#![forbid(unsafe_code)]

//! Safe-Rust bytecode VM dispatch loop for [`VerifiedChunk`]s.
//!
//! Executes verified bytecode chunks with indexed local slots and an explicit operand
//! stack, falling back seamlessly to `phc-vm`'s AST/runtime helpers for non-fast-path
//! operations and calls. Active bytecode frames are pushed onto `RequestIsolate::bytecode_frames`
//! across any call boundary so the `P05` cycle-collecting GC traces all live roots.

use crate::bytecode::{Chunk, Op, VerifiedChunk, verify_chunk};
use crate::eval::{RequestIsolate, VmError, VmSignal};
use phc_syntax::BinaryOp;
use phc_value::{ArrayKey, PhpValue};
use std::cmp::Ordering;
use std::sync::Arc;

/// Active bytecode frame rooted in [`RequestIsolate::bytecode_frames`] for GC tracing.
#[derive(Debug, Clone, Default)]
pub struct BytecodeFrame {
    pub locals: Vec<PhpValue>,
    pub stack: Vec<PhpValue>,
}

const MAX_BYTECODE_CALL_DEPTH: usize = 64;

impl RequestIsolate {
    /// Entry point that validates an unverified [`Chunk`] before execution.
    /// Fails closed with a structured [`VmError::RuntimeError`] on any verification failure
    /// (known-bad control: no host panic or UB).
    pub fn execute_unverified_chunk(&mut self, chunk: &Chunk) -> Result<PhpValue, VmSignal> {
        let verified = verify_chunk(chunk.clone()).map_err(|e| {
            VmSignal::Error(VmError::RuntimeError {
                message: format!("Bytecode verification failed: {e}"),
                line: self.current_line,
            })
        })?;
        self.execute_verified_chunk(&verified, &[])
    }

    /// Execute a [`VerifiedChunk`] with the given initial argument values bound to local slots
    /// `0..args.len()`.
    pub fn execute_verified_chunk(
        &mut self,
        verified: &VerifiedChunk,
        args: &[PhpValue],
    ) -> Result<PhpValue, VmSignal> {
        let max_depth = self.limits.max_call_depth.min(MAX_BYTECODE_CALL_DEPTH);
        if self.frames.len() + self.bytecode_frames.len() >= max_depth {
            return Err(VmSignal::Error(VmError::RuntimeError {
                message: "Maximum call stack depth exceeded".to_string(),
                line: self.current_line,
            }));
        }

        let chunk = verified.chunk();
        let mut locals = vec![PhpValue::Null; chunk.local_names.len()];
        for (i, arg) in args.iter().enumerate() {
            if i < locals.len() {
                locals[i] = arg.clone();
            }
        }
        let mut stack: Vec<PhpValue> = Vec::with_capacity(16);
        self.dispatch_chunk(chunk, &mut locals, &mut stack)
            .map(Option::unwrap_or_default)
    }

    // Reference arguments require lvalues and writeback. Decide before running
    // any instructions so falling back never replays side effects.
    pub(crate) fn can_bind_chunk(&self, verified: &VerifiedChunk) -> bool {
        let chunk = verified.chunk();
        if self.frame().this_obj.is_none() && chunk.local_names.iter().any(|n| n == "this") {
            return false;
        }
        for op in &chunk.code {
            let params = match *op {
                Op::CallNamed { name_const, .. } => chunk
                    .constants
                    .get(name_const as usize)
                    .and_then(|name| self.callable_parameters(name)),
                Op::CallMethod {
                    receiver,
                    name_const,
                    ..
                } => {
                    let Some(var) = chunk.local_names.get(usize::from(receiver)) else {
                        return false;
                    };
                    let Some(PhpValue::Object(id)) = self.read_var(var) else {
                        return false;
                    };
                    let Some(PhpValue::String(name)) = chunk.constants.get(name_const as usize)
                    else {
                        return false;
                    };
                    let reassigned = chunk.code.iter().any(|op| {
                        matches!(op, Op::StoreLocal(i) | Op::StoreLocalPop(i) if *i == receiver)
                    });
                    if reassigned {
                        return false;
                    }
                    self.method_parameters(&self.object_class_lower(id), name)
                }
                _ => continue,
            };
            if params.is_some_and(|params| params.iter().any(|p| p.by_ref)) {
                return false;
            }
        }
        true
    }

    pub(crate) fn execute_bound_chunk(
        &mut self,
        verified: &VerifiedChunk,
    ) -> Result<Option<PhpValue>, VmSignal> {
        let chunk = verified.chunk();
        let mut locals = chunk
            .local_names
            .iter()
            .map(|name| self.read_var(name).unwrap_or_default())
            .collect();
        self.dispatch_chunk(chunk, &mut locals, &mut Vec::with_capacity(16))
    }

    /// Execute a [`VerifiedChunk`] representing a loop or statement block inside the current
    /// [`CallFrame`], syncing local variables in before execution and back out afterward.
    pub(crate) fn execute_verified_stmt_chunk(
        &mut self,
        verified: &VerifiedChunk,
    ) -> Result<(), VmSignal> {
        let chunk = verified.chunk();
        // Bail out to AST if any referenced local variable is currently a reference slot.
        {
            let frame = self.frame();
            for name in &chunk.local_names {
                if matches!(frame.vars.get(name), Some(crate::arena::VarSlot::Ref(_))) {
                    return Err(VmSignal::Error(VmError::RuntimeError {
                        message: "bytecode_fallback_ref".to_string(),
                        line: self.current_line,
                    }));
                }
            }
        }

        let mut locals = Vec::with_capacity(chunk.local_names.len());
        for name in &chunk.local_names {
            let val = self.read_var(name).unwrap_or(PhpValue::Null);
            locals.push(val);
        }
        let mut stack: Vec<PhpValue> = Vec::with_capacity(16);
        let result = self.dispatch_chunk(chunk, &mut locals, &mut stack);

        // Sync modified locals back to the active CallFrame even on early return/error.
        for (name, val) in chunk.local_names.iter().zip(locals) {
            self.set_var(name, val);
        }

        result.map(|_| ())
    }

    // Magic property access and calls may both re-enter PHP and run GC.
    fn with_rooted_frame<T>(
        &mut self,
        locals: &mut Vec<PhpValue>,
        stack: &mut Vec<PhpValue>,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        self.bytecode_frames.push(BytecodeFrame {
            locals: std::mem::take(locals),
            stack: std::mem::take(stack),
        });
        let result = run(self);
        if let Some(frame) = self.bytecode_frames.pop() {
            *locals = frame.locals;
            *stack = frame.stack;
        }
        result
    }

    fn dispatch_chunk(
        &mut self,
        chunk: &Chunk,
        locals: &mut Vec<PhpValue>,
        stack: &mut Vec<PhpValue>,
    ) -> Result<Option<PhpValue>, VmSignal> {
        let code = &chunk.code;
        let lines = &chunk.lines;
        let constants = &chunk.constants;
        let mut pc: usize = 0;
        let mut tick: u32 = 0;
        let mut leaf_cache = crate::integer_leaf::LeafCache::default();

        while pc < code.len() {
            let op = code[pc];
            let line = lines[pc];
            pc += 1;

            match op {
                Op::PushNull => stack.push(PhpValue::Null),
                Op::PushBool(b) => stack.push(PhpValue::Bool(b)),
                Op::PushInt(i) => stack.push(PhpValue::Int(i)),
                Op::PushConst(idx) => {
                    let val = constants.get(idx as usize).ok_or_else(|| {
                        VmSignal::Error(VmError::RuntimeError {
                            message: format!("Bytecode constant index {idx} out of bounds"),
                            line,
                        })
                    })?;
                    stack.push(val.clone());
                }
                Op::Pop => {
                    stack.pop();
                }
                Op::Dup => {
                    if let Some(top) = stack.last().cloned() {
                        stack.push(top);
                    }
                }
                Op::LoadLocal(slot) => {
                    let val = locals.get(usize::from(slot)).ok_or_else(|| {
                        VmSignal::Error(VmError::RuntimeError {
                            message: format!("Bytecode local slot {slot} out of bounds"),
                            line,
                        })
                    })?;
                    stack.push(val.clone());
                }
                Op::StoreLocal(slot) => {
                    let val = stack.last().cloned().unwrap_or(PhpValue::Null);
                    let target = locals.get_mut(usize::from(slot)).ok_or_else(|| {
                        VmSignal::Error(VmError::RuntimeError {
                            message: format!("Bytecode local slot {slot} out of bounds"),
                            line,
                        })
                    })?;
                    *target = val;
                }
                Op::StoreLocalPop(slot) => {
                    let val = stack.pop().unwrap_or(PhpValue::Null);
                    let target = locals.get_mut(usize::from(slot)).ok_or_else(|| {
                        VmSignal::Error(VmError::RuntimeError {
                            message: format!("Bytecode local slot {slot} out of bounds"),
                            line,
                        })
                    })?;
                    *target = val;
                }
                Op::IncLocal(slot)
                | Op::DecLocal(slot)
                | Op::PreIncLocal(slot)
                | Op::PostIncLocal(slot)
                | Op::PreDecLocal(slot)
                | Op::PostDecLocal(slot) => {
                    let index = usize::from(slot);
                    let old = locals.get(index).ok_or_else(|| {
                        VmSignal::Error(VmError::RuntimeError {
                            message: format!("Bytecode local slot {slot} out of bounds"),
                            line,
                        })
                    })?;
                    let inc = matches!(
                        op,
                        Op::IncLocal(_) | Op::PreIncLocal(_) | Op::PostIncLocal(_)
                    );
                    if let Some(counts) = &mut self.operator_counts {
                        counts.bytecode += 1;
                    }
                    // A warning can re-enter PHP via a user-defined handler. Root the
                    // active frame for the duration of the call, even when it throws.
                    let next = if matches!(old, PhpValue::Int(_) | PhpValue::Float(_)) {
                        self.increment_value(old, inc)?
                    } else {
                        self.current_line = line;
                        if self.error_handlers.is_empty() {
                            self.increment_value(old, inc)?
                        } else {
                            let value = old.clone();
                            self.with_rooted_frame(locals, stack, |iso| {
                                iso.increment_value(&value, inc)
                            })?
                        }
                    };
                    let old = std::mem::replace(&mut locals[index], next);
                    match op {
                        Op::PreIncLocal(_) | Op::PreDecLocal(_) => {
                            stack.push(locals[index].clone())
                        }
                        Op::PostIncLocal(_) | Op::PostDecLocal(_) => stack.push(old),
                        _ => {}
                    }
                }
                Op::Add => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => match a.checked_add(*b) {
                            Some(v) => PhpValue::Int(v),
                            None => PhpValue::Float((*a as f64) + (*b as f64)),
                        },
                        _ => self.arith(BinaryOp::Add, &lhs, &rhs)?,
                    };
                    stack.push(res);
                }
                Op::Sub => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => match a.checked_sub(*b) {
                            Some(v) => PhpValue::Int(v),
                            None => PhpValue::Float((*a as f64) - (*b as f64)),
                        },
                        _ => self.arith(BinaryOp::Sub, &lhs, &rhs)?,
                    };
                    stack.push(res);
                }
                Op::Mul => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => match a.checked_mul(*b) {
                            Some(v) => PhpValue::Int(v),
                            None => PhpValue::Float((*a as f64) * (*b as f64)),
                        },
                        _ => self.arith(BinaryOp::Mul, &lhs, &rhs)?,
                    };
                    stack.push(res);
                }
                Op::Div => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    self.current_line = line;
                    stack.push(self.arith(BinaryOp::Div, &lhs, &rhs)?);
                }
                Op::Mod => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) if *b != 0 => {
                            PhpValue::Int(a.wrapping_rem(*b))
                        }
                        _ => {
                            self.current_line = line;
                            self.arith(BinaryOp::Mod, &lhs, &rhs)?
                        }
                    };
                    stack.push(res);
                }
                Op::Pow => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    stack.push(self.arith(BinaryOp::Pow, &lhs, &rhs)?);
                }
                Op::Concat => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let mut buf = match lhs {
                        PhpValue::String(s) => s,
                        other => Arc::new(other.to_php_string()),
                    };
                    let suffix = match rhs {
                        PhpValue::String(s) => s,
                        other => Arc::new(other.to_php_string()),
                    };
                    // Release only the slot about to be overwritten. Other
                    // aliases, including the RHS, still protect their copy.
                    if let Some(Op::StoreLocal(slot) | Op::StoreLocalPop(slot)) = code.get(pc)
                        && let Some(dest) = locals.get_mut(usize::from(*slot))
                        && let PhpValue::String(s) = dest
                        && Arc::ptr_eq(&buf, s)
                    {
                        *dest = PhpValue::Null;
                    }
                    let copied = if Arc::strong_count(&buf) > 1 {
                        buf.len()
                    } else {
                        0
                    };
                    let limit = self.limits.max_memory_bytes;
                    if limit > 0 && buf.len().saturating_add(suffix.len()) > limit {
                        self.current_line = line;
                        self.check_budget(buf.len().saturating_add(suffix.len()))?;
                    }
                    Arc::make_mut(&mut buf).push_str(&suffix);
                    self.record_alloc(copied + suffix.len());
                    stack.push(PhpValue::String(buf));
                }
                Op::BitAnd => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    stack.push(PhpValue::Int(lhs.to_int() & rhs.to_int()));
                }
                Op::BitOr => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    stack.push(PhpValue::Int(lhs.to_int() | rhs.to_int()));
                }
                Op::BitXor => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    stack.push(PhpValue::Int(lhs.to_int() ^ rhs.to_int()));
                }
                Op::Shl => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let shift = rhs.to_int();
                    if shift < 0 {
                        return Err(
                            self.throw_error("ArithmeticError", "Bit shift by negative number")
                        );
                    }
                    let res = if shift >= 64 {
                        0
                    } else {
                        lhs.to_int().wrapping_shl(shift as u32)
                    };
                    stack.push(PhpValue::Int(res));
                }
                Op::Shr => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let shift = rhs.to_int();
                    if shift < 0 {
                        return Err(
                            self.throw_error("ArithmeticError", "Bit shift by negative number")
                        );
                    }
                    let res = if shift >= 64 {
                        if lhs.to_int() < 0 { -1 } else { 0 }
                    } else {
                        lhs.to_int().wrapping_shr(shift as u32)
                    };
                    stack.push(PhpValue::Int(res));
                }
                Op::Neg => {
                    let v = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match v {
                        PhpValue::Int(n) => match n.checked_neg() {
                            Some(neg) => PhpValue::Int(neg),
                            None => PhpValue::Float(-(n as f64)),
                        },
                        PhpValue::Float(f) => PhpValue::Float(-f),
                        other => self.arith(BinaryOp::Sub, &PhpValue::Int(0), &other)?,
                    };
                    stack.push(res);
                }
                Op::Not => {
                    let v = stack.pop().unwrap_or(PhpValue::Null);
                    stack.push(PhpValue::Bool(!v.is_truthy()));
                }
                Op::BitNot => {
                    let v = stack.pop().unwrap_or(PhpValue::Null);
                    stack.push(PhpValue::Int(!v.to_int()));
                }
                Op::UnaryPlus => {
                    let v = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match v {
                        PhpValue::Int(n) => PhpValue::Int(n),
                        PhpValue::Float(f) => PhpValue::Float(f),
                        other => self.arith(BinaryOp::Add, &PhpValue::Int(0), &other)?,
                    };
                    stack.push(res);
                }
                Op::Eq => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a == b,
                        _ => self.loose_equals(&lhs, &rhs),
                    };
                    stack.push(PhpValue::Bool(res));
                }
                Op::Identical => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    stack.push(PhpValue::Bool(lhs.strict_eq(&rhs)));
                }
                Op::NotEq => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a != b,
                        _ => !self.loose_equals(&lhs, &rhs),
                    };
                    stack.push(PhpValue::Bool(res));
                }
                Op::NotIdentical => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    stack.push(PhpValue::Bool(!lhs.strict_eq(&rhs)));
                }
                Op::Lt => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a < b,
                        _ => self.compare_values(&lhs, &rhs) == Ordering::Less,
                    };
                    stack.push(PhpValue::Bool(res));
                }
                Op::LtEq => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a <= b,
                        _ => self.compare_values(&lhs, &rhs) != Ordering::Greater,
                    };
                    stack.push(PhpValue::Bool(res));
                }
                Op::Gt => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a > b,
                        _ => self.compare_values(&lhs, &rhs) == Ordering::Greater,
                    };
                    stack.push(PhpValue::Bool(res));
                }
                Op::GtEq => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a >= b,
                        _ => self.compare_values(&lhs, &rhs) != Ordering::Less,
                    };
                    stack.push(PhpValue::Bool(res));
                }
                Op::Spaceship => {
                    let rhs = stack.pop().unwrap_or(PhpValue::Null);
                    let lhs = stack.pop().unwrap_or(PhpValue::Null);
                    let ord = match self.compare_values(&lhs, &rhs) {
                        Ordering::Less => -1,
                        Ordering::Equal => 0,
                        Ordering::Greater => 1,
                    };
                    stack.push(PhpValue::Int(ord));
                }
                Op::Jump(target) => {
                    pc = target as usize;
                }
                Op::JumpIfFalse(target) => {
                    let cond = stack.pop().unwrap_or(PhpValue::Null);
                    if !cond.is_truthy() {
                        pc = target as usize;
                    }
                }
                Op::JumpIfTrue(target) => {
                    let cond = stack.pop().unwrap_or(PhpValue::Null);
                    if cond.is_truthy() {
                        pc = target as usize;
                    }
                }
                Op::CheckLimits => {
                    tick = tick.wrapping_add(1);
                    if (tick & 0x3ff) == 0 || self.arena.len() != self.reconciled_arena_len {
                        self.current_line = line;
                        self.tick()?;
                    }
                }
                Op::GetProperty(index) | Op::SetProperty(index) => {
                    let Some(PhpValue::String(name)) = constants.get(index as usize) else {
                        return Err(self.fatal("Invalid property name"));
                    };
                    if matches!(op, Op::SetProperty(_)) {
                        let value = stack.pop().unwrap_or_default();
                        let Some(PhpValue::Object(id)) = stack.pop() else {
                            return Err(
                                self.throw_error("Error", "Using $this when not in object context")
                            );
                        };
                        self.with_rooted_frame(locals, stack, |iso| {
                            iso.write_path(
                                &crate::eval::LPath {
                                    base: crate::eval::LBase::Prop(id, name.to_string()),
                                    dims: vec![],
                                },
                                value.clone(),
                            )
                        })?;
                        stack.push(value);
                    } else {
                        let target = stack.pop().unwrap_or_default();
                        let value = self.with_rooted_frame(locals, stack, |iso| {
                            iso.read_property(&target, name)
                        })?;
                        stack.push(value);
                    }
                }
                Op::CallMethod {
                    receiver: _,
                    name_const,
                    argc,
                    line: call_line,
                }
                | Op::CallNamed {
                    name_const,
                    argc,
                    line: call_line,
                } => {
                    let fn_name = match constants.get(name_const as usize) {
                        Some(PhpValue::String(s)) => Arc::clone(s),
                        _ => {
                            return Err(VmSignal::Error(VmError::RuntimeError {
                                message: "Invalid bytecode function name constant".to_string(),
                                line: call_line,
                            }));
                        }
                    };
                    let argc_usize = usize::from(argc);
                    let start = stack.len().saturating_sub(argc_usize);
                    if matches!(op, Op::CallMethod { .. })
                        && start > 0
                        && let PhpValue::Object(id) = stack[start - 1]
                        && let Some(value) =
                            leaf_cache.call(self, pc, id, &fn_name, &stack[start..])
                    {
                        stack.truncate(start - 1);
                        stack.push(PhpValue::Int(value));
                        self.current_line = call_line;
                        self.returned_reference = None;
                        continue;
                    }
                    // A nested backtrace can inspect the caller's current parameters.
                    for (name, value) in chunk
                        .local_names
                        .iter()
                        .zip(locals.iter())
                        .take(usize::from(chunk.param_count))
                    {
                        if let Some(crate::arena::VarSlot::Value(slot)) =
                            self.frame_mut().vars.get_mut(name)
                        {
                            *slot = value.clone();
                        }
                    }
                    let call_args: Vec<PhpValue> = stack.drain(start..).collect();

                    let receiver = if matches!(op, Op::CallMethod { .. }) {
                        stack.pop()
                    } else {
                        None
                    };
                    self.current_line = call_line;
                    let (value, _) =
                        self.with_rooted_frame(locals, stack, |iso| match receiver {
                            Some(target) => iso.call_method_on_value(
                                &target,
                                &fn_name,
                                call_args,
                                indexmap::IndexMap::new(),
                            ),
                            None => iso.call_function_named(
                                &fn_name,
                                call_args,
                                indexmap::IndexMap::new(),
                            ),
                        })?;
                    stack.push(value);
                }
                Op::ArrayDimFetch => {
                    let idx = stack.pop().unwrap_or(PhpValue::Null);
                    let target = stack.pop().unwrap_or(PhpValue::Null);
                    let val = match target {
                        PhpValue::Array(arr) => {
                            let key = ArrayKey::from_value(&idx);
                            if let Some(ref_id) = arr.reference(&key) {
                                self.refs.get(ref_id).cloned().unwrap_or(PhpValue::Null)
                            } else {
                                arr.get(&key).cloned().unwrap_or(PhpValue::Null)
                            }
                        }
                        PhpValue::String(s) => {
                            let i = idx.to_int();
                            let bytes = s.as_bytes();
                            let pos = if i < 0 {
                                bytes.len().wrapping_add(i as usize)
                            } else {
                                i as usize
                            };
                            bytes
                                .get(pos)
                                .map(|b| PhpValue::String(Arc::from(String::from(*b as char))))
                                .unwrap_or_else(|| PhpValue::from_string(""))
                        }
                        _ => PhpValue::Null,
                    };
                    stack.push(val);
                }
                Op::Echo => {
                    let v = stack.pop().unwrap_or(PhpValue::Null);
                    let s = v.to_php_string();
                    self.echo(&s);
                }
                Op::Return => {
                    return Ok(stack.pop());
                }
                Op::Halt => {
                    return Ok(None);
                }
                Op::InvalidOpcode(raw) => {
                    return Err(VmSignal::Error(VmError::RuntimeError {
                        message: format!("Invalid bytecode opcode {raw}"),
                        line,
                    }));
                }
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScriptCache, core_registry, run_source_for_test};

    #[test]
    fn integer_leaf_falls_back_without_replaying_a_write() {
        let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
        let outcome = iso.execute_source(
            r#"<?php
            class Counter {
                private int $n=1;
                function step(int $shift):int {
                    $this->n = $this->n + 1;
                    $this->n = $this->n << $shift;
                    return $this->n;
                }
                function run(int $shift):int {return $this->step($shift);}
                function get():int {return $this->n;}
            }
            $c=new Counter();
            echo $c->run(1);
            try { $c->run(-1); } catch (ArithmeticError $error) { echo $c->get(); }
        "#,
            None,
        );
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
        assert!(
            iso.classes["counter"].methods["step"]
                .integer_leaf
                .is_some()
        );
        assert_eq!(iso.take_output(), b"45");
    }

    #[test]
    fn arguments_and_references_survive_frame_moves() {
        let (output, outcome) = run_source_for_test(
            r#"<?php
            function inspect($a,$b=4,...$rest) {
                $a++;
                $args=func_get_args();
                echo func_num_args(),$args[0],$args[1],$rest["key"];
            }
            class Probe {
                function bump(&$i) { $i++; }
                function run(int $i):int { $this->bump($i); return $i; }
            }
            inspect(b:9,a:3,key:7);
            $p=new Probe();
            echo $p->run(5);
            function bump(&$x){ $x++; }
            try { bump(1); } catch(Error $e){ echo $e->getMessage(); }
            try { $p->run(other:3); } catch(Error $e){ echo $e->getMessage(); }
        "#,
        );
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
        assert_eq!(
            output,
            "24976bump(): Argument #1 ($x) could not be passed by referenceUnknown named parameter $other"
        );
    }

    #[test]
    fn typed_method_dispatch_matches_forced_ast() {
        let source = r#"<?php
            interface Item {}
            class Counter implements Item {
                private int $acc = 2;
                function step(int $x, int $y = 1 + 2): int {
                    $this->acc = $this->acc * $x + $y;
                    return $this->acc;
                }
                function run(?int $x): int|string { return $this->step($x); }
            }
            function pass(Item $v): Item { return $v; }
            function show(float $x, bool $b, string $s): void { echo $x, $b, $s; }
            $obj = pass(new Counter());
            echo $obj->run("4");
            show(2, 1, 3);
        "#;
        for fallback in [false, true] {
            let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
            let src = if fallback {
                source
                    .replace("{ return", "{ if(false){ compact('unused'); } return")
                    .replace("{ echo", "{ if(false){ compact('unused'); } echo")
                    .replace(
                        "$this->acc =",
                        "if(false){ compact('unused'); } $this->acc =",
                    )
            } else {
                source.to_string()
            };
            let outcome = iso.execute_source(&src, None);
            assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
            for name in ["step", "run"] {
                assert_eq!(
                    iso.classes["counter"].methods[name].bytecode.is_some(),
                    !fallback
                );
            }
            for name in ["pass", "show"] {
                assert_eq!(iso.functions[name].bytecode.is_some(), !fallback);
            }
            assert_eq!(iso.take_output(), b"11213");
        }
    }

    #[test]
    fn strict_contract_failures_cross_bytecode_calls() {
        let (out, outcome) = run_source_for_test(
            r#"<?php declare(strict_types=1);
            function typed(int $x) { return $x; }
            function nested(): int { return typed("4"); }
            function wrong(): int { return "4"; }
            try { nested(); } catch (TypeError $e) { echo "argument"; }
            try { wrong(); } catch (TypeError $e) { echo $e->getMessage(); }
        "#,
        );
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
        assert_eq!(
            out,
            "argumentwrong(): Return value must be of type int, string returned"
        );
    }

    #[test]
    fn known_bad_unverified_corrupt_chunk_fails_closed() {
        let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
        let bad_chunk = Chunk {
            code: vec![Op::InvalidOpcode(0xBEEF), Op::Halt],
            lines: vec![1, 1],
            constants: vec![],
            local_names: vec![],
            param_count: 0,
            max_stack_depth: 16,
        };
        let err = iso
            .execute_unverified_chunk(&bad_chunk)
            .expect_err("corrupt chunk must fail closed");
        match err {
            VmSignal::Error(VmError::RuntimeError { message, .. }) => {
                assert!(message.contains("Bytecode verification failed"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn known_bad_infinite_bytecode_loop_respects_tick_budget() {
        let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
        iso.limits.max_ticks = 5;
        let outcome = iso.execute_source("<?php $i = 0; while (true) { $i++; }", None);
        assert!(
            outcome.fatal.is_some() || outcome.uncaught.is_some(),
            "infinite bytecode loop must abort on execution limit"
        );
    }

    #[test]
    fn string_updates_preserve_numeric_type_and_postfix_value() {
        let (out, outcome) = run_source_for_test(
            r#"<?php
            function update($x) { echo $x++, ":", $x, "|"; }
            function dec($x) { return --$x; }
            update("Az");
            update("2.5");
            echo dec("2.5");
            "#,
        );
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
        assert_eq!(out, "Az:Ba|2.5:3.5|1.5");
    }

    #[test]
    fn bytecode_loop_and_function_match_php_semantics() {
        let (out, outcome) = run_source_for_test(
            "<?php
            function fib($n) {
                $a = 0;
                $b = 1;
                for ($i = 0; $i < $n; $i++) {
                    $t = $a + $b;
                    $a = $b;
                    $b = $t;
                }
                return $a;
            }
            echo fib(10);
            ",
        );
        assert!(outcome.fatal.is_none());
        assert!(outcome.uncaught.is_none());
        assert_eq!(out, "55");
    }
}
