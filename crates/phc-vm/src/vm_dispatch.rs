#![forbid(unsafe_code)]

//! Safe-Rust bytecode VM dispatch loop for [`VerifiedChunk`]s.
//!
//! Executes verified bytecode chunks with a flat register window, using shared runtime helpers for non-fast-path
//! operations and calls. Active bytecode frames are pushed onto `RequestIsolate::bytecode_frames`
//! across any call boundary so the `P05` cycle-collecting GC traces all live roots.

use crate::bytecode::{Chunk, Op, VerifiedChunk, verify_chunk};
use crate::eval::{RequestIsolate, VmError, VmSignal};
use crate::language::{FiberIteration, Suspended};
use crate::specialization::{FunctionTarget, Site, integer_binary};
use crate::{
    VarSlot,
    call::{Invocation, MethodRef},
};
use indexmap::IndexMap;
use phc_syntax::BinaryOp;
use phc_value::PhpValue;
use std::cmp::Ordering;
use std::sync::Arc;

// Receiver, scope and file context live in the matching CallFrame and
// Invocation. The suspended caller occupies parked_registers[base..].
struct VmFrame {
    iteration: Option<Box<(FiberIteration, Box<Suspended>)>>,
    code: Arc<VerifiedChunk>,
    inv: Invocation,
    base: usize,
    return_slot: usize,
    resume: usize,
    direct: bool,
    caller: Control,
}

#[derive(Clone)]
pub(crate) enum Transfer {
    Throw(phc_value::ObjectId),
    Return(Option<PhpValue>),
    Jump(usize),
}

struct Control {
    item_ready: bool,
    arguments: Vec<(usize, crate::eval::LPath)>,
    local_args: Vec<(usize, u16)>,
    silence: u32,
    boundary: usize,
    fault_pc: usize,
}

impl Control {
    fn paths(
        &mut self,
        chunk: &Chunk,
        start: usize,
        argc: u16,
        labels: Option<u32>,
    ) -> Vec<crate::references::ArgumentPath> {
        let mut paths = Vec::new();
        if !self.local_args.is_empty() {
            self.local_args.retain(|&(slot, local)| {
                if slot < start {
                    return true;
                }
                self.arguments.push((
                    slot,
                    crate::eval::LPath {
                        base: crate::eval::LBase::Var(chunk.local_names[local as usize].clone()),
                        dims: vec![],
                    },
                ));
                false
            });
            self.arguments.sort_by_key(|(slot, _)| *slot);
        }
        self.arguments.retain(|(slot, path)| {
            if *slot < start {
                return true;
            }
            let pos = *slot - start;
            if pos < usize::from(argc) {
                let name = labels.and_then(|idx| match &chunk.constants[idx as usize + pos] {
                    PhpValue::String(s) => Some(s.to_string()),
                    _ => None,
                });
                paths.push(crate::references::ArgumentPath {
                    position: name.is_none().then_some(pos),
                    name,
                    path: Some(path.clone()),
                });
            }
            false
        });
        paths
    }
}
pub(crate) struct FiberRun {
    entry: Option<Box<crate::CallContext>>,
    pub child: Option<(phc_value::ObjectId, crate::fiber::Action)>,
    pub locals: Vec<PhpValue>,
    stack: Vec<VmFrame>,
    paused: Option<(Control, usize, usize)>,
    closing: bool,
}
impl FiberRun {
    pub fn start(
        iso: &mut RequestIsolate,
        callback: &PhpValue,
        args: Vec<PhpValue>,
    ) -> Result<Self, VmSignal> {
        let mut ctx = Box::new(crate::CallContext::new(vec![], false, iso.current_line));
        ctx.invoke(callback.clone(), args, |_, _, answer| answer.map(|v| v.0))?;
        Ok(Self {
            entry: Some(ctx),
            child: None,
            locals: vec![],
            stack: vec![],
            paused: None,
            closing: false,
        })
    }
    pub(crate) fn trace_paths(&self, trace: &mut crate::heap::Trace<'_>) -> Result<(), ()> {
        for control in self
            .stack
            .iter()
            .map(|f| &f.caller)
            .chain(self.paused.iter().map(|v| &v.0))
        {
            for (_, path) in &control.arguments {
                trace.path_root(&path.base)?;
            }
        }
        Ok(())
    }
    pub fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.locals.capacity() * size_of::<PhpValue>()
            + self.stack.capacity() * size_of::<VmFrame>()
    }
    pub fn suspended(&self) -> bool {
        self.paused.is_some()
    }
    pub fn drive(
        &mut self,
        iso: &mut RequestIsolate,
        input: Option<Result<PhpValue, VmSignal>>,
    ) -> Result<PhpValue, VmSignal> {
        // A single verified return slot lets native and PHP entry callables
        // share the exact same continuation and exception paths.
        static ENTRY: std::sync::LazyLock<VerifiedChunk> = std::sync::LazyLock::new(|| {
            verify_chunk(Chunk {
                code: vec![Op::PushNull, Op::Return],
                lines: vec![0; 2],
                constants: vec![],
                local_names: vec![],
                param_count: 0,
                max_stack_depth: 1,
            })
            .expect("valid fiber return slot")
        });
        let mut locals = std::mem::take(&mut self.locals);
        let result = iso.dispatch_resumable(&ENTRY, &mut locals, &mut [], None, input, Some(self));
        self.locals = locals;
        result.map(Option::unwrap_or_default)
    }
}

enum Step {
    Advance(FiberIteration),
    Switch((phc_value::ObjectId, crate::fiber::Action), usize, usize),
    Suspend(PhpValue, usize, usize),
    Native(
        Box<crate::CallContext>,
        Result<PhpValue, VmSignal>,
        usize,
        usize,
    ),
    Yield(Option<PhpValue>, PhpValue, bool, usize, usize),
    Jump(usize),
    Call(
        Box<Invocation>,
        Vec<PhpValue>,
        IndexMap<String, PhpValue>,
        usize,
        usize,
    ),
    Return(Option<PhpValue>),
}

/// Active bytecode frame rooted in [`RequestIsolate::bytecode_frames`] for GC tracing.
#[derive(Debug, Clone, Default)]
pub struct BytecodeFrame {
    pub locals: Vec<PhpValue>,
}

#[derive(Clone, Copy, PartialEq)]
enum Binding {
    Absent,
    Clean,
    Written,
}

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
        let max_depth = self.limits.max_call_depth;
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
        self.dispatch_chunk(verified, &mut locals, &mut [])
            .map(Option::unwrap_or_default)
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
        self.dispatch_chunk(verified, &mut locals, &mut [])
    }

    /// Execute a [`VerifiedChunk`] representing a loop or statement block inside the current
    /// [`CallFrame`], syncing local variables in before execution and back out afterward.
    pub(crate) fn execute_verified_stmt_chunk(
        &mut self,
        verified: &VerifiedChunk,
    ) -> Result<(), VmSignal> {
        let chunk = verified.chunk();
        let mut locals = vec![PhpValue::Null; verified.frame_slots];
        let mut bindings = vec![Binding::Absent; chunk.local_names.len()];
        self.reload_bindings(chunk, &mut locals, &mut bindings);
        let result = self.dispatch_chunk(verified, &mut locals, &mut bindings);
        self.flush_bindings(chunk, &mut locals, &mut bindings);

        match result? {
            Some(v) => Err(VmSignal::Return(v)),
            None => Ok(()),
        }
    }

    // Includes and standalone loops share the caller's scope. Flush only
    // completed writes, so untaken branches cannot create null variables.
    fn flush_bindings(&mut self, chunk: &Chunk, locals: &mut [PhpValue], bindings: &mut [Binding]) {
        for (i, binding) in bindings.iter_mut().enumerate() {
            if *binding == Binding::Written {
                self.set_var(&chunk.local_names[i], locals[i].clone());
                *binding = Binding::Clean;
            }
        }
    }

    fn frame_is_live(&self, code: &VerifiedChunk) -> bool {
        code.live
            || self
                .frame()
                .vars
                .values()
                .any(|slot| matches!(slot, VarSlot::Ref(_)))
    }

    fn reload_bindings(&self, chunk: &Chunk, locals: &mut [PhpValue], bindings: &mut [Binding]) {
        for (i, binding) in bindings.iter_mut().enumerate() {
            if chunk.local_names[i].starts_with('\0') {
                continue;
            }
            let value = self.read_var(&chunk.local_names[i]);
            *binding = if value.is_some() {
                Binding::Clean
            } else {
                Binding::Absent
            };
            locals[i] = value.unwrap_or_default();
        }
    }

    // Magic property access and calls may both re-enter PHP and run GC.
    fn with_rooted_frame<T>(
        &mut self,
        locals: &mut Vec<PhpValue>,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        self.bytecode_frames.push(BytecodeFrame {
            locals: std::mem::take(locals),
        });
        let result = run(self);
        if let Some(frame) = self.bytecode_frames.pop() {
            *locals = frame.locals;
        }
        result
    }

    // Only the periodic quota check can run a collection from tick().
    fn register_tick(&mut self, locals: &mut Vec<PhpValue>) -> Result<(), VmSignal> {
        if (self.limits.current_ticks + 1).is_multiple_of(1024) {
            self.with_rooted_frame(locals, Self::tick)
        } else {
            self.tick()
        }
    }

    fn dispatch_chunk(
        &mut self,
        verified: &VerifiedChunk,
        locals: &mut Vec<PhpValue>,
        bindings: &mut [Binding],
    ) -> Result<Option<PhpValue>, VmSignal> {
        let depth = self.ctx_stack.len();
        let result = self.dispatch_resumable(verified, locals, bindings, None, None, None);
        self.ctx_stack.truncate(depth);
        result
    }

    pub(crate) fn resume_registers(
        &mut self,
        saved: &mut crate::language::Suspended,
        input: Option<Result<PhpValue, VmSignal>>,
    ) -> Result<Option<(PhpValue, PhpValue)>, VmSignal> {
        let code = saved
            .inv
            .bytecode
            .clone()
            .ok_or_else(|| self.fatal("Missing generator code"))?;
        let mut locals = std::mem::take(&mut saved.registers);
        let result = self.dispatch_resumable(&code, &mut locals, &mut [], Some(saved), input, None);
        saved.registers = locals;
        saved.result = result?.unwrap_or_default();
        Ok(None)
    }

    pub(crate) fn callback_target(&self, target: &PhpValue) -> Option<Invocation> {
        let method = |receiver: &PhpValue, name: &str| {
            if let PhpValue::String(class) = receiver {
                return self.static_target(
                    &class
                        .to_string()
                        .trim_start_matches('\\')
                        .to_ascii_lowercase(),
                    name,
                    false,
                );
            }
            let PhpValue::Object(id) = receiver else {
                return None;
            };
            let class = &self.arena.get(*id)?.class_name;
            let (MethodRef::User(m), owner) =
                self.find_method(&class.to_ascii_lowercase(), &name.to_ascii_lowercase())?
            else {
                return None;
            };
            if !self.property_visible(&owner, m.decl.visibility) {
                return None;
            }
            m.body.as_ref()?;
            let display = format!("{}::{}", m.owner, m.decl.name);
            let this = (!m.decl.is_static).then_some(*id);
            Some(Invocation::method(m, this, class, display))
        };
        let inv = match target {
            PhpValue::Closure(id) => {
                let c = self.closures.get(*id)?;
                if let Some(inner) = &c.target {
                    return self.callback_target(inner);
                }
                Invocation::closure(c.clone())
            }
            PhpValue::String(s) => {
                let name = s.as_str()?.trim_start_matches('\\').to_ascii_lowercase();
                if let Some((class, name)) = name.split_once("::") {
                    return self.static_target(class, name, false);
                }
                Invocation::function(self.functions.get(&name)?)
            }
            PhpValue::Object(_) => method(target, "__invoke")?,
            PhpValue::Array(a) if a.len() == 2 => {
                method(a.get_int(0)?, &a.get_int(1)?.to_php_string())?
            }
            _ => return None,
        };
        (inv.bytecode.is_some() && !inv.yields).then_some(inv)
    }

    fn start_native(
        &mut self,
        handler: crate::NativeFn,
        mut ctx: Box<crate::CallContext>,
        pc: usize,
        dst: usize,
    ) -> Step {
        self.returned_reference = None;
        let result = self
            .check_native_budget()
            .and_then(|_| handler(self, &mut ctx));
        Step::Native(ctx, result, pc, dst)
    }

    fn dispatch_resumable(
        &mut self,
        verified: &VerifiedChunk,
        locals: &mut Vec<PhpValue>,
        bindings: &mut [Binding],
        mut generator: Option<&mut crate::language::Suspended>,
        input: Option<Result<PhpValue, VmSignal>>,
        mut fiber: Option<&mut FiberRun>,
    ) -> Result<Option<PhpValue>, VmSignal> {
        if !fiber.as_ref().is_some_and(|f| f.suspended()) {
            locals.resize(verified.frame_slots, PhpValue::Null);
        }
        let mut stack = Vec::<VmFrame>::new();
        let mut pc = 0;
        let mut state = Control {
            item_ready: false,
            arguments: vec![],
            local_args: vec![],
            silence: self.silence_depth,
            boundary: self.unwinds.len(),
            fault_pc: 0,
        };
        let mut injected = None;
        let mut queued = fiber
            .as_mut()
            .and_then(|f| f.entry.take())
            .map(|ctx| Step::Native(ctx, Ok(PhpValue::Null), 1, 0));
        if let Some(run) = fiber.as_mut()
            && let Some((control, resume, dst)) = run.paused.take()
        {
            stack = std::mem::take(&mut run.stack);
            state = control;
            pc = resume;
            match input {
                Some(answer) if self.native_at(0, stack.len()) => {
                    // The callback was Fiber::suspend itself. Feed the result
                    // through its caller before advancing the PHP window.
                    queued = Some(self.resume_native(locals, answer.map(|v| (v, IndexMap::new()))));
                }
                Some(Ok(v)) => locals[dst] = v,
                Some(Err(e)) => injected = Some(e),
                None => {
                    run.closing = true;
                    queued = Some(Step::Return(None));
                }
            }
        } else if let Some(saved) = generator.as_mut() {
            pc = saved.pc;
            self.unwinds.append(&mut saved.pending);
            match input {
                Some(Ok(value)) => locals[saved.dst] = value,
                Some(Err(signal)) => {
                    state.fault_pc = pc.saturating_sub(1);
                    injected = Some(signal);
                }
                None => {}
            }
        }
        let native_base = if fiber.is_some() {
            0
        } else {
            self.native_frames.len()
        };
        let mut memory = self.quota.reservation();
        'dispatch: loop {
            memory.set(
                stack.capacity() * size_of::<VmFrame>() + locals.capacity() * size_of::<PhpValue>(),
            );

            let code = stack.last().map_or(verified, |frame| frame.code.as_ref());
            let active = if stack.is_empty() {
                &mut *bindings
            } else {
                &mut []
            };
            let mut step = if let Some(next) = queued.take() {
                Ok(next)
            } else {
                match injected.take() {
                    Some(e) => Err(e),
                    None => {
                        self.run_registers(code, locals, active, pc, &mut state, fiber.is_some())
                    }
                }
            };
            while let Ok(Step::Native(mut ctx, result, resume, dst)) = step {
                self.returned_reference = None;
                let answer = match ctx.outcome(result) {
                    crate::NativeOutcome::InvokePhp(mut request) => {
                        let args = std::mem::take(&mut request.args);
                        let named = std::mem::take(&mut request.named);
                        let target = request.callable.clone();
                        let paths = request.paths.clone();
                        self.native_frames.push(crate::native::NativeFrame {
                            ctx: *ctx,
                            request,
                            depth: stack.len(),
                            resume,
                            dst,
                        });
                        if crate::fiber::is_suspend_callback(&target) {
                            if fiber.as_ref().is_some_and(|run| !run.closing) {
                                step = Ok(Step::Suspend(
                                    args.into_iter()
                                        .next()
                                        .or_else(|| named.get("value").cloned())
                                        .unwrap_or_default(),
                                    resume,
                                    dst,
                                ));
                                break;
                            }
                            let error =
                                self.throw_error("FiberError", "Cannot suspend outside of a fiber");
                            step = Ok(self.resume_native(locals, Err(error)));
                            continue;
                        }
                        if let Some(inv) = self.callback_target(&target) {
                            self.argument_paths = (!paths.is_empty()).then_some(paths);
                            step = Ok(Step::Call(Box::new(inv), args, named, resume, dst));
                            break;
                        }
                        if let PhpValue::String(name) = &target
                            && let Some(handler) = self
                                .extensions
                                .functions
                                .get(
                                    &name
                                        .to_string()
                                        .trim_start_matches('\\')
                                        .to_ascii_lowercase(),
                                )
                                .copied()
                        {
                            let mut nested =
                                Box::new(crate::CallContext::new(args, false, self.current_line));
                            nested.named_args = named;
                            nested.argument_paths = paths;
                            step = Ok(self.with_rooted_frame(locals, |iso| {
                                iso.start_native(handler, nested, resume, dst)
                            }));
                            continue;
                        }
                        self.with_rooted_frame(locals, |iso| {
                            iso.with_argument_paths(paths, |iso| {
                                iso.call_value(&target, args, named)
                            })
                        })
                    }
                    crate::NativeOutcome::Throw(error) => Err(error),
                    crate::NativeOutcome::Return(value) => {
                        if !self.native_at(native_base, stack.len()) {
                            let done = self.check_native_budget().and_then(|()| {
                                self.apply_evaluated_writebacks(
                                    &ctx.argument_paths,
                                    std::mem::take(&mut ctx.ref_writebacks),
                                )
                            });
                            if let Err(error) = done {
                                step = Err(error);
                                break;
                            }
                            if active.is_empty() && !code.live {
                                for path in &ctx.argument_paths {
                                    if let Some(crate::eval::LPath {
                                        base: crate::eval::LBase::Var(name),
                                        ..
                                    }) = &path.path
                                        && let Some(i) =
                                            code.chunk().local_names.iter().position(|n| n == name)
                                    {
                                        locals[i] = self.read_var(name).unwrap_or_default();
                                    }
                                }
                            }
                            self.reload_bindings(code.chunk(), locals, active);
                            locals[dst] = value;
                            pc = resume;
                            continue 'dispatch;
                        }
                        Ok((value, ctx.ref_writebacks))
                    }
                };
                if !self.native_at(native_base, stack.len()) {
                    step = Err(answer.unwrap_err());
                    break;
                }
                step = Ok(self.resume_native(locals, answer));
            }
            let mut branch = None;
            let mut result = match step {
                Ok(Step::Advance(mut iteration)) => {
                    let base = self.parked_registers.len();
                    self.parked_registers
                        .extend(locals.drain(..).map(VarSlot::Value));
                    match iteration.enter(self) {
                        Ok(Some((mut saved, error))) => {
                            let inv = saved.inv.clone();
                            let code = inv.bytecode.clone().expect("verified generator");
                            *locals = std::mem::take(&mut saved.registers);
                            locals.resize(code.frame_slots, PhpValue::Null);
                            pc = saved.pc;
                            let boundary = self.unwinds.len();
                            self.unwinds.append(&mut saved.pending);
                            stack.push(VmFrame {
                                iteration: Some(Box::new((iteration, saved))),
                                code,
                                inv,
                                base,
                                return_slot: 0,
                                resume: state.fault_pc,
                                direct: false,
                                caller: state,
                            });
                            state = Control {
                                item_ready: false,
                                arguments: vec![],
                                local_args: vec![],
                                silence: self.silence_depth,
                                boundary,
                                fault_pc: pc.saturating_sub(1),
                            };
                            injected = error;
                            continue;
                        }
                        Ok(None) => {
                            self.restore_window(locals, base);
                            state.item_ready = true;
                            pc = state.fault_pc;
                            continue;
                        }
                        Err(error) => {
                            self.restore_window(locals, base);
                            Err(error)
                        }
                    }
                }
                Ok(Step::Switch(command, resume, dst)) => {
                    if let Some(run) = fiber.as_mut()
                        && !run.closing
                    {
                        run.stack = stack;
                        run.paused = Some((state, resume, dst));
                        run.child = Some(command);
                        return Ok(None);
                    }
                    Err(self.throw_error(
                        "FiberError",
                        "Cannot switch fibers in this execution context",
                    ))
                }
                Ok(Step::Suspend(value, resume, dst)) => {
                    if let Some(run) = fiber.as_mut()
                        && !run.closing
                    {
                        run.stack = stack;
                        run.paused = Some((state, resume, dst));
                        return Ok(Some(value));
                    }
                    Err(self.throw_error("FiberError", "Cannot suspend outside of a fiber"))
                }
                Ok(Step::Native(..)) => unreachable!(),
                Ok(Step::Call(inv, args, mut named, resume, dst)) => {
                    let mut inv = *inv;
                    // Binding the first reference switches the entire caller to
                    // frame-backed reads on resume, including unrelated locals.
                    if active.is_empty()
                        && !self.frame_is_live(code)
                        && inv.params.iter().any(|p| p.by_ref)
                        && self.argument_paths.as_ref().is_some_and(|paths| {
                            paths.iter().any(|arg| {
                                matches!(
                                    &arg.path,
                                    Some(crate::eval::LPath {
                                        base: crate::eval::LBase::Var(_),
                                        ..
                                    })
                                )
                            })
                        })
                    {
                        for (name, value) in code.chunk().local_names.iter().zip(locals.iter()) {
                            if !name.starts_with('\0')
                                && name != "this"
                                && !crate::eval::is_superglobal_name(name)
                            {
                                self.set_var(name, value.clone());
                            }
                        }
                    }
                    let base = self.parked_registers.len();
                    self.parked_registers
                        .extend(locals.drain(..).map(VarSlot::Value));
                    let binding = self
                        .check_user_depth()
                        .and_then(|()| {
                            self.check_register_call(&inv, args.len(), &named, stack.capacity())
                        })
                        .and_then(|()| self.begin_user(&mut inv, args, &mut named));
                    self.argument_paths = None;
                    let outcome = match binding {
                        Ok(direct) => {
                            if let Some(code) = inv.bytecode.clone() {
                                locals.extend(
                                    code.chunk()
                                        .local_names
                                        .iter()
                                        .map(|name| self.read_var(name).unwrap_or_default()),
                                );
                                locals.resize(code.frame_slots, PhpValue::Null);
                                stack.push(VmFrame {
                                    iteration: None,
                                    code,
                                    inv,
                                    base,
                                    return_slot: dst,
                                    resume,
                                    direct,
                                    caller: state,
                                });
                                state = Control {
                                    item_ready: false,
                                    arguments: vec![],
                                    local_args: vec![],
                                    silence: self.silence_depth,
                                    boundary: self.unwinds.len(),
                                    fault_pc: 0,
                                };
                                pc = 0;
                                continue;
                            }
                            let value = self.run_bound(&inv);
                            self.finish_user(&inv, direct, value).map(|(v, _)| v)
                        }
                        Err(e) => Err(e),
                    };
                    self.restore_window(locals, base);
                    if self.native_at(native_base, stack.len()) {
                        queued =
                            Some(self.resume_native(locals, outcome.map(|v| (v, IndexMap::new()))));
                        continue;
                    }
                    match outcome {
                        Ok(value) => {
                            self.reload_bindings(code.chunk(), locals, active);
                            locals[dst] = value;
                            pc = resume;
                            continue;
                        }
                        Err(e) => Err(e),
                    }
                }
                Ok(Step::Yield(key, value, from, resume, dst)) => {
                    if stack.last().is_some_and(|frame| frame.iteration.is_some()) {
                        let frame = stack.pop().expect("generator frame");
                        let (mut iteration, mut saved) = *frame.iteration.expect("generator frame");
                        saved.pc = resume;
                        saved.dst = dst;
                        saved.pending = self.unwinds.split_off(state.boundary);
                        saved.registers = std::mem::take(locals);
                        let result = iteration.pause(self, saved, key, value, from);
                        self.restore_window(locals, frame.base);
                        state = frame.caller;
                        pc = frame.resume;
                        if result {
                            state.item_ready = true;
                        } else {
                            queued = Some(Step::Advance(iteration));
                        }
                        continue;
                    }
                    if let Some(saved) = generator.as_mut()
                        && stack.is_empty()
                    {
                        saved.pc = resume;
                        saved.dst = dst;
                        saved.pending = self.unwinds.split_off(state.boundary);
                        saved.item = Some((key, value, from));
                        return Ok(None);
                    }
                    Err(self.fatal("Cannot yield outside a generator"))
                }
                Ok(Step::Jump(target)) => {
                    branch = Some(target);
                    Ok(None)
                }
                Ok(Step::Return(value)) => Ok(value),
                Err(error) => Err(error),
            };
            // Unwind every pending PHP call on failure, including failures
            // during binding or return coercion. Leave the entry window intact.
            loop {
                let code = stack.last().map_or(verified, |frame| frame.code.as_ref());
                self.silence_depth = state.silence;
                let throwing = matches!(result, Err(VmSignal::Throw(_)));
                if (result.is_ok() || throwing) && !code.handlers.is_empty() {
                    // Innermost ranges are emitted first. A catch range is
                    // nested inside the range guarding its finally clause.
                    for region in &code.handlers {
                        let protected = region.start as usize..region.end as usize;
                        if !protected.contains(&state.fault_pc)
                            || branch.is_some_and(|to| protected.contains(&to))
                        {
                            continue;
                        }
                        let target = region.catch.filter(|_| throwing).or(region.finally);
                        if let Some(target) = target {
                            state.arguments.clear();
                            state.local_args.clear();
                            self.unwinds.push(match result {
                                Err(VmSignal::Throw(id)) => Transfer::Throw(id),
                                Ok(_) if branch.is_some() => {
                                    Transfer::Jump(branch.unwrap_or_default())
                                }
                                Ok(value) => Transfer::Return(value),
                                Err(error) => return Err(error),
                            });
                            if stack.is_empty() {
                                self.flush_bindings(code.chunk(), locals, bindings);
                                self.reload_bindings(code.chunk(), locals, bindings);
                            }
                            locals[code.chunk().local_names.len()..].fill(PhpValue::Null);
                            pc = target as usize;
                            continue 'dispatch;
                        }
                    }
                }
                if let Some(to) = branch {
                    pc = to;
                    continue 'dispatch;
                }
                self.unwinds.truncate(state.boundary);
                let Some(frame) = stack.pop() else {
                    return result;
                };
                let closing = fiber.as_ref().is_some_and(|run| run.closing);
                if let Some(iteration) = frame.iteration {
                    let (mut iteration, _) = *iteration;
                    self.ctx_stack.pop();
                    self.frames.pop();
                    self.restore_window(locals, frame.base);
                    state = frame.caller;
                    pc = frame.resume;
                    match iteration.finish(self, result.map(Option::unwrap_or_default)) {
                        Ok(true) => state.item_ready = true,
                        Ok(false) => queued = Some(Step::Advance(iteration)),
                        Err(e) => injected = Some(e),
                    }
                    continue 'dispatch;
                }
                let value = result.and_then(|v| {
                    if closing {
                        Ok(PhpValue::Null)
                    } else {
                        self.validate_return(&frame.inv, v)
                    }
                });
                let outcome = self.finish_user(&frame.inv, frame.direct, value);
                self.restore_window(locals, frame.base);
                state = frame.caller;
                if closing {
                    result = outcome.map(|_| None);
                    continue;
                }
                if self.native_at(native_base, stack.len()) {
                    queued = Some(self.resume_native(locals, outcome));
                    continue 'dispatch;
                }
                match outcome {
                    Ok((value, _)) => {
                        if stack.is_empty() {
                            self.reload_bindings(verified.chunk(), locals, bindings);
                        }
                        locals[frame.return_slot] = value;
                        pc = frame.resume;
                        break;
                    }
                    Err(error) => result = Err(error),
                }
            }
        }
    }

    fn native_at(&self, base: usize, depth: usize) -> bool {
        self.native_frames.len() > base
            && self.native_frames.last().is_some_and(|f| f.depth == depth)
    }
    fn resume_native(
        &mut self,
        locals: &mut Vec<PhpValue>,
        answer: crate::call::CallResult,
    ) -> Step {
        let mut f = self.native_frames.pop().unwrap();
        let result =
            self.with_rooted_frame(locals, |iso| (f.request.resume)(iso, &mut f.ctx, answer));
        Step::Native(Box::new(f.ctx), result, f.resume, f.dst)
    }

    fn check_register_call(
        &mut self,
        inv: &Invocation,
        positional: usize,
        named: &IndexMap<String, PhpValue>,
        capacity: usize,
    ) -> Result<(), VmSignal> {
        // Native stack distance does not grow with PHP depth. Even when the
        // depth limit is disabled, the heap stack must fit the request quota.
        let limit = self.limits.max_memory_bytes;
        let stack_bytes = capacity * size_of::<VmFrame>()
            + self.frames.capacity() * size_of::<crate::eval::CallFrame>()
            + self.parked_registers.capacity() * size_of::<VarSlot>();
        if limit > 0 && stack_bytes >= limit {
            return Err(self.fatal(format!(
                "Maximum PHP call stack memory of {limit} bytes exceeded"
            )));
        }
        for (i, param) in inv.params.iter().enumerate().filter(|(_, p)| p.by_ref) {
            if (i < positional || named.contains_key(&param.name))
                && !self.argument_paths.as_ref().is_some_and(|paths| {
                    paths.iter().any(|arg| {
                        arg.path.is_some()
                            && (arg.position == Some(i) || arg.name.as_ref() == Some(&param.name))
                    })
                })
            {
                return Err(self.throw_error(
                    "Error",
                    &format!(
                        "{}(): Argument #{} (${}) could not be passed by reference",
                        inv.display_name,
                        i + 1,
                        param.name
                    ),
                ));
            }
        }
        Ok(())
    }

    fn restore_window(&mut self, locals: &mut Vec<PhpValue>, base: usize) {
        locals.clear();
        locals.extend(self.parked_registers.drain(base..).map(|slot| match slot {
            VarSlot::Value(v) => v,
            VarSlot::Ref(id) => self.refs.get(id).cloned().unwrap_or_default(),
        }));
    }

    fn register_target(
        &mut self,
        site: Site,
        receiver: Option<&PhpValue>,
        name: &str,
    ) -> Option<Invocation> {
        let inv = match receiver {
            Some(PhpValue::Object(id)) => {
                let MethodRef::User(m) = self.method_target(site, *id, name)? else {
                    return None;
                };
                if !self.property_visible(&m.owner.to_ascii_lowercase(), m.decl.visibility) {
                    return None;
                }
                let class = &self.arena.get(*id)?.class_name;
                let display = format!("{}::{}", m.owner, m.decl.name);
                m.body.as_ref()?;
                let receiver = (!m.decl.is_static).then_some(*id);
                Invocation::method(m, receiver, class, display)
            }
            Some(_) => return None,
            None => {
                let FunctionTarget::User(def) = self.function_target(site, name)? else {
                    return None;
                };
                Invocation::function(&def)
            }
        };
        (inv.bytecode.is_some() && !inv.yields).then_some(inv)
    }

    fn static_target(&self, class: &str, name: &str, forward: bool) -> Option<Invocation> {
        let (MethodRef::User(m), owner) = self.find_method(class, &name.to_ascii_lowercase())?
        else {
            return None;
        };
        if m.bytecode.is_none() || m.yields || !self.property_visible(&owner, m.decl.visibility) {
            return None;
        }
        let receiver = if m.decl.is_static {
            None
        } else {
            let id = self.frame().this_obj?;
            if !self.instance_of(&self.object_class_lower(id), class) {
                return None;
            }
            Some(id)
        };
        let called = if forward {
            self.frame().static_class.clone()
        } else {
            receiver.and_then(|id| self.arena.get(id).map(|o| o.class_name.clone()))
        }
        .unwrap_or_else(|| self.class_display_name(class));
        let display = format!("{}::{}", m.owner, m.decl.name);
        m.body.as_ref()?;
        Some(Invocation::method(m, receiver, &called, display))
    }

    fn magic_arguments(
        name: &str,
        args: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> Vec<PhpValue> {
        let mut list = phc_value::PhpArray::new();
        for v in args {
            list.push(v);
        }
        for (k, v) in named {
            list.insert(k, v);
        }
        vec![PhpValue::from_string(name), PhpValue::from_array(list)]
    }

    fn register_args(
        &mut self,
        chunk: &Chunk,
        locals: &mut [PhpValue],
        start: usize,
        labels: u32,
        argc: u16,
        state: &mut Control,
    ) -> Result<crate::call::EvaluatedArgs, VmSignal> {
        use crate::eval::{LBase, LPath};
        use crate::references::ArgumentPath;
        let mut paths = state.paths(chunk, start, argc, Some(labels));
        let mut expanded = Vec::new();
        let mut args = Vec::new();
        let mut named = IndexMap::new();
        for i in 0..usize::from(argc) {
            let value = std::mem::take(&mut locals[start + i]);
            match &chunk.constants[labels as usize + i] {
                PhpValue::String(name) => {
                    if named.insert(name.to_string(), value).is_some() {
                        return Err(self.throw_error(
                            "Error",
                            &format!("Named parameter ${name} overwrites previous argument"),
                        ));
                    }
                }
                PhpValue::Bool(true) => {
                    let container = paths
                        .iter()
                        .position(|p| p.position == Some(i))
                        .and_then(|idx| paths.remove(idx).path);
                    let array = if let PhpValue::Array(a) = &value {
                        Some(a.clone())
                    } else {
                        None
                    };
                    for (key, v) in self.iterate_to_vec(value)? {
                        let k = phc_value::ArrayKey::from_value(&key);
                        let path =
                            if let Some(id) = array.as_ref().and_then(|arr| arr.reference(&k)) {
                                Some(LPath {
                                    base: LBase::Reference(id),
                                    dims: vec![],
                                })
                            } else if let Some(mut path) = container.clone() {
                                path.dims.push(Some(k));
                                Some(self.reference_path(&path))
                            } else if array.is_some() {
                                Some(LPath {
                                    base: LBase::Reference(self.refs.insert(v.clone())),
                                    dims: vec![],
                                })
                            } else {
                                None
                            };
                        if let PhpValue::String(name) = key {
                            expanded.push(ArgumentPath {
                                position: None,
                                name: Some(name.to_string()),
                                path,
                            });
                            if named.insert(name.to_string(), v).is_some() {
                                return Err(self.throw_error(
                                    "Error",
                                    &format!(
                                        "Named parameter ${name} overwrites previous argument"
                                    ),
                                ));
                            }
                        } else {
                            if !named.is_empty() {
                                return Err(self.throw_error("Error","Cannot use positional argument after named argument during unpacking"));
                            }
                            expanded.push(ArgumentPath {
                                position: Some(args.len()),
                                name: None,
                                path,
                            });
                            args.push(v);
                        }
                    }
                }
                _ if !named.is_empty() => {
                    return Err(self.throw_error(
                        "Error",
                        "Cannot use positional argument after named argument",
                    ));
                }
                _ => args.push(value),
            }
        }
        paths.extend(expanded);
        Ok((args, named, paths))
    }
    fn run_registers(
        &mut self,
        verified: &VerifiedChunk,
        locals: &mut Vec<PhpValue>,
        bindings: &mut [Binding],
        mut pc: usize,
        state: &mut Control,
        fiber_dispatch: bool,
    ) -> Result<Step, VmSignal> {
        let chunk = verified.chunk();
        locals.resize(verified.frame_slots, PhpValue::Null);
        let code = &verified.instructions;
        // The legacy IR also carries scalar constants for standalone chunks
        // and specialization. Pin the unit once for the whole dispatch.
        let unit = if chunk.constants.is_empty() {
            None
        } else {
            self.current_ctx().unit.compiled()
        };
        let pool = unit.as_ref().and_then(|unit| unit.pool(verified));
        let name_at = |index: usize| match pool {
            Some(pool) => match pool.get(index) {
                Some(phc_value::FrozenValue::String(s)) => Some(s),
                _ => None,
            },
            None => match chunk.constants.get(index) {
                Some(PhpValue::String(s)) => Some(s),
                _ => None,
            },
        };

        let unit_id = self.current_ctx().unit.id;
        let specialize = !self.disable_specialization;
        let live = self.frame_is_live(verified);

        while pc < code.len() {
            state.fault_pc = pc;
            let ins_pc = pc;
            let ins = &code[pc];
            let op = ins.op;
            let (dst, a, b) = (ins.dst as usize, ins.a as usize, ins.b as usize);
            let line = ins.line;
            pc += 1;

            // Register-only bodies need no alias synchronization. Complete
            // scalar operations here and leave both operands intact on a miss.
            if specialize && !live {
                match op {
                    Op::PushInt(n) => {
                        locals[dst] = PhpValue::Int(n);
                        continue;
                    }
                    Op::LoadLocal(slot) => {
                        if let PhpValue::Int(n) = locals[slot as usize] {
                            locals[dst] = PhpValue::Int(n);
                            continue;
                        }
                    }
                    Op::StoreLocalPop(slot) => {
                        if let PhpValue::Int(n) = locals[a] {
                            let slot = slot as usize;
                            locals[slot] = PhpValue::Int(n);
                            if !bindings.is_empty() && !chunk.local_names[slot].starts_with('\0') {
                                bindings[slot] = Binding::Written;
                            }
                            continue;
                        }
                    }
                    Op::Add
                    | Op::Sub
                    | Op::Mul
                    | Op::Mod
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                        if dst >= chunk.local_names.len() =>
                    {
                        if let (PhpValue::Int(x), PhpValue::Int(y)) = (&locals[a], &locals[b])
                            && let Some(n) = integer_binary(op, *x, *y)
                        {
                            locals[dst] = PhpValue::Int(n);
                            continue;
                        }
                    }
                    Op::Lt | Op::LtEq | Op::Gt | Op::GtEq => {
                        if let (PhpValue::Int(x), PhpValue::Int(y)) = (&locals[a], &locals[b]) {
                            locals[dst] = PhpValue::Bool(match op {
                                Op::Lt => x < y,
                                Op::LtEq => x <= y,
                                Op::Gt => x > y,
                                _ => x >= y,
                            });
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            if live
                && let Op::LoadLocal(slot)
                | Op::IncLocal(slot)
                | Op::DecLocal(slot)
                | Op::PreIncLocal(slot)
                | Op::PostIncLocal(slot)
                | Op::PreDecLocal(slot)
                | Op::PostDecLocal(slot)
                | Op::ConcatLocal { slot, .. } = op
            {
                let i = usize::from(slot);
                let name = &chunk.local_names[i];
                if !name.starts_with('\0') {
                    locals[i] = self.read_var(name).unwrap_or_default();
                }
            }
            if !bindings.is_empty() {
                let mut check = |index: usize| -> Result<(), VmSignal> {
                    if bindings[index] == Binding::Absent
                        && !chunk.local_names[index].starts_with('\0')
                    {
                        self.current_line = line;
                        self.warn(&format!("Undefined variable ${}", chunk.local_names[index]))?;
                    }
                    Ok(())
                };
                match op {
                    Op::LoadLocal(slot)
                    | Op::IncLocal(slot)
                    | Op::DecLocal(slot)
                    | Op::PreIncLocal(slot)
                    | Op::PostIncLocal(slot)
                    | Op::PreDecLocal(slot)
                    | Op::PostDecLocal(slot)
                    | Op::ConcatLocal { slot, .. } => check(slot.into())?,
                    Op::Add | Op::Sub | Op::Mul if dst < bindings.len() => {
                        check(a)?;
                        check(b)?;
                    }
                    _ => {}
                }
            }
            match op {
                Op::BeginSilence => self.silence_depth = self.silence_depth.saturating_add(1),
                Op::EndSilence => {
                    self.silence_depth = self.silence_depth.saturating_sub(1).max(state.silence)
                }
                Op::Exit => match std::mem::take(&mut locals[a]) {
                    PhpValue::Int(code) => return Err(VmSignal::Exit(code as i32)),
                    other => {
                        let bytes = self.to_bytes_string(&other)?;
                        self.output.write_bytes(bytes.as_bytes());
                        return Err(VmSignal::Exit(0));
                    }
                },
                Op::InstanceOf(literal) => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let target = match rhs {
                        PhpValue::String(s) if literal => {
                            self.instanceof_target(s.as_str().unwrap_or_default())?
                        }
                        PhpValue::String(s) => s
                            .to_utf8_lossy()
                            .trim_start_matches('\\')
                            .to_ascii_lowercase(),
                        PhpValue::Object(id) => self.object_class_lower(id),
                        _ => {
                            return Err(self.throw_error(
                                "Error",
                                "Class name must be a valid object or a string",
                            ));
                        }
                    };
                    locals[dst] = PhpValue::Bool(match locals[a] {
                        PhpValue::Object(id) => {
                            self.instance_of(&self.object_class_lower(id), &target)
                        }
                        PhpValue::Closure(_) => target == "closure",
                        _ => false,
                    });
                }
                Op::ClassName(literal) => {
                    let name = locals[a].to_php_string();
                    locals[dst] = PhpValue::from_string(if literal {
                        self.current_ctx().resolve_class(&name)
                    } else {
                        self.class_display_name(&name)
                    });
                }
                Op::FirstClass(resolve) => {
                    let mut callable = std::mem::take(&mut locals[a]);
                    if resolve {
                        let (primary, fallback) = self
                            .current_ctx()
                            .resolve_function(&callable.to_php_string());
                        let resolved = std::iter::once(primary.clone())
                            .chain(fallback)
                            .find(|name| self.function_exists(name))
                            .unwrap_or(primary);
                        callable = PhpValue::from_string(resolved);
                    }
                    locals[dst] = self.make_first_class_callable(callable)?;
                }
                Op::CheckName(constant) => {
                    if !matches!(locals[a], PhpValue::String(_)) {
                        return Err(if constant {
                            self.throw_error(
                                "TypeError",
                                &format!(
                                    "Cannot use value of type {} as class constant name",
                                    locals[a].type_name()
                                ),
                            )
                        } else {
                            self.throw_error("Error", "Method name must be a string")
                        });
                    }
                }
                Op::LocalArgument(slot) => state.local_args.push((dst, slot)),
                Op::DimArgument(slot, invoke_position) => {
                    use crate::eval::{LBase, LPath};
                    let key = std::mem::take(&mut locals[b]);
                    let target = std::mem::take(&mut locals[a]);
                    let mut quiet = false;
                    if matches!(target, PhpValue::Array(_) | PhpValue::Null) {
                        let name = &chunk.local_names[slot as usize];
                        let k = self.array_key(&key)?;
                        // Invoke places the receiver and method immediately before
                        // its arguments. A missing cell passed by reference is a
                        // write context, whereas an ordinary read must still warn.
                        if let Some(pos) = invoke_position
                            && !matches!(&target, PhpValue::Array(arr) if arr.get(&k).is_some())
                            && let Some(start) = a.checked_sub(usize::from(pos) + 2)
                        {
                            let class = match &locals[start] {
                                PhpValue::Object(id) => self.object_class_lower(*id),
                                value => value.to_php_string().to_ascii_lowercase(),
                            };
                            quiet = self
                                .method_parameters(&class, &locals[start + 1].to_php_string())
                                .is_some_and(|params| {
                                    params
                                        .get(usize::from(pos))
                                        .or_else(|| params.last().filter(|p| p.variadic))
                                        .is_some_and(|p| p.by_ref)
                                });
                        }
                        let path = if name == "GLOBALS" {
                            LPath {
                                base: LBase::Var(format!("\0g:{k}")),
                                dims: vec![],
                            }
                        } else {
                            LPath {
                                base: LBase::Var(name.clone()),
                                dims: vec![Some(k)],
                            }
                        };
                        state.arguments.push((dst, path));
                    }
                    locals[dst] = if quiet {
                        PhpValue::Null
                    } else {
                        self.read_dim(&target, &key)?
                    };
                }
                Op::ExtendDimArgument => {
                    let key = std::mem::take(&mut locals[b]);
                    let target = std::mem::take(&mut locals[a]);
                    if let Some((_, path)) =
                        state.arguments.last_mut().filter(|(slot, _)| *slot == a)
                    {
                        if matches!(target, PhpValue::Array(_) | PhpValue::Null) {
                            path.dims.push(Some(self.array_key(&key)?));
                        } else {
                            // String offsets and overloaded reads are not array cells.
                            state.arguments.pop();
                        }
                    }
                    locals[dst] = self.read_dim(&target, &key)?;
                }
                Op::BindArgument { callee, position } => {
                    if let Some((_, path)) =
                        state.arguments.last_mut().filter(|(slot, _)| *slot == dst)
                        && self
                            .callable_parameters(&chunk.constants[callee as usize])
                            .is_some_and(|params| {
                                params
                                    .get(position as usize)
                                    .or_else(|| params.last().filter(|p| p.variadic))
                                    .is_some_and(|p| p.by_ref)
                            })
                    {
                        let id = self.make_path_ref(path)?;
                        *path = crate::eval::LPath {
                            base: crate::eval::LBase::Reference(id),
                            dims: vec![],
                        };
                    }
                }
                Op::ReturnedArgument => {
                    if let Some(id) = self.returned_reference.take() {
                        state.arguments.push((
                            dst,
                            crate::eval::LPath {
                                base: crate::eval::LBase::Reference(id),
                                dims: vec![],
                            },
                        ));
                    }
                }
                Op::PropertyArgument(idx) => {
                    let name = chunk.constants[idx as usize].to_php_string();
                    let target = std::mem::take(&mut locals[a]);
                    if let PhpValue::Object(id) = target {
                        state.arguments.push((
                            dst,
                            crate::eval::LPath {
                                base: crate::eval::LBase::Prop(
                                    id,
                                    self.property_storage_key(id, &name),
                                ),
                                dims: vec![],
                            },
                        ));
                    }
                    locals[dst] =
                        self.with_rooted_frame(locals, |iso| iso.read_property(&target, &name))?;
                }
                Op::Swap => locals.swap(a, b),
                Op::Namespace(index) => {
                    let unit = self
                        .current_ctx()
                        .unit
                        .compiled()
                        .ok_or_else(|| self.fatal("Missing namespace unit"))?;
                    let stmt = &unit.program.statements[index as usize];
                    let ctx = unit
                        .namespace(stmt)
                        .ok_or_else(|| self.fatal("Missing namespace context"))?;
                    self.ctx_stack.push(ctx);
                    if let phc_syntax::Stmt::Namespace {
                        body: Some(body), ..
                    } = stmt
                    {
                        self.hoist_declarations(body);
                    }
                }
                Op::EndNamespace => {
                    self.ctx_stack.pop();
                }
                Op::DeclareConstant(idx) => {
                    let name = chunk.constants[idx as usize].to_php_string();
                    let fq = match &self.current_ctx().namespace {
                        Some(ns) => format!("{ns}\\{name}"),
                        None => name,
                    };
                    self.constants.insert(fq, std::mem::take(&mut locals[a]));
                }
                Op::Anonymous(index) => {
                    self.current_line = line;
                    locals[dst] = PhpValue::from_string(
                        self.declare_anonymous(&verified.declarations[index as usize])?,
                    );
                }
                Op::Declaration(index) | Op::DeclareClass(index) => {
                    let ctx = self.current_ctx();
                    let unit = ctx
                        .unit
                        .compiled()
                        .ok_or_else(|| self.fatal("Missing declaration unit"))?;
                    let stmt = if matches!(op, Op::Declaration(_)) {
                        &verified.declarations[index as usize]
                    } else {
                        &unit.program.statements[index as usize]
                    };
                    if matches!(stmt, phc_syntax::Stmt::FunctionDecl { .. }) {
                        self.declare_function(stmt, &ctx);
                    }
                    if let phc_syntax::Stmt::ClassDecl { name, line, .. } = stmt
                        && self
                            .class_def(&crate::exec::qualify(&ctx, name).to_ascii_lowercase())
                            .is_none()
                    {
                        self.current_line = *line;
                        self.declare_class(stmt, &ctx, true)?;
                    }
                }
                Op::ClassConstant(display) => {
                    let class = std::mem::take(&mut locals[a]).to_php_string();
                    let name = std::mem::take(&mut locals[b]).to_php_string();
                    locals[dst] = if display && name.eq_ignore_ascii_case("class") {
                        PhpValue::from_string(self.class_display_name(&class))
                    } else {
                        self.class_constant(&class, &name)?
                    };
                }
                Op::Eval | Op::Include(_) => {
                    let path = self.to_str(&std::mem::take(&mut locals[a]))?;
                    self.current_line = line;
                    self.flush_bindings(chunk, locals, bindings);
                    let result = self.with_rooted_frame(locals, |iso| match op {
                        Op::Include(kind) => iso.include_file(&path, kind),
                        _ => iso.eval_code(&path),
                    });
                    self.current_line = line;
                    self.reload_bindings(chunk, locals, bindings);
                    locals[dst] = result?;
                }
                Op::ResolveClass(dynamic) => {
                    let value = std::mem::take(&mut locals[a]);
                    let lower = self.with_rooted_frame(locals, |iso| match value {
                        PhpValue::String(name) if dynamic => iso.resolve_class_name_to_lower(
                            &format!("\\{}", name.to_utf8_lossy().trim_start_matches('\\')),
                        ),
                        PhpValue::String(name) => {
                            iso.resolve_class_name_to_lower(name.as_str().unwrap_or_default())
                        }
                        PhpValue::Object(id) => Ok(iso.object_class_lower(id)),
                        PhpValue::Closure(_) => Ok("closure".into()),
                        _ => Err(iso.throw_error("Error", "Cannot use value as class name")),
                    })?;
                    locals[dst] = PhpValue::from_string(lower);
                }
                Op::Allocate => {
                    let class = locals[a].to_php_string();
                    let (id, _) =
                        self.with_rooted_frame(locals, |iso| iso.allocate_instance(&class))?;
                    locals[dst] = PhpValue::Object(id);
                }
                Op::QuietDim | Op::QuietProperty => {
                    let target = std::mem::take(&mut locals[a]);
                    let index = std::mem::take(&mut locals[b]);
                    locals[dst] = self
                        .with_rooted_frame(locals, |iso| {
                            if op == Op::QuietDim {
                                iso.quiet_dimension(target, index)
                            } else {
                                let name = iso.to_str(&index)?;
                                iso.quiet_property(target, name)
                            }
                        })?
                        .unwrap_or_default();
                }
                Op::DynamicProperty => {
                    let target = std::mem::take(&mut locals[a]);
                    let name = self.to_str(&std::mem::take(&mut locals[b]))?;
                    locals[dst] =
                        self.with_rooted_frame(locals, |iso| iso.read_property(&target, &name))?;
                }
                Op::Invoke { kind, argc, labels } => {
                    use crate::bytecode::InvokeKind;
                    self.current_line = line;
                    self.check_control_budget()?;
                    self.register_tick(locals)?;
                    let target = std::mem::take(&mut locals[a]);
                    let name = self.to_str(&std::mem::take(&mut locals[b]))?;
                    self.flush_bindings(chunk, locals, bindings);
                    let (args, named, paths) =
                        self.register_args(chunk, locals, b + 1, labels, argc, state)?;
                    let site = Site::new(unit_id, verified, ins_pc);
                    if name.eq_ignore_ascii_case("suspend")
                        && (matches!(kind, InvokeKind::Static(_))
                            && target.to_php_string().eq_ignore_ascii_case("fiber")
                            || matches!(target, PhpValue::Object(id) if self.object_class_lower(id) == "fiber"))
                    {
                        return Ok(Step::Suspend(
                            args.into_iter()
                                .next()
                                .or_else(|| named.get("value").cloned())
                                .unwrap_or_default(),
                            pc,
                            dst,
                        ));
                    }
                    let inv = if let InvokeKind::Static(forward) = kind {
                        self.static_target(&target.to_php_string(), &name, forward)
                    } else {
                        self.register_target(site, Some(&target), &name)
                    };
                    if let Some(inv) = inv {
                        if !paths.is_empty() {
                            self.argument_paths = Some(paths);
                        }
                        return Ok(Step::Call(Box::new(inv), args, named, pc, dst));
                    }
                    let magic = match kind {
                        InvokeKind::Method if matches!(target,PhpValue::Object(id) if self.find_method(&self.object_class_lower(id),&name.to_ascii_lowercase()).is_none()) => {
                            self.register_target(site, Some(&target), "__call")
                        }
                        InvokeKind::Static(forward)
                            if self
                                .find_method(&target.to_php_string(), &name.to_ascii_lowercase())
                                .is_none() =>
                        {
                            self.static_target(&target.to_php_string(), "__callstatic", forward)
                        }
                        _ => None,
                    };
                    if let Some(inv) = magic {
                        return Ok(Step::Call(
                            Box::new(inv),
                            Self::magic_arguments(&name, args, named),
                            IndexMap::new(),
                            pc,
                            dst,
                        ));
                    }
                    if let PhpValue::Closure(id) = &target
                        && name.eq_ignore_ascii_case("call")
                    {
                        let mut ctx =
                            Box::new(crate::CallContext::new(vec![], false, self.current_line));
                        let result = self.with_rooted_frame(locals, |iso| {
                            iso.invoke_bound_closure(&mut ctx, *id, args, named)
                        });
                        return Ok(Step::Native(ctx, result, pc, dst));
                    }
                    let mut args = args;
                    // Re-entrant PHP (e.g. __get) has its own dispatch loop.
                    // Only the fiber owner can yield to the iterative scheduler.
                    // Other loops run the child via the rooted native method.
                    if fiber_dispatch
                        && let Some(command) =
                            crate::fiber::nested_action(self, &target, &name, &mut args)?
                    {
                        return Ok(Step::Switch(command, pc, dst));
                    }
                    let (value,writebacks)=self.with_rooted_frame(locals,|iso|iso.with_argument_paths(paths.clone(),|iso| match kind {
                        InvokeKind::Static(forward)=>iso.call_static_method(&target.to_php_string(),&name,args,named,forward),
                        InvokeKind::Constructor if matches!(target,PhpValue::Object(id) if iso.find_method(&iso.object_class_lower(id),"__construct").is_none())=>Ok((PhpValue::Null,IndexMap::new())),
                        _=>iso.call_method_on_value(&target,&name,args,named),
                    }))?;
                    self.apply_evaluated_writebacks(&paths, writebacks)?;
                    self.reload_bindings(chunk, locals, bindings);
                    locals[dst] = value;
                }
                Op::Closure(idx) => {
                    let site = &verified.closures[idx as usize];
                    locals[dst] = self.create_closure(
                        site.returns_reference,
                        site.is_static,
                        &site.params,
                        &site.uses,
                        site.return_type.as_deref(),
                        &site.body,
                        site.is_arrow,
                    )?;
                }
                Op::Access(path, action) => {
                    let mut argument = None;
                    let value = self.access_registers(
                        chunk,
                        path,
                        action,
                        &mut locals[dst..],
                        &mut argument,
                    )?;
                    if let Some(path) = argument {
                        state.arguments.push((dst, path));
                    }
                    self.reload_bindings(chunk, locals, bindings);
                    locals[dst] = value;
                }
                Op::ReferenceBindings => {}
                Op::ReturnRef(slot) => {
                    let id = self.make_var_ref(&chunk.local_names[slot as usize]);
                    self.frame_mut().returned_reference = Some(id);
                    locals[dst] = self.refs.get(id).cloned().unwrap_or_default();
                }
                Op::Global(slot)
                | Op::Unset(slot)
                | Op::Alias(slot, _)
                | Op::StaticLookup(slot)
                | Op::StaticInit(slot)
                | Op::UnsetDim(slot)
                | Op::StoreDim(slot, _) => {
                    let i = usize::from(slot);
                    let name = &chunk.local_names[i];
                    match op {
                        Op::Global(_) => {
                            let id = self.make_var_ref_in(0, name);
                            self.bind_ref(name, id);
                        }
                        Op::Unset(_) => {
                            locals[i] = PhpValue::Null;
                            let previous = self.read_var(name);
                            self.unset_var(name);
                            if let Some(PhpValue::Object(id)) = previous {
                                let mut ctx =
                                    Box::new(crate::CallContext::new(vec![], false, line));
                                let result = self.with_rooted_frame(locals, |iso| {
                                    iso.finalize_unset_object(id, &mut ctx)
                                });
                                if ctx.pending.is_some() {
                                    if !bindings.is_empty() {
                                        bindings[i] = Binding::Absent;
                                    }
                                    return Ok(Step::Native(ctx, result, pc, i));
                                }
                                result?;
                            }
                        }
                        Op::Alias(_, other) => {
                            let id = self.make_var_ref(&chunk.local_names[usize::from(other)]);
                            self.bind_ref(name, id);
                            locals[dst] = self.refs.get(id).cloned().unwrap_or_default();
                        }
                        Op::StaticLookup(_) | Op::StaticInit(_) => {
                            let frame = self.frame();
                            let key = format!(
                                "{}::{}::{name}",
                                frame.class.as_deref().unwrap_or_default(),
                                frame.function_name.as_deref().unwrap_or_default()
                            );
                            if let Op::StaticInit(_) = op {
                                let id = self.refs.insert(std::mem::take(&mut locals[a]));
                                self.static_vars.insert(key, id);
                                self.bind_ref(name, id);
                            } else if let Some(id) = self.static_vars.get(&key).copied() {
                                self.bind_ref(name, id);
                                locals[dst] = PhpValue::Bool(true);
                            } else {
                                locals[dst] = PhpValue::Bool(false);
                            }
                        }
                        _ if matches!(locals[i], PhpValue::Object(_)) => {
                            let PhpValue::Object(id) = locals[i] else {
                                unreachable!()
                            };
                            let class = self.object_class_lower(id);
                            if !self.instance_of(&class, "arrayaccess") {
                                let name = self.class_display_name(&class);
                                return Err(self.throw_error(
                                    "Error",
                                    &format!("Cannot use object of type {name} as array"),
                                ));
                            }
                            if let Op::StoreDim(_, keyed) = op {
                                let key = if keyed {
                                    std::mem::take(&mut locals[a])
                                } else {
                                    PhpValue::Null
                                };
                                let value = std::mem::take(&mut locals[if keyed { b } else { a }]);
                                self.with_rooted_frame(locals, |iso| {
                                    iso.call_method(id, "offsetSet", vec![key, value.clone()])
                                })?;
                                locals[dst] = value;
                            } else {
                                let key = std::mem::take(&mut locals[a]);
                                self.with_rooted_frame(locals, |iso| {
                                    iso.call_method(id, "offsetUnset", vec![key])
                                })?;
                            }
                        }
                        _ => {
                            locals[i] = PhpValue::Null;
                            let key = if matches!(op, Op::StoreDim(_, false)) {
                                None
                            } else {
                                Some(self.array_key(&locals[a])?)
                            };
                            let path = crate::eval::LPath {
                                base: crate::eval::LBase::Var(name.clone()),
                                dims: vec![key],
                            };
                            if let Op::StoreDim(_, has_key) = op {
                                let value =
                                    std::mem::take(&mut locals[if has_key { b } else { a }]);
                                self.write_path(&path, value.clone())?;
                                locals[dst] = value;
                            } else {
                                self.unset_path(&path)?;
                            }
                        }
                    }
                    locals[i] = self.read_var(name).unwrap_or_default();
                    if !bindings.is_empty() {
                        bindings[i] = if op == Op::Unset(slot) {
                            Binding::Absent
                        } else {
                            Binding::Clean
                        };
                    }
                }
                Op::Quiet(slot) => {
                    locals[dst] = self
                        .read_var(&chunk.local_names[usize::from(slot)])
                        .unwrap_or_default()
                }
                Op::IterNext {
                    source,
                    cursor,
                    key,
                    value,
                    by_ref,
                } => {
                    let index = match &locals[usize::from(cursor)] {
                        PhpValue::Array(visited) => visited.len(),
                        value => value.to_int() as usize,
                    };
                    let src = &chunk.local_names[usize::from(source)];
                    if by_ref && index == 0 && src.starts_with('\0') {
                        if let Some(reference) = self.returned_reference.take() {
                            self.bind_ref(src, reference);
                        } else {
                            self.set_var(src, locals[usize::from(source)].clone());
                        }
                    }
                    let mut subject = if by_ref {
                        self.read_var(src).unwrap_or_default()
                    } else {
                        locals[usize::from(source)].clone()
                    };
                    if let PhpValue::Object(id) = subject {
                        let class = self.object_class_lower(id);
                        if by_ref
                            && (self.instance_of(&class, "iteratoraggregate")
                                || self.instance_of(&class, "iterator"))
                        {
                            return Err(self.throw_error(
                                "Error",
                                "An iterator cannot be used with foreach by reference",
                            ));
                        }
                        if self.instance_of(&class, "iteratoraggregate") {
                            subject = self.with_rooted_frame(locals, |iso| {
                                iso.call_method(id, "getIterator", vec![])
                            })?;
                            locals[usize::from(source)] = subject.clone();
                        }
                    }
                    let object = if let PhpValue::Object(id) = subject {
                        Some(id)
                    } else {
                        None
                    };
                    let mut array_cursor = false;
                    let pair = match subject {
                        PhpValue::Array(arr) if by_ref => {
                            // Removing the current element shifts the next element
                            // into its index. Track keys separately from the array's
                            // public cursor, including entries appended by the body.
                            array_cursor = true;
                            let storage = &mut locals[usize::from(cursor)];
                            if !matches!(storage, PhpValue::Array(_)) {
                                *storage = PhpValue::empty_array();
                            }
                            let visited = storage
                                .as_array_mut()
                                .ok_or_else(|| self.fatal("Invalid iteration cursor"))?;
                            let next = if index == 0
                                || arr
                                    .get_index(index - 1)
                                    .is_some_and(|(key, _)| visited.contains_key(&key))
                            {
                                arr.get_index(index)
                            } else {
                                arr.iter().find(|(key, _)| !visited.contains_key(key))
                            };
                            next.map(|(key, value)| {
                                let k = key.to_php_value();
                                visited.insert(key, PhpValue::Bool(true));
                                (k, value.clone())
                            })
                        }
                        PhpValue::Array(arr) => arr
                            .get_index(index)
                            .map(|(k, v)| (k.to_php_value(), v.clone())),
                        PhpValue::Object(id)
                            if self.instance_of(&self.object_class_lower(id), "iterator") =>
                        {
                            let resumable =
                                fiber_dispatch && self.object_class_lower(id) == "generator";
                            if resumable && !std::mem::take(&mut state.item_ready) {
                                return Ok(Step::Advance(FiberIteration::new(id, index == 0)));
                            }
                            self.with_rooted_frame(locals, |iso| -> Result<_, VmSignal> {
                                if !resumable {
                                    iso.call_method(
                                        id,
                                        if index == 0 { "rewind" } else { "next" },
                                        vec![],
                                    )?;
                                }
                                if iso.call_method(id, "valid", vec![])?.is_truthy() {
                                    let v = iso.call_method(id, "current", vec![])?;
                                    Ok(Some((iso.call_method(id, "key", vec![])?, v)))
                                } else {
                                    Ok(None)
                                }
                            })?
                        }
                        PhpValue::Object(id) => {
                            self.visible_property_keys(id).get(index).map(|k| {
                                (
                                    PhpValue::from_string(Self::property_display_name(k)),
                                    self.stored_property_value(id, k),
                                )
                            })
                        }
                        other => {
                            self.warn(&format!(
                                "foreach() argument must be of type array|object, {} given",
                                other.type_name()
                            ))?;
                            None
                        }
                    };
                    locals[dst] = PhpValue::Bool(pair.is_some());
                    if let Some((k, v)) = pair {
                        if !array_cursor {
                            locals[usize::from(cursor)] =
                                PhpValue::Int(index.saturating_add(1) as i64);
                        }
                        if let Some(slot) = key {
                            self.set_var(&chunk.local_names[usize::from(slot)], k.clone());
                            locals[usize::from(slot)] = k.clone();
                            if !bindings.is_empty() {
                                bindings[usize::from(slot)] = Binding::Clean;
                            }
                        }
                        let name = &chunk.local_names[usize::from(value)];
                        if by_ref {
                            let path = crate::eval::LPath {
                                base: crate::eval::LBase::Var(
                                    chunk.local_names[usize::from(source)].clone(),
                                ),
                                dims: vec![Some(phc_value::ArrayKey::from_value(&k))],
                            };
                            let path = if let Some(id) = object {
                                crate::eval::LPath {
                                    base: crate::eval::LBase::Prop(
                                        id,
                                        self.property_storage_key(id, &k.to_php_string()),
                                    ),
                                    dims: vec![],
                                }
                            } else {
                                path
                            };
                            let id = self.make_path_ref(&path)?;
                            self.bind_ref(name, id);
                        } else {
                            self.set_var(name, v.clone());
                        }
                        locals[usize::from(value)] = v;
                        if !bindings.is_empty() {
                            bindings[usize::from(value)] = Binding::Clean;
                        }
                    }
                }
                Op::Yield { keyed, from } => {
                    let key = keyed.then(|| std::mem::take(&mut locals[a]));
                    let value = std::mem::take(&mut locals[if keyed { b } else { a }]);
                    return Ok(Step::Yield(key, value, from, pc, dst));
                }
                Op::ArrayNew => locals[dst] = PhpValue::empty_array(),
                Op::ArrayAppend | Op::ArraySpread | Op::ArrayInsert => {
                    let mut value = std::mem::take(&mut locals[a]);
                    let arr = value
                        .as_array_mut()
                        .ok_or_else(|| self.fatal("Invalid array register"))?;
                    if op == Op::ArraySpread {
                        let source = std::mem::take(&mut locals[b]);
                        self.spread_array(arr, source)?;
                    } else {
                        let (key, source) = if op == Op::ArrayInsert {
                            (self.array_key(&std::mem::take(&mut locals[b]))?, b + 1)
                        } else {
                            (
                                arr.append_key()
                                    .map_err(|msg| self.throw_error("Error", msg))?,
                                b,
                            )
                        };
                        arr.unbind_reference(&key);
                        arr.insert(key, std::mem::take(&mut locals[source]));
                    }
                    locals[dst] = value;
                }
                Op::Cast(kind) => locals[dst] = self.cast(kind, std::mem::take(&mut locals[a]))?,
                Op::Magic(kind) => locals[dst] = self.magic_const(kind),
                Op::Clone => {
                    let v = std::mem::take(&mut locals[a]);
                    locals[dst] = self.with_rooted_frame(locals, |iso| iso.clone_value(v))?;
                }
                Op::Constant(idx) => {
                    locals[dst] =
                        self.lookup_constant(&chunk.constants[idx as usize].to_php_string())?
                }
                Op::Xor => {
                    locals[dst] = PhpValue::Bool(locals[a].is_truthy() ^ locals[b].is_truthy())
                }
                Op::IsNull => locals[dst] = PhpValue::Bool(locals[a].is_null()),
                Op::UnhandledMatch => return Err(self.unhandled_match(&locals[a])),
                Op::Throw => return Err(self.throw_value(std::mem::take(&mut locals[a]))),
                Op::CatchType(idx) => {
                    let Some(Transfer::Throw(id)) = self.unwinds.last() else {
                        return Err(self.fatal("Missing exception"));
                    };
                    let ty =
                        self.resolve_catch_type(&chunk.constants[idx as usize].to_php_string());
                    locals[dst] =
                        PhpValue::Bool(self.instance_of(&self.object_class_lower(*id), &ty));
                }
                Op::Caught | Op::Rethrow | Op::EndFinally => {
                    if self.unwinds.len() <= state.boundary {
                        return Err(self.fatal("Missing pending control flow"));
                    }
                    match self.unwinds.pop() {
                        Some(Transfer::Throw(id)) if op == Op::Caught => {
                            locals[dst] = PhpValue::Object(id)
                        }
                        Some(Transfer::Throw(id)) => return Err(VmSignal::Throw(id)),
                        Some(Transfer::Return(v)) => return Ok(Step::Return(v)),
                        Some(Transfer::Jump(target)) => return Ok(Step::Jump(target)),
                        None => return Err(self.fatal("Missing pending control flow")),
                    }
                }
                Op::PushNull => locals[dst] = PhpValue::Null,
                Op::PushBool(b) => locals[dst] = PhpValue::Bool(b),
                Op::PushInt(i) => locals[dst] = PhpValue::Int(i),
                Op::PushConst(idx) => {
                    locals[dst] = match pool {
                        Some(pool) => pool[idx as usize].to_php_value(),
                        None => chunk.constants[idx as usize].clone(),
                    };
                }
                Op::Pop => locals[a] = PhpValue::Null,
                Op::Dup => locals[dst] = locals[a].clone(),
                Op::LoadArgument {
                    slot,
                    callee,
                    position,
                } => {
                    let i = usize::from(slot);
                    if bindings.get(i) == Some(&Binding::Absent)
                        && !self
                            .callable_parameters(&chunk.constants[callee as usize])
                            .is_some_and(|params| {
                                params
                                    .get(position as usize)
                                    .or_else(|| params.last().filter(|p| p.variadic))
                                    .is_some_and(|p| p.by_ref)
                            })
                    {
                        self.current_line = line;
                        self.warn(&format!("Undefined variable ${}", chunk.local_names[i]))?;
                    }
                    locals[dst] = if live {
                        self.read_var(&chunk.local_names[i]).unwrap_or_default()
                    } else {
                        locals[i].clone()
                    };
                }
                Op::LoadLocal(slot) => {
                    if chunk.local_names[slot as usize] == "this" && self.frame().this_obj.is_none()
                    {
                        return Err(
                            self.throw_error("Error", "Using $this when not in object context")
                        );
                    }
                    locals[dst] = locals[usize::from(slot)].clone();
                }
                Op::StoreLocal(slot) => locals[usize::from(slot)] = locals[a].clone(),
                Op::StoreLocalPop(slot) => {
                    locals[usize::from(slot)] = std::mem::take(&mut locals[a])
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
                    let next = if specialize
                        && let PhpValue::Int(n) = old
                        && let Some(value) = n.checked_add(if inc { 1 } else { -1 })
                    {
                        PhpValue::Int(value)
                    } else if matches!(old, PhpValue::Int(_) | PhpValue::Float(_)) {
                        self.increment_value(old, inc)?
                    } else {
                        self.current_line = line;
                        if self.error_handlers.is_empty() {
                            self.increment_value(old, inc)?
                        } else {
                            let value = old.clone();
                            self.with_rooted_frame(locals, |iso| iso.increment_value(&value, inc))?
                        }
                    };
                    let old = std::mem::replace(&mut locals[index], next);
                    match op {
                        Op::PreIncLocal(_) | Op::PreDecLocal(_) => {
                            locals[dst] = locals[index].clone()
                        }
                        Op::PostIncLocal(_) | Op::PostDecLocal(_) => locals[dst] = old,
                        _ => {}
                    }
                }
                Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::Pow
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor
                | Op::Shl
                | Op::Shr => {
                    let fast = match (&locals[a], &locals[b]) {
                        (PhpValue::Int(x), PhpValue::Int(y)) if specialize => {
                            integer_binary(op, *x, *y)
                        }
                        _ => None,
                    };
                    let result = if let Some(value) = fast {
                        PhpValue::Int(value)
                    } else {
                        let operation = match op {
                            Op::Add => BinaryOp::Add,
                            Op::Sub => BinaryOp::Sub,
                            Op::Mul => BinaryOp::Mul,
                            Op::Div => BinaryOp::Div,
                            Op::Mod => BinaryOp::Mod,
                            Op::Pow => BinaryOp::Pow,
                            Op::BitAnd => BinaryOp::BitwiseAnd,
                            Op::BitOr => BinaryOp::BitwiseOr,
                            Op::BitXor => BinaryOp::BitwiseXor,
                            Op::Shl => BinaryOp::ShiftLeft,
                            Op::Shr => BinaryOp::ShiftRight,
                            _ => unreachable!(),
                        };
                        self.current_line = line;
                        self.arith(operation, &locals[a], &locals[b])?
                    };
                    if dst >= chunk.local_names.len() {
                        locals[b] = PhpValue::Null;
                    }
                    locals[dst] = result;
                }
                Op::Concat | Op::ConcatLocal { .. } => {
                    let rhs = std::mem::take(&mut locals[if op == Op::Concat { b } else { a }]);
                    let lhs = if let Op::ConcatLocal { slot, .. } = op {
                        std::mem::take(&mut locals[usize::from(slot)])
                    } else {
                        std::mem::take(&mut locals[a])
                    };
                    let mut buf = match lhs {
                        PhpValue::String(s) => s,
                        other => {
                            self.with_rooted_frame(locals, |iso| iso.to_bytes_string(&other))?
                        }
                    };
                    let suffix = match rhs {
                        PhpValue::String(s) => s,
                        other => {
                            self.with_rooted_frame(locals, |iso| iso.to_bytes_string(&other))?
                        }
                    };
                    // Release only the slot about to be overwritten. Other
                    // aliases, including the RHS, still protect their copy.
                    if specialize
                        && op == Op::Concat
                        && let Some(Op::StoreLocal(slot) | Op::StoreLocalPop(slot)) =
                            code.get(pc).map(|ins| &ins.op)
                        && let Some(dest) = locals.get_mut(usize::from(*slot))
                        && let PhpValue::String(s) = dest
                        && buf.shares_buffer(s)
                    {
                        *dest = PhpValue::Null;
                    }

                    let limit = self.limits.max_memory_bytes;
                    if limit > 0 && buf.len().saturating_add(suffix.len()) > limit {
                        self.current_line = line;
                        self.with_rooted_frame(locals, |iso| {
                            iso.check_budget(buf.len().saturating_add(suffix.len()))
                        })?;
                    }
                    buf.push_bytes(suffix.as_bytes());
                    self.with_rooted_frame(locals, Self::check_native_budget)?;
                    let result = PhpValue::String(buf);
                    if let Op::ConcatLocal { slot, keep } = op {
                        if keep {
                            locals[dst] = result.clone();
                        }
                        locals[usize::from(slot)] = result;
                    } else {
                        locals[dst] = result;
                    }
                }
                Op::Neg => {
                    let v = std::mem::take(&mut locals[a]);
                    let res = match v {
                        PhpValue::Int(n) => match n.checked_neg() {
                            Some(neg) => PhpValue::Int(neg),
                            None => PhpValue::Float(-(n as f64)),
                        },
                        PhpValue::Float(f) => PhpValue::Float(-f),
                        other => self.arith(BinaryOp::Sub, &PhpValue::Int(0), &other)?,
                    };
                    locals[dst] = res;
                }
                Op::Not => {
                    let v = std::mem::take(&mut locals[a]);
                    locals[dst] = PhpValue::Bool(!v.is_truthy());
                }
                Op::BitNot => {
                    let v = std::mem::take(&mut locals[a]);
                    locals[dst] = PhpValue::Int(!v.to_int());
                }
                Op::UnaryPlus => {
                    let v = std::mem::take(&mut locals[a]);
                    let res = match v {
                        PhpValue::Int(n) => PhpValue::Int(n),
                        PhpValue::Float(f) => PhpValue::Float(f),
                        other => self.arith(BinaryOp::Add, &PhpValue::Int(0), &other)?,
                    };
                    locals[dst] = res;
                }
                Op::Eq => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) if specialize => a == b,
                        _ => self.loose_equals(&lhs, &rhs),
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::Identical => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    locals[dst] = PhpValue::Bool(lhs.strict_eq(&rhs));
                }
                Op::NotEq => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) if specialize => a != b,
                        _ => !self.loose_equals(&lhs, &rhs),
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::NotIdentical => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    locals[dst] = PhpValue::Bool(!lhs.strict_eq(&rhs));
                }
                Op::Lt => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) if specialize => a < b,
                        _ => self.compare_values(&lhs, &rhs) == Ordering::Less,
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::LtEq => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) if specialize => a <= b,
                        _ => self.compare_values(&lhs, &rhs) != Ordering::Greater,
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::Gt => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) if specialize => a > b,
                        _ => self.compare_values(&lhs, &rhs) == Ordering::Greater,
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::GtEq => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) if specialize => a >= b,
                        _ => self.compare_values(&lhs, &rhs) != Ordering::Less,
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::Spaceship => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let ord = match self.compare_values(&lhs, &rhs) {
                        Ordering::Less => -1,
                        Ordering::Equal => 0,
                        Ordering::Greater => 1,
                    };
                    locals[dst] = PhpValue::Int(ord);
                }
                Op::Jump(target) => {
                    if !verified.handlers.is_empty() {
                        if target as usize <= ins_pc {
                            self.check_control_budget()?;
                            self.register_tick(locals)?;
                        }
                        return Ok(Step::Jump(target as usize));
                    }
                    pc = target as usize;
                }
                Op::JumpIfFalse(target) => {
                    let cond = std::mem::take(&mut locals[a]);
                    if !(if specialize && let PhpValue::Bool(flag) = cond {
                        flag
                    } else {
                        cond.is_truthy()
                    }) {
                        pc = target as usize;
                    }
                }
                Op::JumpIfTrue(target) => {
                    let cond = std::mem::take(&mut locals[a]);
                    if if specialize && let PhpValue::Bool(flag) = cond {
                        flag
                    } else {
                        cond.is_truthy()
                    } {
                        pc = target as usize;
                    }
                }
                Op::Statement | Op::CheckLimits => {
                    self.current_line = line;
                    if matches!(op, Op::Statement) {
                        self.register_tick(locals)?;
                    }
                    if self.gc_alloc_count >= 256 {
                        self.with_rooted_frame(locals, Self::maybe_reclaim_plain_objects)?;
                    }
                }
                Op::GetProperty(index) | Op::SetProperty(index) => {
                    let Some(name) = name_at(index as usize) else {
                        return Err(self.fatal("Invalid property name"));
                    };
                    if matches!(op, Op::SetProperty(_)) {
                        let value = std::mem::take(&mut locals[b]);
                        let PhpValue::Object(id) = std::mem::take(&mut locals[a]) else {
                            return Err(
                                self.throw_error("Error", "Using $this when not in object context")
                            );
                        };
                        self.with_rooted_frame(locals, |iso| {
                            iso.write_path(
                                &crate::eval::LPath {
                                    base: crate::eval::LBase::Prop(id, name.to_string()),
                                    dims: vec![],
                                },
                                value.clone(),
                            )
                        })?;
                        locals[dst] = value;
                    } else {
                        let target = std::mem::take(&mut locals[a]);
                        if specialize
                            && let PhpValue::Object(id) = target
                            && let Some(value) = self.cached_property(
                                Site::new(unit_id, verified, ins_pc),
                                id,
                                name.as_str().unwrap_or_default(),
                            )
                        {
                            locals[dst] = value;
                            continue;
                        }
                        let value = self.with_rooted_frame(locals, |iso| {
                            iso.read_property(&target, name.as_str().unwrap_or_default())
                        })?;
                        locals[dst] = value;
                    }
                }
                Op::CallArgs {
                    name_const,
                    labels,
                    argc,
                    line,
                } => {
                    self.current_line = line;
                    self.register_tick(locals)?;
                    self.check_control_budget()?;
                    let dynamic = name_const.is_none();
                    let start = dst + usize::from(dynamic);
                    self.flush_bindings(chunk, locals, bindings);
                    let (args, named, paths) =
                        self.register_args(chunk, locals, start, labels, argc, state)?;
                    let target = if let Some(index) = name_const {
                        chunk.constants[index as usize].clone()
                    } else {
                        std::mem::take(&mut locals[dst])
                    };
                    let inv = match &target {
                        PhpValue::Closure(id) => self
                            .closures
                            .get(*id)
                            .filter(|c| c.target.is_none())
                            .cloned()
                            .map(Invocation::closure),
                        // Static callables need the same argument paths as a
                        // direct method call, including references that escape.
                        PhpValue::String(name)
                            if dynamic && name.as_str().is_some_and(|s| s.contains("::")) =>
                        {
                            self.callback_target(&target)
                        }
                        PhpValue::Array(pair)
                            if matches!(pair.get_int(0), Some(PhpValue::String(_))) =>
                        {
                            self.callback_target(&target)
                        }
                        PhpValue::String(name) if dynamic => {
                            let raw = name.as_str().unwrap_or_default();
                            self.register_target(
                                Site::new(unit_id, verified, ins_pc),
                                None,
                                &format!("\\{}", raw.trim_start_matches('\\')),
                            )
                        }
                        PhpValue::String(name) => self.register_target(
                            Site::new(unit_id, verified, ins_pc),
                            None,
                            name.as_str().unwrap_or_default(),
                        ),
                        PhpValue::Object(_) => self.register_target(
                            Site::new(unit_id, verified, ins_pc),
                            Some(&target),
                            "__invoke",
                        ),
                        PhpValue::Array(pair) if pair.len() == 2 => pair
                            .get_int(0)
                            .zip(pair.get_int(1))
                            .and_then(|(receiver, name)| {
                                self.register_target(
                                    Site::new(unit_id, verified, ins_pc),
                                    Some(receiver),
                                    &name.to_php_string(),
                                )
                            }),
                        _ => None,
                    };

                    if let Some(inv) = inv.filter(|inv| inv.bytecode.is_some() && !inv.yields) {
                        if !paths.is_empty() {
                            self.argument_paths = Some(paths);
                        }
                        return Ok(Step::Call(Box::new(inv), args, named, pc, dst));
                    }
                    if let PhpValue::String(name) = &target {
                        let name = name.to_string();
                        let raw = if dynamic {
                            format!("\\{}", name.trim_start_matches('\\'))
                        } else {
                            name
                        };
                        if let Some(FunctionTarget::Native(handler)) =
                            self.function_target(Site::new(unit_id, verified, ins_pc), &raw)
                        {
                            let mut ctx = Box::new(crate::CallContext::new(
                                args,
                                self.current_ctx().strict_types,
                                line,
                            ));
                            ctx.named_args = named;
                            ctx.argument_paths = paths;
                            return Ok(self.with_rooted_frame(locals, |iso| {
                                iso.start_native(handler, ctx, pc, dst)
                            }));
                        }
                    }
                    let (value, _) = self.with_rooted_frame(locals, |iso| {
                        if dynamic {
                            iso.call_value(&target, args, named)
                        } else {
                            iso.call_function_named(&target.to_php_string(), args, named)
                        }
                    })?;
                    self.reload_bindings(chunk, locals, bindings);
                    locals[dst] = value;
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
                    ..
                } => {
                    let fn_name = match name_at(name_const as usize) {
                        Some(s) => s.to_utf8_lossy(),
                        _ => {
                            return Err(VmSignal::Error(VmError::RuntimeError {
                                message: "Invalid bytecode function name constant".to_string(),
                                line: call_line,
                            }));
                        }
                    };
                    self.current_line = call_line;
                    self.register_tick(locals)?;
                    self.check_control_budget()?;
                    let argc_usize = usize::from(argc);
                    let start = dst + usize::from(matches!(op, Op::CallMethod { .. }));
                    let end = start + argc_usize;
                    if specialize
                        && matches!(op, Op::CallMethod { .. })
                        && start > 0
                        && let PhpValue::Object(id) = locals[start - 1]
                        && let Some(value) = self.guarded_method(
                            Site::new(unit_id, verified, ins_pc),
                            id,
                            &fn_name,
                            &locals[start..end],
                        )
                    {
                        state.local_args.retain(|(slot, _)| *slot < start);
                        state.arguments.retain(|(slot, _)| *slot < start);
                        locals[dst..end].fill(PhpValue::Null);
                        locals[dst] = PhpValue::Int(value);
                        self.current_line = call_line;
                        self.returned_reference = None;
                        continue;
                    }
                    let mut paths = state.paths(chunk, start, argc, None);
                    // Live frames already hold current parameters. Publishing stale
                    // registers here would undo path writes and native out arguments.
                    if !live {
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
                    }
                    let call_args: Vec<PhpValue> =
                        locals[start..end].iter_mut().map(std::mem::take).collect();

                    let receiver = if matches!(op, Op::CallMethod { .. }) {
                        Some(std::mem::take(&mut locals[dst]))
                    } else {
                        None
                    };
                    self.current_line = call_line;
                    self.flush_bindings(chunk, locals, bindings);
                    let site = Site::new(unit_id, verified, ins_pc);
                    let function = if receiver.is_none() {
                        self.function_target(site, &fn_name)
                    } else {
                        None
                    };
                    if let Op::CallNamed {
                        slots: Some(first), ..
                    } = op
                        && match &function {
                            Some(FunctionTarget::Native(_)) => true,
                            Some(FunctionTarget::User(def)) => def.params.iter().any(|p| p.by_ref),
                            None => false,
                        }
                    {
                        for (position, arg) in call_args.iter().enumerate() {
                            let path = if let PhpValue::Int(slot) =
                                chunk.constants[first as usize + position]
                            {
                                let name = &chunk.local_names[slot as usize];
                                if bindings.is_empty() && !live {
                                    self.set_var(name, arg.clone());
                                }
                                Some(crate::eval::LPath {
                                    base: crate::eval::LBase::Var(name.clone()),
                                    dims: vec![],
                                })
                            } else {
                                None
                            };
                            if paths.iter().any(|p| p.position == Some(position)) {
                                continue;
                            }
                            paths.push(crate::references::ArgumentPath {
                                position: Some(position),
                                name: None,
                                path,
                            });
                        }
                    }
                    if let Some(FunctionTarget::Native(handler)) = function {
                        let strict = self.ctx_stack.last().is_some_and(|ctx| ctx.strict_types);
                        let mut ctx =
                            Box::new(crate::CallContext::new(call_args, strict, call_line));
                        ctx.argument_paths = paths;
                        return Ok(self.with_rooted_frame(locals, |iso| {
                            iso.start_native(handler, ctx, pc, dst)
                        }));
                    }
                    if let Some(inv) = self.register_target(
                        Site::new(unit_id, verified, ins_pc),
                        receiver.as_ref(),
                        &fn_name,
                    ) {
                        if !paths.is_empty() {
                            self.argument_paths = Some(paths);
                        }
                        return Ok(Step::Call(
                            Box::new(inv),
                            call_args,
                            IndexMap::new(),
                            pc,
                            dst,
                        ));
                    }
                    if let Some(PhpValue::Object(id)) = receiver.as_ref()
                        && self
                            .find_method(
                                &self.object_class_lower(*id),
                                &fn_name.to_ascii_lowercase(),
                            )
                            .is_none()
                        && let Some(inv) = self.register_target(site, receiver.as_ref(), "__call")
                    {
                        return Ok(Step::Call(
                            Box::new(inv),
                            Self::magic_arguments(&fn_name, call_args, IndexMap::new()),
                            IndexMap::new(),
                            pc,
                            dst,
                        ));
                    }
                    if let PhpValue::Closure(id) = receiver.as_ref().unwrap_or(&PhpValue::Null)
                        && fn_name.eq_ignore_ascii_case("call")
                    {
                        let mut ctx =
                            Box::new(crate::CallContext::new(vec![], false, self.current_line));
                        let result = self.with_rooted_frame(locals, |iso| {
                            iso.invoke_bound_closure(&mut ctx, *id, call_args, IndexMap::new())
                        });
                        return Ok(Step::Native(ctx, result, pc, dst));
                    }
                    // PHP also permits static Fiber::suspend through an instance.
                    // Suspend the current continuation, regardless of the receiver.
                    if fn_name.eq_ignore_ascii_case("suspend")
                        && matches!(receiver, Some(PhpValue::Object(id)) if self.object_class_lower(id) == "fiber")
                    {
                        return Ok(Step::Suspend(
                            call_args.into_iter().next().unwrap_or_default(),
                            pc,
                            dst,
                        ));
                    }
                    let mut call_args = call_args;
                    if fiber_dispatch
                        && let Some(target) = &receiver
                        && let Some(command) =
                            crate::fiber::nested_action(self, target, &fn_name, &mut call_args)?
                    {
                        return Ok(Step::Switch(command, pc, dst));
                    }
                    let (value, _) = self.with_rooted_frame(locals, |iso| match receiver {
                        Some(target) => iso.call_method_on_value(
                            &target,
                            &fn_name,
                            call_args,
                            indexmap::IndexMap::new(),
                        ),
                        None => {
                            iso.call_function_named(&fn_name, call_args, indexmap::IndexMap::new())
                        }
                    })?;
                    self.reload_bindings(chunk, locals, bindings);
                    locals[dst] = value;
                }
                Op::ArrayDimFetch => {
                    let idx = std::mem::take(&mut locals[b]);
                    let target = std::mem::take(&mut locals[a]);
                    let val = if specialize
                        && let Some(v) = crate::specialization::offset(&target, &idx)
                    {
                        v
                    } else {
                        self.read_dim(&target, &idx)?
                    };
                    locals[dst] = val;
                }
                Op::Echo => {
                    let v = std::mem::take(&mut locals[a]);
                    let s = self.to_bytes_string(&v)?;
                    self.output.write_bytes(s.as_bytes());
                }
                Op::Return => {
                    return Ok(Step::Return(Some(std::mem::take(&mut locals[a]))));
                }
                Op::Halt => {
                    return Ok(Step::Return(None));
                }
                Op::InvalidOpcode(raw) => {
                    return Err(VmSignal::Error(VmError::RuntimeError {
                        message: format!("Invalid bytecode opcode {raw}"),
                        line,
                    }));
                }
            }
            if matches!(op, Op::Jump(_) | Op::JumpIfTrue(_) | Op::JumpIfFalse(_)) && pc <= ins_pc {
                self.check_control_budget()?;
                self.register_tick(locals)?;
            }
            let written = match op {
                Op::StoreLocal(slot)
                | Op::StoreLocalPop(slot)
                | Op::IncLocal(slot)
                | Op::DecLocal(slot)
                | Op::PreIncLocal(slot)
                | Op::PostIncLocal(slot)
                | Op::PreDecLocal(slot)
                | Op::PostDecLocal(slot)
                | Op::ConcatLocal { slot, .. } => Some(usize::from(slot)),
                Op::Add | Op::Sub | Op::Mul if dst < chunk.local_names.len() => Some(dst),
                _ => None,
            };
            if let Some(i) = written
                && !chunk.local_names[i].starts_with('\0')
            {
                if live {
                    self.write_path(
                        &crate::eval::LPath {
                            base: crate::eval::LBase::Var(chunk.local_names[i].clone()),
                            dims: vec![],
                        },
                        locals[i].clone(),
                    )?;
                }
                if !bindings.is_empty() {
                    bindings[i] = if live {
                        Binding::Clean
                    } else {
                        Binding::Written
                    };
                }
            }
        }

        Ok(Step::Return(None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScriptCache, core_registry, run_source_for_test};

    #[test]
    fn iterative_calls_fit_small_host_stack() {
        std::thread::Builder::new()
            .stack_size(4 * 1024 * 1024)
            .spawn(|| {
                for depth in [2600, 128] {
                    let mut iso =
                        RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
                    iso.limits.max_call_depth = depth;
                    let outcome = iso.execute_source(
                        r#"<?php
                    function down(int $n, int $step = 1): int {
                        if ($n <= 0) return 0;
                        return $step + down(n: $n - 1);
                    }
                    echo down(2500);
                    class RecursiveReceiver {
                        public function __construct(int $n) {
                            if ($n>0) new self($n-1);
                        }
                        public function step(int $n):int {
                            return $n===0 ? 0 : 1+$this->step($n-1);
                        }
                    }
                    $receiver=new RecursiveReceiver(2500);
                    echo ":",$receiver->step(2500);
                    $f=function(int $n)use(&$f):int{return $n===0 ? 0 : 1+$f($n-1);};
                    echo ":",$f(2500);
                "#,
                        None,
                    );
                    if depth == 2600 {
                        assert!(
                            outcome.fatal.is_none() && outcome.uncaught.is_none(),
                            "{outcome:?}"
                        );
                        assert_eq!(iso.take_output(), b"2500:2500:2500");
                    } else {
                        assert!(format!("{outcome:?}").contains("Maximum function nesting"));
                    }
                    assert!(iso.parked_registers.is_empty());
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn failed_shift_preserves_the_previous_write() {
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
        assert_eq!(iso.take_output(), b"45");
    }

    #[test]
    fn property_dimensions_keep_argument_identity_and_evaluate_keys_once() {
        let (output, outcome) = run_source_for_test(
            r#"<?php
            class Bag {
                function init(&$slot) { $slot[] = 42; }
            }
            class Store {
                private array $data = [];
                function load($bag) {
                    $i = 0;
                    $this->data[$i] ??= [];
                    $copy = $this->data;
                    $bag->init($this->data[$i++]);
                    $bag->init(slot: $this->data[0]);
                    echo $i, ':', $this->data[0][0], ',', $this->data[0][1], ':', (int)empty($copy[0]);
                }
            }
            (new Store)->load(new Bag);
        "#,
        );
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
        assert_eq!(output, "1:42,42:1");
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
    fn typed_method_dispatch_matches_generic_registers() {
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
            iso.disable_specialization = fallback;
            let outcome = iso.execute_source(source, None);
            assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
            for name in ["step", "run"] {
                assert!(iso.classes["counter"].methods[name].bytecode.is_some());
            }
            for name in ["pass", "show"] {
                assert!(iso.functions[name].bytecode.is_some());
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
