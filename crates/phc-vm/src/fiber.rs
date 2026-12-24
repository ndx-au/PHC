//! A fiber owns its parked VM windows and continuation chain. Call frames
//! below the boundary stay in the isolate so globals remain shared.
use crate::arena::{PhpResource, RefId, VarSlot};
use crate::eval::{CallFrame, RequestIsolate, VmSignal};
use crate::registry::{CallContext, ClassDef, ExtensionRegistry, FileCtx};
use crate::vm_dispatch::FiberRun;
use phc_value::{ObjectId, PhpValue};
use std::any::Any;
use std::sync::Arc;
type R = Result<PhpValue, VmSignal>;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    New,
    Running,
    Suspended,
    Terminated,
}
pub(crate) enum Action {
    Child(R),
    Start(Vec<PhpValue>),
    Resume(PhpValue),
    Throw(ObjectId),
    Close,
}
struct Scalars {
    line: u32,
    silence: u32,
    native_class: Option<String>,
    reference: Option<RefId>,
    in_handler: bool,
    paths: Option<Vec<crate::references::ArgumentPath>>,
}
impl Scalars {
    fn take(iso: &mut RequestIsolate) -> Self {
        Self {
            line: iso.current_line,
            silence: std::mem::take(&mut iso.silence_depth),
            native_class: iso.native_called_class.take(),
            reference: iso.returned_reference.take(),
            in_handler: std::mem::take(&mut iso.in_error_handler),
            paths: iso.argument_paths.take(),
        }
    }
    fn restore(self, iso: &mut RequestIsolate) {
        iso.current_line = self.line;
        iso.silence_depth = self.silence;
        iso.native_called_class = self.native_class;
        iso.returned_reference = self.reference;
        iso.in_error_handler = self.in_handler;
        iso.argument_paths = self.paths;
    }
}
struct Saved {
    run: FiberRun,
    frames: Vec<CallFrame>,
    contexts: Vec<Arc<FileCtx>>,
    scalars: Scalars,
}
#[derive(Default)]
struct Registers {
    native: Vec<crate::native::NativeFrame>,
    frames: Vec<crate::vm_dispatch::BytecodeFrame>,
    windows: Vec<VarSlot>,
    unwinds: Vec<crate::vm_dispatch::Transfer>,
}

// The saved register bases are relative to one fiber. Exchanging the entire
// stack keeps them valid when a different caller resumes the fiber.
fn exchange_registers(iso: &mut RequestIsolate, id: ObjectId) {
    let current = Registers {
        native: std::mem::take(&mut iso.native_frames),
        frames: std::mem::take(&mut iso.bytecode_frames),
        windows: std::mem::take(&mut iso.parked_registers),
        unwinds: std::mem::take(&mut iso.unwinds),
    };
    let other = std::mem::replace(
        &mut state_mut(iso, id).expect("active fiber").registers,
        current,
    );
    iso.native_frames = other.native;
    iso.bytecode_frames = other.frames;
    iso.parked_registers = other.windows;
    iso.unwinds = other.unwinds;
}

pub(crate) struct FiberState {
    id: ObjectId,
    registers: Registers,
    callback: PhpValue,
    status: Status,
    saved: Option<Saved>,
    result: Option<PhpValue>,
    failed: bool,
}
impl PhpResource for FiberState {
    fn resource_type(&self) -> &'static str {
        "fiber"
    }
    fn estimated_bytes(&self) -> usize {
        size_of::<Self>()
            + self.registers.frames.capacity() * size_of::<crate::vm_dispatch::BytecodeFrame>()
            + self.registers.windows.capacity() * size_of::<VarSlot>()
            + self.registers.native.capacity() * size_of::<crate::native::NativeFrame>()
            + self.registers.unwinds.capacity() * size_of::<crate::vm_dispatch::Transfer>()
            + self.saved.as_ref().map_or(0, |s| {
                s.run.bytes()
                    + s.frames.capacity() * size_of::<CallFrame>()
                    + s.contexts.capacity() * size_of::<Arc<FileCtx>>()
            })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_class(ClassDef::new("FiberError").with_parent("Error"));
    let mut fiber = ClassDef::new("Fiber");
    fiber.is_final = true;
    fiber.add_native_method("__construct", |iso, this, ctx| {
        let callback = ctx.arg_or_null(0);
        if !iso.prepare_callable(&callback)? {
            return Err(iso.throw_error(
                "TypeError",
                "Fiber::__construct(): Argument #1 ($callback) must be a valid callback",
            ));
        }
        let id = this.unwrap();
        if iso.object_resource(id).is_some() {
            return Err(iso.throw_error("Error", "Fiber is already initialized"));
        }
        let rid = iso.resources.insert(FiberState {
            id,
            registers: Registers::default(),
            callback,
            status: Status::New,
            saved: None,
            result: None,
            failed: false,
        });
        iso.arena
            .get_mut(id)
            .unwrap()
            .set_native_resource(Some(rid));
        Ok(PhpValue::Null)
    });
    fiber.add_native_method("start", start);
    fiber.add_native_method("resume", |iso, this, ctx| {
        transfer(iso, this.unwrap(), Action::Resume(ctx.arg_or_null(0)))
    });
    fiber.add_native_method("throw", |iso, this, ctx| {
        let PhpValue::Object(id) = ctx.arg_or_null(0) else {
            return Err(iso.throw_error(
                "TypeError",
                "Fiber::throw(): Argument #1 must implement Throwable",
            ));
        };
        if !iso.instance_of(&iso.object_class_lower(id), "throwable") {
            return Err(iso.throw_error(
                "TypeError",
                "Fiber::throw(): Argument #1 must implement Throwable",
            ));
        }
        transfer(iso, this.unwrap(), Action::Throw(id))
    });
    fiber.add_static_native_method("suspend", |iso, _, _| {
        Err(iso.throw_error("FiberError", "Cannot suspend outside of a fiber"))
    });
    fiber.add_static_native_method("getCurrent", |iso, _, _| {
        Ok(iso.active_fiber.map(PhpValue::Object).unwrap_or_default())
    });
    fiber.add_native_method("isStarted", |iso, this, _| {
        Ok(PhpValue::Bool(
            state(iso, this.unwrap()).is_some_and(|s| s.status != Status::New),
        ))
    });
    fiber.add_native_method("isRunning", |iso, this, _| {
        Ok(PhpValue::Bool(
            state(iso, this.unwrap()).is_some_and(|s| s.status == Status::Running),
        ))
    });
    fiber.add_native_method("isSuspended", |iso, this, _| {
        Ok(PhpValue::Bool(
            state(iso, this.unwrap()).is_some_and(|s| s.status == Status::Suspended),
        ))
    });
    fiber.add_native_method("isTerminated", |iso, this, _| {
        Ok(PhpValue::Bool(
            state(iso, this.unwrap()).is_some_and(|s| s.status == Status::Terminated),
        ))
    });
    fiber.add_native_method("getReturn", |iso, this, _| {
        let Some(s) = state(iso, this.unwrap()) else {
            return Err(iso.throw_error("FiberError", "Fiber is not initialized"));
        };
        if s.status != Status::Terminated {
            return Err(iso.throw_error(
                "FiberError",
                "Cannot get fiber return value: The fiber has not returned",
            ));
        }
        if s.failed {
            return Err(iso.throw_error(
                "FiberError",
                "Cannot get fiber return value: The fiber threw an exception",
            ));
        }
        Ok(s.result.clone().unwrap_or_default())
    });
    fiber.add_native_method("__clone", |iso, _, _| {
        Err(iso.throw_error(
            "Error",
            "Trying to clone an uncloneable object of class Fiber",
        ))
    });
    fiber.add_native_method("__serialize", |iso, _, _| {
        Err(iso.throw_error("Exception", "Serialization of 'Fiber' is not allowed"))
    });
    reg.register_class(fiber);
}
fn state(iso: &RequestIsolate, id: ObjectId) -> Option<&FiberState> {
    iso.resources.get_downcast(iso.object_resource(id)?)
}
fn state_mut(iso: &mut RequestIsolate, id: ObjectId) -> Option<&mut FiberState> {
    let rid = iso.object_resource(id)?;
    iso.resources.get_downcast_mut(rid)
}
fn start(iso: &mut RequestIsolate, this: Option<ObjectId>, ctx: &mut CallContext) -> R {
    let id = this.unwrap();
    let Some(s) = state(iso, id) else {
        return Err(iso.throw_error("FiberError", "Fiber is not initialized"));
    };
    if s.status != Status::New {
        return Err(iso.throw_error(
            "FiberError",
            "Cannot start a fiber that has already been started",
        ));
    }
    transfer(iso, id, Action::Start(std::mem::take(&mut ctx.args)))
}

pub(crate) fn close(iso: &mut RequestIsolate, id: ObjectId) -> Result<(), VmSignal> {
    if state(iso, id).is_some_and(|s| s.status == Status::Suspended) {
        transfer(iso, id, Action::Close)?;
    }
    Ok(())
}

// Nested switches return to this scheduler before the next fiber runs.
// Waiting parents remain running and traceable until the child yields.
fn transfer(iso: &mut RequestIsolate, mut id: ObjectId, mut action: Action) -> R {
    let mut parents = Vec::new();
    loop {
        let mut next = None;
        let result = transfer_once(iso, id, action, &mut next);
        if let Some((child, command)) = next {
            parents.push(id);
            id = child;
            action = command;
        } else if let Some(parent) = parents.pop() {
            id = parent;
            action = Action::Child(result);
        } else {
            return result;
        }
    }
}

pub(crate) fn is_suspend_callback(target: &PhpValue) -> bool {
    match target {
        PhpValue::String(name) => name.as_str().is_some_and(|s| {
            s.trim_start_matches('\\')
                .eq_ignore_ascii_case("Fiber::suspend")
        }),
        PhpValue::Array(a) if a.len() == 2 => matches!((a.get_int(0),a.get_int(1)),
            (Some(PhpValue::String(class)),Some(PhpValue::String(method)))
            if class.as_str().is_some_and(|s| s.trim_start_matches('\\').eq_ignore_ascii_case("Fiber"))
            && method.as_str().is_some_and(|s| s.eq_ignore_ascii_case("suspend"))),
        _ => false,
    }
}

pub(crate) fn nested_action(
    iso: &mut RequestIsolate,
    target: &PhpValue,
    name: &str,
    args: &mut Vec<PhpValue>,
) -> Result<Option<(ObjectId, Action)>, VmSignal> {
    let PhpValue::Object(id) = target else {
        return Ok(None);
    };
    if iso.active_fiber.is_none() || state(iso, *id).is_none() {
        return Ok(None);
    }
    let action = if name.eq_ignore_ascii_case("start") {
        if state(iso, *id).is_some_and(|s| s.status != Status::New) {
            return Err(iso.throw_error(
                "FiberError",
                "Cannot start a fiber that has already been started",
            ));
        }
        Action::Start(std::mem::take(args))
    } else if name.eq_ignore_ascii_case("resume") {
        Action::Resume(args.first().cloned().unwrap_or_default())
    } else if name.eq_ignore_ascii_case("throw") {
        let Some(PhpValue::Object(error)) = args.first() else {
            return Err(iso.throw_error(
                "TypeError",
                "Fiber::throw(): Argument #1 must implement Throwable",
            ));
        };
        if !iso.instance_of(&iso.object_class_lower(*error), "throwable") {
            return Err(iso.throw_error(
                "TypeError",
                "Fiber::throw(): Argument #1 must implement Throwable",
            ));
        }
        Action::Throw(*error)
    } else {
        return Ok(None);
    };
    Ok(Some((*id, action)))
}

fn transfer_once(
    iso: &mut RequestIsolate,
    id: ObjectId,
    action: Action,
    next: &mut Option<(ObjectId, Action)>,
) -> R {
    let Some(s) = state(iso, id) else {
        return Err(iso.throw_error("FiberError", "Fiber is not initialized"));
    };
    let allowed = matches!(
        (&action, s.status),
        (Action::Child(_), Status::Running)
            | (Action::Start(_), Status::New)
            | (
                Action::Resume(_) | Action::Throw(_) | Action::Close,
                Status::Suspended
            )
    );
    if !allowed {
        return Err(iso.throw_error("FiberError", "Cannot resume a fiber that is not suspended"));
    }

    let callback = s.callback.clone();
    iso.check_control_budget()?;
    let parent = iso.active_fiber.replace(id);
    let base = iso.frames.len();
    let ctx_base = iso.ctx_stack.len();
    let scalars = Scalars::take(iso);
    exchange_registers(iso, id);
    let state = state_mut(iso, id).unwrap();
    state.status = Status::Running;
    let saved = state.saved.take();
    let (mut run, input) = if let Some(saved) = saved {
        iso.frames.extend(saved.frames);
        iso.ctx_stack.extend(saved.contexts);
        saved.scalars.restore(iso);
        let input = match action {
            Action::Child(answer) => Some(answer),
            Action::Resume(v) => Some(Ok(v)),
            Action::Throw(id) => Some(Err(VmSignal::Throw(id))),
            Action::Close => None,
            Action::Start(_) => unreachable!(),
        };
        (Ok(saved.run), input)
    } else {
        let Action::Start(args) = action else {
            unreachable!()
        };
        (FiberRun::start(iso, &callback, args), None)
    };
    let result = match &mut run {
        Ok(run) => run.drive(iso, input),
        Err(e) => Err(e.clone()),
    };
    if let Ok(run) = &mut run {
        *next = run.child.take();
    }
    let suspended = run.ok().filter(|run| run.suspended());
    let child = Scalars::take(iso);
    let saved = suspended.map(|run| Saved {
        run,
        frames: iso.frames.split_off(base),
        contexts: iso.ctx_stack.split_off(ctx_base),
        scalars: child,
    });
    iso.frames.truncate(base);
    iso.ctx_stack.truncate(ctx_base);
    exchange_registers(iso, id);
    scalars.restore(iso);
    iso.active_fiber = parent;
    let state = state_mut(iso, id).unwrap();
    if saved.is_some() {
        state.saved = saved;
        state.status = if next.is_some() {
            Status::Running
        } else {
            Status::Suspended
        };
        result
    } else {
        state.status = Status::Terminated;
        state.callback = PhpValue::Null;
        state.registers = Registers::default();
        state.failed = result.is_err();
        state.result = Some(result?);
        Ok(PhpValue::Null)
    }
}
pub(crate) fn is_suspended(iso: &RequestIsolate, id: ObjectId) -> bool {
    state(iso, id).is_some_and(|s| s.status == Status::Suspended)
}

impl FiberState {
    pub(crate) fn running(&self) -> Option<ObjectId> {
        (self.status == Status::Running).then_some(self.id)
    }
    pub(crate) fn trace<'a>(&'a self, trace: &mut crate::heap::Trace<'a>) -> Result<(), ()> {
        trace.values([&self.callback])?;
        trace.values(&self.result)?;
        let r = &self.registers;
        let frames = self.saved.as_ref().map_or(&[][..], |s| s.frames.as_slice());
        trace.execution(frames, &r.unwinds, &r.windows, &r.frames, &r.native)?;
        if let Some(saved) = &self.saved {
            trace.values(&saved.run.locals)?;
            trace.reference_ids(saved.scalars.reference)?;
            saved.run.trace_paths(trace)?;
            for arg in saved.scalars.paths.iter().flatten() {
                if let Some(path) = &arg.path {
                    trace.path_root(&path.base)?;
                }
            }
        }
        Ok(())
    }
}
