#![forbid(unsafe_code)]

use crate::fs::{Stream, StreamKind};
use crate::{NativeResult, arg_str, arr_val, str_val};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, PhpResource, RequestIsolate};
use std::any::Any;
use std::io::BufReader;
use std::process::{Child, Command, Stdio};

const PROC_DENIED: &str = "process execution is disabled by the PHC sandbox";

#[derive(Default)]
struct Pipes(std::collections::HashMap<phc_value::ResourceId, Child>);

impl Drop for Pipes {
    fn drop(&mut self) {
        for child in self.0.values_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct ProcHandle {
    command: String,
    child: Child,
    exit_code: Option<i32>,
}

impl PhpResource for ProcHandle {
    fn estimated_bytes(&self) -> usize {
        self.command.len() + 64
    }
    fn resource_type(&self) -> &'static str {
        "process"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_function("proc_open", proc_open);
    reg.register_function("proc_close", proc_close);
    reg.register_function("proc_get_status", proc_get_status);
    reg.register_function("proc_terminate", proc_terminate);
    reg.register_function("popen", popen);
    reg.register_function("pclose", pclose);
}

fn is_proc_allowed(iso: &RequestIsolate) -> bool {
    iso.sandbox.allow_proc_open
}

#[cfg(unix)]
fn pipe_to_stream(fd: impl Into<std::os::fd::OwnedFd>, uri: &str, mode: &str) -> Stream {
    let file = std::fs::File::from(fd.into());
    Stream {
        kind: StreamKind::File(BufReader::new(file)),
        eof: false,
        uri: uri.to_string(),
        mode: mode.to_string(),
    }
}

fn popen(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if !is_proc_allowed(iso) {
        iso.warn(&format!("popen(): {PROC_DENIED}"))?;
        return Ok(PhpValue::Bool(false));
    }
    let cmd_str = arg_str(iso, ctx, 0)?;
    let mode = arg_str(iso, ctx, 1)?;
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(&cmd_str);
    if mode.starts_with('w') {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
    } else {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
    }
    let Ok(mut child) = cmd.spawn() else {
        iso.warn("popen(): failed to spawn process")?;
        return Ok(PhpValue::Bool(false));
    };

    #[cfg(unix)]
    {
        if mode.starts_with('w') {
            if let Some(stdin) = child.stdin.take() {
                let rid = iso
                    .resources
                    .insert(pipe_to_stream(stdin, "pipe://stdin", &mode));
                iso.ext_state.get_mut::<Pipes>().0.insert(rid, child);
                return Ok(PhpValue::Resource(rid));
            }
        } else if let Some(stdout) = child.stdout.take() {
            let rid = iso
                .resources
                .insert(pipe_to_stream(stdout, "pipe://stdout", &mode));
            iso.ext_state.get_mut::<Pipes>().0.insert(rid, child);
            return Ok(PhpValue::Resource(rid));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Ok(PhpValue::Bool(false))
}

fn pclose(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Resource(rid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Int(-1));
    };
    let Some(mut child) = iso.ext_state.get_mut::<Pipes>().0.remove(&rid) else {
        return Ok(PhpValue::Int(-1));
    };
    iso.resources.remove(rid);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(PhpValue::Int(i64::from(status.code().unwrap_or(-1)))),
            Ok(None)
                if !iso
                    .limits
                    .cancelled
                    .load(std::sync::atomic::Ordering::Relaxed)
                    && iso
                        .limits
                        .deadline
                        .is_none_or(|d| std::time::Instant::now() < d) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(PhpValue::Int(-1));
            }
        }
    }
}

fn proc_open(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if !is_proc_allowed(iso) {
        iso.warn(&format!("proc_open(): {PROC_DENIED}"))?;
        return Ok(PhpValue::Bool(false));
    }
    let (mut cmd, cmd_display) = match ctx.arg(0) {
        Some(PhpValue::Array(arr)) => {
            let parts: Vec<String> = arr.values().map(PhpValue::to_php_string).collect();
            let Some((prog, args)) = parts.split_first() else {
                iso.warn("proc_open(): empty command array")?;
                return Ok(PhpValue::Bool(false));
            };
            let mut c = Command::new(prog);
            c.args(args);
            (c, parts.join(" "))
        }
        _ => {
            let s = arg_str(iso, ctx, 0)?;
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg(&s);
            (c, s)
        }
    };

    let spec = crate::arg_array(iso, ctx, 1, "proc_open")?;
    let mut want_stdin = false;
    let mut want_stdout = false;
    let mut want_stderr = false;
    for (k, v) in spec.iter() {
        let fd = match k {
            ArrayKey::Int(n) => n,
            ArrayKey::Str(s) => s.as_str().unwrap_or_default().parse::<i64>().unwrap_or(-1),
        };
        if let PhpValue::Array(desc) = v {
            let kind = desc.get(&ArrayKey::Int(0)).map(PhpValue::to_php_string);
            if kind.as_deref() == Some("pipe") {
                match fd {
                    0 => {
                        cmd.stdin(Stdio::piped());
                        want_stdin = true;
                    }
                    1 => {
                        cmd.stdout(Stdio::piped());
                        want_stdout = true;
                    }
                    2 => {
                        cmd.stderr(Stdio::piped());
                        want_stderr = true;
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(PhpValue::String(cwd)) = ctx.arg(3)
        && !cwd.is_empty()
    {
        cmd.current_dir(
            cwd.as_str()
                .ok_or_else(|| iso.throw_error("ValueError", "Invalid working directory"))?,
        );
    }
    if let Some(PhpValue::Array(env)) = ctx.arg(4) {
        cmd.env_clear();
        for (k, v) in env.iter() {
            cmd.env(k.to_string(), v.to_php_string());
        }
    }

    let Ok(mut child) = cmd.spawn() else {
        iso.warn("proc_open(): failed to spawn process")?;
        return Ok(PhpValue::Bool(false));
    };

    let mut pipes = PhpArray::new();
    #[cfg(unix)]
    {
        if want_stdin && let Some(stdin) = child.stdin.take() {
            let rid = iso.resources.insert(pipe_to_stream(stdin, "pipe://0", "w"));
            pipes.insert(ArrayKey::Int(0), PhpValue::Resource(rid));
        }
        if want_stdout && let Some(stdout) = child.stdout.take() {
            let rid = iso
                .resources
                .insert(pipe_to_stream(stdout, "pipe://1", "r"));
            pipes.insert(ArrayKey::Int(1), PhpValue::Resource(rid));
        }
        if want_stderr && let Some(stderr) = child.stderr.take() {
            let rid = iso
                .resources
                .insert(pipe_to_stream(stderr, "pipe://2", "r"));
            pipes.insert(ArrayKey::Int(2), PhpValue::Resource(rid));
        }
    }

    ctx.set_out_arg(2, arr_val(pipes));
    let rid = iso.resources.insert(ProcHandle {
        command: cmd_display,
        child,
        exit_code: None,
    });
    Ok(PhpValue::Resource(rid))
}

fn proc_get_status(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Resource(rid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(ph) = iso.resources.get_downcast_mut::<ProcHandle>(rid) else {
        return Ok(PhpValue::Bool(false));
    };
    let pid = ph.child.id() as i64;
    let mut running = ph.exit_code.is_none();
    if running && let Ok(Some(status)) = ph.child.try_wait() {
        ph.exit_code = Some(status.code().unwrap_or(-1));
        running = false;
    }
    let exitcode = ph.exit_code.unwrap_or(-1) as i64;
    let command = ph.command.clone();
    let mut out = PhpArray::new();
    out.insert(ArrayKey::from_str_canonical("command"), str_val(command));
    out.insert(ArrayKey::from_str_canonical("pid"), PhpValue::Int(pid));
    out.insert(
        ArrayKey::from_str_canonical("running"),
        PhpValue::Bool(running),
    );
    out.insert(
        ArrayKey::from_str_canonical("signaled"),
        PhpValue::Bool(false),
    );
    out.insert(
        ArrayKey::from_str_canonical("stopped"),
        PhpValue::Bool(false),
    );
    out.insert(
        ArrayKey::from_str_canonical("exitcode"),
        PhpValue::Int(exitcode),
    );
    out.insert(ArrayKey::from_str_canonical("termsig"), PhpValue::Int(0));
    out.insert(ArrayKey::from_str_canonical("stopsig"), PhpValue::Int(0));
    Ok(arr_val(out))
}

fn proc_terminate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Resource(rid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(ph) = iso.resources.get_downcast_mut::<ProcHandle>(rid) else {
        return Ok(PhpValue::Bool(false));
    };
    let _ = ph.child.kill();
    Ok(PhpValue::Bool(true))
}

fn proc_close(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Resource(rid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Int(-1));
    };
    let code = if let Some(ph) = iso.resources.get_downcast_mut::<ProcHandle>(rid) {
        if let Some(c) = ph.exit_code {
            c
        } else {
            ph.child.wait().ok().and_then(|s| s.code()).unwrap_or(-1)
        }
    } else {
        -1
    };
    iso.resources.remove(rid);
    Ok(PhpValue::Int(code as i64))
}
