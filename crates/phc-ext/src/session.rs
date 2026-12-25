//! Session engine. Files use PHP's `files` handler layout (`sess_<id>`, `php` serializer) so
//! sessions survive a switch between PHP-FPM and PHC.
//!
//! Hardening compared to stock PHP defaults:
//! * the native file handler rejects unknown/expired ids; custom handlers obey strict-mode policy;
//! * one request at a time per session id (in-process lock, released by RAII even on panic);
//! * writes are atomic (temp file + rename) and are skipped when the request hit a fatal
//!   error, so a request killed by a resource limit cannot persist half-updated state.

use crate::serialize::{session_decode, session_encode};
use crate::{NativeResult, arg_bool, arg_str, arr_val, bytes_val, str_val};
use phc_value::{ObjectId, PhpArray, PhpValue};
use phc_vm::{
    CallContext, ClassDef, CookieSpec, ExtensionRegistry, PhcExtension, RequestIsolate,
    SessionStatus, VmError, VmSignal,
};
use rand::Rng;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub struct SessionModule;

impl PhcExtension for SessionModule {
    fn name(&self) -> &'static str {
        "session"
    }

    fn register(&self, reg: &mut ExtensionRegistry) {
        let fns: &[(&str, phc_vm::NativeFn)] = &[
            ("session_start", session_start),
            ("session_status", session_status),
            ("session_id", session_id),
            ("session_name", session_name),
            ("session_regenerate_id", session_regenerate_id),
            ("session_destroy", session_destroy),
            ("session_write_close", session_write_close),
            ("session_commit", session_write_close),
            ("session_abort", session_abort),
            ("session_reset", session_reset),
            ("session_unset", session_unset),
            ("session_set_cookie_params", session_set_cookie_params),
            ("session_get_cookie_params", session_get_cookie_params),
            ("session_save_path", session_save_path),
            ("session_cache_limiter", session_cache_limiter),
            ("session_cache_expire", session_cache_expire),
            ("session_gc", session_gc),
            ("session_encode", session_encode_fn),
            ("session_decode", session_decode_fn),
            ("session_create_id", session_create_id),
            ("session_set_save_handler", session_set_save_handler),
            ("session_register_shutdown", session_register_shutdown),
        ];
        for (name, f) in fns {
            reg.register_function(name, *f);
        }
        reg.register_constant("PHP_SESSION_DISABLED", PhpValue::Int(0));
        reg.register_constant("PHP_SESSION_NONE", PhpValue::Int(1));
        reg.register_constant("PHP_SESSION_ACTIVE", PhpValue::Int(2));
        register_session_handler_classes(reg);
    }

    fn on_request_shutdown(&self, iso: &mut RequestIsolate) -> Result<(), VmError> {
        if iso.session.status == SessionStatus::Active {
            if iso.request_failed {
                iso.record_diagnostic("session: request failed; session changes discarded".into());
            } else if let Err(e) = write_session(iso) {
                WRITE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                iso.record_diagnostic(format!("session: write failed: {e}"));
                iso.request_failed = true;
                iso.response.status_code = 500;
            }
            iso.session.status = SessionStatus::None;
        }
        iso.ext_state.get_mut::<SessionExt>().lock = None;
        Ok(())
    }
}

// ----- per-id lock table -----

static WRITE_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn write_failure_count() -> u64 {
    WRITE_FAILURES.load(std::sync::atomic::Ordering::Relaxed)
}

fn lock_table() -> &'static (Mutex<HashMap<String, std::thread::ThreadId>>, Condvar) {
    static T: OnceLock<(Mutex<HashMap<String, std::thread::ThreadId>>, Condvar)> = OnceLock::new();
    T.get_or_init(|| (Mutex::new(HashMap::new()), Condvar::new()))
}

/// Exclusive hold on one session id; dropping it wakes waiting requests.
pub struct SessionLock {
    key: String,
    _file: std::fs::File,
}

impl SessionLock {
    fn acquire(key: String, deadline: Instant) -> Option<Self> {
        let (m, cv) = lock_table();
        let mut held = m.lock().unwrap_or_else(|p| p.into_inner());
        while held.contains_key(&key) {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            held = cv
                .wait_timeout(held, deadline - now)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        held.insert(key.clone(), std::thread::current().id());
        drop(held);
        let acquired = (|| {
            let (dir, id) = key.split_once('\0')?;
            let path = Path::new(dir).join(format!(".phc-lock-{id}"));
            std::fs::create_dir_all(dir).ok()?;
            let mut options = std::fs::OpenOptions::new();
            options.read(true).write(true).create(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options
                    .mode(0o600)
                    .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
            }
            let file = options.open(path).ok()?;
            loop {
                match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
                {
                    Ok(()) => return Some(file),
                    Err(rustix::io::Errno::WOULDBLOCK) => {}
                    Err(_) => return None,
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })();
        match acquired {
            Some(file) => Some(Self { key, _file: file }),
            None => {
                m.lock().unwrap_or_else(|p| p.into_inner()).remove(&key);
                cv.notify_all();
                None
            }
        }
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        let (m, cv) = lock_table();
        let mut held = m.lock().unwrap_or_else(|p| p.into_inner());
        held.remove(&self.key);
        cv.notify_all();
    }
}

#[derive(Default)]
pub struct SessionExt {
    lock: Option<SessionLock>,
    /// Serialized data as read, for lazy writes.
    original: Option<Vec<u8>>,
    cache_limiter: Option<String>,
    cache_expire: Option<i64>,
    save_handler: Option<ObjectId>,
    shutdown_registered: bool,
}

fn register_session_handler_classes(reg: &mut ExtensionRegistry) {
    reg.register_class(ClassDef::interface("SessionHandlerInterface"));
    reg.register_class(ClassDef::interface("SessionIdInterface"));
    reg.register_class(ClassDef::interface(
        "SessionUpdateTimestampHandlerInterface",
    ));
    let mut handler = ClassDef::new("SessionHandler")
        .with_interface("SessionHandlerInterface")
        .with_interface("SessionIdInterface")
        .with_interface("SessionUpdateTimestampHandlerInterface");
    handler.add_native_method("open", |iso, this, ctx| {
        let path = ctx.arg_or_null(0).to_php_string();
        let Some(id) = this else {
            return Ok(PhpValue::Bool(false));
        };
        // Native methods always use the sandbox-authorized session directory.
        if std::path::Path::new(&path) != iso.session.save_path || !iso.session.save_path.is_dir() {
            return Ok(PhpValue::Bool(false));
        }
        iso.set_prop(id, "phcSessionOpen", PhpValue::Bool(true));
        Ok(PhpValue::Bool(true))
    });
    handler.add_native_method("close", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Bool(false));
        };
        let opened = iso.get_prop(id, "phcSessionOpen").is_truthy();
        iso.set_prop(id, "phcSessionOpen", PhpValue::Bool(false));
        Ok(PhpValue::Bool(opened))
    });
    handler.add_native_method("read", session_handler_read);
    handler.add_native_method("write", session_handler_write);
    handler.add_native_method("destroy", session_handler_destroy);
    handler.add_native_method("gc", |iso, _, _| Ok(PhpValue::Int(gc(iso))));
    handler.add_native_method("create_sid", |_, _, _| {
        Ok(PhpValue::from_string(create_id("")))
    });
    handler.add_native_method("validateId", session_handler_validate);
    handler.add_native_method("updateTimestamp", session_handler_touch);
    reg.register_class(handler);
}

/// Native handler methods share the same lock protocol as session_start/regeneration.
fn handler_storage_lock(iso: &RequestIsolate, id: &str) -> Result<Option<SessionLock>, ()> {
    let key = lock_key(iso, id);
    if lock_table()
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&key)
        == Some(&std::thread::current().id())
    {
        return Ok(None);
    }
    SessionLock::acquire(key, lock_deadline(iso))
        .map(Some)
        .ok_or(())
}

pub(crate) const MAX_SESSION_BYTES: usize = 16 * 1024 * 1024;
fn session_budget(iso: &RequestIsolate) -> usize {
    iso.remaining_memory()
        .saturating_div(4)
        .min(MAX_SESSION_BYTES)
}

fn read_session_file(path: &Path, max: usize) -> std::io::Result<Vec<u8>> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > max as u64 {
        return Err(std::io::Error::other("session payload exceeds limit"));
    }
    read_session_bytes(file, max)
}

fn read_session_bytes(reader: impl Read, max: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    reader
        .take(max.saturating_add(1) as u64)
        .read_to_end(&mut out)?;
    if out.len() > max {
        return Err(std::io::Error::other("session payload exceeds limit"));
    }
    Ok(out)
}

fn session_handler_read(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = arg_str(iso, ctx, 0)?;
    if !valid_id(&id) {
        return Ok(PhpValue::from_string(""));
    }
    let Ok(_lock) = handler_storage_lock(iso, &id) else {
        return Ok(PhpValue::Bool(false));
    };
    let path = session_file(iso, &id);
    match read_session_file(&path, session_budget(iso)) {
        Ok(b) => Ok(bytes_val(&b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PhpValue::from_string("")),
        Err(_) => Ok(PhpValue::Bool(false)),
    }
}

fn session_handler_write(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = arg_str(iso, ctx, 0)?;
    let data = crate::arg_bytes(iso, ctx, 1)?;
    if !valid_id(&id) {
        return Ok(PhpValue::Bool(false));
    }
    let Ok(_lock) = handler_storage_lock(iso, &id) else {
        return Ok(PhpValue::Bool(false));
    };
    if data.len() > session_budget(iso) {
        return Ok(PhpValue::Bool(false));
    }
    let path = session_file(iso, &id);
    Ok(PhpValue::Bool(atomic_write(&path, data.as_ref()).is_ok()))
}

fn session_handler_destroy(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = arg_str(iso, ctx, 0)?;
    if !valid_id(&id) {
        return Ok(PhpValue::Bool(false));
    }
    let Ok(_lock) = handler_storage_lock(iso, &id) else {
        return Ok(PhpValue::Bool(false));
    };
    let path = session_file(iso, &id);
    Ok(PhpValue::Bool(match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }))
}

fn session_handler_validate(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = arg_str(iso, ctx, 0)?;
    if !valid_id(&id) {
        return Ok(PhpValue::Bool(false));
    }
    let Ok(_lock) = handler_storage_lock(iso, &id) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Bool(
        read_session_file(&session_file(iso, &id), session_budget(iso)).is_ok(),
    ))
}

fn session_handler_touch(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = arg_str(iso, ctx, 0)?;
    if !valid_id(&id) {
        return Ok(PhpValue::Bool(false));
    }
    let Ok(_lock) = handler_storage_lock(iso, &id) else {
        return Ok(PhpValue::Bool(false));
    };
    let path = session_file(iso, &id);
    Ok(PhpValue::Bool(
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|f| f.set_modified(SystemTime::now()))
            .is_ok(),
    ))
}

fn session_register_shutdown(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let state = iso.ext_state.get_mut::<SessionExt>();
    if !state.shutdown_registered {
        state.shutdown_registered = true;
        iso.shutdown_functions
            .push((PhpValue::from_string("session_write_close"), Vec::new()));
    }
    Ok(PhpValue::Null)
}

fn session_set_save_handler(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if iso.session.status == SessionStatus::Active {
        iso.warn("Session save handler cannot be changed when a session is active")?;
        return Ok(PhpValue::Bool(false));
    }
    match ctx.arg(0) {
        Some(PhpValue::Object(id)) => {
            if !iso.instance_of(&iso.object_class_lower(*id), "sessionhandlerinterface") {
                return Err(iso.throw_error(
                    "TypeError",
                    "Session handler must implement SessionHandlerInterface",
                ));
            }
            iso.ext_state.get_mut::<SessionExt>().save_handler = Some(*id);
            iso.set_ext_roots("session.save_handler", vec![PhpValue::Object(*id)]);
            if ctx.arg(1).is_none_or(PhpValue::to_bool) {
                session_register_shutdown(iso, ctx)?;
            }
            Ok(PhpValue::Bool(true))
        }
        _ => Ok(PhpValue::Bool(false)),
    }
}

// ----- helpers -----

pub fn valid_id(id: &str) -> bool {
    (22..=256).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b',' || b == b'-')
}

pub fn create_id(prefix: &str) -> String {
    const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuv";
    let mut rng = rand::rngs::OsRng;
    let body: String = (0..32)
        .map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char)
        .collect();
    format!("{prefix}{body}")
}

fn session_file(iso: &RequestIsolate, id: &str) -> PathBuf {
    iso.session.save_path.join(format!("sess_{id}"))
}

fn max_lifetime(iso: &RequestIsolate) -> u64 {
    iso.ini_get("session.gc_maxlifetime")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1440)
}

fn is_expired(path: &Path, lifetime: u64) -> bool {
    match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(t) => SystemTime::now()
            .duration_since(t)
            .map(|d| d.as_secs() > lifetime)
            .unwrap_or(false),
        Err(_) => true,
    }
}

fn lock_deadline(iso: &RequestIsolate) -> Instant {
    // Follow the request deadline when present. A short fixed cap made Drupal's
    // post-install BigPipe + parallel CSS/JS aggregates fail session_start() with
    // 500s while the HTML request still held the session lock.
    iso.limits
        .deadline
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(120))
}

fn lock_key(iso: &RequestIsolate, id: &str) -> String {
    format!("{}\0{id}", iso.session.save_path.display())
}

fn send_cookie(iso: &mut RequestIsolate, id: &str) {
    let p = iso.session.cookie_params.clone();
    let name = iso.session.name.clone();
    iso.response.cookies.retain(|c| c.name != name);
    iso.response.cookies.push(CookieSpec {
        name,
        value: id.to_string(),
        expires: (p.lifetime > 0).then(|| crate::date::now_ts().0 + p.lifetime),
        path: p.path,
        domain: p.domain,
        secure: p.secure,
        httponly: p.httponly,
        samesite: (!p.samesite.is_empty()).then_some(p.samesite),
    });
}

fn send_cache_headers(iso: &mut RequestIsolate) {
    let ext = iso.ext_state.get_mut::<SessionExt>();
    let limiter = ext
        .cache_limiter
        .clone()
        .unwrap_or_else(|| "nocache".into());
    let expire = ext.cache_expire.unwrap_or(180);
    let hdrs: Vec<String> = match limiter.as_str() {
        "nocache" => vec![
            "Expires: Thu, 19 Nov 1981 08:52:00 GMT".into(),
            "Cache-Control: no-store, no-cache, must-revalidate".into(),
            "Pragma: no-cache".into(),
        ],
        "private" => vec![format!("Cache-Control: private, max-age={}", expire * 60)],
        "private_no_expire" => vec![format!("Cache-Control: private, max-age={}", expire * 60)],
        "public" => vec![format!("Cache-Control: public, max-age={}", expire * 60)],
        _ => vec![],
    };
    for h in hdrs {
        iso.response.set_header(&h, true, None);
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if data.len() > MAX_SESSION_BYTES {
        return Err(std::io::Error::other("session payload exceeds limit"));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("sess"),
        rand::random::<u32>()
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_data()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn current_data(iso: &RequestIsolate) -> PhpArray {
    match iso.read_var("_SESSION") {
        Some(PhpValue::Array(a)) => (*a).clone(),
        _ => PhpArray::new(),
    }
}

fn write_session(iso: &mut RequestIsolate) -> Result<(), String> {
    let Some(id) = iso.session.id.clone() else {
        return Ok(());
    };
    let data = current_data(iso);
    let encoded = session_encode(iso, &data)
        .map_err(|_| "session data could not be serialized".to_string())?;
    if let Some(hid) = iso.ext_state.get_mut::<SessionExt>().save_handler {
        let payload = bytes_val(&encoded);
        let written = iso
            .call_method(hid, "write", vec![PhpValue::from_string(id), payload])
            .map_err(|e| format!("{e:?}"))?;
        let closed = iso
            .call_method(hid, "close", Vec::new())
            .map_err(|e| format!("{e:?}"))?;
        if !written.to_bool() || !closed.to_bool() {
            return Err("session handler did not persist/close successfully".into());
        }
        return Ok(());
    }
    let path = session_file(iso, &id);
    let unchanged = iso.ext_state.get_mut::<SessionExt>().original.as_deref() == Some(&encoded[..]);
    if unchanged && path.exists() {
        let f = std::fs::File::options()
            .write(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        f.set_modified(SystemTime::now())
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    atomic_write(&path, &encoded).map_err(|e| e.to_string())
}

fn release(iso: &mut RequestIsolate) {
    let ext = iso.ext_state.get_mut::<SessionExt>();
    ext.lock = None;
    ext.original = None;
    iso.session.status = SessionStatus::None;
}

fn maybe_gc(iso: &mut RequestIsolate) {
    let prob: u32 = iso
        .ini_get("session.gc_probability")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let div: u32 = iso
        .ini_get("session.gc_divisor")
        .and_then(|v| v.parse().ok())
        .unwrap_or(100)
        .max(1);
    if prob > 0 && rand::thread_rng().gen_range(0..div) < prob {
        gc(iso);
    }
}

fn gc(iso: &RequestIsolate) -> i64 {
    let lifetime = max_lifetime(iso);
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(&iso.session.save_path) {
        for entry in rd.flatten().take(4096) {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(id) = name.strip_prefix("sess_").filter(|id| valid_id(id)) else {
                continue;
            };
            if !is_expired(&entry.path(), lifetime) {
                continue;
            }
            let Some(_lock) = SessionLock::acquire(lock_key(iso, id), Instant::now()) else {
                continue;
            };
            if is_expired(&entry.path(), lifetime) && std::fs::remove_file(entry.path()).is_ok() {
                n += 1;
            }
        }
    }
    n
}

fn custom_session_id(
    iso: &mut RequestIsolate,
    handler: Option<ObjectId>,
) -> Result<String, VmSignal> {
    if let Some(handler) = handler
        && iso.instance_of(&iso.object_class_lower(handler), "sessionidinterface")
    {
        let id = iso
            .call_method(handler, "create_sid", Vec::new())?
            .to_php_string();
        if !valid_id(&id) {
            return Err(iso.throw_error("Error", "Session handler returned an invalid session ID"));
        }
        return Ok(id);
    }
    Ok(create_id(""))
}

/// Loads (or creates) the session for `id`, taking its lock. Returns false on lock timeout.
fn open_session(iso: &mut RequestIsolate, requested: Option<String>) -> Result<bool, VmSignal> {
    let lifetime = max_lifetime(iso);
    let deadline = lock_deadline(iso);
    let handler = iso.ext_state.get_mut::<SessionExt>().save_handler;
    if let Some(handler) = handler {
        let path = iso.session.save_path.display().to_string();
        let name = iso.session.name.clone();
        if !iso
            .call_method(handler, "open", vec![str_val(path), str_val(name)])?
            .to_bool()
        {
            iso.warn("session_start(): Session handler failed to open storage")?;
            return Ok(false);
        }
    }
    let mut id = requested.filter(|i| valid_id(i));
    let mut data: Option<Vec<u8>> = None;
    if let Some(cand) = id.clone() {
        let lock = SessionLock::acquire(lock_key(iso, &cand), deadline);
        let Some(lock) = lock else {
            iso.warn("session_start(): Failed to acquire session lock (another request holds it)")?;
            return Ok(false);
        };
        let accepted = if let Some(handler) = handler {
            let strict = iso
                .ini_get("session.use_strict_mode")
                .is_none_or(|v| !matches!(v, "0" | "" | "off"));
            let class = iso.object_class_lower(handler);
            if strict && iso.instance_of(&class, "sessionupdatetimestamphandlerinterface") {
                iso.call_method(handler, "validateId", vec![str_val(&cand)])?
                    .to_bool()
            } else {
                true
            }
        } else {
            let path = session_file(iso, &cand);
            if path.is_file() && !is_expired(&path, lifetime) {
                match read_session_file(&path, session_budget(iso)) {
                    Ok(bytes) => {
                        data = Some(bytes);
                        true
                    }
                    Err(_) => {
                        iso.warn(
                            "session_start(): Stored session exceeds limits or cannot be read",
                        )?;
                        return Ok(false);
                    }
                }
            } else {
                false
            }
        };
        if accepted {
            iso.ext_state.get_mut::<SessionExt>().lock = Some(lock);
        } else {
            drop(lock);
            id = None;
        }
    }

    let is_new = id.is_none();
    let id = match id {
        Some(i) => i,
        None => {
            let fresh = custom_session_id(iso, handler)?;
            match SessionLock::acquire(lock_key(iso, &fresh), deadline) {
                Some(l) => iso.ext_state.get_mut::<SessionExt>().lock = Some(l),
                None => return Ok(false),
            }
            fresh
        }
    };
    if let Some(hid) = handler {
        let raw = iso.call_method(hid, "read", vec![PhpValue::from_string(id.clone())])?;
        if matches!(raw, PhpValue::Bool(false)) {
            let _ = iso.call_method(hid, "close", Vec::new());
            release(iso);
            iso.warn("session_start(): Session handler failed to read session data")?;
            return Ok(false);
        }
        let s = iso.to_bytes_string(&raw)?;
        if s.len() > session_budget(iso) {
            let _ = iso.call_method(hid, "close", Vec::new());
            release(iso);
            iso.warn("session_start(): Session handler payload exceeds limit")?;
            return Ok(false);
        }
        if !s.is_empty() {
            data = Some(s.into_bytes());
        }
    }
    let arr = match &data {
        Some(bytes) if !bytes.is_empty() => match session_decode(iso, bytes)? {
            Some(a) => a,
            None => {
                iso.record_diagnostic("session: corrupt stored data; starting empty".into());
                PhpArray::new()
            }
        },
        _ => PhpArray::new(),
    };
    iso.ext_state.get_mut::<SessionExt>().original = data;
    // PHP replaces the session array on start/reset. Old aliases stay detached.
    iso.unset_var("_SESSION");
    iso.set_var("_SESSION", arr_val(arr));
    iso.session.id = Some(id.clone());
    iso.session.status = SessionStatus::Active;
    let cookie_id = cookie_value(iso);
    if is_new || cookie_id.as_deref() != Some(&id) {
        send_cookie(iso, &id);
    }
    Ok(true)
}

fn cookie_value(iso: &RequestIsolate) -> Option<String> {
    match iso.read_var("_COOKIE") {
        Some(PhpValue::Array(c)) => c.get_str(&iso.session.name).map(PhpValue::to_php_string),
        _ => None,
    }
}

// ----- functions -----

fn session_start(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if iso.session.status == SessionStatus::Active {
        iso.raise(
            phc_vm::E_NOTICE,
            "session_start(): Ignoring session_start() because a session is already active",
        )?;
        return Ok(PhpValue::Bool(true));
    }
    if iso.response.headers_sent {
        iso.warn(
            "session_start(): Session cannot be started after headers have already been sent",
        )?;
        return Ok(PhpValue::Bool(false));
    }
    let mut read_and_close = false;
    if let Some(PhpValue::Array(opts)) = ctx.arg(0) {
        for (k, v) in opts.iter() {
            let k = k.to_string();
            let p = &mut iso.session.cookie_params;
            match k.as_str() {
                "read_and_close" => read_and_close = v.to_bool(),
                "name" => iso.session.name = v.to_php_string(),
                "cookie_lifetime" => p.lifetime = v.to_int(),
                "cookie_path" => p.path = v.to_php_string(),
                "cookie_domain" => p.domain = v.to_php_string(),
                "cookie_secure" => p.secure = v.to_bool(),
                "cookie_httponly" => p.httponly = v.to_bool(),
                "cookie_samesite" => p.samesite = v.to_php_string(),
                "cache_limiter" => {
                    iso.ext_state.get_mut::<SessionExt>().cache_limiter = Some(v.to_php_string())
                }
                other => {
                    iso.ini
                        .insert(format!("session.{other}"), v.to_php_string());
                }
            }
        }
    }
    let requested = iso.session.id.clone().or_else(|| cookie_value(iso));
    if !open_session(iso, requested)? {
        return Ok(PhpValue::Bool(false));
    }
    send_cache_headers(iso);
    maybe_gc(iso);
    if read_and_close {
        release(iso);
    }
    Ok(PhpValue::Bool(true))
}

fn session_status(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(iso.session.status as i64))
}

fn session_id(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let old = iso.session.id.clone().unwrap_or_default();
    if let Some(v) = ctx.arg(0).filter(|v| !v.is_null()) {
        if iso.session.status == SessionStatus::Active {
            iso.warn("session_id(): Session ID cannot be changed when a session is active")?;
            return Ok(PhpValue::Bool(false));
        }
        let new = v.to_php_string();
        iso.session.id = (!new.is_empty()).then_some(new);
    }
    Ok(str_val(old))
}

fn session_name(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let old = iso.session.name.clone();
    if let Some(v) = ctx.arg(0).filter(|v| !v.is_null()) {
        if iso.session.status == SessionStatus::Active {
            iso.warn("session_name(): Session name cannot be changed when a session is active")?;
            return Ok(PhpValue::Bool(false));
        }
        let new = v.to_php_string();
        if new.is_empty()
            || new.bytes().all(|b| b.is_ascii_digit())
            || !new
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            iso.warn("session_name(): session.name cannot be a numeric or empty string")?;
            return Ok(PhpValue::Bool(false));
        }
        iso.session.name = new;
    }
    Ok(str_val(old))
}

fn session_regenerate_id(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        iso.warn("session_regenerate_id(): Session ID cannot be regenerated when there is no active session")?;
        return Ok(PhpValue::Bool(false));
    }
    let delete_old = arg_bool(ctx, 0, false);
    let old = iso.session.id.clone();
    let handler = iso.ext_state.get_mut::<SessionExt>().save_handler;
    let fresh = custom_session_id(iso, handler)?;
    let Some(lock) = SessionLock::acquire(lock_key(iso, &fresh), lock_deadline(iso)) else {
        return Ok(PhpValue::Bool(false));
    };
    let data = current_data(iso);
    let encoded = session_encode(iso, &data)?;
    if let Some(handler) = handler {
        if !delete_old
            && let Some(old) = &old
            && !iso
                .call_method(handler, "write", vec![str_val(old), bytes_val(&encoded)])?
                .to_bool()
        {
            iso.warn("session_regenerate_id(): old session could not be persisted")?;
            return Ok(PhpValue::Bool(false));
        }
        if !iso
            .call_method(handler, "write", vec![str_val(&fresh), bytes_val(&encoded)])?
            .to_bool()
        {
            iso.warn("session_regenerate_id(): replacement session could not be persisted")?;
            return Ok(PhpValue::Bool(false));
        }
        if delete_old
            && let Some(old) = &old
            && !iso
                .call_method(handler, "destroy", vec![str_val(old)])?
                .to_bool()
        {
            let _ = iso.call_method(handler, "destroy", vec![str_val(&fresh)]);
            iso.warn("session_regenerate_id(): old session could not be removed")?;
            return Ok(PhpValue::Bool(false));
        }
        let state = iso.ext_state.get_mut::<SessionExt>();
        state.lock = Some(lock);
        state.original = Some(encoded);
        iso.session.id = Some(fresh.clone());
        send_cookie(iso, &fresh);
        return Ok(PhpValue::Bool(true));
    }
    if atomic_write(&session_file(iso, &fresh), &encoded).is_err() {
        iso.warn("session_regenerate_id(): replacement session could not be persisted")?;
        return Ok(PhpValue::Bool(false));
    }
    if delete_old
        && let Some(old) = old.as_ref()
        && std::fs::remove_file(session_file(iso, old))
            .is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound)
    {
        let _ = std::fs::remove_file(session_file(iso, &fresh));
        iso.warn("session_regenerate_id(): old session could not be removed")?;
        return Ok(PhpValue::Bool(false));
    }
    let ext = iso.ext_state.get_mut::<SessionExt>();
    ext.lock = Some(lock);
    ext.original = Some(encoded);
    iso.session.id = Some(fresh.clone());
    send_cookie(iso, &fresh);
    Ok(PhpValue::Bool(true))
}

fn session_destroy(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        iso.warn("session_destroy(): Trying to destroy uninitialized session")?;
        return Ok(PhpValue::Bool(false));
    }
    if let Some(handler) = iso.ext_state.get_mut::<SessionExt>().save_handler {
        let id = iso.session.id.clone().unwrap_or_default();
        if !iso
            .call_method(handler, "destroy", vec![str_val(id)])?
            .to_bool()
        {
            iso.warn("session_destroy(): Session handler failed to destroy data")?;
            return Ok(PhpValue::Bool(false));
        }
        iso.call_method(handler, "close", Vec::new())?;
        iso.session.id = None;
        release(iso);
        return Ok(PhpValue::Bool(true));
    }
    if let Some(id) = iso.session.id.as_ref()
        && std::fs::remove_file(session_file(iso, id))
            .is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound)
    {
        iso.warn("session_destroy(): stored session could not be removed")?;
        return Ok(PhpValue::Bool(false));
    }
    iso.session.id = None;
    release(iso);
    Ok(PhpValue::Bool(true))
}

fn session_write_close(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        return Ok(PhpValue::Bool(false));
    }
    if iso.request_failed {
        release(iso);
        return Ok(PhpValue::Bool(false));
    }
    if let Err(e) = write_session(iso) {
        iso.warn(&format!(
            "session_write_close(): Failed to write session data: {e}"
        ))?;
        release(iso);
        return Ok(PhpValue::Bool(false));
    }
    release(iso);
    Ok(PhpValue::Bool(true))
}

fn session_abort(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        return Ok(PhpValue::Bool(false));
    }
    release(iso);
    Ok(PhpValue::Bool(true))
}

fn session_reset(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        return Ok(PhpValue::Bool(false));
    }
    let original = iso
        .ext_state
        .get_mut::<SessionExt>()
        .original
        .clone()
        .unwrap_or_default();
    let arr = session_decode(iso, &original)?.unwrap_or_default();
    // PHP replaces the session array on start/reset. Old aliases stay detached.
    iso.unset_var("_SESSION");
    iso.set_var("_SESSION", arr_val(arr));
    Ok(PhpValue::Bool(true))
}

fn session_unset(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        return Ok(PhpValue::Bool(false));
    }
    iso.set_var("_SESSION", PhpValue::empty_array());
    Ok(PhpValue::Bool(true))
}

fn session_set_cookie_params(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if iso.session.status == SessionStatus::Active {
        iso.warn("session_set_cookie_params(): Session cookie parameters cannot be changed when a session is active")?;
        return Ok(PhpValue::Bool(false));
    }
    let p = &mut iso.session.cookie_params;
    match ctx.arg(0) {
        Some(PhpValue::Array(opts)) => {
            for (k, v) in opts.iter() {
                match k.to_string().as_str() {
                    "lifetime" => p.lifetime = v.to_int(),
                    "path" => p.path = v.to_php_string(),
                    "domain" => p.domain = v.to_php_string(),
                    "secure" => p.secure = v.to_bool(),
                    "httponly" => p.httponly = v.to_bool(),
                    "samesite" => p.samesite = v.to_php_string(),
                    _ => {}
                }
            }
        }
        Some(v) => {
            p.lifetime = v.to_int();
            if let Some(v) = ctx.arg(1).filter(|v| !v.is_null()) {
                p.path = v.to_php_string();
            }
            if let Some(v) = ctx.arg(2).filter(|v| !v.is_null()) {
                p.domain = v.to_php_string();
            }
            if let Some(v) = ctx.arg(3).filter(|v| !v.is_null()) {
                p.secure = v.to_bool();
            }
            if let Some(v) = ctx.arg(4).filter(|v| !v.is_null()) {
                p.httponly = v.to_bool();
            }
        }
        None => {}
    }
    Ok(PhpValue::Bool(true))
}

fn session_get_cookie_params(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let p = &iso.session.cookie_params;
    let mut a = PhpArray::new();
    a.insert("lifetime", PhpValue::Int(p.lifetime));
    a.insert("path", str_val(&p.path));
    a.insert("domain", str_val(&p.domain));
    a.insert("secure", PhpValue::Bool(p.secure));
    a.insert("httponly", PhpValue::Bool(p.httponly));
    a.insert("samesite", str_val(&p.samesite));
    Ok(arr_val(a))
}

fn session_save_path(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let old = iso.session.save_path.display().to_string();
    if let Some(v) = ctx.arg(0).filter(|v| !v.is_null()) {
        if iso.session.status == SessionStatus::Active {
            iso.warn(
                "session_save_path(): Session save path cannot be changed when a session is active",
            )?;
            return Ok(PhpValue::Bool(false));
        }
        let raw = v.to_php_string();
        let path = iso.cwd.join(&raw);
        match iso.sandbox.check_path(&path) {
            Ok(p) => iso.session.save_path = p,
            Err(e) => {
                iso.warn(&format!("session_save_path(): {e}"))?;
                return Ok(PhpValue::Bool(false));
            }
        }
    }
    Ok(str_val(old))
}

fn session_cache_limiter(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let ext = iso.ext_state.get_mut::<SessionExt>();
    let old = ext
        .cache_limiter
        .clone()
        .unwrap_or_else(|| "nocache".into());
    if let Some(v) = ctx.arg(0).filter(|v| !v.is_null()) {
        ext.cache_limiter = Some(v.to_php_string());
    }
    Ok(str_val(old))
}

fn session_cache_expire(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let ext = iso.ext_state.get_mut::<SessionExt>();
    let old = ext.cache_expire.unwrap_or(180);
    if let Some(v) = ctx.arg(0).filter(|v| !v.is_null()) {
        ext.cache_expire = Some(v.to_int());
    }
    Ok(PhpValue::Int(old))
}

fn session_gc(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        iso.warn(
            "session_gc(): Session cannot be garbage collected when there is no active session",
        )?;
        return Ok(PhpValue::Bool(false));
    }
    Ok(PhpValue::Int(gc(iso)))
}

fn session_encode_fn(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        return Ok(PhpValue::Bool(false));
    }
    let data = current_data(iso);
    Ok(bytes_val(&session_encode(iso, &data)?))
}

fn session_decode_fn(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if iso.session.status != SessionStatus::Active {
        return Ok(PhpValue::Bool(false));
    }
    let raw = crate::arg_bytes(iso, ctx, 0)?;
    match session_decode(iso, &raw)? {
        Some(a) => {
            let mut cur = current_data(iso);
            for (k, v) in a.iter() {
                cur.insert(k.clone(), v.clone());
            }
            iso.set_var("_SESSION", arr_val(cur));
            Ok(PhpValue::Bool(true))
        }
        None => Ok(PhpValue::Bool(false)),
    }
}

fn session_create_id(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let prefix = arg_str(iso, ctx, 0)?;
    if !prefix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b',' || b == b'-')
    {
        iso.warn("session_create_id(): Prefix cannot contain special characters")?;
        return Ok(PhpValue::Bool(false));
    }
    Ok(str_val(create_id(&prefix)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_reads_and_writes_obey_limits_without_replacing_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sess_test");
        std::fs::write(&path, b"original").unwrap();
        assert!(atomic_write(&path, &vec![0; MAX_SESSION_BYTES + 1]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len((MAX_SESSION_BYTES + 1) as u64)
            .unwrap();
        assert!(read_session_file(&path, MAX_SESSION_BYTES).is_err());
        // Represents a source that grows after the metadata check. No unbounded read occurs.
        assert!(read_session_bytes(std::io::repeat(0), 128).is_err());
        assert_eq!(read_session_bytes(&b"ok"[..], 128).unwrap(), b"ok");
    }

    #[test]
    fn native_handler_reuses_own_lock_but_rejects_another_threads_lock() {
        let dir = tempfile::tempdir().unwrap();
        let mut iso = RequestIsolate::new(
            std::sync::Arc::new(crate::default_registry()),
            phc_vm::ScriptCache::new(),
        );
        iso.session.save_path = dir.path().into();
        let id = "01234567890123456789012345678901";
        let owned = SessionLock::acquire(lock_key(&iso, id), Instant::now()).unwrap();
        assert!(handler_storage_lock(&iso, id).unwrap().is_none());
        drop(owned);
        let key = lock_key(&iso, id);
        let (tx, rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _lock = SessionLock::acquire(key, Instant::now()).unwrap();
            tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        rx.recv().unwrap();
        iso.limits.deadline = Some(Instant::now() + Duration::from_millis(20));
        assert!(handler_storage_lock(&iso, id).is_err());
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(handler_storage_lock(&iso, id).is_ok());
    }

    #[test]
    fn gc_skips_locked_expired_session_and_rechecks_freshness() {
        let dir = tempfile::tempdir().unwrap();
        let mut iso = RequestIsolate::new(
            std::sync::Arc::new(crate::default_registry()),
            phc_vm::ScriptCache::new(),
        );
        iso.session.save_path = dir.path().to_path_buf();
        let id = "01234567890123456789012345678901";
        let path = session_file(&iso, id);
        std::fs::write(&path, b"old").unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        let lock = SessionLock::acquire(lock_key(&iso, id), Instant::now()).unwrap();
        assert_eq!(gc(&iso), 0);
        assert!(path.exists());
        file.set_modified(SystemTime::now()).unwrap();
        drop(lock);
        assert_eq!(gc(&iso), 0, "refreshed session must survive");
        file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(gc(&iso), 1);
        assert!(!path.exists());
        assert!(dir.path().join(format!(".phc-lock-{id}")).exists());
    }

    #[test]
    fn failed_atomic_replace_removes_staging_and_preserves_original() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("sess_existing");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("original"), b"unchanged").unwrap();
        assert!(atomic_write(&destination, b"replacement").is_err());
        assert_eq!(
            std::fs::read(destination.join("original")).unwrap(),
            b"unchanged"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no staging leak"
        );
    }
    #[test]
    fn session_start_and_reset_replace_aliases_but_unset_clears_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let mut iso = RequestIsolate::new(
            std::sync::Arc::new(crate::default_registry()),
            phc_vm::ScriptCache::new(),
        );
        iso.session.save_path = dir.path().into();
        let outcome = iso.execute_source(
            r#"<?php
            $_SESSION = ['old'];
            $old =& $_SESSION;
            session_start();
            $current =& $_SESSION;
            $current['key'] = 1;
            session_unset();
            $cleared = $current;
            $current['key'] = 2;
            session_reset();
            echo json_encode([$old, $cleared, $current, $_SESSION]);
            session_destroy();
            "#,
            None,
        );
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
        assert_eq!(iso.take_output(), br#"[["old"],[],{"key":2},[]]"#);
    }

    #[test]
    fn shutdown_storage_failure_is_an_execution_failure_without_session_id_log() {
        let dir = tempfile::tempdir().unwrap();
        let mut iso = RequestIsolate::new(
            std::sync::Arc::new(crate::default_registry()),
            phc_vm::ScriptCache::new(),
        );
        iso.session.save_path = dir.path().to_path_buf();
        iso.display_errors = false;
        let outcome = iso.execute_source("<?php session_start(); $_SESSION['n']=1; mkdir(session_save_path().'/sess_'.session_id()); echo 'ok';", None);
        assert!(iso.request_failed);
        assert_eq!(outcome.exit_code, 255);
        assert!(outcome.fatal.is_some());
        assert_eq!(iso.response.status_code, 500);
        let id = iso.session.id.as_ref().unwrap();
        assert!(iso.diagnostics.iter().all(|d| !d.contains(id)));
    }
    #[test]
    fn regeneration_commits_before_cookie_transition_and_preserves_old_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("sessions");
        std::fs::create_dir(&storage).unwrap();
        let mut iso = RequestIsolate::new(
            std::sync::Arc::new(crate::default_registry()),
            phc_vm::ScriptCache::new(),
        );
        iso.display_errors = false;
        iso.session.save_path = storage.clone();
        assert!(open_session(&mut iso, None).unwrap());
        let first = iso.session.id.clone().unwrap();
        let mut ctx = CallContext::new(vec![PhpValue::Bool(true)], false, 1);
        assert_eq!(
            session_regenerate_id(&mut iso, &mut ctx).unwrap(),
            PhpValue::Bool(true)
        );
        let second = iso.session.id.clone().unwrap();
        assert_ne!(first, second);
        assert!(session_file(&iso, &second).is_file());
        assert_eq!(iso.response.cookies.last().unwrap().value, second);
        // A replacement cannot be persisted when the store path is a file.
        std::fs::rename(&storage, dir.path().join("saved")).unwrap();
        std::fs::write(&storage, b"blocked").unwrap();
        assert_eq!(
            session_regenerate_id(&mut iso, &mut ctx).unwrap(),
            PhpValue::Bool(false)
        );
        assert_eq!(iso.session.id.as_deref(), Some(second.as_str()));
        assert_eq!(iso.response.cookies.last().unwrap().value, second);
        assert!(
            dir.path()
                .join("saved")
                .join(format!("sess_{second}"))
                .is_file()
        );
    }
}
