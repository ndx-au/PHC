//! Turns an HTTP request into a configured [`RequestIsolate`], runs it, and collects the
//! response. Runs on a PHP pool thread (blocking).

use crate::config::{AppConfig, ExecMode, ip_in};
use crate::request::{RequestBody, RequestHead};
use phc_value::{ArrayKey, PhpArray, PhpValue, string_from_bytes};
use phc_vm::{ExtensionRegistry, RequestIsolate, ScriptCache, WarmState};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

#[cfg(feature = "ndx")]
use phc_ext::ndx::{BrokerClient, BrokerExecutor, NdxRequestContext};

pub use crate::request::RequestEnvelope as PhpJob;

/// Splits `a=1&b=2` at the `max`-th pair, matching PHP's `max_input_vars` truncation.
fn truncate_pairs(body: &[u8], max: usize) -> (&[u8], bool) {
    if max == 0 {
        return (&[], !body.is_empty());
    }
    let mut seen = 0;
    for (i, &c) in body.iter().enumerate() {
        if c == b'&' {
            seen += 1;
            if seen >= max {
                return (&body[..i], true);
            }
        }
    }
    (body, false)
}

fn parse_urlencoded(out: &mut PhpArray, body: &[u8], max_vars: usize, notes: &mut Vec<String>) {
    let (kept, truncated) = truncate_pairs(body, max_vars);
    if truncated {
        notes.push(format!("PHP Warning:  Unknown: Input variables exceeded {max_vars}. To increase the limit change max_input_vars"));
    }
    phc_ext::http::parse_query_into(out, kept);
}

fn client_basename(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()
}

fn add_file_entry(files: &mut PhpArray, field: &str, entry: [(&str, PhpValue); 6]) {
    let (base, rest) = match field.find('[') {
        Some(p) => (&field[..p], &field[p..]),
        None => (field, ""),
    };
    if base.is_empty() {
        return;
    }
    for (attr, value) in entry {
        phc_ext::http::insert_bracketed(files, &format!("{base}[{attr}]{rest}"), value);
    }
}

#[derive(Default)]
struct Materialized {
    post: PhpArray,
    files: PhpArray,
    notes: Vec<String>,
}

fn materialize(body: &RequestBody, max: usize, max_files: usize) -> Materialized {
    let mut out = Materialized::default();
    match body {
        RequestBody::Empty | RequestBody::Raw(_) => {}
        RequestBody::UrlEncoded(bytes) => {
            parse_urlencoded(&mut out.post, bytes, max, &mut out.notes);
        }
        RequestBody::Multipart(data) => {
            for field in data.fields.iter().take(max) {
                phc_ext::http::insert_bracketed(
                    &mut out.post,
                    &string_from_bytes(&field.name),
                    PhpValue::from_string(string_from_bytes(&field.value)),
                );
            }
            if data.vars_exceeded || data.fields.len() > max {
                out.notes.push(format!(
                    "PHP Warning:  Unknown: Input variables exceeded {max}"
                ));
            }
            if data.files_exceeded {
                out.notes.push(format!("PHP Warning:  Maximum number of allowable file uploads has been exceeded ({max_files})"));
            }
            for file in &data.files {
                add_file_entry(
                    &mut out.files,
                    &file.field,
                    [
                        ("name", s(client_basename(&file.filename))),
                        ("full_path", s(file.filename.clone())),
                        ("type", s(file.ctype.clone())),
                        ("tmp_name", s(file.tmp_name.clone())),
                        ("error", PhpValue::Int(file.error)),
                        ("size", PhpValue::Int(file.size)),
                    ],
                );
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn inspect_body(body: &RequestBody, max: usize) -> (String, String, Vec<String>) {
    let out = materialize(body, max, 2);
    let json = |a| PhpValue::from_array(a).to_json_value().to_string();
    (json(out.post), json(out.files), out.notes)
}

#[derive(Debug, Default)]
pub struct PhpResult {
    pub materialize_us: u64,
    pub execution_us: u64,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub diagnostics: Vec<String>,
    pub failed: bool,
}

struct Active {
    flag: std::sync::Weak<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "ndx")]
    wake: std::sync::Weak<tokio::sync::Notify>,
}

pub struct Engine {
    #[cfg(feature = "ndx")]
    broker: Option<Arc<BrokerClient>>,
    pub cfg: Arc<AppConfig>,
    registry: Arc<ExtensionRegistry>,
    pub cache: ScriptCache,
    warm: Option<Arc<WarmState>>,
    filesystem: phc_vm::sapi::SandboxPolicy,
    stopping: Arc<std::sync::atomic::AtomicBool>,
    active: Arc<std::sync::Mutex<Vec<Active>>>,
}

/// Client address and scheme after applying `trusted_proxies`.
pub fn effective_client(cfg: &AppConfig, head: &RequestHead) -> (Option<std::net::IpAddr>, bool) {
    let Some((peer, _)) = head.origin.endpoints() else {
        return (None, true);
    };
    let mut ip = peer.ip();
    let mut https = head.https;
    if !ip_in(&cfg.server.trusted_proxies, ip) {
        return (Some(ip), https);
    }
    if let Some(xff) = head.header("x-forwarded-for") {
        for hop in xff.rsplit(',') {
            let Ok(addr) = hop.trim().parse::<std::net::IpAddr>() else {
                break;
            };
            ip = addr;
            if !ip_in(&cfg.server.trusted_proxies, addr) {
                break;
            }
        }
    }
    if let Some(proto) = head.header("x-forwarded-proto") {
        https = proto.trim().eq_ignore_ascii_case("https");
    }
    (Some(ip), https)
}

fn s(v: impl Into<String>) -> PhpValue {
    PhpValue::from_string(v.into())
}

fn parse_cookies(header: &str) -> PhpArray {
    let mut out = PhpArray::new();
    for part in header.split(';') {
        let part = part.trim();
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if k.is_empty() {
            continue;
        }
        if !k.contains('[') && out.get(&ArrayKey::from_str_canonical(k)).is_some() {
            continue;
        }
        let val = PhpValue::from_string(string_from_bytes(&phc_ext::http::url_decode_bytes(
            v.trim().as_bytes(),
            false,
        )));
        phc_ext::http::insert_bracketed(&mut out, k, val);
    }
    out
}

impl Engine {
    pub fn new(cfg: Arc<AppConfig>) -> Result<Self, String> {
        Self::build(cfg, true)
    }

    pub(crate) fn build(cfg: Arc<AppConfig>, bootstrap: bool) -> Result<Self, String> {
        let registry = Arc::new(phc_ext::default_registry());
        let cache = ScriptCache::with_limits(
            (cfg.server.script_cache_mb as u64).saturating_mul(1024 * 1024),
            cfg.server.script_revalidate_ms,
        );
        let mut filesystem = phc_vm::sapi::SandboxPolicy::default();
        filesystem.allowed_roots = cfg.sandbox.allowed_roots.clone();
        filesystem
            .pin_roots()
            .map_err(|e| format!("cannot pin filesystem roots: {e}"))?;
        #[cfg(feature = "ndx")]
        let broker = if let Some(policy) = cfg.outbound().filter(|p| bootstrap && p.enabled()) {
            let executor = if cfg.server.is_supervised() {
                BrokerExecutor::worker().map_err(|e| e.to_string())?
            } else {
                BrokerExecutor::Server(
                    tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?,
                )
            };
            Some(Arc::new(BrokerClient {
                socket: policy.socket(),
                expected_broker_uid: policy.uid(),
                executor,
            }))
        } else {
            None
        };
        let mut engine = Self {
            #[cfg(feature = "ndx")]
            broker,
            cfg,
            registry,
            cache,
            warm: None,
            filesystem,
            stopping: Default::default(),
            active: Default::default(),
        };
        if bootstrap && engine.cfg.server.mode == ExecMode::Worker {
            let boot = Self {
                #[cfg(feature = "ndx")]
                broker: None,
                cfg: Arc::clone(&engine.cfg),
                registry: Arc::clone(&engine.registry),
                cache: engine.cache.clone(),
                warm: None,
                filesystem: engine.filesystem.clone(),
                stopping: Arc::clone(&engine.stopping),
                active: Arc::clone(&engine.active),
            };
            let stack = engine.cfg.server.php_stack_mb * 1024 * 1024;
            let warm = std::thread::Builder::new()
                .name("phc-bootstrap".into())
                .stack_size(stack)
                .spawn(move || boot.boot_worker())
                .map_err(|e| e.to_string())?
                .join()
                .map_err(|_| "worker bootstrap panicked".to_string())??;
            engine.warm = Some(Arc::new(warm));
        }
        std::fs::create_dir_all(engine.cfg.session_dir()).map_err(|e| {
            format!(
                "session save_path {}: {e}",
                engine.cfg.session_dir().display()
            )
        })?;
        Ok(engine)
    }

    pub fn stop(&self) {
        self.stopping
            .store(true, std::sync::atomic::Ordering::Release);
        if let Ok(active) = self.active.lock() {
            for request in active.iter() {
                if let Some(flag) = request.flag.upgrade() {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                #[cfg(feature = "ndx")]
                if let Some(wake) = request.wake.upgrade() {
                    wake.notify_one();
                }
            }
        }
    }

    pub fn is_warm(&self) -> bool {
        self.warm.is_some()
    }

    fn base_isolate(&self, https: bool, cache: &ScriptCache) -> RequestIsolate {
        let cfg = &self.cfg;
        let mut iso = RequestIsolate::new(Arc::clone(&self.registry), cache.clone());
        iso.is_cli = false;
        iso.display_errors = false;
        iso.limits.max_ticks = cfg.limits.max_ticks;
        iso.limits.max_call_depth = cfg.limits.max_call_depth;
        iso.limits.max_memory_bytes = cfg.limits.memory_mb * 1024 * 1024;
        iso.limits = iso
            .limits
            .clone()
            .with_timeout(Duration::from_secs(cfg.server.request_timeout_secs.max(1)))
            .with_stack(cfg.server.php_stack_mb.max(2) * 1024 * 1024);
        iso.sandbox = self.filesystem.clone();
        iso.sandbox.allow_proc_open = cfg.sandbox.allow_proc_open;
        iso.sandbox.allow_network = cfg.sandbox.allow_network;
        iso.sandbox.allow_file_databases = cfg.sandbox.allow_file_databases;
        iso.sandbox.env_allowlist = cfg.sandbox.env_allowlist.clone();
        iso.sandbox.env_overrides = cfg.sandbox.env.clone();
        iso.session.save_path = cfg.session_dir();
        iso.session.name = cfg.session.name.clone();
        iso.session.cookie_params.lifetime = cfg.session.cookie_lifetime;
        iso.session.cookie_params.httponly = cfg.session.cookie_httponly;
        iso.session.cookie_params.samesite = cfg.session.cookie_samesite.clone();
        iso.session.cookie_params.secure = cfg.session.cookie_secure.unwrap_or(https);
        iso.ini.insert(
            "session.gc_maxlifetime".into(),
            cfg.session.gc_maxlifetime.to_string(),
        );
        iso.ini.insert(
            "upload_tmp_dir".into(),
            cfg.upload_dir().display().to_string(),
        );
        iso.ini
            .insert("memory_limit".into(), format!("{}M", cfg.limits.memory_mb));
        iso.ini.insert(
            "max_execution_time".into(),
            cfg.server.request_timeout_secs.to_string(),
        );
        for (k, v) in &cfg.ini {
            iso.ini.insert(k.clone(), v.clone());
        }
        if let Some(v) = cfg.ini.get("display_errors") {
            iso.display_errors = matches!(
                v.to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes" | "stdout"
            );
        }
        if let Some(warm) = &self.warm {
            iso = iso.with_warm_state(warm);
        }
        iso
    }

    fn boot_worker(&self) -> Result<WarmState, String> {
        let mut iso = self.base_isolate(false, &self.cache);
        iso.capturing_declarations = true;
        iso.limits.deadline = Some(Instant::now() + Duration::from_secs(120));
        let mut files: Vec<PathBuf> = Vec::new();
        for dir in &self.cfg.worker.preload {
            match self.filesystem.check_path(dir) {
                Ok(root) => collect_php(&root, &mut files, 0),
                Err(error) => eprintln!("phc worker: not preloading {}: {error}", dir.display()),
            }
        }
        files.sort();
        files.retain(
            |f| match self.cache.load_or_parse_sandbox(f, &self.filesystem) {
                Ok(program) if declarations_only(&program.statements) => true,
                Ok(_) => {
                    eprintln!(
                        "phc worker: not preloading {} (has top-level side effects)",
                        f.display()
                    );
                    false
                }
                Err(e) => {
                    eprintln!("phc worker: not preloading {}: {e}", f.display());
                    false
                }
            },
        );
        let mut src = String::from("<?php\n");
        if let Some(b) = &self.cfg.worker.bootstrap {
            src.push_str(&format!(
                "require_once {};\n",
                php_quote(&b.display().to_string())
            ));
        }
        // Retry in passes so subclasses load after parents regardless of file order.
        let list: Vec<String> = files
            .iter()
            .map(|f| php_quote(&f.display().to_string()))
            .collect();
        src.push_str(&format!(
            "$__phc_pending = [{}];\n\
             do {{\n\
               $__phc_progress = false; $__phc_failed = [];\n\
               foreach ($__phc_pending as $__phc_f) {{\n\
                 try {{ require $__phc_f; $__phc_progress = true; }}\n\
                 catch (\\Throwable $__phc_e) {{ $__phc_failed[$__phc_f] = $__phc_e->getMessage(); }}\n\
               }}\n\
               $__phc_pending = array_keys($__phc_failed);\n\
             }} while ($__phc_progress && $__phc_pending);\n\
             foreach ($__phc_failed as $__phc_f => $__phc_m) {{ error_log('phc preload ' . $__phc_f . ': ' . $__phc_m); }}\n",
            list.join(", ")
        ));
        let entry = self.cfg.base_dir.join("phc-worker-boot.php");
        let outcome = iso.execute_source(&src, Some(entry));
        if let Some(fatal) = outcome.fatal.or(outcome.uncaught) {
            return Err(format!("worker bootstrap failed: {fatal}"));
        }
        for d in &iso.diagnostics {
            eprintln!("phc worker boot: {d}");
        }
        if iso
            .frames
            .first()
            .is_some_and(|frame| frame.vars.keys().any(|name| !name.starts_with("__phc_")))
            || !iso.static_vars.is_empty()
        {
            return Err("worker bootstrap must not retain globals or function static state; initialize request state in the entry script".into());
        }
        fn immutable(value: &PhpValue) -> bool {
            let mut pending = vec![value];
            while let Some(value) = pending.pop() {
                match value {
                    PhpValue::Object(_) | PhpValue::Closure(_) | PhpValue::Resource(_) => {
                        return false;
                    }
                    PhpValue::Array(a) => {
                        if a.reference_slots().next().is_some() {
                            return false;
                        }
                        pending.extend(a.values());
                    }
                    _ => {}
                }
            }
            true
        }
        if !iso.constants.values().all(immutable)
            || !iso.autoloaders.iter().all(|v| match v {
                PhpValue::String(_) => true,
                PhpValue::Array(a) => {
                    immutable(v)
                        && a.len() == 2
                        && a.values().all(|v| matches!(v, PhpValue::String(_)))
                }
                _ => false,
            })
        {
            return Err("worker bootstrap can retain immutable constants and named autoloaders only; register object/closure callbacks per request".into());
        }
        if iso.declared_classes.iter().any(|c| {
            !c.static_properties.values().all(immutable) || !c.constants.values().all(immutable)
        }) {
            return Err(
                "worker declarations cannot retain objects, resources or reference cells".into(),
            );
        }
        let mut warm = WarmState {
            constants: iso.constants.clone(),
            autoloaders: iso.autoloaders.clone(),
            ..Default::default()
        };
        for f in &iso.declared_functions {
            warm.functions
                .insert(f.name.to_ascii_lowercase(), f.clone());
        }
        for c in &iso.declared_classes {
            warm.classes.insert(c.name.to_ascii_lowercase(), c.clone());
        }
        eprintln!(
            "phc worker: warmed {} classes, {} functions from {} files",
            warm.classes.len(),
            warm.functions.len(),
            files.len()
        );
        Ok(warm)
    }

    fn server_vars(&self, job: &PhpJob, https: bool, client: Option<std::net::IpAddr>) -> PhpArray {
        let cfg = &self.cfg;
        let head = &job.head;
        let mut sv = PhpArray::new();
        let mut set = |k: &str, v: PhpValue| sv.insert(ArrayKey::from_str_canonical(k), v);
        for (name, value) in &head.headers {
            // Underscored names would collide with dash-normalized ones (spoofing), and
            // `Proxy:` must never become HTTP_PROXY (httpoxy).
            if name.contains('_') || name.eq_ignore_ascii_case("proxy") {
                continue;
            }
            let key = name.to_ascii_uppercase().replace('-', "_");
            #[cfg(feature = "ndx-ingress")]
            if key.starts_with("X_NDX_") || key.starts_with("PHC_NDX_") {
                continue;
            }
            let key = match key.as_str() {
                "CONTENT_TYPE" | "CONTENT_LENGTH" => key,
                _ => format!("HTTP_{key}"),
            };
            set(&key, s(value.clone()));
        }
        let host = head.header("host").unwrap_or("");
        let server_name = cfg.server.server_name.clone().unwrap_or_else(|| {
            if host.starts_with('[') {
                host.split(']')
                    .next()
                    .map(|h| format!("{h}]"))
                    .unwrap_or_default()
            } else {
                host.split(':').next().unwrap_or("").to_string()
            }
        });
        let docroot = cfg.server.document_root.display().to_string();
        let now = job
            .received_at
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        set(
            "SERVER_SOFTWARE",
            s(concat!("PHC/", env!("CARGO_PKG_VERSION"))),
        );
        set("SERVER_NAME", s(server_name));
        if let (Some((peer, local)), Some(client)) = (head.origin.endpoints(), client) {
            set("SERVER_ADDR", s(local.ip().to_string()));
            set("SERVER_PORT", s(local.port().to_string()));
            set("REMOTE_ADDR", s(client.to_string()));
            set("REMOTE_PORT", s(peer.port().to_string()));
        }
        set("DOCUMENT_ROOT", s(docroot.clone()));
        set("CONTEXT_DOCUMENT_ROOT", s(docroot));
        set("REQUEST_SCHEME", s(if https { "https" } else { "http" }));
        set("GATEWAY_INTERFACE", s("CGI/1.1"));
        set("SERVER_PROTOCOL", s(head.protocol.clone()));
        set("REQUEST_METHOD", s(head.method.clone()));
        set("QUERY_STRING", s(head.query.clone()));
        set("REQUEST_URI", s(head.request_uri()));
        set("SCRIPT_NAME", s(job.script_name.clone()));
        set("SCRIPT_FILENAME", s(job.script.display().to_string()));
        let mut php_self = job.script_name.clone();
        if let Some(pi) = &job.path_info {
            set("PATH_INFO", s(pi.clone()));
            set(
                "PATH_TRANSLATED",
                s(format!("{}{pi}", cfg.server.document_root.display())),
            );
            php_self.push_str(pi);
        }
        set("PHP_SELF", s(php_self));
        if https {
            set("HTTPS", s("on"));
        }
        #[cfg(feature = "ndx-ingress")]
        if let crate::request::RequestOrigin::Ndx { verified } = &head.origin {
            for (name, value) in verified.fields() {
                set(&format!("PHC_NDX_{}", name.to_ascii_uppercase()), s(value));
            }
            set(
                "PHC_NDX_CONSEQUENCE",
                s(verified.service.consequence.to_string()),
            );
            set(
                "PHC_NDX_EXPIRES_AT",
                s(verified.peer.expires_at.to_string()),
            );
        }
        set("PHC_REQUEST_ID", s(job.request_id.clone()));
        set("REQUEST_TIME_FLOAT", PhpValue::Float(now.as_secs_f64()));
        set("REQUEST_TIME", PhpValue::Int(now.as_secs() as i64));
        sv
    }

    /// Runs one request to completion. Never panics on PHP errors; the caller still wraps it
    /// in `catch_unwind` so an engine bug only fails this request.
    pub fn execute(&self, job: PhpJob) -> PhpResult {
        self.execute_cached(job, &self.cache)
    }
    pub(crate) fn execute_cached(&self, job: PhpJob, cache: &ScriptCache) -> PhpResult {
        if self.stopping.load(std::sync::atomic::Ordering::Acquire) {
            return PhpResult {
                status: 503,
                failed: true,
                ..Default::default()
            };
        }
        if let Ok(mut active) = self.active.lock() {
            active.retain(|w| w.flag.strong_count() > 0);
            active.push(Active {
                flag: Arc::downgrade(&job.cancelled),
                #[cfg(feature = "ndx")]
                wake: Arc::downgrade(&job.wake),
            });
        }

        if Instant::now() >= job.deadline
            || self.stopping.load(std::sync::atomic::Ordering::Acquire)
            || job.cancelled.load(std::sync::atomic::Ordering::Relaxed)
        {
            return PhpResult {
                status: 504,
                failed: true,
                ..Default::default()
            };
        }
        let (client, https) = effective_client(&self.cfg, &job.head);
        let mut iso = self.base_isolate(https, cache);
        iso.limits.deadline = Some(job.deadline);
        iso.limits.cancelled = Arc::clone(&job.cancelled);
        #[cfg(feature = "ndx")]
        if let (Some(policy), Some(client)) = (self.cfg.outbound(), &self.broker) {
            iso.set_service(Arc::new(NdxRequestContext {
                policy: policy.clone(),
                client: client.clone(),
                server_deadline: job.deadline,
                cancel: job.wake.clone(),
            }));
        }
        #[cfg(feature = "ndx-ingress")]
        if let crate::request::RequestOrigin::Ndx { verified } = &job.head.origin {
            iso.set_service(Arc::new(verified.as_ref().clone()));
        }
        let started = Instant::now();
        let input = materialize(
            &job.body,
            self.cfg.server.max_input_vars,
            self.cfg.server.max_file_uploads,
        );
        iso.diagnostics.extend(input.notes);
        let server = self.server_vars(&job, https, client);
        let mut get = PhpArray::new();
        parse_urlencoded(
            &mut get,
            job.head.query.as_bytes(),
            self.cfg.server.max_input_vars,
            &mut Vec::new(),
        );
        let cookie = job
            .head
            .header("cookie")
            .map(parse_cookies)
            .unwrap_or_default();
        let mut request = get.clone();
        for (k, v) in input.post.iter() {
            request.insert(k.clone(), v.clone());
        }
        iso.superglobals
            .insert("_SERVER".into(), PhpValue::from_array(server));
        iso.superglobals
            .insert("_GET".into(), PhpValue::from_array(get));
        iso.superglobals
            .insert("_POST".into(), PhpValue::from_array(input.post));
        iso.superglobals
            .insert("_COOKIE".into(), PhpValue::from_array(cookie));
        iso.superglobals
            .insert("_FILES".into(), PhpValue::from_array(input.files));
        iso.superglobals
            .insert("_REQUEST".into(), PhpValue::from_array(request));
        match job.body {
            RequestBody::Raw(bytes) | RequestBody::UrlEncoded(bytes) => {
                iso.raw_body = Arc::new(bytes.into())
            }
            RequestBody::Multipart(data) => drop(data),
            RequestBody::Empty => {}
        }
        for upload in &job.uploads {
            if iso.sandbox.grant_upload_read(upload).is_err() {
                return PhpResult {
                    status: 500,
                    failed: true,
                    ..Default::default()
                };
            }
        }
        iso.ext_state
            .get_mut::<phc_ext::fs::UploadedFiles>()
            .paths
            .extend(job.uploads);

        let materialize_us = started.elapsed().as_micros() as u64;
        let run = Instant::now();
        let outcome = iso.execute_main(&job.script);
        let failed = outcome.fatal.is_some() || outcome.uncaught.is_some() || iso.request_failed;
        let body = iso.take_output();
        let mut headers = std::mem::take(&mut iso.response.headers);
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("Content-Type".into(), "text/html; charset=UTF-8".into()));
        }
        for c in &iso.response.cookies {
            headers.push(("Set-Cookie".into(), phc_ext::http::cookie_header(c)));
        }
        let mut status = iso.response.status_code;
        if std::time::Instant::now() >= job.deadline {
            status = 504;
        }
        if !(100..=999).contains(&status) {
            status = 500;
        }
        PhpResult {
            materialize_us,
            execution_us: run.elapsed().as_micros() as u64,
            status,
            headers,
            body,
            diagnostics: std::mem::take(&mut iso.diagnostics),
            failed,
        }
    }
}

/// True when a file only declares things (classes, functions, constants, imports), so
/// including it at boot cannot start sessions, open connections, or emit output.
fn declarations_only(stmts: &[phc_syntax::Stmt]) -> bool {
    use phc_syntax::Stmt;
    stmts.iter().all(|s| match s {
        Stmt::ClassDecl { .. }
        | Stmt::FunctionDecl { .. }
        | Stmt::Use { .. }
        | Stmt::ConstDecl { .. }
        | Stmt::Noop => true,
        Stmt::InlineHtml(h) => h.trim().is_empty(),
        Stmt::Declare { body, .. } => body.as_deref().is_none_or(declarations_only),
        Stmt::Namespace { body, .. } => body.as_deref().is_none_or(declarations_only),
        Stmt::Block(b) => declarations_only(b),
        _ => false,
    })
}

fn php_quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn collect_php(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 32 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            collect_php(&p, out, depth + 1);
        } else if ft.is_file() && p.extension().is_some_and(|e| e == "php") {
            out.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(peer: &str, headers: &[(&str, &str)]) -> RequestHead {
        RequestHead {
            method: "GET".into(),
            path: "/".into(),
            query: String::new(),
            protocol: "HTTP/1.1".into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            origin: crate::request::RequestOrigin::Http {
                peer: peer.parse().unwrap(),
                local: "127.0.0.1:8080".parse().unwrap(),
            },
            https: false,
        }
    }

    #[test]
    fn forwarded_headers_only_from_trusted_proxies() {
        let cfg = AppConfig::default();
        let spoof = head(
            "203.0.113.9:5000",
            &[
                ("X-Forwarded-For", "1.2.3.4"),
                ("X-Forwarded-Proto", "https"),
            ],
        );
        assert_eq!(
            effective_client(&cfg, &spoof),
            (Some("203.0.113.9".parse().unwrap()), false)
        );
        let proxied = head(
            "127.0.0.1:5000",
            &[
                ("X-Forwarded-For", "1.2.3.4, 198.51.100.7"),
                ("X-Forwarded-Proto", "https"),
            ],
        );
        assert_eq!(
            effective_client(&cfg, &proxied),
            (Some("198.51.100.7".parse().unwrap()), true)
        );
    }

    #[test]
    fn cookies_first_wins_and_decode() {
        let c = parse_cookies("a=1; b=x%20y; a=2; arr[k]=v");
        let json = serde_json::to_string(&PhpValue::from_array(c).to_json_value()).unwrap();
        assert_eq!(json, "{\"a\":\"1\",\"b\":\"x y\",\"arr\":{\"k\":\"v\"}}");
    }
}
