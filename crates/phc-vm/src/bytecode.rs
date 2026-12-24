#![forbid(unsafe_code)]

//! Compact, pure safe-Rust bytecode IR, AST-to-bytecode compiler, and static verifier.
//!
//! Supported hot PHP functions and loops are lowered into [`Chunk`]s with indexed local
//! slots and a transient operand stack. The verifier assigns registers once. Every [`Chunk`] must pass [`verify_chunk`] before
//! execution, producing a [`VerifiedChunk`] that guarantees valid opcodes, in-bounds jump
//! targets, in-bounds local/constant indices, and balanced stack depth without underflow
//! or overflow.

use crate::eval::is_superglobal_name;
use crate::fast_hash::FxHashMap;
use phc_syntax::{AssignOp, BinaryOp, Expr, Param, Stmt, UnaryOp};
use phc_value::PhpValue;
use std::collections::VecDeque;
use thiserror::Error;

/// Maximum operand stack depth allowed for a single verified bytecode chunk.
pub const MAX_BYTECODE_STACK_DEPTH: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvokeKind {
    Constructor,
    Method,
    Static(bool),
}

/// Compact bytecode instruction set for hot PHP functions and loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Invoke {
        kind: InvokeKind,
        argc: u16,
    },
    DeclareClass(u32),
    ClassConstant,
    DynamicProperty,
    Allocate,
    ResolveClass(bool),
    Eval,
    Include(phc_syntax::IncludeKind),
    Global(u16),
    Unset(u16),
    UnsetDim(u16),
    StoreDim(u16, bool),
    Alias(u16, u16),
    Quiet(u16),
    StaticLookup(u16),
    StaticInit(u16),
    Closure(u32),
    IterNext {
        source: u16,
        cursor: u16,
        key: Option<u16>,
        value: u16,
        by_ref: bool,
    },
    Yield {
        keyed: bool,
        from: bool,
    },
    ArrayNew,
    ArrayAppend,
    ArraySpread,
    ArrayInsert,
    Cast(phc_syntax::CastKind),
    Magic(phc_syntax::MagicConst),
    Clone,
    Constant(u32),
    UnhandledMatch,
    Throw,
    CatchType(u32),
    Caught,
    Rethrow,
    EndFinally,
    Xor,
    IsNull,
    PushNull,
    PushBool(bool),
    PushInt(i64),
    PushConst(u32),
    Pop,
    Dup,

    LoadLocal(u16),
    /// Stores top of stack into local slot without popping (expression value).
    StoreLocal(u16),
    /// Pops top of stack and stores into local slot (statement assignment).
    StoreLocalPop(u16),
    /// Append the evaluated RHS to the current local, optionally yielding the result.
    ConcatLocal {
        slot: u16,
        keep: bool,
    },
    /// In-place `++$x` / `$x++` when the expression result is discarded.
    IncLocal(u16),
    /// In-place `--$x` / `$x--` when the expression result is discarded.
    DecLocal(u16),
    PreIncLocal(u16),
    PostIncLocal(u16),
    PreDecLocal(u16),
    PostDecLocal(u16),

    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Concat,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,

    Neg,
    Not,
    BitNot,
    UnaryPlus,

    Eq,
    Identical,
    NotEq,
    NotIdentical,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Spaceship,

    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    /// Loop back-edge hook to enforce execution deadline and memory limits.
    CheckLimits,
    /// Preserve the request tick at a compiled file statement boundary.
    Statement,

    GetProperty(u32),
    SetProperty(u32),
    CallMethod {
        receiver: u16,
        name_const: u32,
        argc: u16,
        line: u32,
    },
    CallNamed {
        name_const: u32,
        argc: u16,
        line: u32,
    },
    /// Null labels are positional, true marks unpack, strings are argument names.
    /// A dynamic callable occupies the register before the arguments.
    CallArgs {
        name_const: Option<u32>,
        labels: u32,
        argc: u16,
        line: u32,
    },
    ArrayDimFetch,
    Echo,
    Return,
    Halt,

    /// Explicit malformed opcode sentinel used for known-bad verification controls.
    InvalidOpcode(u16),
}

/// Unverified compiled bytecode chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub code: Vec<Op>,
    pub lines: Vec<u32>,
    pub constants: Vec<PhpValue>,
    pub local_names: Vec<String>,
    pub param_count: u16,
    pub max_stack_depth: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ClosureSite {
    pub returns_reference: bool,
    pub is_static: bool,
    pub params: std::sync::Arc<Vec<Param>>,
    pub uses: Vec<phc_syntax::UseCapture>,
    pub return_type: Option<String>,
    pub body: std::sync::Arc<Vec<Stmt>>,
    pub is_arrow: bool,
}

/// Statically verified bytecode chunk. Can only be constructed via [`verify_chunk`].
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedChunk {
    pub(crate) closures: Box<[ClosureSite]>,
    pub(crate) live: bool,
    inner: Chunk,
    pub(crate) instructions: Box<[Instruction]>,
    pub(crate) frame_slots: usize,
    pub(crate) handlers: Box<[Handler]>,
    frame_free: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Instruction {
    pub op: Op,
    pub line: u32,
    pub dst: u32,
    pub a: u32,
    pub b: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Handler {
    pub start: u32,
    pub end: u32,
    pub catch: Option<u32>,
    pub finally: Option<u32>,
}

impl VerifiedChunk {
    pub(crate) fn check_window(&self) -> Result<(), VerifyError> {
        for (pc, ins) in self.instructions.iter().enumerate() {
            if let Op::Jump(target) | Op::JumpIfTrue(target) | Op::JumpIfFalse(target) = ins.op
                && target as usize >= self.instructions.len()
            {
                return Err(VerifyError::JumpOutOfBounds {
                    pc,
                    target,
                    code_len: self.instructions.len(),
                });
            }
            if let Op::Invoke { argc, .. } = ins.op
                && (ins.dst != ins.a
                    || ins.b != ins.a + 1
                    || ins.a as usize + 2 + usize::from(argc) > self.frame_slots)
            {
                return Err(VerifyError::BadRegister { pc, slot: ins.a });
            }
            if ins.op == Op::ArrayInsert
                && (ins.b != ins.a + 1 || ins.b as usize + 1 >= self.frame_slots)
            {
                return Err(VerifyError::BadRegister { pc, slot: ins.b });
            }
            for slot in [ins.a, ins.b, ins.dst] {
                if slot as usize >= self.frame_slots {
                    return Err(VerifyError::BadRegister { pc, slot });
                }
            }
            if let Op::CallMethod { argc, .. }
            | Op::CallNamed { argc, .. }
            | Op::CallArgs { argc, .. } = ins.op
            {
                let count = usize::from(argc)
                    + usize::from(matches!(
                        ins.op,
                        Op::CallMethod { .. }
                            | Op::CallArgs {
                                name_const: None,
                                ..
                            }
                    ));
                if ins.a != ins.dst || ins.a as usize + count > self.frame_slots {
                    return Err(VerifyError::BadRegister { pc, slot: ins.a });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn frame_free(&self) -> bool {
        self.frame_free
    }
    #[inline]
    pub fn chunk(&self) -> &Chunk {
        &self.inner
    }
}

/// Reasons a PHP AST function or statement block cannot yet be lowered to bytecode.
/// Callers fall back seamlessly to AST evaluation on `CompileError::Unsupported`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CompileError {
    #[error("unsupported construct for bytecode lowering: {0}")]
    Unsupported(&'static str),
    #[error(transparent)]
    Verification(#[from] VerifyError),
    #[error("too many local variables in chunk")]
    TooManyLocals,
    #[error("too many constants in chunk")]
    TooManyConstants,
    #[error("bytecode chunk exceeds maximum instruction length")]
    ChunkTooLarge,
}

/// Static bytecode verification failures. Every check fails closed without panic or UB.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum VerifyError {
    #[error("invalid frame size")]
    InvalidFrame,
    #[error("invalid register {slot} at {pc}")]
    BadRegister { pc: usize, slot: u32 },
    #[error("invalid handler {index}")]
    BadHandler { index: usize },
    #[error("invalid {table} reference {index}")]
    BadReference { table: &'static str, index: usize },
    #[error("bytecode chunk is empty")]
    EmptyChunk,
    #[error("line table length ({lines}) does not match instruction count ({code})")]
    LineTableMismatch { lines: usize, code: usize },
    #[error("invalid opcode {opcode} at pc {pc}")]
    InvalidOpcode { pc: usize, opcode: u16 },
    #[error("jump target {target} at pc {pc} is out of bounds (code_len={code_len})")]
    JumpOutOfBounds {
        pc: usize,
        target: u32,
        code_len: usize,
    },
    #[error("local slot {slot} at pc {pc} is out of bounds (locals={local_count})")]
    LocalOutOfBounds {
        pc: usize,
        slot: u16,
        local_count: usize,
    },
    #[error("constant index {index} at pc {pc} is out of bounds (constants={const_count})")]
    ConstOutOfBounds {
        pc: usize,
        index: u32,
        const_count: usize,
    },
    #[error("stack underflow at pc {pc}: depth {depth}, needed {needed}")]
    StackUnderflow {
        pc: usize,
        depth: usize,
        needed: usize,
    },
    #[error("stack overflow at pc {pc}: depth {depth} exceeds max {max_depth}")]
    StackOverflow {
        pc: usize,
        depth: usize,
        max_depth: usize,
    },
    #[error("stack depth mismatch at pc {pc}: expected {expected}, got {actual}")]
    StackDepthMismatch {
        pc: usize,
        expected: usize,
        actual: usize,
    },
    #[error("control flow falls off end of chunk at pc {pc} without Return or Halt")]
    MissingTerminator { pc: usize },
}

/// Statically verify a [`Chunk`] before execution.
pub fn verify_chunk(chunk: Chunk) -> Result<VerifiedChunk, VerifyError> {
    verify_with_handlers(chunk, Box::default())
}

pub fn verify_with_handlers(
    chunk: Chunk,
    handlers: Box<[Handler]>,
) -> Result<VerifiedChunk, VerifyError> {
    verify_body(chunk, handlers, Box::default(), 0)
}

fn verify_body(
    chunk: Chunk,
    handlers: Box<[Handler]>,
    closures: Box<[ClosureSite]>,
    statements: usize,
) -> Result<VerifiedChunk, VerifyError> {
    let code_len = chunk.code.len();
    if code_len == 0 {
        return Err(VerifyError::EmptyChunk);
    }
    if chunk.lines.len() != code_len {
        return Err(VerifyError::LineTableMismatch {
            lines: chunk.lines.len(),
            code: code_len,
        });
    }
    let max_depth = usize::from(chunk.max_stack_depth).min(MAX_BYTECODE_STACK_DEPTH);
    let local_count = chunk.local_names.len();
    let const_count = chunk.constants.len();

    let mut visited_depth: Vec<Option<usize>> = vec![None; code_len];
    let mut worklist: VecDeque<(usize, usize)> = VecDeque::new();
    visited_depth[0] = Some(0);
    worklist.push_back((0, 0));

    if usize::from(chunk.param_count) > local_count
        || local_count > 65536
        || usize::from(chunk.max_stack_depth) > MAX_BYTECODE_STACK_DEPTH
    {
        return Err(VerifyError::InvalidFrame);
    }
    for (index, h) in handlers.iter().enumerate() {
        if h.start >= h.end
            || h.end as usize > code_len
            || h.catch.or(h.finally).is_none()
            || h.catch.zip(h.finally).is_some_and(|(c, f)| c >= f)
        {
            return Err(VerifyError::BadHandler { index });
        }
        for target in [h.catch, h.finally].into_iter().flatten() {
            if target < h.end || target as usize >= code_len {
                return Err(VerifyError::BadHandler { index });
            }
            if visited_depth[target as usize].replace(0).is_none() {
                worklist.push_back((target as usize, 0));
            }
        }
    }
    // Check operands even in unreachable compiler IR.
    let mut live = false;
    let mut effects = Vec::with_capacity(code_len);
    for pc in 0..code_len {
        let op = chunk.code[pc];
        if let Op::CallMethod { receiver: slot, .. } = op
            && usize::from(slot) >= local_count
        {
            return Err(VerifyError::LocalOutOfBounds {
                pc,
                slot,
                local_count,
            });
        }
        let (pops, pushes, fallthrough, jump_target): (usize, usize, bool, Option<u32>) = match op {
            Op::Invoke { argc, kind } => {
                live |= matches!(kind, InvokeKind::Static(_));
                (2 + usize::from(argc), 1, true, None)
            }
            Op::DeclareClass(index) => {
                if index as usize >= statements {
                    return Err(VerifyError::BadReference {
                        table: "class statement",
                        index: index as usize,
                    });
                }
                (0, 0, true, None)
            }
            Op::ClassConstant | Op::DynamicProperty => (2, 1, true, None),
            Op::Allocate | Op::ResolveClass(_) => (1, 1, true, None),
            Op::Eval | Op::Include(_) => {
                live = true;
                (1, 1, true, None)
            }
            Op::Closure(idx) => {
                if idx as usize >= closures.len() {
                    return Err(VerifyError::BadReference {
                        table: "closure",
                        index: idx as usize,
                    });
                }
                live = true;
                (0, 1, true, None)
            }
            Op::IterNext {
                source,
                cursor,
                key,
                value,
                ..
            } => {
                for slot in [source, cursor, value].into_iter().chain(key) {
                    if usize::from(slot) >= local_count {
                        return Err(VerifyError::LocalOutOfBounds {
                            pc,
                            slot,
                            local_count,
                        });
                    }
                }
                live = true;
                (0, 1, true, None)
            }
            Op::Global(slot)
            | Op::Unset(slot)
            | Op::UnsetDim(slot)
            | Op::StoreDim(slot, _)
            | Op::Alias(slot, _)
            | Op::StaticLookup(slot)
            | Op::StaticInit(slot)
            | Op::Quiet(slot) => {
                if usize::from(slot) >= local_count {
                    return Err(VerifyError::LocalOutOfBounds {
                        pc,
                        slot,
                        local_count,
                    });
                }
                if let Op::Alias(_, slot) = op
                    && usize::from(slot) >= local_count
                {
                    return Err(VerifyError::LocalOutOfBounds {
                        pc,
                        slot,
                        local_count,
                    });
                }
                live = true;
                match op {
                    Op::StoreDim(_, key) => (1 + usize::from(key), 1, true, None),
                    Op::UnsetDim(_) | Op::StaticInit(_) => (1, 0, true, None),
                    Op::Alias(..) | Op::StaticLookup(_) | Op::Quiet(_) => (0, 1, true, None),
                    _ => (0, 0, true, None),
                }
            }
            Op::Yield { keyed, .. } => (1 + usize::from(keyed), 1, true, None),
            Op::ArrayNew | Op::Magic(_) | Op::Caught => (0, 1, true, None),
            Op::ArrayAppend | Op::ArraySpread | Op::Xor => (2, 1, true, None),
            Op::ArrayInsert => (3, 1, true, None),
            Op::Cast(_) | Op::Clone | Op::IsNull => (1, 1, true, None),
            Op::UnhandledMatch | Op::Throw => (1, 0, false, None),
            Op::Rethrow => (0, 0, false, None),
            Op::EndFinally => (0, 0, true, None),
            Op::Constant(idx) | Op::CatchType(idx) => {
                if !matches!(chunk.constants.get(idx as usize), Some(PhpValue::String(_))) {
                    return Err(VerifyError::BadReference {
                        table: "name",
                        index: idx as usize,
                    });
                }
                (0, 1, true, None)
            }
            Op::PushNull | Op::PushBool(_) | Op::PushInt(_) => (0, 1, true, None),
            Op::PushConst(idx) => {
                if (idx as usize) >= const_count {
                    return Err(VerifyError::ConstOutOfBounds {
                        pc,
                        index: idx,
                        const_count,
                    });
                }
                (0, 1, true, None)
            }
            Op::Pop => (1, 0, true, None),
            Op::Dup => (1, 2, true, None),
            Op::LoadLocal(slot)
            | Op::PreIncLocal(slot)
            | Op::PostIncLocal(slot)
            | Op::PreDecLocal(slot)
            | Op::PostDecLocal(slot) => {
                if usize::from(slot) >= local_count {
                    return Err(VerifyError::LocalOutOfBounds {
                        pc,
                        slot,
                        local_count,
                    });
                }
                (0, 1, true, None)
            }
            Op::StoreLocal(slot) | Op::ConcatLocal { slot, keep: true } => {
                if usize::from(slot) >= local_count {
                    return Err(VerifyError::LocalOutOfBounds {
                        pc,
                        slot,
                        local_count,
                    });
                }
                (1, 1, true, None)
            }
            Op::StoreLocalPop(slot) | Op::ConcatLocal { slot, keep: false } => {
                if usize::from(slot) >= local_count {
                    return Err(VerifyError::LocalOutOfBounds {
                        pc,
                        slot,
                        local_count,
                    });
                }
                (1, 0, true, None)
            }
            Op::IncLocal(slot) | Op::DecLocal(slot) => {
                if usize::from(slot) >= local_count {
                    return Err(VerifyError::LocalOutOfBounds {
                        pc,
                        slot,
                        local_count,
                    });
                }
                (0, 0, true, None)
            }
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Pow
            | Op::Concat
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::Eq
            | Op::Identical
            | Op::NotEq
            | Op::NotIdentical
            | Op::Lt
            | Op::LtEq
            | Op::Gt
            | Op::GtEq
            | Op::Spaceship
            | Op::ArrayDimFetch => (2, 1, true, None),
            Op::Neg | Op::Not | Op::BitNot | Op::UnaryPlus => (1, 1, true, None),
            Op::Jump(target) => (0, 0, false, Some(target)),
            Op::JumpIfFalse(target) | Op::JumpIfTrue(target) => (1, 0, true, Some(target)),
            Op::CheckLimits | Op::Statement => (0, 0, true, None),
            Op::GetProperty(index) | Op::SetProperty(index) => {
                if index as usize >= const_count {
                    return Err(VerifyError::ConstOutOfBounds {
                        pc,
                        index,
                        const_count,
                    });
                }
                (
                    if matches!(op, Op::SetProperty(_)) {
                        2
                    } else {
                        1
                    },
                    1,
                    true,
                    None,
                )
            }
            Op::CallMethod {
                name_const, argc, ..
            }
            | Op::CallNamed {
                name_const, argc, ..
            } => {
                if (name_const as usize) >= const_count {
                    return Err(VerifyError::ConstOutOfBounds {
                        pc,
                        index: name_const,
                        const_count,
                    });
                }
                (
                    usize::from(argc) + usize::from(matches!(op, Op::CallMethod { .. })),
                    1,
                    true,
                    None,
                )
            }
            Op::CallArgs {
                name_const,
                labels,
                argc,
                ..
            } => {
                let start = labels as usize;
                let count = usize::from(argc);
                if name_const.is_some_and(|idx| {
                    !matches!(chunk.constants.get(idx as usize), Some(PhpValue::String(_)))
                }) || chunk
                    .constants
                    .get(start..start.saturating_add(count))
                    .is_none_or(|tags| {
                        tags.iter().any(|tag| {
                            !matches!(
                                tag,
                                PhpValue::Null | PhpValue::Bool(true) | PhpValue::String(_)
                            )
                        })
                    })
                {
                    return Err(VerifyError::BadReference {
                        table: "call descriptor",
                        index: pc,
                    });
                }
                (count + usize::from(name_const.is_none()), 1, true, None)
            }
            Op::Echo => (1, 0, true, None),
            Op::Return => (1, 0, false, None),
            Op::Halt => (0, 0, false, None),
            Op::InvalidOpcode(opcode) => {
                return Err(VerifyError::InvalidOpcode { pc, opcode });
            }
        };

        if let Some(target) = jump_target
            && target as usize >= code_len
        {
            return Err(VerifyError::JumpOutOfBounds {
                pc,
                target,
                code_len,
            });
        }
        effects.push((pops, pushes, fallthrough, jump_target));
    }
    let mut instructions = vec![
        Instruction {
            op: Op::Halt,
            line: 0,
            dst: 0,
            a: 0,
            b: 0
        };
        code_len
    ];
    let mut frame_slots = local_count.max(1);
    while let Some((pc, depth)) = worklist.pop_front() {
        let (pops, pushes, fallthrough, jump_target) = effects[pc];
        if depth < pops {
            return Err(VerifyError::StackUnderflow {
                pc,
                depth,
                needed: pops,
            });
        }
        let next_depth = depth - pops + pushes;
        if next_depth > max_depth {
            return Err(VerifyError::StackOverflow {
                pc,
                depth: next_depth,
                max_depth,
            });
        }

        // A join has one verified depth, so every edge agrees on temporary registers.
        frame_slots = frame_slots.max(local_count + next_depth);
        let first = (local_count + depth - pops) as u32;
        let op = chunk.code[pc];
        instructions[pc] = Instruction {
            op,
            line: chunk.lines[pc],
            a: if pops > 0 || matches!(op, Op::CallNamed { .. } | Op::CallArgs { .. }) {
                first
            } else {
                0
            },
            b: if pops > 1 { first + 1 } else { 0 },
            dst: if pushes > 0 {
                first + pushes as u32 - 1
            } else {
                0
            },
        };
        if let Some(target) = jump_target {
            let target_idx = target as usize;
            match visited_depth[target_idx] {
                None => {
                    visited_depth[target_idx] = Some(next_depth);
                    worklist.push_back((target_idx, next_depth));
                }
                Some(prev) if prev != next_depth => {
                    return Err(VerifyError::StackDepthMismatch {
                        pc: target_idx,
                        expected: prev,
                        actual: next_depth,
                    });
                }
                Some(_) => {}
            }
        }

        if fallthrough {
            let next_pc = pc + 1;
            if next_pc >= code_len {
                return Err(VerifyError::MissingTerminator { pc });
            }
            match visited_depth[next_pc] {
                None => {
                    visited_depth[next_pc] = Some(next_depth);
                    worklist.push_back((next_pc, next_depth));
                }
                Some(prev) if prev != next_depth => {
                    return Err(VerifyError::StackDepthMismatch {
                        pc: next_pc,
                        expected: prev,
                        actual: next_depth,
                    });
                }
                Some(_) => {}
            }
        }
    }

    let frame_free = !live
        && !chunk.local_names.iter().any(|n| n == "this")
        && !chunk.code.iter().any(|op| {
            matches!(
                op,
                Op::CallMethod { .. }
                    | Op::Invoke { .. }
                    | Op::Allocate
                    | Op::ResolveClass(_)
                    | Op::DynamicProperty
                    | Op::GetProperty(_)
                    | Op::SetProperty(_)
                    | Op::CallNamed { .. }
                    | Op::CallArgs { .. }
            )
        });
    if handlers.is_empty() && !live {
        fuse_arithmetic(&mut instructions);
    }
    let verified = VerifiedChunk {
        live,
        closures,
        inner: chunk,
        frame_free,
        frame_slots,
        instructions: instructions.into(),
        handlers,
    };
    verified.check_window()?;
    Ok(verified)
}

// Fuse only within a basic block. Reads happen before the store even if
// either source aliases the destination. Preserve IR PCs for handler chunks.
fn fuse_arithmetic(code: &mut Vec<Instruction>) {
    let mut targets = vec![false; code.len()];
    for ins in code.iter() {
        if let Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) = ins.op {
            targets[t as usize] = true;
        }
    }
    let mut remap = vec![0; code.len()];
    let (mut read, mut write) = (0, 0);
    while read < code.len() {
        remap[read] = write as u32;
        if let [x, y, op, store, ..] = &code[read..]
            && let (
                Op::LoadLocal(a),
                Op::LoadLocal(b),
                Op::Add | Op::Sub | Op::Mul,
                Op::StoreLocalPop(dst),
            ) = (x.op, y.op, op.op, store.op)
            && !targets[read + 1..read + 4].contains(&true)
        {
            code[write] = Instruction {
                op: op.op,
                line: op.line,
                a: a.into(),
                b: b.into(),
                dst: dst.into(),
            };
            read += 4;
        } else {
            code[write] = code[read];
            read += 1;
        }
        write += 1;
    }
    code.truncate(write);
    for ins in code {
        if let Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) = &mut ins.op {
            *t = remap[*t as usize];
        }
    }
}

struct LoopContext {
    break_patches: Vec<usize>,
    continue_patches: Vec<usize>,
}

struct Compiler {
    bound: bool,
    code: Vec<Op>,
    lines: Vec<u32>,
    constants: Vec<PhpValue>,
    local_names: Vec<String>,
    local_map: FxHashMap<String, u16>,
    statements: usize,
    closures: Vec<ClosureSite>,
    handlers: Vec<Handler>,
    loops: Vec<LoopContext>,
    current_line: u32,
}

impl Compiler {
    fn new() -> Self {
        Self {
            bound: false,
            code: Vec::new(),
            lines: Vec::new(),
            constants: Vec::new(),
            local_names: Vec::new(),
            local_map: FxHashMap::default(),
            statements: 0,
            closures: Vec::new(),
            handlers: Vec::new(),
            loops: Vec::new(),
            current_line: 1,
        }
    }

    fn emit(&mut self, op: Op) -> Result<usize, CompileError> {
        if self.code.len() >= u32::MAX as usize {
            return Err(CompileError::ChunkTooLarge);
        }
        let idx = self.code.len();
        self.code.push(op);
        self.lines.push(self.current_line);
        Ok(idx)
    }

    fn patch_jump(&mut self, patch_idx: usize, target: usize) -> Result<(), CompileError> {
        let target_u32 = u32::try_from(target).map_err(|_| CompileError::ChunkTooLarge)?;
        match self.code[patch_idx] {
            Op::Jump(_) => self.code[patch_idx] = Op::Jump(target_u32),
            Op::JumpIfFalse(_) => self.code[patch_idx] = Op::JumpIfFalse(target_u32),
            Op::JumpIfTrue(_) => self.code[patch_idx] = Op::JumpIfTrue(target_u32),
            _ => return Err(CompileError::Unsupported("invalid jump patch")),
        }
        Ok(())
    }

    fn add_const(&mut self, val: PhpValue) -> Result<u32, CompileError> {
        let idx =
            u32::try_from(self.constants.len()).map_err(|_| CompileError::TooManyConstants)?;
        self.constants.push(val);
        Ok(idx)
    }

    fn intern_local(&mut self, name: &str) -> Result<u16, CompileError> {
        if name == "this" || is_superglobal_name(name) {
            return Err(CompileError::Unsupported("superglobal or $this"));
        }
        self.allocate_slot(name)
    }
    fn allocate_slot(&mut self, name: &str) -> Result<u16, CompileError> {
        if let Some(&slot) = self.local_map.get(name) {
            return Ok(slot);
        }
        let slot =
            u16::try_from(self.local_names.len()).map_err(|_| CompileError::TooManyLocals)?;
        self.local_names.push(name.to_string());
        self.local_map.insert(name.to_string(), slot);
        Ok(slot)
    }

    fn compile_stmts(&mut self, stmts: &[Stmt]) -> Result<(), CompileError> {
        for stmt in stmts {
            self.compile_stmt(stmt)?;
        }
        Ok(())
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), CompileError> {
        match stmt {
            Stmt::Global { vars } => {
                for name in vars {
                    let slot = self.intern_local(name)?;
                    self.emit(Op::Global(slot))?;
                }
                Ok(())
            }
            Stmt::StaticVar { vars } => {
                for (name, init) in vars {
                    let slot = self.intern_local(name)?;
                    self.emit(Op::StaticLookup(slot))?;
                    let skip = self.emit(Op::JumpIfTrue(0))?;
                    if let Some(expr) = init {
                        self.compile_expr(expr)?;
                    } else {
                        self.emit(Op::PushNull)?;
                    }
                    self.emit(Op::StaticInit(slot))?;
                    self.patch_jump(skip, self.code.len())?;
                }
                Ok(())
            }
            Stmt::Unset { targets } => {
                for target in targets {
                    match target {
                        Expr::Variable(name) => {
                            let slot = self.intern_local(name)?;
                            self.emit(Op::Unset(slot))?;
                        }
                        Expr::ArrayDimFetch {
                            target,
                            index: Some(key),
                        } if matches!(target.as_ref(), Expr::Variable(_)) => {
                            let Expr::Variable(name) = target.as_ref() else {
                                unreachable!()
                            };
                            let slot = self.intern_local(name)?;
                            self.compile_expr(key)?;
                            self.emit(Op::UnsetDim(slot))?;
                        }
                        _ => return Err(CompileError::Unsupported("unset target")),
                    }
                }
                Ok(())
            }
            Stmt::Foreach {
                iterable,
                key_var,
                value_var,
                by_ref,
                body,
            } => {
                let Expr::Variable(name) = value_var else {
                    return Err(CompileError::Unsupported("foreach destructuring"));
                };
                let value = self.intern_local(name)?;
                let key = match key_var {
                    Some(Expr::Variable(name)) => Some(self.intern_local(name)?),
                    None => None,
                    _ => return Err(CompileError::Unsupported("foreach key")),
                };
                let source = if *by_ref {
                    let Expr::Variable(name) = iterable else {
                        return Err(CompileError::Unsupported("foreach reference source"));
                    };
                    self.intern_local(name)?
                } else {
                    let temp = self.allocate_slot(&format!("\0iter{}", self.code.len()))?;
                    self.compile_expr(iterable)?;
                    self.emit(Op::StoreLocalPop(temp))?;
                    temp
                };
                let cursor = self.allocate_slot(&format!("\0pos{}", self.code.len()))?;
                self.emit(Op::PushInt(0))?;
                self.emit(Op::StoreLocalPop(cursor))?;
                let top = self.emit(Op::CheckLimits)?;
                self.emit(Op::IterNext {
                    source,
                    cursor,
                    key,
                    value,
                    by_ref: *by_ref,
                })?;
                let exit = self.emit(Op::JumpIfFalse(0))?;
                self.loops.push(LoopContext {
                    break_patches: vec![exit],
                    continue_patches: vec![],
                });
                self.compile_stmts(body)?;
                self.emit(Op::Jump(top as u32))?;
                let ctx = self.loops.pop().expect("loop context");
                for jump in ctx.continue_patches {
                    self.patch_jump(jump, top)?;
                }
                for jump in ctx.break_patches {
                    self.patch_jump(jump, self.code.len())?;
                }
                if !by_ref {
                    self.emit(Op::PushNull)?;
                    self.emit(Op::StoreLocalPop(source))?;
                }
                Ok(())
            }
            Stmt::InlineHtml(html) => {
                let idx = self.add_const(PhpValue::String(html.clone()))?;
                self.emit(Op::PushConst(idx))?;
                self.emit(Op::Echo)?;
                Ok(())
            }
            Stmt::Declare { body, .. } => self.compile_stmts(body.as_deref().unwrap_or_default()),
            Stmt::Use { .. } | Stmt::Namespace { body: None, .. } => Ok(()),
            Stmt::Throw(expr) => {
                self.compile_expr(expr)?;
                self.emit(Op::Throw)?;
                Ok(())
            }
            Stmt::Try {
                body,
                catches,
                finally_body,
            } => {
                let start = self.code.len() as u32;
                self.compile_stmts(body)?;
                let mut exits = vec![self.emit(Op::Jump(0))?];
                if !catches.is_empty() {
                    let end = self.code.len() as u32;
                    self.handlers.push(Handler {
                        start,
                        end,
                        catch: Some(end),
                        finally: None,
                    });
                    for clause in catches {
                        let mut matches = Vec::new();
                        for ty in &clause.types {
                            let index = self.add_const(PhpValue::from_string(ty))?;
                            self.emit(Op::CatchType(index))?;
                            matches.push(self.emit(Op::JumpIfTrue(0))?);
                        }
                        let next = self.emit(Op::Jump(0))?;
                        for jump in matches {
                            self.patch_jump(jump, self.code.len())?;
                        }
                        self.emit(Op::Caught)?;
                        if let Some(name) = &clause.var {
                            let slot = self.intern_local(name)?;
                            self.emit(Op::StoreLocalPop(slot))?;
                        } else {
                            self.emit(Op::Pop)?;
                        }
                        self.compile_stmts(&clause.body)?;
                        exits.push(self.emit(Op::Jump(0))?);
                        self.patch_jump(next, self.code.len())?;
                    }
                    self.emit(Op::Rethrow)?;
                }
                if let Some(finally) = finally_body {
                    let end = self.code.len() as u32;
                    self.handlers.push(Handler {
                        start,
                        end,
                        catch: None,
                        finally: Some(end),
                    });
                    self.compile_stmts(finally)?;
                    self.emit(Op::EndFinally)?;
                }
                for exit in exits {
                    self.patch_jump(exit, self.code.len())?;
                }
                Ok(())
            }
            Stmt::Noop => Ok(()),
            Stmt::Block(stmts) => self.compile_stmts(stmts),
            Stmt::Echo(exprs) => {
                for expr in exprs {
                    self.compile_expr(expr)?;
                    self.emit(Op::Echo)?;
                }
                Ok(())
            }
            Stmt::Expr { expr, line } => {
                self.current_line = *line;
                self.compile_expr_discard(expr)
            }
            Stmt::Return(expr) => {
                if let Some(e) = expr {
                    self.compile_expr(e)?;
                } else {
                    self.emit(Op::PushNull)?;
                }
                self.emit(Op::Return)?;
                Ok(())
            }
            Stmt::If {
                condition,
                then_branch,
                elseif_branches,
                else_branch,
            } => {
                let mut end_jumps = Vec::new();
                self.compile_expr(condition)?;
                let mut false_jump = self.emit(Op::JumpIfFalse(0))?;
                self.compile_stmts(then_branch)?;
                if !elseif_branches.is_empty() || else_branch.is_some() {
                    end_jumps.push(self.emit(Op::Jump(0))?);
                }
                let next_target = self.code.len();
                self.patch_jump(false_jump, next_target)?;

                for (cond, body) in elseif_branches {
                    self.compile_expr(cond)?;
                    false_jump = self.emit(Op::JumpIfFalse(0))?;
                    self.compile_stmts(body)?;
                    end_jumps.push(self.emit(Op::Jump(0))?);
                    let next_target = self.code.len();
                    self.patch_jump(false_jump, next_target)?;
                }

                if let Some(else_stmts) = else_branch {
                    self.compile_stmts(else_stmts)?;
                }
                let end_target = self.code.len();
                for j in end_jumps {
                    self.patch_jump(j, end_target)?;
                }
                Ok(())
            }
            Stmt::While { condition, body } => {
                let loop_start = self.code.len();
                self.emit(Op::CheckLimits)?;
                self.compile_expr(condition)?;
                let exit_jump = self.emit(Op::JumpIfFalse(0))?;

                self.loops.push(LoopContext {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });
                self.compile_stmts(body)?;
                let ctx = self.loops.pop().expect("loop context balanced");

                for c in ctx.continue_patches {
                    self.patch_jump(c, loop_start)?;
                }
                self.emit(Op::Jump(
                    u32::try_from(loop_start).map_err(|_| CompileError::ChunkTooLarge)?,
                ))?;
                let loop_end = self.code.len();
                self.patch_jump(exit_jump, loop_end)?;
                for b in ctx.break_patches {
                    self.patch_jump(b, loop_end)?;
                }
                Ok(())
            }
            Stmt::DoWhile { body, condition } => {
                let loop_start = self.code.len();
                self.loops.push(LoopContext {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });
                self.compile_stmts(body)?;
                let ctx = self.loops.pop().expect("loop context balanced");

                let cond_start = self.code.len();
                for c in ctx.continue_patches {
                    self.patch_jump(c, cond_start)?;
                }
                self.emit(Op::CheckLimits)?;
                self.compile_expr(condition)?;
                self.emit(Op::JumpIfTrue(
                    u32::try_from(loop_start).map_err(|_| CompileError::ChunkTooLarge)?,
                ))?;
                let loop_end = self.code.len();
                for b in ctx.break_patches {
                    self.patch_jump(b, loop_end)?;
                }
                Ok(())
            }
            Stmt::For {
                init,
                condition,
                update,
                body,
            } => {
                for expr in init {
                    self.compile_expr_discard(expr)?;
                }
                let cond_start = self.code.len();
                self.emit(Op::CheckLimits)?;
                let exit_jump = if condition.is_empty() {
                    None
                } else {
                    for expr in &condition[..condition.len() - 1] {
                        self.compile_expr_discard(expr)?;
                    }
                    self.compile_expr(condition.last().expect("non-empty"))?;
                    Some(self.emit(Op::JumpIfFalse(0))?)
                };

                self.loops.push(LoopContext {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });
                self.compile_stmts(body)?;
                let ctx = self.loops.pop().expect("loop context balanced");

                let update_start = self.code.len();
                for c in ctx.continue_patches {
                    self.patch_jump(c, update_start)?;
                }
                for expr in update {
                    self.compile_expr_discard(expr)?;
                }
                self.emit(Op::Jump(
                    u32::try_from(cond_start).map_err(|_| CompileError::ChunkTooLarge)?,
                ))?;
                let loop_end = self.code.len();
                if let Some(ej) = exit_jump {
                    self.patch_jump(ej, loop_end)?;
                }
                for b in ctx.break_patches {
                    self.patch_jump(b, loop_end)?;
                }
                Ok(())
            }
            Stmt::Break(level) => {
                let n = match level {
                    None => 1,
                    Some(Expr::Int(n)) if *n > 0 => *n as usize,
                    _ => return Err(CompileError::Unsupported("loop depth")),
                };
                let j = self.emit(Op::Jump(0))?;
                let ctx = self
                    .loops
                    .iter_mut()
                    .rev()
                    .nth(n - 1)
                    .ok_or(CompileError::Unsupported("break outside loop"))?;
                ctx.break_patches.push(j);
                Ok(())
            }
            Stmt::Continue(level) => {
                let n = match level {
                    None => 1,
                    Some(Expr::Int(n)) if *n > 0 => *n as usize,
                    _ => return Err(CompileError::Unsupported("loop depth")),
                };
                let j = self.emit(Op::Jump(0))?;
                let ctx = self
                    .loops
                    .iter_mut()
                    .rev()
                    .nth(n - 1)
                    .ok_or(CompileError::Unsupported("continue outside loop"))?;
                ctx.continue_patches.push(j);
                Ok(())
            }
            _ => Err(CompileError::Unsupported("statement")),
        }
    }

    fn compile_expr_discard(&mut self, expr: &Expr) -> Result<(), CompileError> {
        match expr {
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } => {
                if let Expr::Variable(name) = target.as_ref() {
                    let slot = self.intern_local(name)?;
                    self.compile_expr(value)?;
                    self.emit(Op::StoreLocalPop(slot))?;
                    return Ok(());
                }
                self.compile_expr(expr)?;
                self.emit(Op::Pop)?;
                Ok(())
            }
            Expr::Assign {
                op: AssignOp::AssignRef | AssignOp::NullCoalesceAssign,
                ..
            } => {
                self.compile_expr(expr)?;
                self.emit(Op::Pop)?;
                Ok(())
            }
            Expr::Assign { op, target, value } => {
                let Some(bin_op) = compound_assign_op(*op) else {
                    return Err(CompileError::Unsupported("assign op"));
                };
                if let Expr::Variable(name) = target.as_ref() {
                    let slot = self.intern_local(name)?;
                    if *op == AssignOp::ConcatAssign {
                        self.compile_expr(value)?;
                        self.emit(Op::ConcatLocal { slot, keep: false })?;
                    } else {
                        self.emit(Op::LoadLocal(slot))?;
                        self.compile_expr(value)?;
                        self.emit(bin_op)?;
                        self.emit(Op::StoreLocalPop(slot))?;
                    }
                    return Ok(());
                }
                Err(CompileError::Unsupported("non-local compound assignment"))
            }
            Expr::Unary {
                op: UnaryOp::PreInc | UnaryOp::PostInc,
                expr: inner,
            } => {
                if let Expr::Variable(name) = inner.as_ref() {
                    let slot = self.intern_local(name)?;
                    self.emit(Op::IncLocal(slot))?;
                    return Ok(());
                }
                Err(CompileError::Unsupported("non-local inc"))
            }
            Expr::Unary {
                op: UnaryOp::PreDec | UnaryOp::PostDec,
                expr: inner,
            } => {
                if let Expr::Variable(name) = inner.as_ref() {
                    let slot = self.intern_local(name)?;
                    self.emit(Op::DecLocal(slot))?;
                    return Ok(());
                }
                Err(CompileError::Unsupported("non-local dec"))
            }
            _ => {
                self.compile_expr(expr)?;
                self.emit(Op::Pop)?;
                Ok(())
            }
        }
    }

    fn null_guard(&mut self, nullsafe: bool) -> Result<Option<usize>, CompileError> {
        if !nullsafe {
            return Ok(None);
        }
        self.emit(Op::Dup)?;
        self.emit(Op::IsNull)?;
        Ok(Some(self.emit(Op::JumpIfTrue(0))?))
    }

    fn class_value(&mut self, class: &Expr) -> Result<(), CompileError> {
        if let Expr::Constant(name) = class {
            let idx = self.add_const(PhpValue::from_string(name))?;
            self.emit(Op::PushConst(idx))?;
            self.emit(Op::ResolveClass(false))?;
        } else {
            self.compile_expr(class)?;
            self.emit(Op::ResolveClass(true))?;
        }
        Ok(())
    }

    fn invoke(
        &mut self,
        args: &[phc_syntax::CallArg],
        kind: InvokeKind,
        line: u32,
    ) -> Result<(), CompileError> {
        for arg in args {
            if arg.unpack || arg.name.is_some() {
                return Err(CompileError::Unsupported("complex member argument"));
            }
            self.compile_expr(&arg.value)?;
        }
        let argc = u16::try_from(args.len()).map_err(|_| CompileError::ChunkTooLarge)?;
        self.current_line = line;
        self.emit(Op::Invoke { kind, argc })?;
        Ok(())
    }

    fn destructure(
        &mut self,
        index: usize,
        key: Option<&Expr>,
        target: &Expr,
    ) -> Result<(), CompileError> {
        self.emit(Op::Dup)?;
        if let Some(key) = key {
            self.compile_expr(key)?;
        } else {
            self.emit(Op::PushInt(index as i64))?;
        }
        self.emit(Op::ArrayDimFetch)?;
        let Expr::Variable(name) = target else {
            return Err(CompileError::Unsupported("destructure target"));
        };
        let slot = self.intern_local(name)?;
        self.emit(Op::StoreLocalPop(slot))?;
        Ok(())
    }

    fn quiet(&mut self, expr: &Expr) -> Result<(), CompileError> {
        if let Expr::Variable(name) = expr {
            let slot = self.intern_local(name)?;
            self.emit(Op::Quiet(slot))?;
            Ok(())
        } else {
            self.compile_expr(expr)
        }
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<(), CompileError> {
        match expr {
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } if matches!(
                target.as_ref(),
                Expr::ArrayLiteral(_) | Expr::ListDestructure(_)
            ) =>
            {
                self.compile_expr(value)?;
                match target.as_ref() {
                    Expr::ArrayLiteral(items) => {
                        for (i, item) in items.iter().enumerate() {
                            if item.by_ref || item.unpack {
                                return Err(CompileError::Unsupported("destructure reference"));
                            }
                            self.destructure(i, item.key.as_ref(), &item.value)?;
                        }
                    }
                    Expr::ListDestructure(items) => {
                        for (i, item) in items.iter().enumerate() {
                            if let Some((key, target)) = item {
                                self.destructure(i, key.as_ref(), target)?;
                            }
                        }
                    }
                    _ => unreachable!(),
                }
                Ok(())
            }
            Expr::ClassConstant { class, name } if !name.eq_ignore_ascii_case("class") => {
                self.class_value(class)?;
                let idx = self.add_const(PhpValue::from_string(name))?;
                self.emit(Op::PushConst(idx))?;
                self.emit(Op::ClassConstant)?;
                Ok(())
            }
            Expr::DynamicClassConstant { class, name } => {
                self.class_value(class)?;
                self.compile_expr(name)?;
                self.emit(Op::ClassConstant)?;
                Ok(())
            }
            Expr::Eval(expr) => {
                self.compile_expr(expr)?;
                self.emit(Op::Eval)?;
                Ok(())
            }
            Expr::Include { kind, path, line } => {
                self.current_line = *line;
                self.compile_expr(path)?;
                self.emit(Op::Include(*kind))?;
                Ok(())
            }
            Expr::New { class, args, line } => {
                self.current_line = *line;
                self.class_value(class)?;
                self.emit(Op::Allocate)?;
                self.emit(Op::Dup)?;
                let name = self.add_const(PhpValue::from_string("__construct"))?;
                self.emit(Op::PushConst(name))?;
                self.invoke(args, InvokeKind::Constructor, *line)?;
                self.emit(Op::Pop)?;
                Ok(())
            }
            Expr::StaticCall {
                class,
                method,
                args,
                line,
            } => {
                let forward = matches!(class.as_ref(),Expr::Constant(name) if matches!(name.to_ascii_lowercase().as_str(),"self"|"parent"|"static"));
                self.class_value(class)?;
                self.compile_expr(method)?;
                self.invoke(args, InvokeKind::Static(forward), *line)
            }
            Expr::PropertyFetch {
                target,
                property,
                nullsafe,
            } if *nullsafe || !self.bound || !matches!(property.as_ref(), Expr::String(_)) => {
                self.compile_expr(target)?;
                let skip = self.null_guard(*nullsafe)?;
                if let Expr::String(name) = property.as_ref() {
                    let index = self.add_const(PhpValue::String(name.clone()))?;
                    self.emit(Op::GetProperty(index))?;
                } else {
                    self.compile_expr(property)?;
                    self.emit(Op::DynamicProperty)?;
                }
                if let Some(skip) = skip {
                    self.patch_jump(skip, self.code.len())?;
                }
                Ok(())
            }
            Expr::MethodCall {
                target,
                method,
                args,
                line,
                nullsafe,
            } if *nullsafe
                || !self.bound
                || !matches!(method.as_ref(), Expr::String(_))
                || !matches!(target.as_ref(), Expr::Variable(_)) =>
            {
                self.compile_expr(target)?;
                let skip = self.null_guard(*nullsafe)?;
                self.compile_expr(method)?;
                self.invoke(args, InvokeKind::Method, *line)?;
                if let Some(skip) = skip {
                    self.patch_jump(skip, self.code.len())?;
                }
                Ok(())
            }
            Expr::Closure {
                returns_reference,
                is_static,
                params,
                uses,
                return_type,
                body,
                is_arrow,
            } => {
                let idx =
                    u32::try_from(self.closures.len()).map_err(|_| CompileError::ChunkTooLarge)?;
                self.closures.push(ClosureSite {
                    returns_reference: *returns_reference,
                    is_static: *is_static,
                    params: params.clone(),
                    uses: uses.clone(),
                    return_type: return_type.clone(),
                    body: body.clone(),
                    is_arrow: *is_arrow,
                });
                self.emit(Op::Closure(idx))?;
                Ok(())
            }
            Expr::Assign {
                op: AssignOp::AssignRef,
                target,
                value,
            } => {
                let (Expr::Variable(name), Expr::Variable(other)) =
                    (target.as_ref(), value.as_ref())
                else {
                    return Err(CompileError::Unsupported("complex reference"));
                };
                let dst = self.intern_local(name)?;
                let src = self.intern_local(other)?;
                self.emit(Op::Alias(dst, src))?;
                Ok(())
            }
            Expr::Assign {
                op: AssignOp::NullCoalesceAssign,
                target,
                value,
            } => {
                let Expr::Variable(name) = target.as_ref() else {
                    return Err(CompileError::Unsupported("coalesce path"));
                };
                let slot = self.intern_local(name)?;
                self.emit(Op::Quiet(slot))?;
                self.emit(Op::Dup)?;
                self.emit(Op::IsNull)?;
                let skip = self.emit(Op::JumpIfFalse(0))?;
                self.emit(Op::Pop)?;
                self.compile_expr(value)?;
                self.emit(Op::StoreLocal(slot))?;
                self.patch_jump(skip, self.code.len())?;
                Ok(())
            }
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } if matches!(target.as_ref(), Expr::ArrayDimFetch { .. }) => {
                let Expr::ArrayDimFetch { target, index } = target.as_ref() else {
                    unreachable!()
                };
                let Expr::Variable(name) = target.as_ref() else {
                    return Err(CompileError::Unsupported("nested dimension"));
                };
                let slot = self.intern_local(name)?;
                if let Some(key) = index {
                    self.compile_expr(key)?;
                }
                self.compile_expr(value)?;
                self.emit(Op::StoreDim(slot, index.is_some()))?;
                Ok(())
            }
            Expr::Empty(expr) if matches!(expr.as_ref(), Expr::Variable(_)) => {
                self.quiet(expr)?;
                self.emit(Op::Not)?;
                Ok(())
            }
            Expr::Isset(args) if args.iter().all(|e| matches!(e, Expr::Variable(_))) => {
                let mut misses = vec![];
                for expr in args {
                    self.quiet(expr)?;
                    self.emit(Op::IsNull)?;
                    misses.push(self.emit(Op::JumpIfTrue(0))?);
                }
                self.emit(Op::PushBool(true))?;
                let exit = self.emit(Op::Jump(0))?;
                for miss in misses {
                    self.patch_jump(miss, self.code.len())?;
                }
                self.emit(Op::PushBool(false))?;
                self.patch_jump(exit, self.code.len())?;
                Ok(())
            }
            Expr::Yield { key, value, from } if self.bound => {
                if let Some(k) = key {
                    self.compile_expr(k)?;
                }
                if let Some(v) = value {
                    self.compile_expr(v)?;
                } else {
                    self.emit(Op::PushNull)?;
                }
                self.emit(Op::Yield {
                    keyed: key.is_some(),
                    from: *from,
                })?;
                Ok(())
            }
            Expr::MagicConst(kind) => {
                self.emit(Op::Magic(*kind))?;
                Ok(())
            }
            Expr::Constant(name) => {
                let index = self.add_const(PhpValue::from_string(name))?;
                self.emit(Op::Constant(index))?;
                Ok(())
            }
            Expr::Cast { kind, expr } => {
                self.compile_expr(expr)?;
                self.emit(Op::Cast(*kind))?;
                Ok(())
            }
            Expr::Clone(expr) => {
                self.compile_expr(expr)?;
                self.emit(Op::Clone)?;
                Ok(())
            }
            Expr::Print(expr) => {
                self.compile_expr(expr)?;
                self.emit(Op::Echo)?;
                self.emit(Op::PushInt(1))?;
                Ok(())
            }
            Expr::Throw(expr) => {
                self.compile_expr(expr)?;
                self.emit(Op::Throw)?;
                Ok(())
            }
            Expr::InterpolatedString(parts) => {
                let idx = self.add_const(PhpValue::from_string(""))?;
                self.emit(Op::PushConst(idx))?;
                for part in parts {
                    self.compile_expr(part)?;
                    self.emit(Op::Cast(phc_syntax::CastKind::String))?;
                    self.emit(Op::Concat)?;
                }
                Ok(())
            }
            Expr::ArrayLiteral(items) => {
                self.emit(Op::ArrayNew)?;
                for item in items {
                    if item.by_ref {
                        return Err(CompileError::Unsupported("array reference"));
                    }
                    if let Some(key) = &item.key {
                        self.compile_expr(key)?;
                    }
                    self.compile_expr(&item.value)?;
                    self.emit(if item.unpack {
                        Op::ArraySpread
                    } else if item.key.is_some() {
                        Op::ArrayInsert
                    } else {
                        Op::ArrayAppend
                    })?;
                }
                Ok(())
            }
            Expr::Match { subject, arms } => {
                self.compile_expr(subject)?;
                let mut exits = Vec::new();
                let mut default = None;
                for arm in arms {
                    let Some(conditions) = &arm.conditions else {
                        default = Some(&arm.body);
                        continue;
                    };
                    let mut hits = Vec::new();
                    for condition in conditions {
                        self.emit(Op::Dup)?;
                        self.compile_expr(condition)?;
                        self.emit(Op::Identical)?;
                        hits.push(self.emit(Op::JumpIfTrue(0))?);
                    }
                    let miss = self.emit(Op::Jump(0))?;
                    for hit in hits {
                        self.patch_jump(hit, self.code.len())?;
                    }
                    self.emit(Op::Pop)?;
                    self.compile_expr(&arm.body)?;
                    exits.push(self.emit(Op::Jump(0))?);
                    self.patch_jump(miss, self.code.len())?;
                }
                if let Some(body) = default {
                    self.emit(Op::Pop)?;
                    self.compile_expr(body)?;
                } else {
                    self.emit(Op::UnhandledMatch)?;
                }
                for exit in exits {
                    self.patch_jump(exit, self.code.len())?;
                }
                Ok(())
            }
            Expr::Null => {
                self.emit(Op::PushNull)?;
                Ok(())
            }
            Expr::Bool(b) => {
                self.emit(Op::PushBool(*b))?;
                Ok(())
            }
            Expr::Int(i) => {
                self.emit(Op::PushInt(*i))?;
                Ok(())
            }
            Expr::Float(s) => {
                let f: f64 = s
                    .parse()
                    .map_err(|_| CompileError::Unsupported("invalid float literal"))?;
                let idx = self.add_const(PhpValue::Float(f))?;
                self.emit(Op::PushConst(idx))?;
                Ok(())
            }
            Expr::String(s) => {
                let idx = self.add_const(PhpValue::String(s.clone()))?;
                self.emit(Op::PushConst(idx))?;
                Ok(())
            }
            Expr::Variable(name) if self.bound && name == "this" => {
                let slot = self.allocate_slot("this")?;
                self.emit(Op::LoadLocal(slot))?;
                Ok(())
            }
            Expr::PropertyFetch {
                target,
                property,
                nullsafe: false,
            } if self.bound => {
                let Expr::String(name) = property.as_ref() else {
                    return Err(CompileError::Unsupported("dynamic property"));
                };
                self.compile_expr(target)?;
                let index = self.add_const(PhpValue::from_string(name.as_bytes()))?;
                self.emit(Op::GetProperty(index))?;
                Ok(())
            }
            Expr::MethodCall {
                target,
                method,
                args,
                line,
                nullsafe: false,
            } if self.bound => {
                let Expr::String(name) = method.as_ref() else {
                    return Err(CompileError::Unsupported("dynamic method"));
                };
                let Expr::Variable(var) = target.as_ref() else {
                    return Err(CompileError::Unsupported("dynamic receiver"));
                };
                let receiver = self.allocate_slot(var)?;
                self.compile_expr(target)?;
                for arg in args {
                    if arg.name.is_some() || arg.unpack {
                        return Err(CompileError::Unsupported("complex method argument"));
                    }
                    self.compile_expr(&arg.value)?;
                }
                let argc = u16::try_from(args.len())
                    .map_err(|_| CompileError::Unsupported("argument count"))?;
                let name_const = self.add_const(PhpValue::from_string(name.as_bytes()))?;
                self.emit(Op::CallMethod {
                    receiver,
                    name_const,
                    argc,
                    line: *line,
                })?;
                Ok(())
            }
            Expr::Variable(name) => {
                let slot = self.intern_local(name)?;
                self.emit(Op::LoadLocal(slot))?;
                Ok(())
            }
            Expr::ArrayDimFetch { target, index } => {
                let Some(idx_expr) = index.as_deref() else {
                    return Err(CompileError::Unsupported("empty array dim fetch"));
                };
                self.compile_expr(target)?;
                self.compile_expr(idx_expr)?;
                self.emit(Op::ArrayDimFetch)?;
                Ok(())
            }
            Expr::Unary { op, expr: inner } => match op {
                UnaryOp::Neg => {
                    self.compile_expr(inner)?;
                    self.emit(Op::Neg)?;
                    Ok(())
                }
                UnaryOp::Not => {
                    self.compile_expr(inner)?;
                    self.emit(Op::Not)?;
                    Ok(())
                }
                UnaryOp::BitwiseNot => {
                    self.compile_expr(inner)?;
                    self.emit(Op::BitNot)?;
                    Ok(())
                }
                UnaryOp::Plus => {
                    self.compile_expr(inner)?;
                    self.emit(Op::UnaryPlus)?;
                    Ok(())
                }
                UnaryOp::PreInc => {
                    let Expr::Variable(name) = inner.as_ref() else {
                        return Err(CompileError::Unsupported("non-local pre-inc"));
                    };
                    let slot = self.intern_local(name)?;
                    self.emit(Op::PreIncLocal(slot))?;
                    Ok(())
                }
                UnaryOp::PostInc => {
                    let Expr::Variable(name) = inner.as_ref() else {
                        return Err(CompileError::Unsupported("non-local post-inc"));
                    };
                    let slot = self.intern_local(name)?;
                    self.emit(Op::PostIncLocal(slot))?;
                    Ok(())
                }
                UnaryOp::PreDec => {
                    let Expr::Variable(name) = inner.as_ref() else {
                        return Err(CompileError::Unsupported("non-local pre-dec"));
                    };
                    let slot = self.intern_local(name)?;
                    self.emit(Op::PreDecLocal(slot))?;
                    Ok(())
                }
                UnaryOp::PostDec => {
                    let Expr::Variable(name) = inner.as_ref() else {
                        return Err(CompileError::Unsupported("non-local post-dec"));
                    };
                    let slot = self.intern_local(name)?;
                    self.emit(Op::PostDecLocal(slot))?;
                    Ok(())
                }
                UnaryOp::Silence => Err(CompileError::Unsupported("silence operator")),
            },
            Expr::Binary { op, left, right } => {
                match op {
                    BinaryOp::NullCoalesce => {
                        self.quiet(left)?;
                        self.emit(Op::Dup)?;
                        self.emit(Op::IsNull)?;
                        let skip = self.emit(Op::JumpIfFalse(0))?;
                        self.emit(Op::Pop)?;
                        self.compile_expr(right)?;
                        self.patch_jump(skip, self.code.len())?;
                        return Ok(());
                    }
                    BinaryOp::BooleanAnd | BinaryOp::LogicalAnd => {
                        self.compile_expr(left)?;
                        let skip = self.emit(Op::JumpIfFalse(0))?;
                        self.compile_expr(right)?;
                        let right_false = self.emit(Op::JumpIfFalse(0))?;
                        self.emit(Op::PushBool(true))?;
                        let end = self.emit(Op::Jump(0))?;
                        let false_pc = self.code.len();
                        self.patch_jump(skip, false_pc)?;
                        self.patch_jump(right_false, false_pc)?;
                        self.emit(Op::PushBool(false))?;
                        let end_pc = self.code.len();
                        self.patch_jump(end, end_pc)?;
                        return Ok(());
                    }
                    BinaryOp::BooleanOr | BinaryOp::LogicalOr => {
                        self.compile_expr(left)?;
                        let skip = self.emit(Op::JumpIfTrue(0))?;
                        self.compile_expr(right)?;
                        let right_true = self.emit(Op::JumpIfTrue(0))?;
                        self.emit(Op::PushBool(false))?;
                        let end = self.emit(Op::Jump(0))?;
                        let true_pc = self.code.len();
                        self.patch_jump(skip, true_pc)?;
                        self.patch_jump(right_true, true_pc)?;
                        self.emit(Op::PushBool(true))?;
                        let end_pc = self.code.len();
                        self.patch_jump(end, end_pc)?;
                        return Ok(());
                    }
                    _ => {}
                }
                let bc_op = match op {
                    BinaryOp::LogicalXor => Op::Xor,
                    BinaryOp::Add => Op::Add,
                    BinaryOp::Sub => Op::Sub,
                    BinaryOp::Mul => Op::Mul,
                    BinaryOp::Div => Op::Div,
                    BinaryOp::Mod => Op::Mod,
                    BinaryOp::Pow => Op::Pow,
                    BinaryOp::Concat => Op::Concat,
                    BinaryOp::Eq => Op::Eq,
                    BinaryOp::Identical => Op::Identical,
                    BinaryOp::NotEq => Op::NotEq,
                    BinaryOp::NotIdentical => Op::NotIdentical,
                    BinaryOp::Lt => Op::Lt,
                    BinaryOp::LtEq => Op::LtEq,
                    BinaryOp::Gt => Op::Gt,
                    BinaryOp::GtEq => Op::GtEq,
                    BinaryOp::Spaceship => Op::Spaceship,
                    BinaryOp::BitwiseAnd => Op::BitAnd,
                    BinaryOp::BitwiseOr => Op::BitOr,
                    BinaryOp::BitwiseXor => Op::BitXor,
                    BinaryOp::ShiftLeft => Op::Shl,
                    BinaryOp::ShiftRight => Op::Shr,
                    _ => return Err(CompileError::Unsupported("binary op")),
                };
                self.compile_expr(left)?;
                self.compile_expr(right)?;
                self.emit(bc_op)?;
                Ok(())
            }
            Expr::Assign { op, target, value } => {
                if self.bound
                    && *op == AssignOp::Assign
                    && let Expr::PropertyFetch {
                        target: receiver,
                        property,
                        nullsafe: false,
                    } = target.as_ref()
                    && matches!(receiver.as_ref(),Expr::Variable(n) if n=="this")
                    && let Expr::String(name) = property.as_ref()
                {
                    self.compile_expr(receiver)?;
                    self.compile_expr(value)?;
                    let index = self.add_const(PhpValue::from_string(name.as_bytes()))?;
                    self.emit(Op::SetProperty(index))?;
                    return Ok(());
                }
                let Expr::Variable(name) = target.as_ref() else {
                    return Err(CompileError::Unsupported("non-local assignment"));
                };
                let slot = self.intern_local(name)?;
                if *op == AssignOp::Assign {
                    self.compile_expr(value)?;
                    self.emit(Op::StoreLocal(slot))?;
                    return Ok(());
                }
                let Some(bin_op) = compound_assign_op(*op) else {
                    return Err(CompileError::Unsupported("assign op"));
                };
                if *op == AssignOp::ConcatAssign {
                    self.compile_expr(value)?;
                    self.emit(Op::ConcatLocal { slot, keep: true })?;
                } else {
                    self.emit(Op::LoadLocal(slot))?;
                    self.compile_expr(value)?;
                    self.emit(bin_op)?;
                    self.emit(Op::StoreLocal(slot))?;
                }
                Ok(())
            }
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                let Some(then_e) = then_expr.as_deref() else {
                    self.compile_expr(condition)?;
                    self.emit(Op::Dup)?;
                    let skip = self.emit(Op::JumpIfTrue(0))?;
                    self.emit(Op::Pop)?;
                    self.compile_expr(else_expr)?;
                    self.patch_jump(skip, self.code.len())?;
                    return Ok(());
                };
                self.compile_expr(condition)?;
                let false_jump = self.emit(Op::JumpIfFalse(0))?;
                self.compile_expr(then_e)?;
                let end_jump = self.emit(Op::Jump(0))?;
                let else_pc = self.code.len();
                self.patch_jump(false_jump, else_pc)?;
                self.compile_expr(else_expr)?;
                let end_pc = self.code.len();
                self.patch_jump(end_jump, end_pc)?;
                Ok(())
            }
            Expr::FunctionCall { callee, args, line } => {
                let fn_name = match callee.as_ref() {
                    Expr::Constant(name) => Some(name),
                    Expr::Variable(_) => None,
                    _ => return Err(CompileError::Unsupported("dynamic callee")),
                };
                if let Some(fn_name) = fn_name
                    && matches!(
                        fn_name
                            .trim_start_matches('\\')
                            .to_ascii_lowercase()
                            .as_str(),
                        "eval"
                            | "extract"
                            | "compact"
                            | "get_defined_vars"
                            | "func_get_args"
                            | "func_get_arg"
                            | "func_num_args"
                            | "debug_backtrace"
                    )
                {
                    return Err(CompileError::Unsupported("frame inspection"));
                }
                let argc = u16::try_from(args.len())
                    .map_err(|_| CompileError::Unsupported("too many call args"))?;
                if fn_name.is_none() {
                    self.compile_expr(callee)?;
                }
                for arg in args {
                    self.compile_expr(&arg.value)?;
                }
                self.current_line = *line;
                let name_const = fn_name
                    .map(|n| self.add_const(PhpValue::from_string(n)))
                    .transpose()?;
                if name_const.is_none() || args.iter().any(|arg| arg.name.is_some() || arg.unpack) {
                    let labels = u32::try_from(self.constants.len())
                        .map_err(|_| CompileError::TooManyConstants)?;
                    for arg in args {
                        self.add_const(if arg.unpack {
                            PhpValue::Bool(true)
                        } else if let Some(name) = &arg.name {
                            PhpValue::from_string(name)
                        } else {
                            PhpValue::Null
                        })?;
                    }
                    self.emit(Op::CallArgs {
                        name_const,
                        labels,
                        argc,
                        line: *line,
                    })?;
                    return Ok(());
                }
                let name_const = name_const.ok_or(CompileError::Unsupported("missing name"))?;
                self.emit(Op::CallNamed {
                    name_const,
                    argc,
                    line: *line,
                })?;
                Ok(())
            }
            _ => Err(CompileError::Unsupported("expression")),
        }
    }

    fn finish(self, param_count: u16) -> Result<VerifiedChunk, VerifyError> {
        let chunk = Chunk {
            code: self.code,
            lines: self.lines,
            constants: self.constants,
            local_names: self.local_names,
            param_count,
            max_stack_depth: 512,
        };
        verify_body(
            chunk,
            self.handlers.into(),
            self.closures.into(),
            self.statements,
        )
    }
}

fn compound_assign_op(op: AssignOp) -> Option<Op> {
    match op {
        AssignOp::AddAssign => Some(Op::Add),
        AssignOp::SubAssign => Some(Op::Sub),
        AssignOp::MulAssign => Some(Op::Mul),
        AssignOp::DivAssign => Some(Op::Div),
        AssignOp::ModAssign => Some(Op::Mod),
        AssignOp::PowAssign => Some(Op::Pow),
        AssignOp::ConcatAssign => Some(Op::Concat),
        AssignOp::BitwiseAndAssign => Some(Op::BitAnd),
        AssignOp::BitwiseOrAssign => Some(Op::BitOr),
        AssignOp::BitwiseXorAssign => Some(Op::BitXor),
        AssignOp::ShiftLeftAssign => Some(Op::Shl),
        AssignOp::ShiftRightAssign => Some(Op::Shr),
        AssignOp::Assign | AssignOp::AssignRef | AssignOp::NullCoalesceAssign => None,
    }
}

/// Compile and verify a user-defined PHP function body into a [`VerifiedChunk`].
/// Returns `Err(CompileError::Unsupported(_))` for functions that should remain on AST evaluation.
pub fn compile_function(
    params: &[Param],
    body: &[Stmt],
    returns_reference: bool,
) -> Result<VerifiedChunk, CompileError> {
    crate::telemetry::Counter::Function.increment();
    if returns_reference {
        return Err(CompileError::Unsupported("by-ref return"));
    }
    let mut compiler = Compiler::new();
    compiler.bound = true;
    for p in params {
        if p.by_ref {
            return Err(CompileError::Unsupported("complex parameter"));
        }
        compiler.intern_local(&p.name)?;
    }
    let param_count = u16::try_from(params.len()).map_err(|_| CompileError::TooManyLocals)?;
    compiler.compile_stmts(body)?;
    // Distinguish falling off the end from explicitly returning null.
    compiler.emit(Op::Halt)?;
    compiler
        .finish(param_count)
        .map_err(CompileError::Verification)
}

pub(crate) fn compile_entry(stmts: &[Stmt]) -> Result<VerifiedChunk, CompileError> {
    let mut compiler = Compiler::new();
    compiler.statements = stmts.len();
    for (index, stmt) in stmts.iter().enumerate() {
        compiler.emit(Op::Statement)?;
        if matches!(stmt, Stmt::ClassDecl { .. }) {
            compiler.emit(Op::DeclareClass(
                u32::try_from(index).map_err(|_| CompileError::ChunkTooLarge)?,
            ))?;
        } else if !matches!(stmt, Stmt::FunctionDecl { .. }) {
            compiler.compile_stmt(stmt)?;
        }
    }
    compiler.emit(Op::Halt)?;
    Ok(compiler.finish(0)?)
}

/// Compile and verify a standalone loop or statement block into a [`VerifiedChunk`].
pub fn compile_stmt(stmt: &Stmt) -> Result<VerifiedChunk, CompileError> {
    #[cfg(test)]
    crate::telemetry::record_attempt(2);
    let mut compiler = Compiler::new();
    compiler.compile_stmt(stmt)?;
    compiler.emit(Op::Halt)?;
    compiler.finish(0).map_err(CompileError::Verification)
}

#[cfg(test)]
mod tests {
    use super::*;
    use phc_syntax::parse_php_source;

    #[test]
    fn compiles_and_verifies_hot_for_loop() {
        let prog = parse_php_source(
            "<?php $s = 0; for ($i = 0; $i < 100; $i++) { $s = ($s + ($i * 3)) ^ ($i >> 1); }",
            None,
        )
        .unwrap();
        let verified = compile_stmt(&prog.statements[1]).expect("for-loop should compile");
        assert!(verified.chunk().code.contains(&Op::CheckLimits));
        assert!(
            verified.chunk().code.contains(&Op::IncLocal(0))
                || verified.chunk().code.contains(&Op::IncLocal(1))
        );
    }

    #[test]
    fn compiles_and_verifies_hot_function() {
        let prog = parse_php_source(
            "<?php function fib($n) { $a = 0; $b = 1; for ($i = 0; $i < $n; $i++) { $t = $a + $b; $a = $b; $b = $t; } return $a; }",
            None,
        )
        .unwrap();
        let Stmt::FunctionDecl {
            params,
            body,
            returns_reference,
            ..
        } = &prog.statements[0]
        else {
            panic!("expected function decl");
        };
        let verified = compile_function(params, body, *returns_reference)
            .expect("fib should compile and verify");
        assert_eq!(verified.chunk().param_count, 1);
    }

    #[test]
    fn known_bad_malformed_opcode_fails_closed() {
        let bad = Chunk {
            code: vec![Op::InvalidOpcode(0xDEAD), Op::Halt],
            lines: vec![1, 1],
            constants: vec![],
            local_names: vec![],
            param_count: 0,
            max_stack_depth: 16,
        };
        assert_eq!(
            verify_chunk(bad),
            Err(VerifyError::InvalidOpcode {
                pc: 0,
                opcode: 0xDEAD
            })
        );
    }

    #[test]
    fn known_bad_stack_underflow_fails_closed() {
        let bad = Chunk {
            code: vec![Op::PushInt(1), Op::Add, Op::Halt],
            lines: vec![1, 1, 1],
            constants: vec![],
            local_names: vec![],
            param_count: 0,
            max_stack_depth: 16,
        };
        assert_eq!(
            verify_chunk(bad),
            Err(VerifyError::StackUnderflow {
                pc: 1,
                depth: 1,
                needed: 2
            })
        );
    }

    #[test]
    fn known_bad_stack_overflow_fails_closed() {
        let bad = Chunk {
            code: vec![Op::PushInt(1), Op::PushInt(2), Op::PushInt(3), Op::Halt],
            lines: vec![1, 1, 1, 1],
            constants: vec![],
            local_names: vec![],
            param_count: 0,
            max_stack_depth: 2,
        };
        assert_eq!(
            verify_chunk(bad),
            Err(VerifyError::StackOverflow {
                pc: 2,
                depth: 3,
                max_depth: 2
            })
        );
    }

    #[test]
    fn known_bad_jump_out_of_bounds_fails_closed() {
        let bad = Chunk {
            code: vec![Op::Jump(99), Op::Halt],
            lines: vec![1, 1],
            constants: vec![],
            local_names: vec![],
            param_count: 0,
            max_stack_depth: 16,
        };
        assert_eq!(
            verify_chunk(bad),
            Err(VerifyError::JumpOutOfBounds {
                pc: 0,
                target: 99,
                code_len: 2
            })
        );
    }

    #[test]
    fn known_bad_stack_depth_mismatch_fails_closed() {
        let bad = Chunk {
            code: vec![
                Op::PushBool(true),
                Op::JumpIfFalse(3),
                Op::PushInt(1),
                Op::Halt,
            ],
            lines: vec![1, 1, 1, 1],
            constants: vec![],
            local_names: vec![],
            param_count: 0,
            max_stack_depth: 16,
        };
        assert_eq!(
            verify_chunk(bad),
            Err(VerifyError::StackDepthMismatch {
                pc: 3,
                expected: 0,
                actual: 1
            })
        );
    }
}

#[cfg(test)]
mod register_controls {
    use super::*;
    fn chunk(op: Op) -> Chunk {
        Chunk {
            code: vec![op, Op::Halt],
            lines: vec![1, 1],
            constants: vec![],
            local_names: vec![],
            param_count: 0,
            max_stack_depth: 8,
        }
    }
    #[test]
    fn arithmetic_uses_local_registers() {
        let mut source = chunk(Op::Halt);
        source.local_names = vec!["a".into(), "b".into()];
        source.code = vec![
            Op::LoadLocal(0),
            Op::LoadLocal(1),
            Op::Add,
            Op::StoreLocalPop(1),
            Op::Jump(5),
            Op::Halt,
        ];
        source.lines = vec![1; 6];
        let verified = verify_chunk(source).unwrap();
        let add = verified.instructions[0];
        assert_eq!((add.op, add.dst, add.a, add.b), (Op::Add, 1, 0, 1));
        assert_eq!(verified.instructions[1].op, Op::Jump(2));
    }
    #[test]
    fn bad_operands_even_in_dead_code() {
        assert!(matches!(
            verify_chunk(chunk(Op::LoadLocal(0))),
            Err(VerifyError::LocalOutOfBounds { .. })
        ));
        let mut dead = chunk(Op::Halt);
        dead.code[1] = Op::PushConst(0);
        assert!(matches!(
            verify_chunk(dead),
            Err(VerifyError::ConstOutOfBounds { .. })
        ));
        let mut verified = verify_chunk(chunk(Op::PushNull)).unwrap();
        verified.instructions[0].dst = verified.frame_slots as u32;
        assert!(matches!(
            verified.check_window(),
            Err(VerifyError::BadRegister { .. })
        ));
    }
    #[test]
    fn invalid_exception_regions() {
        let good = Handler {
            start: 0,
            end: 1,
            catch: None,
            finally: Some(1),
        };
        for bad in [
            Handler { end: 0, ..good },
            Handler {
                finally: Some(2),
                ..good
            },
            Handler {
                catch: Some(0),
                ..good
            },
            Handler {
                finally: None,
                ..good
            },
        ] {
            assert!(matches!(
                verify_with_handlers(chunk(Op::Halt), Box::new([bad])),
                Err(VerifyError::BadHandler { .. })
            ));
        }
        verify_with_handlers(chunk(Op::Halt), Box::new([good])).unwrap();
    }
}
