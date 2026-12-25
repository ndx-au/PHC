//! Outbound network: `curl_*`, `fsockopen`, and URL reads. All of it is gated by
//! `SandboxPolicy::allow_network`; a denied call fails the way PHP fails on an unreachable host.

use crate::fs::{Stream, StreamKind};
use crate::{NativeResult, arg_int, arg_str, arr_val, bytes_val, str_val};
use phc_value::{ObjectId, PhpArray, PhpValue, ResourceId};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate, VmSignal};
use std::any::Any;
use std::io::{BufReader, Read};
use std::time::Duration;

const DENIED: &str =
    "network access is disabled by the PHC sandbox (set allow_network in phc.toml)";

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_class(ClassDef::new("CurlHandle"));
    reg.register_class(ClassDef::new("CurlMultiHandle"));
    for (name, val) in [
        ("CURLM_OK", 0i64),
        ("CURLM_BAD_HANDLE", 1),
        ("CURLM_BAD_EASY_HANDLE", 2),
        ("CURLM_OUT_OF_MEMORY", 3),
        ("CURLM_INTERNAL_ERROR", 4),
        ("CURLMSG_DONE", 1),
        ("CURLE_OK", 0),
        ("CURLE_COULDNT_CONNECT", 7),
        ("CURLE_OPERATION_TIMEDOUT", 28),
        ("CURLOPT_WRITEFUNCTION", 20011),
        ("CURLOPT_HEADERFUNCTION", 20079),
        ("CURLOPT_TIMEOUT_MS", 155),
        ("CURLOPT_CONNECTTIMEOUT_MS", 156),
        ("CURLOPT_SSL_VERIFYPEER", 64),
        ("CURLOPT_SSL_VERIFYHOST", 81),
        ("CURLOPT_HTTP_VERSION", 84),
        ("CURLOPT_PROXY", 10004),
    ] {
        reg.register_constant(name, PhpValue::Int(val));
    }
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("curl_init", curl_init),
        ("curl_setopt", curl_setopt),
        ("curl_setopt_array", curl_setopt_array),
        ("curl_exec", curl_exec),
        ("curl_getinfo", curl_getinfo),
        ("curl_error", curl_error),
        ("curl_errno", curl_errno),
        ("curl_close", curl_close),
        ("curl_reset", curl_reset),
        ("curl_version", curl_version),
        ("curl_multi_init", curl_multi_init),
        ("curl_multi_add_handle", curl_multi_add_handle),
        ("curl_multi_remove_handle", curl_multi_remove_handle),
        ("curl_multi_exec", curl_multi_exec),
        ("curl_multi_getcontent", curl_multi_getcontent),
        ("curl_multi_info_read", curl_multi_info_read),
        ("curl_multi_errno", curl_multi_errno),
        ("curl_multi_strerror", curl_multi_strerror),
        ("curl_multi_close", curl_multi_close),
        ("fsockopen", fsockopen),
        ("stream_socket_client", stream_socket_client),
        ("stream_socket_enable_crypto", stream_socket_enable_crypto),
    ];
    for (name, f) in fns {
        reg.register_function(name, *f);
    }
}

#[derive(Default)]
pub struct CurlState {
    url: String,
    method: Option<String>,
    headers: Vec<String>,
    body: Option<Vec<u8>>,
    return_transfer: bool,
    include_header: bool,
    nobody: bool,
    timeout: Option<u64>,
    connect_timeout: Option<u64>,
    timeout_ms: Option<u64>,
    connect_timeout_ms: Option<u64>,
    userpwd: Option<String>,
    follow: bool,
    max_redirs: u32,
    user_agent: Option<String>,
    write_function: Option<PhpValue>,
    header_function: Option<PhpValue>,
    last_content: Option<Vec<u8>>,
    http_code: i64,
    content_type: Option<String>,
    effective_url: String,
    error: String,
    errno: i64,
}

impl PhpResource for CurlState {
    fn estimated_bytes(&self) -> usize {
        self.body.as_ref().map_or(0, Vec::capacity)
            + self.url.len()
            + self.headers.iter().map(String::len).sum::<usize>()
    }
    fn resource_type(&self) -> &'static str {
        "curl"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn handle(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    fname: &str,
) -> Result<ResourceId, VmSignal> {
    if let Some(PhpValue::Object(id)) = ctx.arg(0)
        && let Some(rid) = iso.object_resource(*id)
        && iso.resources.get_downcast::<CurlState>(rid).is_some()
    {
        return Ok(rid);
    }
    Err(iso.throw_error(
        "TypeError",
        &format!("{fname}(): Argument #1 ($handle) must be of type CurlHandle"),
    ))
}

fn curl_init(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let url = match ctx.arg(0) {
        None | Some(PhpValue::Null) => String::new(),
        Some(_) => arg_str(iso, ctx, 0)?,
    };
    let rid = iso.resources.insert(CurlState {
        url,
        max_redirs: 20,
        ..Default::default()
    });
    let id: ObjectId = iso.create_object("curlhandle")?;
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    Ok(PhpValue::Object(id))
}

fn set_opt(
    iso: &mut RequestIsolate,
    rid: ResourceId,
    opt: i64,
    v: &PhpValue,
) -> Result<bool, VmSignal> {
    let body = match (opt, v) {
        (10015, PhpValue::Array(_)) => {
            let (q, _) =
                iso.call_function_named("http_build_query", vec![v.clone()], Default::default())?;
            Some(iso.to_bytes_string(&q)?.into_bytes())
        }
        (10015, other) => Some(iso.to_bytes_string(other)?.into_bytes()),
        _ => None,
    };
    let headers: Option<Vec<String>> = match (opt, v) {
        (10023, PhpValue::Array(a)) => Some(a.values().map(PhpValue::to_php_string).collect()),
        _ => None,
    };
    let Some(st) = iso.resources.get_downcast_mut::<CurlState>(rid) else {
        return Ok(false);
    };
    match opt {
        10002 => st.url = v.to_php_string(),
        19913 => st.return_transfer = v.to_bool(),
        47 => {
            if v.to_bool() {
                st.method = Some("POST".into());
            }
        }
        80 => {
            if v.to_bool() {
                st.method = Some("GET".into());
            }
        }
        10015 => {
            st.body = body;
            if st.method.is_none() {
                st.method = Some("POST".into());
            }
        }
        10023 => st.headers = headers.unwrap_or_default(),
        13 => st.timeout = Some(v.to_int().max(0) as u64),
        78 => st.connect_timeout = Some(v.to_int().max(0) as u64),
        10036 => st.method = Some(v.to_php_string().to_ascii_uppercase()),
        10005 => st.userpwd = Some(v.to_php_string()),
        52 => st.follow = v.to_bool(),
        68 => st.max_redirs = v.to_int().clamp(0, 50) as u32,
        42 => st.include_header = v.to_bool(),
        44 => st.nobody = v.to_bool(),
        10018 => st.user_agent = Some(v.to_php_string()),
        155 => st.timeout_ms = Some(v.to_int().max(0) as u64),
        156 => st.connect_timeout_ms = Some(v.to_int().max(0) as u64),
        // The adapter always verifies the TLS peer and host.
        64 => return Ok(v.to_bool()),
        81 => return Ok(v.to_int() == 2),
        20011 => st.write_function = Some(v.clone()),
        20079 => st.header_function = Some(v.clone()),
        _ => return Ok(false),
    }
    Ok(true)
}

fn curl_setopt(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let rid = handle(iso, ctx, "curl_setopt")?;
    let opt = arg_int(ctx, 1, 0);
    let v = ctx.arg_or_null(2);
    Ok(PhpValue::Bool(set_opt(iso, rid, opt, &v)?))
}

fn curl_setopt_array(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let rid = handle(iso, ctx, "curl_setopt_array")?;
    let opts = crate::arg_array(iso, ctx, 1, "curl_setopt_array")?;
    for (k, v) in opts.iter() {
        let phc_value::ArrayKey::Int(o) = k else {
            return Ok(PhpValue::Bool(false));
        };
        if !set_opt(iso, rid, o, v)? {
            return Ok(PhpValue::Bool(false));
        }
    }
    Ok(PhpValue::Bool(true))
}

struct HttpResult {
    code: i64,
    content_type: Option<String>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    url: String,
}

#[allow(clippy::too_many_arguments)] // Explicit HTTP adapter options and host resource budget.
fn perform(
    method: &str,
    url: &str,
    headers: &[String],
    body: Option<&[u8]>,
    timeout: Option<u64>,
    connect_timeout: Option<u64>,
    redirects: u32,
    max_bytes: usize,
    deadline: Option<std::time::Instant>,
) -> Result<HttpResult, String> {
    let remaining = deadline.map(|d| d.saturating_duration_since(std::time::Instant::now()));
    if remaining.is_some_and(|r| r.is_zero()) {
        return Err("request deadline exceeded".into());
    }
    let requested = Duration::from_secs(timeout.filter(|t| *t > 0).unwrap_or(30));
    let overall = remaining.map_or(requested, |r| r.min(requested));
    let connect =
        Duration::from_secs(connect_timeout.filter(|t| *t > 0).unwrap_or(10)).min(overall);
    let b = ureq::AgentBuilder::new()
        .redirects(redirects)
        .timeout(overall)
        .timeout_connect(connect);
    let agent = b.build();
    let mut req = agent.request(method, url);
    for h in headers {
        if let Some((k, v)) = h.split_once(':') {
            req = req.set(k.trim(), v.trim());
        }
    }
    let resp = match body {
        Some(b) => req.send_bytes(b),
        None => req.call(),
    };
    let resp = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return Err(e.to_string()),
    };
    let code = resp.status() as i64;
    let content_type = resp.header("content-type").map(str::to_string);
    let url = resp.get_url().to_string();
    let headers: Vec<(String, String)> = resp
        .headers_names()
        .into_iter()
        .filter_map(|n| resp.header(&n).map(|v| (n.clone(), v.to_string())))
        .collect();
    let mut out = Vec::new();
    resp.into_reader()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() > max_bytes {
        return Err("HTTP response exceeds memory budget".into());
    }
    Ok(HttpResult {
        code,
        content_type,
        headers,
        body: out,
        url,
    })
}

fn curl_exec(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let rid = handle(iso, ctx, "curl_exec")?;
    let allow = iso.sandbox.allow_network;
    let max = iso.remaining_memory() / 8;
    let deadline = iso.limits.deadline;
    let Some(st) = iso.resources.get_downcast_mut::<CurlState>(rid) else {
        return Ok(PhpValue::Bool(false));
    };
    if !allow {
        st.errno = 7;
        st.error = format!("Failed to connect: {DENIED}");
        st.http_code = 0;
        return Ok(PhpValue::Bool(false));
    }
    // Only multi execution drives callbacks. Reject before sending a request.
    if st.write_function.is_some() || st.header_function.is_some() {
        st.errno = 4;
        st.error = "Callbacks require curl_multi_exec".into();
        st.http_code = 0;
        return Ok(PhpValue::Bool(false));
    }
    let mut headers = st.headers.clone();
    if let Some(up) = &st.userpwd {
        use base64::Engine;
        headers.push(format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode(up)
        ));
    }
    if let Some(ua) = &st.user_agent {
        headers.push(format!("User-Agent: {ua}"));
    }
    if st.body.is_some()
        && !headers
            .iter()
            .any(|h| h.to_ascii_lowercase().starts_with("content-type:"))
    {
        headers.push("Content-Type: application/x-www-form-urlencoded".into());
    }
    let method = if st.nobody {
        "HEAD".to_string()
    } else {
        st.method.clone().unwrap_or_else(|| "GET".into())
    };
    let redirects = if st.follow { st.max_redirs } else { 0 };
    let result = perform(
        &method,
        &st.url,
        &headers,
        st.body.as_deref(),
        st.timeout
            .or_else(|| st.timeout_ms.map(|ms| ms.div_ceil(1000))),
        st.connect_timeout
            .or_else(|| st.connect_timeout_ms.map(|ms| ms.div_ceil(1000))),
        redirects,
        max,
        deadline,
    );
    let (rt, inc) = (st.return_transfer, st.include_header);
    let payload = match result {
        Ok(r) => {
            st.http_code = r.code;
            st.content_type = r.content_type;
            st.effective_url = r.url;
            st.errno = 0;
            st.error.clear();
            let mut payload = Vec::new();
            if inc {
                payload.extend_from_slice(format!("HTTP/1.1 {}\r\n", r.code).as_bytes());
                for (k, v) in &r.headers {
                    payload.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
                }
                payload.extend_from_slice(b"\r\n");
            }
            payload.extend_from_slice(&r.body);
            payload
        }
        Err(e) => {
            st.errno = 6;
            st.error = e;
            st.http_code = 0;
            return Ok(PhpValue::Bool(false));
        }
    };
    if rt {
        Ok(bytes_val(&payload))
    } else {
        iso.output.write_bytes(&payload);
        Ok(PhpValue::Bool(true))
    }
}

fn curl_getinfo(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let rid = handle(iso, ctx, "curl_getinfo")?;
    let opt = ctx.arg(1).map(PhpValue::to_int);
    let Some(st) = iso.resources.get_downcast::<CurlState>(rid) else {
        return Ok(PhpValue::Bool(false));
    };
    let ct = st
        .content_type
        .clone()
        .map(str_val)
        .unwrap_or(PhpValue::Null);
    Ok(match opt {
        Some(2_097_154) => PhpValue::Int(st.http_code),
        Some(1_048_594) => ct,
        Some(1_048_577) => str_val(&st.effective_url),
        Some(_) => PhpValue::Bool(false),
        None => {
            let mut a = PhpArray::new();
            a.insert(
                "url",
                str_val(if st.effective_url.is_empty() {
                    &st.url
                } else {
                    &st.effective_url
                }),
            );
            a.insert("content_type", ct);
            a.insert("http_code", PhpValue::Int(st.http_code));
            arr_val(a)
        }
    })
}

fn curl_error(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let rid = handle(iso, ctx, "curl_error")?;
    Ok(str_val(
        iso.resources
            .get_downcast::<CurlState>(rid)
            .map(|s| s.error.clone())
            .unwrap_or_default(),
    ))
}

fn curl_errno(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let rid = handle(iso, ctx, "curl_errno")?;
    Ok(PhpValue::Int(
        iso.resources
            .get_downcast::<CurlState>(rid)
            .map(|s| s.errno)
            .unwrap_or(0),
    ))
}

fn curl_close(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    // PHP 8 handles are objects. The last reference releases the handle.
    handle(iso, ctx, "curl_close")?;
    Ok(PhpValue::Null)
}

fn curl_reset(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let rid = handle(iso, ctx, "curl_reset")?;
    if let Some(st) = iso.resources.get_downcast_mut::<CurlState>(rid) {
        *st = CurlState {
            max_redirs: 20,
            ..Default::default()
        };
    }
    Ok(PhpValue::Null)
}

fn curl_version(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let mut a = PhpArray::new();
    a.insert("version", str_val("phc-ureq"));
    // PHC does not link libcurl. Do not claim a libcurl release number.
    a.insert("version_number", PhpValue::Int(0));
    a.insert("features", PhpValue::Int(4)); // CURL_VERSION_SSL: ureq uses rustls.
    a.insert(
        "protocols",
        arr_val(PhpArray::from_vec(vec![str_val("http"), str_val("https")])),
    );
    a.insert("ssl_version", str_val("rustls"));
    Ok(arr_val(a))
}

/// `file_get_contents('https://...')`.
pub fn fetch_url_contents(iso: &mut RequestIsolate, url: &str) -> NativeResult {
    if iso.ini_get("allow_url_fopen").is_some_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "" | "0" | "off" | "false"
        )
    }) {
        iso.warn("file_get_contents(): HTTP URL wrapper is disabled by allow_url_fopen")?;
        return Ok(PhpValue::Bool(false));
    }
    if !iso.sandbox.allow_network {
        iso.warn(&format!(
            "file_get_contents({url}): Failed to open stream: {DENIED}"
        ))?;
        return Ok(PhpValue::Bool(false));
    }
    match perform(
        "GET",
        url,
        &[],
        None,
        Some(30),
        Some(10),
        5,
        iso.remaining_memory() / 8,
        iso.limits.deadline,
    ) {
        Ok(r) if r.code < 400 => Ok(bytes_val(&r.body)),
        Ok(r) => {
            iso.warn(&format!(
                "file_get_contents({url}): Failed to open stream: HTTP request failed! HTTP/1.1 {}",
                r.code
            ))?;
            Ok(PhpValue::Bool(false))
        }
        Err(e) => {
            iso.warn(&format!(
                "file_get_contents({url}): Failed to open stream: {e}"
            ))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn connect_tcp(
    iso: &mut RequestIsolate,
    target: &str,
    port: i64,
    timeout: f64,
    ctx: &mut CallContext,
    errno_idx: usize,
    fname: &str,
) -> NativeResult {
    let set_err = |ctx: &mut CallContext, code: i64, msg: &str| {
        if ctx.len() > errno_idx {
            ctx.set_out_arg(errno_idx, PhpValue::Int(code));
        }
        if ctx.len() > errno_idx + 1 {
            ctx.set_out_arg(errno_idx + 1, str_val(msg));
        }
    };
    if !iso.sandbox.allow_network {
        set_err(ctx, 13, DENIED);
        iso.warn(&format!(
            "{fname}(): Unable to connect to {target}:{port} ({DENIED})"
        ))?;
        return Ok(PhpValue::Bool(false));
    }
    let (scheme, host) = match target.split_once("://") {
        Some((s, h)) => (s, h),
        None => ("tcp", target),
    };
    if scheme != "tcp" {
        let msg = format!("{scheme}:// sockets are not supported by PHC; use curl for TLS");
        set_err(ctx, 95, &msg);
        iso.warn(&format!(
            "{fname}(): Unable to connect to {target}:{port} ({msg})"
        ))?;
        return Ok(PhpValue::Bool(false));
    }
    use std::net::ToSocketAddrs;
    let addrs = (host, port as u16)
        .to_socket_addrs()
        .map(|a| a.collect::<Vec<_>>())
        .unwrap_or_default();
    let to = Duration::from_secs_f64(if timeout > 0.0 {
        timeout.min(60.0)
    } else {
        30.0
    });
    for addr in addrs {
        let to = iso.limits.deadline.map_or(to, |d| {
            to.min(d.saturating_duration_since(std::time::Instant::now()))
        });
        if to.is_zero() {
            break;
        }
        if let Ok(s) = std::net::TcpStream::connect_timeout(&addr, to) {
            let _ = s.set_read_timeout(Some(to));
            let _ = s.set_write_timeout(Some(to));
            set_err(ctx, 0, "");
            let id = iso.resources.insert(Stream {
                kind: StreamKind::Tcp(BufReader::new(s)),
                eof: false,
                uri: format!("{target}:{port}"),
                mode: "r+".into(),
            });
            return Ok(PhpValue::Resource(id));
        }
    }
    set_err(ctx, 111, "Connection refused");
    iso.warn(&format!(
        "{fname}(): Unable to connect to {target}:{port} (Connection refused)"
    ))?;
    Ok(PhpValue::Bool(false))
}

fn fsockopen(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let host = arg_str(iso, ctx, 0)?;
    let port = arg_int(ctx, 1, -1);
    let timeout = crate::arg_float(ctx, 4, 30.0);
    connect_tcp(iso, &host, port, timeout, ctx, 2, "fsockopen")
}

fn stream_socket_client(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let remote = arg_str(iso, ctx, 0)?;
    let (host, port) = match remote.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().unwrap_or(0)),
        None => (remote.clone(), 0),
    };
    let timeout = crate::arg_float(ctx, 3, 30.0);
    connect_tcp(iso, &host, port, timeout, ctx, 1, "stream_socket_client")
}

fn stream_socket_enable_crypto(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    iso.warn("stream_socket_enable_crypto(): TLS upgrade of raw sockets is not supported by PHC; use curl")?;
    Ok(PhpValue::Bool(false))
}

#[derive(Default)]
struct CurlMultiState {
    handles: Vec<(ObjectId, ResourceId)>,
    results: std::collections::VecDeque<(ObjectId, i64)>,
    executed: bool,
    errno: i64,
}

impl PhpResource for CurlMultiState {
    fn estimated_bytes(&self) -> usize {
        self.handles.len() * 16 + self.results.len() * 16
    }
    fn resource_type(&self) -> &'static str {
        "curl_multi"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn multi_handle(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    fname: &str,
) -> Result<ResourceId, VmSignal> {
    if let Some(PhpValue::Object(id)) = ctx.arg(0)
        && let Some(rid) = iso.object_resource(*id)
        && iso.resources.get_downcast::<CurlMultiState>(rid).is_some()
    {
        return Ok(rid);
    }
    Err(iso.throw_error(
        "TypeError",
        &format!("{fname}(): Argument #1 ($multi_handle) must be of type CurlMultiHandle"),
    ))
}

fn curl_multi_init(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let rid = iso.resources.insert(CurlMultiState::default());
    let id: ObjectId = iso.create_object("curlmultihandle")?;
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    Ok(PhpValue::Object(id))
}

fn curl_multi_add_handle(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mrid = multi_handle(iso, ctx, "curl_multi_add_handle")?;
    let Some(PhpValue::Object(ch_obj)) = ctx.arg(1).cloned() else {
        return Ok(PhpValue::Int(2)); // CURLM_BAD_EASY_HANDLE
    };
    let Some(ch_rid) = iso.object_resource(ch_obj) else {
        return Ok(PhpValue::Int(2));
    };
    if iso.resources.get_downcast::<CurlState>(ch_rid).is_none() {
        return Ok(PhpValue::Int(2));
    }
    if let Some(ms) = iso.resources.get_downcast_mut::<CurlMultiState>(mrid) {
        if !ms.handles.iter().any(|(_, r)| *r == ch_rid) {
            ms.handles.push((ch_obj, ch_rid));
        }
        ms.executed = false;
        ms.errno = 0;
    }
    Ok(PhpValue::Int(0))
}

fn curl_multi_remove_handle(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mrid = multi_handle(iso, ctx, "curl_multi_remove_handle")?;
    let Some(PhpValue::Object(ch_obj)) = ctx.arg(1).cloned() else {
        return Ok(PhpValue::Int(2));
    };
    let Some(ch_rid) = iso.object_resource(ch_obj) else {
        return Ok(PhpValue::Int(2));
    };
    if let Some(ms) = iso.resources.get_downcast_mut::<CurlMultiState>(mrid) {
        ms.handles.retain(|(_, r)| *r != ch_rid);
        ms.errno = 0;
    }
    Ok(PhpValue::Int(0))
}

struct MultiJob {
    obj: ObjectId,
    rid: ResourceId,
    method: String,
    url: String,
    headers: Vec<String>,
    body: Option<Vec<u8>>,
    timeout: Option<u64>,
    connect_timeout: Option<u64>,
    redirects: u32,
}

fn curl_multi_exec(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mrid = multi_handle(iso, ctx, "curl_multi_exec")?;
    let allow = iso.sandbox.allow_network;
    let max_bytes = iso.remaining_memory() / 8;
    let deadline = iso.limits.deadline;

    let (already_executed, pairs) = {
        let Some(ms) = iso.resources.get_downcast::<CurlMultiState>(mrid) else {
            return Ok(PhpValue::Int(1));
        };
        (ms.executed, ms.handles.clone())
    };

    if already_executed || pairs.is_empty() {
        ctx.set_out_arg(1, PhpValue::Int(0));
        return Ok(PhpValue::Int(0));
    }

    if !allow {
        let mut results = Vec::with_capacity(pairs.len());
        for (ch_obj, ch_rid) in &pairs {
            if let Some(st) = iso.resources.get_downcast_mut::<CurlState>(*ch_rid) {
                st.errno = 7;
                st.error = format!("Failed to connect: {DENIED}");
                st.http_code = 0;
                st.last_content = None;
            }
            results.push((*ch_obj, 7i64));
        }
        if let Some(ms) = iso.resources.get_downcast_mut::<CurlMultiState>(mrid) {
            ms.executed = true;
            ms.errno = 0;
            for r in results {
                ms.results.push_back(r);
            }
        }
        ctx.set_out_arg(1, PhpValue::Int(0));
        return Ok(PhpValue::Int(0));
    }

    let mut jobs = Vec::with_capacity(pairs.len());
    for (ch_obj, ch_rid) in &pairs {
        if let Some(st) = iso.resources.get_downcast::<CurlState>(*ch_rid) {
            let mut headers = st.headers.clone();
            if let Some(ua) = &st.user_agent {
                headers.push(format!("User-Agent: {ua}"));
            }
            if let Some(up) = &st.userpwd {
                use base64::Engine;
                let tok = base64::engine::general_purpose::STANDARD.encode(up.as_bytes());
                headers.push(format!("Authorization: Basic {tok}"));
            }
            let method = if st.nobody {
                "HEAD".to_string()
            } else {
                st.method.clone().unwrap_or_else(|| "GET".to_string())
            };
            let timeout = st
                .timeout
                .or_else(|| st.timeout_ms.map(|ms| ms.div_ceil(1000)));
            let connect_timeout = st
                .connect_timeout
                .or_else(|| st.connect_timeout_ms.map(|ms| ms.div_ceil(1000)));
            let redirects = if st.follow { st.max_redirs } else { 0 };
            jobs.push(MultiJob {
                obj: *ch_obj,
                rid: *ch_rid,
                method,
                url: st.url.clone(),
                headers,
                body: st.body.clone(),
                timeout,
                connect_timeout,
                redirects,
            });
        }
    }

    let outcomes: Vec<(ObjectId, ResourceId, Result<HttpResult, String>)> =
        std::thread::scope(|s| {
            let handles: Vec<_> = jobs
                .into_iter()
                .map(|job| {
                    s.spawn(move || {
                        let res = perform(
                            &job.method,
                            &job.url,
                            &job.headers,
                            job.body.as_deref(),
                            job.timeout,
                            job.connect_timeout,
                            job.redirects,
                            max_bytes,
                            deadline,
                        );
                        (job.obj, job.rid, res)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| panic!("curl_multi worker panicked"))
                })
                .collect()
        });

    struct PendingCallback {
        ch_obj: ObjectId,
        hdr_cb: Option<PhpValue>,
        wr_cb: Option<PhpValue>,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }
    let mut queued = Vec::with_capacity(outcomes.len());
    let mut callbacks_to_run: Vec<PendingCallback> = Vec::new();

    for (ch_obj, ch_rid, res) in outcomes {
        match res {
            Ok(hr) => {
                let (hdr_cb, wr_cb, return_transfer) = {
                    if let Some(st) = iso.resources.get_downcast_mut::<CurlState>(ch_rid) {
                        st.http_code = hr.code;
                        st.content_type = hr.content_type.clone();
                        st.effective_url = hr.url.clone();
                        st.errno = 0;
                        st.error.clear();
                        st.last_content = Some(hr.body.clone());
                        (
                            st.header_function.clone(),
                            st.write_function.clone(),
                            st.return_transfer,
                        )
                    } else {
                        (None, None, true)
                    }
                };
                if hdr_cb.is_some() || wr_cb.is_some() {
                    callbacks_to_run.push(PendingCallback {
                        ch_obj,
                        hdr_cb,
                        wr_cb,
                        headers: hr.headers,
                        body: hr.body,
                    });
                } else if !return_transfer {
                    iso.output.write_bytes(&hr.body);
                }
                queued.push((ch_obj, 0i64));
            }
            Err(err) => {
                if let Some(st) = iso.resources.get_downcast_mut::<CurlState>(ch_rid) {
                    st.errno = 7;
                    st.error = err;
                    st.http_code = 0;
                    st.last_content = None;
                }
                queued.push((ch_obj, 7i64));
            }
        }
    }

    for PendingCallback {
        ch_obj,
        hdr_cb,
        wr_cb,
        headers,
        body,
    } in callbacks_to_run
    {
        if let Some(cb) = hdr_cb {
            for (k, v) in headers {
                let line = format!("{k}: {v}\r\n");
                let _ = iso.call_callable(&cb, vec![PhpValue::Object(ch_obj), str_val(line)]);
            }
        }
        if let Some(cb) = wr_cb {
            let _ = iso.call_callable(&cb, vec![PhpValue::Object(ch_obj), bytes_val(&body)]);
        }
    }

    if let Some(ms) = iso.resources.get_downcast_mut::<CurlMultiState>(mrid) {
        ms.executed = true;
        ms.errno = 0;
        for r in queued {
            ms.results.push_back(r);
        }
    }

    ctx.set_out_arg(1, PhpValue::Int(0));
    Ok(PhpValue::Int(0))
}

fn curl_multi_getcontent(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let rid = handle(iso, ctx, "curl_multi_getcontent")?;
    let content = iso
        .resources
        .get_downcast::<CurlState>(rid)
        .and_then(|st| st.last_content.clone());
    Ok(match content {
        Some(b) => bytes_val(&b),
        None => PhpValue::Null,
    })
}

fn curl_multi_info_read(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mrid = multi_handle(iso, ctx, "curl_multi_info_read")?;
    let (item, remaining) = {
        let Some(ms) = iso.resources.get_downcast_mut::<CurlMultiState>(mrid) else {
            return Ok(PhpValue::Bool(false));
        };
        let item = ms.results.pop_front();
        (item, ms.results.len() as i64)
    };
    ctx.set_out_arg(1, PhpValue::Int(remaining));
    let Some((ch_obj, result_code)) = item else {
        return Ok(PhpValue::Bool(false));
    };
    let mut arr = PhpArray::new();
    arr.insert(
        phc_value::ArrayKey::from_str_canonical("msg"),
        PhpValue::Int(1), // CURLMSG_DONE
    );
    arr.insert(
        phc_value::ArrayKey::from_str_canonical("result"),
        PhpValue::Int(result_code),
    );
    arr.insert(
        phc_value::ArrayKey::from_str_canonical("handle"),
        PhpValue::Object(ch_obj),
    );
    Ok(arr_val(arr))
}

fn curl_multi_errno(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mrid = multi_handle(iso, ctx, "curl_multi_errno")?;
    let code = iso
        .resources
        .get_downcast::<CurlMultiState>(mrid)
        .map_or(1, |ms| ms.errno);
    Ok(PhpValue::Int(code))
}

fn curl_multi_strerror(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let code = arg_int(ctx, 0, 0);
    let msg = match code {
        0 => "No error",
        1 => "Invalid multi handle",
        2 => "Invalid easy handle",
        3 => "Out of memory",
        4 => "Internal error",
        _ => "Unknown error",
    };
    Ok(str_val(msg))
}

fn curl_multi_close(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mrid = multi_handle(iso, ctx, "curl_multi_close")?;
    if let Some(ms) = iso.resources.get_downcast_mut::<CurlMultiState>(mrid) {
        ms.handles.clear();
        ms.results.clear();
    }
    Ok(PhpValue::Null)
}
