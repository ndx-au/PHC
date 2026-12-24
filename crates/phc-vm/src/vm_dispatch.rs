#![forbid(unsafe_code)]

//! Safe-Rust bytecode VM dispatch loop for [`VerifiedChunk`]s.
//!
//! Executes verified bytecode chunks with a flat register window, falling back seamlessly to `phc-vm`'s AST/runtime helpers for non-fast-path
//! operations and calls. Active bytecode frames are pushed onto `RequestIsolate::bytecode_frames`
//! across any call boundary so the `P05` cycle-collecting GC traces all live roots.

use crate::bytecode::{Chunk, Op, VerifiedChunk, verify_chunk};
use crate::eval::{RequestIsolate, VmError, VmSignal};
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
    boundary: usize,
    fault_pc: usize,
}

enum Step {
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

    // Reference arguments require lvalues and writeback. Decide before running
    // any instructions so falling back never replays side effects.
    pub(crate) fn can_bind_chunk(&self, verified: &VerifiedChunk) -> bool {
        let chunk = verified.chunk();
        if self.frame().this_obj.is_none() && chunk.local_names.iter().any(|n| n == "this") {
            return false;
        }
        for op in &chunk.code {
            let params = match *op {
                Op::CallNamed { name_const, .. }
                | Op::CallArgs {
                    name_const: Some(name_const),
                    ..
                } => chunk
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
                        matches!(op, Op::StoreLocal(i) | Op::StoreLocalPop(i) | Op::ConcatLocal{slot:i,..} if *i == receiver)
                    });
                    if reassigned {
                        return false;
                    }
                    self.method_parameters(
                        &self.object_class_lower(id),
                        name.as_str().unwrap_or_default(),
                    )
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
        self.dispatch_chunk(verified, &mut locals, &mut [])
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
                self.set_var(&chunk.local_names[i], std::mem::take(&mut locals[i]));
                *binding = Binding::Clean;
            }
        }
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

    fn dispatch_chunk(
        &mut self,
        verified: &VerifiedChunk,
        locals: &mut Vec<PhpValue>,
        bindings: &mut [Binding],
    ) -> Result<Option<PhpValue>, VmSignal> {
        self.dispatch_resumable(verified, locals, bindings, None, None)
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
        let result = self.dispatch_resumable(&code, &mut locals, &mut [], Some(saved), input);
        saved.registers = locals;
        saved.result = result?.unwrap_or_default();
        Ok(None)
    }

    fn dispatch_resumable(
        &mut self,
        verified: &VerifiedChunk,
        locals: &mut Vec<PhpValue>,
        bindings: &mut [Binding],
        mut generator: Option<&mut crate::language::Suspended>,
        input: Option<Result<PhpValue, VmSignal>>,
    ) -> Result<Option<PhpValue>, VmSignal> {
        locals.resize(verified.frame_slots, PhpValue::Null);
        let mut stack = Vec::<VmFrame>::new();
        let mut pc = 0;
        let mut state = Control {
            boundary: self.unwinds.len(),
            fault_pc: 0,
        };
        let mut injected = None;
        if let Some(saved) = generator.as_mut() {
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
        'dispatch: loop {
            let code = stack.last().map_or(verified, |frame| frame.code.as_ref());
            let active = if stack.is_empty() {
                &mut *bindings
            } else {
                &mut []
            };
            let step = match injected.take() {
                Some(e) => Err(e),
                None => self.run_registers(code, locals, active, pc, &mut state),
            };
            let mut branch = None;
            let mut result = match step {
                Ok(Step::Call(inv, args, mut named, resume, dst)) => {
                    let mut inv = *inv;
                    let base = self.parked_registers.len();
                    self.parked_registers
                        .extend(locals.drain(..).map(VarSlot::Value));
                    let binding = self
                        .check_user_depth()
                        .and_then(|()| self.begin_user(&mut inv, args, &mut named));
                    let outcome = match binding {
                        Ok(direct) => {
                            if let Some(code) = inv.bytecode.clone()
                                && self.can_bind_chunk(&code)
                            {
                                locals.extend(
                                    code.chunk()
                                        .local_names
                                        .iter()
                                        .map(|name| self.read_var(name).unwrap_or_default()),
                                );
                                locals.resize(code.frame_slots, PhpValue::Null);
                                stack.push(VmFrame {
                                    code,
                                    inv,
                                    base,
                                    return_slot: dst,
                                    resume,
                                    direct,
                                    caller: state,
                                });
                                state = Control {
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
                            self.unwinds.push(match result {
                                Err(VmSignal::Throw(id)) => Transfer::Throw(id),
                                Ok(_) if branch.is_some() => {
                                    Transfer::Jump(branch.unwrap_or_default())
                                }
                                Ok(value) => Transfer::Return(value),
                                Err(error) => return Err(error),
                            });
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
                let value = result.and_then(|v| self.validate_return(&frame.inv, v));
                let outcome = self.finish_user(&frame.inv, frame.direct, value);
                self.restore_window(locals, frame.base);
                state = frame.caller;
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

    fn restore_window(&mut self, locals: &mut Vec<PhpValue>, base: usize) {
        locals.clear();
        locals.extend(self.parked_registers.drain(base..).map(|slot| match slot {
            VarSlot::Value(v) => v,
            VarSlot::Ref(id) => self.refs.get(id).cloned().unwrap_or_default(),
        }));
    }

    fn register_target(&self, receiver: Option<&PhpValue>, name: &str) -> Option<Invocation> {
        let inv = match receiver {
            Some(PhpValue::Object(id)) => {
                let class = &self.arena.get(*id)?.class_name;
                let (MethodRef::User(m), _) =
                    self.find_method(&class.to_ascii_lowercase(), &name.to_ascii_lowercase())?
                else {
                    return None;
                };
                let display = format!("{}::{}", m.owner, m.decl.name);
                let body = m.body.clone()?;
                Invocation::method(m, body, Some(*id), class, display)
            }
            Some(_) => return None,
            None => {
                let (primary, fallback) = self.current_ctx().resolve_function(name);
                let mut function = None;
                for candidate in std::iter::once(primary).chain(fallback) {
                    let lower = candidate.to_ascii_lowercase();
                    if let Some(def) = self.functions.get(&lower) {
                        function = Some(Invocation::function(def));
                        break;
                    }
                    if self.extensions.functions.contains_key(&lower) {
                        return None;
                    }
                }
                function?
            }
        };
        (inv.bytecode.is_some() && !inv.yields).then_some(inv)
    }

    fn run_registers(
        &mut self,
        verified: &VerifiedChunk,
        locals: &mut Vec<PhpValue>,
        bindings: &mut [Binding],
        mut pc: usize,
        state: &mut Control,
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

        let mut tick: u32 = 0;
        let mut leaf_cache = crate::integer_leaf::LeafCache::default();

        while pc < code.len() {
            state.fault_pc = pc;
            let ins_pc = pc;
            let ins = code[pc];
            let op = ins.op;
            let (dst, a, b) = (ins.dst as usize, ins.a as usize, ins.b as usize);
            let line = ins.line;
            pc += 1;

            if verified.live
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
                    if bindings[index] == Binding::Absent {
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
                Op::DeclareClass(index) => {
                    let ctx = self.current_ctx();
                    let unit = ctx
                        .unit
                        .compiled()
                        .ok_or_else(|| self.fatal("Missing declaration unit"))?;
                    let stmt = &unit.program.statements[index as usize];
                    if let phc_syntax::Stmt::ClassDecl { name, line, .. } = stmt
                        && self
                            .class_def(&crate::exec::qualify(&ctx, name).to_ascii_lowercase())
                            .is_none()
                    {
                        self.current_line = *line;
                        self.declare_class(stmt, &ctx, true)?;
                    }
                }
                Op::ClassConstant => {
                    let class = std::mem::take(&mut locals[a]).to_php_string();
                    let name = std::mem::take(&mut locals[b]).to_php_string();
                    locals[dst] = self.class_constant(&class, &name)?;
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
                Op::DynamicProperty => {
                    let target = std::mem::take(&mut locals[a]);
                    let name = self.to_str(&std::mem::take(&mut locals[b]))?;
                    locals[dst] =
                        self.with_rooted_frame(locals, |iso| iso.read_property(&target, &name))?;
                }
                Op::Invoke { kind, argc } => {
                    use crate::bytecode::InvokeKind;
                    self.current_line = line;
                    self.check_control_budget()?;
                    self.tick()?;
                    let target = std::mem::take(&mut locals[a]);
                    let name = self.to_str(&std::mem::take(&mut locals[b]))?;
                    let args = locals[b + 1..b + 1 + usize::from(argc)]
                        .iter_mut()
                        .map(std::mem::take)
                        .collect();
                    self.flush_bindings(chunk, locals, bindings);
                    let inv = if let InvokeKind::Static(forward) = kind {
                        let class = target.to_php_string();
                        match self.find_method(&class, &name.to_ascii_lowercase()) {
                            Some((MethodRef::User(m), _))
                                if m.decl.is_static && m.bytecode.is_some() && !m.yields =>
                            {
                                let called = if forward {
                                    self.frame().static_class.clone()
                                } else {
                                    None
                                }
                                .unwrap_or_else(|| self.class_display_name(&class));
                                let display = format!("{}::{}", m.owner, m.decl.name);
                                m.body
                                    .clone()
                                    .map(|body| Invocation::method(m, body, None, &called, display))
                            }
                            _ => None,
                        }
                    } else {
                        self.register_target(Some(&target), &name)
                    };
                    if let Some(inv) = inv {
                        return Ok(Step::Call(Box::new(inv), args, IndexMap::new(), pc, dst));
                    }
                    let (value,_)=self.with_rooted_frame(locals,|iso|match kind {
                        InvokeKind::Static(forward)=>iso.call_static_method(&target.to_php_string(),&name,args,IndexMap::new(),forward),
                        InvokeKind::Constructor if matches!(target,PhpValue::Object(id) if iso.find_method(&iso.object_class_lower(id),"__construct").is_none())=>Ok((PhpValue::Null,IndexMap::new())),
                        _=>iso.call_method_on_value(&target,&name,args,IndexMap::new()),
                    })?;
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
                        Op::Unset(_) => self.unset_var(name),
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
                    let index = locals[usize::from(cursor)].to_int() as usize;
                    let subject = if by_ref {
                        self.read_var(&chunk.local_names[usize::from(source)])
                            .unwrap_or_default()
                    } else {
                        locals[usize::from(source)].clone()
                    };
                    let pair = match subject {
                        PhpValue::Array(arr) => arr
                            .get_index(index)
                            .map(|(k, v)| (k.to_php_value(), v.clone())),
                        PhpValue::Object(id)
                            if self.instance_of(&self.object_class_lower(id), "iterator") =>
                        {
                            self.with_rooted_frame(locals, |iso| -> Result<_, VmSignal> {
                                iso.call_method(
                                    id,
                                    if index == 0 { "rewind" } else { "next" },
                                    vec![],
                                )?;
                                if iso.call_method(id, "valid", vec![])?.is_truthy() {
                                    let v = iso.call_method(id, "current", vec![])?;
                                    Ok(Some((iso.call_method(id, "key", vec![])?, v)))
                                } else {
                                    Ok(None)
                                }
                            })?
                        }
                        PhpValue::Object(id) => self
                            .object_properties(id, true)
                            .get_index(index)
                            .map(|(k, v)| (PhpValue::from_string(k), v.clone())),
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
                        locals[usize::from(cursor)] = PhpValue::Int(index.saturating_add(1) as i64);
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
                Op::LoadLocal(slot) => locals[dst] = locals[usize::from(slot)].clone(),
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
                    let next = if matches!(old, PhpValue::Int(_) | PhpValue::Float(_)) {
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
                Op::Add | Op::Sub | Op::Mul if dst < chunk.local_names.len() => {
                    let kind = match op {
                        Op::Add => BinaryOp::Add,
                        Op::Sub => BinaryOp::Sub,
                        _ => BinaryOp::Mul,
                    };
                    locals[dst] = self.arith(kind, &locals[a], &locals[b])?;
                }
                Op::Add => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => match a.checked_add(*b) {
                            Some(v) => PhpValue::Int(v),
                            None => PhpValue::Float((*a as f64) + (*b as f64)),
                        },
                        _ => self.arith(BinaryOp::Add, &lhs, &rhs)?,
                    };
                    locals[dst] = res;
                }
                Op::Sub => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => match a.checked_sub(*b) {
                            Some(v) => PhpValue::Int(v),
                            None => PhpValue::Float((*a as f64) - (*b as f64)),
                        },
                        _ => self.arith(BinaryOp::Sub, &lhs, &rhs)?,
                    };
                    locals[dst] = res;
                }
                Op::Mul => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => match a.checked_mul(*b) {
                            Some(v) => PhpValue::Int(v),
                            None => PhpValue::Float((*a as f64) * (*b as f64)),
                        },
                        _ => self.arith(BinaryOp::Mul, &lhs, &rhs)?,
                    };
                    locals[dst] = res;
                }
                Op::Div => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    self.current_line = line;
                    locals[dst] = self.arith(BinaryOp::Div, &lhs, &rhs)?;
                }
                Op::Mod => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) if *b != 0 => {
                            PhpValue::Int(a.wrapping_rem(*b))
                        }
                        _ => {
                            self.current_line = line;
                            self.arith(BinaryOp::Mod, &lhs, &rhs)?
                        }
                    };
                    locals[dst] = res;
                }
                Op::Pow => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    locals[dst] = self.arith(BinaryOp::Pow, &lhs, &rhs)?;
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
                    if op == Op::Concat
                        && let Some(Op::StoreLocal(slot) | Op::StoreLocalPop(slot)) =
                            code.get(pc).map(|ins| &ins.op)
                        && let Some(dest) = locals.get_mut(usize::from(*slot))
                        && let PhpValue::String(s) = dest
                        && buf.shares_buffer(s)
                    {
                        *dest = PhpValue::Null;
                    }
                    let copied = if buf.is_shared() { buf.len() } else { 0 };
                    let limit = self.limits.max_memory_bytes;
                    if limit > 0 && buf.len().saturating_add(suffix.len()) > limit {
                        self.current_line = line;
                        self.check_budget(buf.len().saturating_add(suffix.len()))?;
                    }
                    buf.push_bytes(suffix.as_bytes());
                    self.record_alloc(copied + suffix.len());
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
                Op::BitAnd => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    locals[dst] = PhpValue::Int(lhs.to_int() & rhs.to_int());
                }
                Op::BitOr => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    locals[dst] = PhpValue::Int(lhs.to_int() | rhs.to_int());
                }
                Op::BitXor => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    locals[dst] = PhpValue::Int(lhs.to_int() ^ rhs.to_int());
                }
                Op::Shl => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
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
                    locals[dst] = PhpValue::Int(res);
                }
                Op::Shr => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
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
                    locals[dst] = PhpValue::Int(res);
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
                        (PhpValue::Int(a), PhpValue::Int(b)) => a == b,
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
                        (PhpValue::Int(a), PhpValue::Int(b)) => a != b,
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
                        (PhpValue::Int(a), PhpValue::Int(b)) => a < b,
                        _ => self.compare_values(&lhs, &rhs) == Ordering::Less,
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::LtEq => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a <= b,
                        _ => self.compare_values(&lhs, &rhs) != Ordering::Greater,
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::Gt => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a > b,
                        _ => self.compare_values(&lhs, &rhs) == Ordering::Greater,
                    };
                    locals[dst] = PhpValue::Bool(res);
                }
                Op::GtEq => {
                    let rhs = std::mem::take(&mut locals[b]);
                    let lhs = std::mem::take(&mut locals[a]);
                    let res = match (&lhs, &rhs) {
                        (PhpValue::Int(a), PhpValue::Int(b)) => a >= b,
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
                        }
                        return Ok(Step::Jump(target as usize));
                    }
                    pc = target as usize;
                }
                Op::JumpIfFalse(target) => {
                    let cond = std::mem::take(&mut locals[a]);
                    if !cond.is_truthy() {
                        pc = target as usize;
                    }
                }
                Op::JumpIfTrue(target) => {
                    let cond = std::mem::take(&mut locals[a]);
                    if cond.is_truthy() {
                        pc = target as usize;
                    }
                }
                Op::Statement => self.tick()?,
                Op::CheckLimits => {
                    tick = tick.wrapping_add(1);
                    if (tick & 0x3ff) == 0 || self.arena.len() != self.reconciled_arena_len {
                        self.current_line = line;
                        self.tick()?;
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
                    self.tick()?;
                    self.check_control_budget()?;
                    let dynamic = name_const.is_none();
                    let start = dst + usize::from(dynamic);
                    let mut args = Vec::new();
                    let mut named = IndexMap::new();
                    for i in 0..usize::from(argc) {
                        let value = std::mem::take(&mut locals[start + i]);
                        match &chunk.constants[labels as usize + i] {
                            PhpValue::String(name) => {
                                named.insert(name.to_string(), value);
                            }
                            PhpValue::Bool(true) => {
                                for (key, v) in self.iterate_to_vec(value)? {
                                    if let PhpValue::String(name) = key {
                                        named.insert(name.to_string(), v);
                                    } else {
                                        args.push(v);
                                    }
                                }
                            }
                            _ => args.push(value),
                        }
                    }
                    self.flush_bindings(chunk, locals, bindings);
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
                        PhpValue::String(name) if !dynamic => {
                            self.register_target(None, name.as_str().unwrap_or_default())
                        }
                        _ => None,
                    };
                    if let Some(inv) = inv.filter(|inv| inv.bytecode.is_some() && !inv.yields) {
                        return Ok(Step::Call(Box::new(inv), args, named, pc, dst));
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
                    self.tick()?;
                    self.check_control_budget()?;
                    let argc_usize = usize::from(argc);
                    let start = dst + usize::from(matches!(op, Op::CallMethod { .. }));
                    let end = start + argc_usize;
                    if matches!(op, Op::CallMethod { .. })
                        && start > 0
                        && let PhpValue::Object(id) = locals[start - 1]
                        && let Some(value) =
                            leaf_cache.call(self, pc, id, &fn_name, &locals[start..end])
                    {
                        locals[dst..end].fill(PhpValue::Null);
                        locals[dst] = PhpValue::Int(value);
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
                    let call_args: Vec<PhpValue> =
                        locals[start..end].iter_mut().map(std::mem::take).collect();

                    let receiver = if matches!(op, Op::CallMethod { .. }) {
                        Some(std::mem::take(&mut locals[dst]))
                    } else {
                        None
                    };
                    self.current_line = call_line;
                    self.flush_bindings(chunk, locals, bindings);
                    if let Some(inv) = self.register_target(receiver.as_ref(), &fn_name) {
                        return Ok(Step::Call(
                            Box::new(inv),
                            call_args,
                            IndexMap::new(),
                            pc,
                            dst,
                        ));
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
                    let val = self.read_dim(&target, &idx)?;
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
                if verified.live {
                    self.write_path(
                        &crate::eval::LPath {
                            base: crate::eval::LBase::Var(chunk.local_names[i].clone()),
                            dims: vec![],
                        },
                        locals[i].clone(),
                    )?;
                }
                if !bindings.is_empty() {
                    bindings[i] = if verified.live {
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
                "#,
                        None,
                    );
                    if depth == 2600 {
                        assert!(
                            outcome.fatal.is_none() && outcome.uncaught.is_none(),
                            "{outcome:?}"
                        );
                        assert_eq!(iso.take_output(), b"2500");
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
