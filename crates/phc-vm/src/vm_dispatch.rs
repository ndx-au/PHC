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

    fn dispatch_chunk(
        &mut self,
        chunk: &Chunk,
        locals: &mut Vec<PhpValue>,
        stack: &mut Vec<PhpValue>,
    ) -> Result<PhpValue, VmSignal> {
        let code = &chunk.code;
        let lines = &chunk.lines;
        let constants = &chunk.constants;
        let mut pc: usize = 0;
        let mut tick: u32 = 0;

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
                            self.bytecode_frames.push(BytecodeFrame {
                                locals: std::mem::take(locals),
                                stack: std::mem::take(stack),
                            });
                            let result = self.increment_value(&value, inc);
                            if let Some(frame) = self.bytecode_frames.pop() {
                                *locals = frame.locals;
                                *stack = frame.stack;
                            }
                            result?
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
                    let s = format!("{}{}", lhs.to_php_string(), rhs.to_php_string());
                    self.record_alloc(24 + s.len());
                    if self.limits.max_memory_bytes > 0
                        && self
                            .cached_heap_bytes
                            .saturating_add(self.incremental_alloc_bytes)
                            > self.limits.max_memory_bytes
                    {
                        self.current_line = line;
                        self.tick()?;
                    }
                    stack.push(PhpValue::String(Arc::from(s)));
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
                Op::CallNamed {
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
                    let call_args: Vec<PhpValue> = stack.drain(start..).collect();

                    // Root current bytecode frame across the call so P05 GC traces it.
                    let saved_locals = std::mem::take(locals);
                    let saved_stack = std::mem::take(stack);
                    self.bytecode_frames.push(BytecodeFrame {
                        locals: saved_locals,
                        stack: saved_stack,
                    });

                    // Fast-path: direct verified bytecode-to-bytecode call for simple user functions.
                    let fast_callee = {
                        let lower = fn_name.to_ascii_lowercase();
                        self.functions.get(&lower).and_then(|f| {
                            if f.return_type.is_none()
                                && let Some(bc) = &f.bytecode
                                && usize::from(bc.chunk().param_count) == call_args.len()
                            {
                                Some(Arc::clone(bc))
                            } else {
                                None
                            }
                        })
                    };

                    let call_res = if let Some(callee_bc) = fast_callee {
                        self.execute_verified_chunk(&callee_bc, &call_args)
                    } else {
                        self.current_line = call_line;
                        self.call_function_named(&fn_name, call_args, indexmap::IndexMap::new())
                            .map(|(v, _)| v)
                    };

                    if let Some(frame) = self.bytecode_frames.pop() {
                        *locals = frame.locals;
                        *stack = frame.stack;
                    }

                    stack.push(call_res?);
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
                                .unwrap_or_else(|| PhpValue::String(Arc::from("")))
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
                    return Ok(stack.pop().unwrap_or(PhpValue::Null));
                }
                Op::Halt => {
                    return Ok(PhpValue::Null);
                }
                Op::InvalidOpcode(raw) => {
                    return Err(VmSignal::Error(VmError::RuntimeError {
                        message: format!("Invalid bytecode opcode {raw}"),
                        line,
                    }));
                }
            }
        }

        Ok(PhpValue::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScriptCache, core_registry, run_source_for_test};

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
