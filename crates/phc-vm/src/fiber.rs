//! Stackful PHP Fibers using dedicated threads and ownership transfer. Only one
//! thread owns the request state at a time; suspended Rust stacks hold placeholders.
use crate::arena::{PhpResource, RefId, VarSlot};
use crate::eval::{CallFrame, RequestIsolate, VmError, VmSignal};
use crate::registry::{CallContext, ClassDef, ExtensionRegistry, FileCtx};
use phc_value::{ObjectId, PhpValue};
use std::any::Any;
use std::cell::RefCell;
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver, Sender},
};

type R = Result<PhpValue, VmSignal>;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    New,
    Running,
    Suspended,
    Terminated,
}
enum Action {
    Start(Vec<PhpValue>),
    Resume(PhpValue),
    Throw(ObjectId),
}
struct Command {
    iso: Box<RequestIsolate>,
    action: Action,
}
struct Event {
    iso: Box<RequestIsolate>,
    result: R,
    complete: bool,
}

struct Scalars {
    line: u32,
    silence: u32,
    native_class: Option<String>,
    reference: Option<RefId>,
    in_handler: bool,
    collecting: bool,
    generator_next_key: i64,
    generator_items: Option<Vec<(PhpValue, PhpValue)>>,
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
            collecting: std::mem::take(&mut iso.collecting_generator),
            generator_next_key: std::mem::take(&mut iso.generator_next_key),
            generator_items: iso.generator_items.take(),
            paths: iso.argument_paths.take(),
        }
    }
    fn restore(self, iso: &mut RequestIsolate) {
        iso.current_line = self.line;
        iso.silence_depth = self.silence;
        iso.native_called_class = self.native_class;
        iso.returned_reference = self.reference;
        iso.in_error_handler = self.in_handler;
        iso.collecting_generator = self.collecting;
        iso.generator_next_key = self.generator_next_key;
        iso.generator_items = self.generator_items;
        iso.argument_paths = self.paths;
    }
}
struct Saved {
    frames: Vec<CallFrame>,
    contexts: Vec<Arc<FileCtx>>,
    scalars: Scalars,
}
#[derive(Default)]
struct Registers {
    frames: Vec<crate::vm_dispatch::BytecodeFrame>,
    windows: Vec<VarSlot>,
    unwinds: Vec<crate::vm_dispatch::Transfer>,
}

// The saved register bases are relative to one fiber. Exchanging the entire
// stack keeps them valid when a different caller resumes the fiber.
fn exchange_registers(iso: &mut RequestIsolate, id: ObjectId) {
    let current = Registers {
        frames: std::mem::take(&mut iso.bytecode_frames),
        windows: std::mem::take(&mut iso.parked_registers),
        unwinds: std::mem::take(&mut iso.unwinds),
    };
    let other = std::mem::replace(
        &mut state_mut(iso, id).expect("active fiber").registers,
        current,
    );
    iso.bytecode_frames = other.frames;
    iso.parked_registers = other.windows;
    iso.unwinds = other.unwinds;
}

struct FiberState {
    registers: Registers,
    callback: PhpValue,
    status: Status,
    command: Option<Sender<Command>>,
    events: Option<Arc<Mutex<Receiver<Event>>>>,
    saved: Option<Saved>,
    result: Option<PhpValue>,
    failed: bool,
}
impl PhpResource for FiberState {
    fn resource_type(&self) -> &'static str {
        "fiber"
    }
    fn estimated_bytes(&self) -> usize {
        256 + self
            .saved
            .as_ref()
            .map(|s| {
                s.frames
                    .iter()
                    .map(|f| 128 + f.vars.len() * 48)
                    .sum::<usize>()
            })
            .unwrap_or(0)
    }
    fn php_values(&self) -> Vec<&PhpValue> {
        let mut values = vec![&self.callback];
        values.extend(self.result.iter());
        values.extend(self.registers.frames.iter().flat_map(|f| f.locals.iter()));
        for slot in &self.registers.windows {
            if let VarSlot::Value(v) = slot {
                values.push(v);
            }
        }
        for flow in &self.registers.unwinds {
            if let crate::vm_dispatch::Transfer::Return(Some(v)) = flow {
                values.push(v);
            }
        }
        if let Some(saved) = &self.saved {
            for frame in &saved.frames {
                values.extend(frame.args.iter());
                values.extend(frame.named_variadic.iter());
                for slot in frame.vars.values() {
                    if let VarSlot::Value(v) = slot {
                        values.push(v);
                    }
                }
            }
            if let Some(items) = &saved.scalars.generator_items {
                for (k, v) in items {
                    values.push(k);
                    values.push(v);
                }
            }
        }
        values
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
struct Control {
    id: ObjectId,
    commands: Receiver<Command>,
    events: Sender<Event>,
    parent: Option<ObjectId>,
    frame_base: usize,
    ctx_base: usize,
    stack_base: usize,
    stack_budget: usize,
    parent_scalars: Option<Scalars>,
    disconnected: bool,
}
thread_local! { static CONTROL: RefCell<Option<Control>> = const { RefCell::new(None) }; }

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
            registers: Registers::default(),
            callback,
            status: Status::New,
            command: None,
            events: None,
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
    fiber.add_static_native_method("suspend", |iso, _, ctx| {
        CONTROL.with(|slot| {
            let mut control = slot.borrow_mut();
            let Some(c) = control.as_mut() else {
                return Err(iso.throw_error("FiberError", "Cannot suspend outside of a fiber"));
            };
            suspend(iso, c, ctx.arg_or_null(0))
        })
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
fn take_iso(iso: &mut RequestIsolate) -> Box<RequestIsolate> {
    let holder = RequestIsolate::new(Arc::clone(&iso.extensions), iso.script_cache.clone());
    Box::new(std::mem::replace(iso, holder))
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
    if iso.fiber_threads >= iso.limits.max_call_depth.min(128) {
        return Err(iso.fatal("Maximum number of suspended fiber threads exceeded"));
    }
    let callback = s.callback.clone();
    iso.check_budget(65536)?;
    let (commands_tx, commands_rx) = mpsc::channel();
    let (events_tx, events_rx) = mpsc::channel();
    let stack_size =
        (iso.limits.stack_budget_bytes + 512 * 1024).clamp(2 * 1024 * 1024, 32 * 1024 * 1024);
    let spawned = std::thread::Builder::new()
        .name("phc-fiber".into())
        .stack_size(stack_size)
        .spawn(move || run(id, callback, commands_rx, events_tx, stack_size));
    if let Err(e) = spawned {
        return Err(iso.throw_error("FiberError", &format!("Unable to create fiber thread: {e}")));
    }
    iso.fiber_threads += 1;
    let s = state_mut(iso, id).unwrap();
    s.command = Some(commands_tx);
    s.events = Some(Arc::new(Mutex::new(events_rx)));
    transfer(iso, id, Action::Start(ctx.args.clone()))
}
fn transfer(iso: &mut RequestIsolate, id: ObjectId, action: Action) -> R {
    let Some(s) = state(iso, id) else {
        return Err(iso.throw_error("FiberError", "Fiber is not initialized"));
    };
    let allowed = matches!(
        (&action, s.status),
        (Action::Start(_), Status::New) | (Action::Resume(_) | Action::Throw(_), Status::Suspended)
    );
    if !allowed {
        return Err(iso.throw_error("FiberError", "Cannot resume a fiber that is not suspended"));
    }
    let command = s.command.as_ref().unwrap().clone();
    let events = Arc::clone(s.events.as_ref().unwrap());
    state_mut(iso, id).unwrap().status = Status::Running;
    let moved = take_iso(iso);
    if let Err(e) = command.send(Command { iso: moved, action }) {
        *iso = *e.0.iso;
        return Err(iso.fatal("Fiber worker stopped unexpectedly"));
    }
    let event = events.lock().unwrap_or_else(|e| e.into_inner()).recv();
    let event = match event {
        Ok(e) => e,
        Err(_) => return Err(iso.fatal("Fiber worker stopped without returning request state")),
    };
    *iso = *event.iso;
    match event.result {
        Ok(v) => Ok(if event.complete { PhpValue::Null } else { v }),
        Err(e) => Err(e),
    }
}
fn run(
    id: ObjectId,
    callback: PhpValue,
    commands: Receiver<Command>,
    events: Sender<Event>,
    stack_size: usize,
) {
    #[cfg(test)]
    let _worker = TestWorker::new();
    let Ok(Command {
        mut iso,
        action: Action::Start(args),
    }) = commands.recv()
    else {
        return;
    };
    let parent = iso.active_fiber;
    let frame_base = iso.frames.len();
    let ctx_base = iso.ctx_stack.len();
    let stack_base = iso.limits.stack_base;
    let stack_budget = iso.limits.stack_budget_bytes;
    exchange_registers(&mut iso, id);
    let parent_scalars = Some(Scalars::take(&mut iso));
    iso.active_fiber = Some(id);
    iso.limits.stack_base = crate::sapi::approx_stack_pointer();
    iso.limits.stack_budget_bytes =
        crate::sapi::ResourceLimits::budget_for_thread_stack(stack_size);
    CONTROL.with(|slot| {
        *slot.borrow_mut() = Some(Control {
            id,
            commands,
            events: events.clone(),
            parent,
            frame_base,
            ctx_base,
            stack_base,
            stack_budget,
            parent_scalars,
            disconnected: false,
        })
    });
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        iso.call_callable(&callback, args)
    }));
    let result = result.unwrap_or_else(|_| Err(iso.fatal("Fiber worker panicked")));
    let mut c = CONTROL.with(|slot| slot.borrow_mut().take().unwrap());
    if c.disconnected {
        return;
    }
    iso.active_fiber = c.parent;
    iso.limits.stack_base = c.stack_base;
    iso.limits.stack_budget_bytes = c.stack_budget;
    if let Some(parent) = c.parent_scalars.take() {
        parent.restore(&mut iso);
    }
    exchange_registers(&mut iso, id);
    iso.fiber_threads = iso.fiber_threads.saturating_sub(1);
    if let Some(s) = state_mut(&mut iso, id) {
        s.status = Status::Terminated;
        s.failed = result.is_err();
        s.result = result.as_ref().ok().cloned();
    }
    let _ = events.send(Event {
        iso,
        result,
        complete: true,
    });
}
fn suspend(iso: &mut RequestIsolate, c: &mut Control, value: PhpValue) -> R {
    let frame_count = iso.frames.len();
    let ctx_count = iso.ctx_stack.len();
    exchange_registers(iso, c.id);
    let saved = Saved {
        frames: iso.frames.split_off(c.frame_base),
        contexts: iso.ctx_stack.split_off(c.ctx_base),
        scalars: Scalars::take(iso),
    };
    state_mut(iso, c.id).unwrap().saved = Some(saved);
    state_mut(iso, c.id).unwrap().status = Status::Suspended;
    iso.active_fiber = c.parent;
    iso.limits.stack_base = c.stack_base;
    iso.limits.stack_budget_bytes = c.stack_budget;
    c.parent_scalars.take().unwrap().restore(iso);
    let live = take_iso(iso);
    if c.events
        .send(Event {
            iso: live,
            result: Ok(value),
            complete: false,
        })
        .is_err()
    {
        c.disconnected = true;
        prepare_cancelled_unwind(iso, frame_count, ctx_count);
        return Err(VmError::ExecutionLimitExceeded { line: 0 }.into());
    }
    let command = match c.commands.recv() {
        Ok(command) => command,
        Err(_) => {
            c.disconnected = true;
            prepare_cancelled_unwind(iso, frame_count, ctx_count);
            return Err(VmError::ExecutionLimitExceeded { line: 0 }.into());
        }
    };
    *iso = *command.iso;
    c.parent = iso.active_fiber;
    c.frame_base = iso.frames.len();
    c.ctx_base = iso.ctx_stack.len();
    c.stack_base = iso.limits.stack_base;
    c.stack_budget = iso.limits.stack_budget_bytes;
    c.parent_scalars = Some(Scalars::take(iso));
    let saved = state_mut(iso, c.id).unwrap().saved.take().unwrap();
    iso.frames.extend(saved.frames);
    iso.ctx_stack.extend(saved.contexts);
    exchange_registers(iso, c.id);
    saved.scalars.restore(iso);
    iso.active_fiber = Some(c.id);
    iso.limits.stack_base = crate::sapi::approx_stack_pointer();
    iso.limits.stack_budget_bytes = crate::sapi::ResourceLimits::budget_for_thread_stack(
        (c.stack_budget + 512 * 1024).clamp(2 * 1024 * 1024, 32 * 1024 * 1024),
    );
    state_mut(iso, c.id).unwrap().status = Status::Running;
    match command.action {
        Action::Resume(v) => Ok(v),
        Action::Throw(id) => Err(VmSignal::Throw(id)),
        Action::Start(_) => unreachable!(),
    }
}

fn prepare_cancelled_unwind(iso: &mut RequestIsolate, frames: usize, contexts: usize) {
    // The owning request was dropped, taking the suspended PHP state with it.
    // Retain empty frame slots while the remaining Rust invocations unwind a fatal
    // cancellation; their normal epilogues must still be able to pop their frames.
    iso.frames.resize_with(frames, CallFrame::default);
    iso.ctx_stack
        .resize_with(contexts, || Arc::new(FileCtx::default()));
}

#[cfg(test)]
static TEST_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
struct TestWorker;
#[cfg(test)]
impl TestWorker {
    fn new() -> Self {
        TEST_WORKERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self
    }
}
#[cfg(test)]
impl Drop for TestWorker {
    fn drop(&mut self) {
        TEST_WORKERS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suspended_state_is_metered_and_threads_exit_on_request_drop_or_timeout() {
        let mut iso =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let outcome = iso.execute_source(
            r#"<?php
            function deep() { $s='x'; for($i=0;$i<19;$i++) {$s.=$s;} Fiber::suspend(); }
            $f=new Fiber(function () { deep(); }); $f->start();
        "#,
            None,
        );
        assert!(
            outcome.fatal.is_none() && outcome.uncaught.is_none(),
            "{outcome:?}"
        );
        assert!(iso.estimate_memory() >= 524288);
        drop(iso);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while TEST_WORKERS.load(std::sync::atomic::Ordering::SeqCst) != 0
            && std::time::Instant::now() < end
        {
            std::thread::yield_now();
        }
        assert_eq!(TEST_WORKERS.load(std::sync::atomic::Ordering::SeqCst), 0);
        let mut iso =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        iso.display_errors = false;
        iso.limits.deadline =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(50));
        let outcome = iso.execute_source(
            "<?php $f=new Fiber(function(){while(true){}}); $f->start();",
            None,
        );
        assert!(
            outcome
                .fatal
                .is_some_and(|s| s.contains("Maximum execution"))
        );
    }
}
