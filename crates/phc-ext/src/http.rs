//! SAPI-facing functions: headers, cookies, URL handling, filters and runtime information.

use crate::{NativeResult, arg_array, arg_bool, arg_int, arg_str, arr_val, bytes_val, str_val};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::sapi::CookieSpec;
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate, VmSignal};

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("header", header),
        ("header_remove", header_remove),
        ("headers_list", headers_list),
        ("headers_sent", headers_sent),
        ("http_response_code", http_response_code),
        ("setcookie", setcookie),
        ("setrawcookie", setrawcookie),
        ("urlencode", urlencode),
        ("urldecode", urldecode),
        ("rawurlencode", rawurlencode),
        ("rawurldecode", rawurldecode),
        ("http_build_query", http_build_query),
        ("parse_url", parse_url),
        ("parse_str", parse_str),
        ("filter_var", filter_var),
        ("filter_var_array", filter_var_array),
        ("filter_input", filter_input),
        ("filter_input_array", filter_input_array),
        ("filter_has_var", filter_has_var),
        ("filter_id", filter_id),
        ("filter_list", filter_list),
        ("version_compare", version_compare),
        ("php_sapi_name", php_sapi_name),
        ("phpversion", phpversion),
        ("php_uname", php_uname),
        ("gethostname", gethostname),
        ("getmypid", getmypid),
        ("memory_get_usage", memory_get_usage),
        ("memory_get_peak_usage", memory_get_peak_usage),
        ("memory_reset_peak_usage", memory_reset_peak_usage),
        ("sleep", sleep),
        ("usleep", usleep),
        ("extension_loaded", extension_loaded),
        ("get_loaded_extensions", get_loaded_extensions),
        ("setlocale", setlocale),
        ("ignore_user_abort", ignore_user_abort),
        ("connection_aborted", connection_state),
        ("connection_status", connection_state),
        ("gc_collect_cycles", gc_collect_cycles),
        ("gc_enable", gc_enable),
        ("gc_disable", gc_disable),
        ("gc_enabled", gc_enabled),
        ("gc_status", gc_status),
        ("php_ini_loaded_file", always_false),
        ("set_include_path", set_include_path),
        ("get_include_path", get_include_path),
        ("debug_backtrace", debug_backtrace),
        ("escapeshellarg", escapeshellarg),
        ("mail", mail),
        ("get_current_user", get_current_user),
        ("sys_getloadavg", sys_getloadavg),
        ("headers_sent_info", headers_sent),
        ("gethostbyname", gethostbyname),
        ("ip2long", ip2long),
        ("long2ip", long2ip),
    ];
    for (name, f) in fns {
        reg.register_function(name, *f);
    }
}

fn ignore_user_abort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    use std::sync::atomic::Ordering;
    let flag = &iso.limits.ignore_user_abort;
    let previous = match ctx.arg(0).filter(|v| !v.is_null()) {
        Some(value) => flag.swap(value.to_bool(), Ordering::AcqRel),
        None => flag.load(Ordering::Acquire),
    };
    Ok(PhpValue::Int(i64::from(previous)))
}

fn connection_state(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(i64::from(
        iso.limits
            .cancelled
            .load(std::sync::atomic::Ordering::Relaxed),
    )))
}

fn always_false(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(false))
}

fn memory_get_peak_usage(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(
        iso.reported_peak_memory_usage() as i64 + 2 * 1024 * 1024,
    ))
}

fn memory_reset_peak_usage(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    iso.reset_peak_memory_usage();
    Ok(PhpValue::Null)
}

fn gc_collect_cycles(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    iso.collect_cycles_native(ctx)
}

fn gc_enable(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    iso.gc_enable();
    Ok(PhpValue::Null)
}

fn gc_disable(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    iso.gc_disable();
    Ok(PhpValue::Null)
}

fn gc_enabled(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(iso.gc_enabled()))
}

fn gc_status(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let st = iso.gc_status();
    let mut arr = PhpArray::new();
    arr.insert(ArrayKey::Str("runs".into()), PhpValue::Int(st.runs as i64));
    arr.insert(
        ArrayKey::Str("collected".into()),
        PhpValue::Int(st.collected as i64),
    );
    arr.insert(
        ArrayKey::Str("threshold".into()),
        PhpValue::Int(st.threshold as i64),
    );
    arr.insert(
        ArrayKey::Str("roots".into()),
        PhpValue::Int(st.roots as i64),
    );
    arr.insert(ArrayKey::Str("running".into()), PhpValue::Bool(st.running));
    arr.insert(
        ArrayKey::Str("protected".into()),
        PhpValue::Bool(st.protected),
    );
    arr.insert(ArrayKey::Str("full".into()), PhpValue::Bool(st.full));
    arr.insert(
        ArrayKey::Str("buffer_size".into()),
        PhpValue::Int(st.buffer_size as i64),
    );
    Ok(PhpValue::from_array(arr))
}

// ----- headers & cookies -----

fn header(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let replace = arg_bool(ctx, 1, true);
    let code = match arg_int(ctx, 2, 0) {
        0 => None,
        c => u16::try_from(c).ok(),
    };
    if raw.contains(['\r', '\n']) || raw.contains('\0') {
        iso.warn("Header may not contain more than a single header, new line detected")?;
        return Ok(PhpValue::Null);
    }
    if iso.response.headers_sent {
        iso.warn("Cannot modify header information - headers already sent")?;
        return Ok(PhpValue::Null);
    }
    iso.response.set_header(&raw, replace, code);
    Ok(PhpValue::Null)
}

fn header_remove(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if iso.response.headers_sent {
        iso.warn("Cannot modify header information - headers already sent")?;
        return Ok(PhpValue::Null);
    }
    match ctx.arg(0) {
        None | Some(PhpValue::Null) => iso.response.headers.clear(),
        Some(_) => {
            let name = arg_str(iso, ctx, 0)?;
            iso.response
                .headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
        }
    }
    Ok(PhpValue::Null)
}

fn headers_list(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(arr_val(PhpArray::from_vec(
        iso.response
            .headers
            .iter()
            .map(|(k, v)| str_val(format!("{k}: {v}")))
            .collect(),
    )))
}

fn headers_sent(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    // An explicit SAPI flush has no source output location.
    if !ctx.is_empty() {
        ctx.set_out_arg(0, str_val(""));
    }
    if ctx.len() > 1 {
        ctx.set_out_arg(1, PhpValue::Int(0));
    }
    Ok(PhpValue::Bool(iso.response.headers_sent))
}

fn http_response_code(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let prev = iso.response.status_code as i64;
    if let Some(v) = ctx.arg(0).filter(|v| !v.is_null()) {
        let code = v.to_int();
        if !(100..=599).contains(&code) {
            return Err(iso.throw_error("ValueError", "http_response_code(): Argument #1 ($response_code) must be a valid HTTP status code"));
        }
        if iso.response.headers_sent {
            return Ok(PhpValue::Bool(false));
        }
        iso.response.status_code = code as u16;
    }
    Ok(PhpValue::Int(prev))
}

fn cookie_impl(iso: &mut RequestIsolate, ctx: &CallContext, raw: bool) -> NativeResult {
    let name = arg_str(iso, ctx, 0)?;
    let value = arg_str(iso, ctx, 1)?;
    if name.is_empty() || name.contains(['=', ',', ';', ' ', '\t', '\r', '\n', '\x0b', '\x0c']) {
        return Err(iso.throw_error("ValueError", "setcookie(): Argument #1 ($name) cannot be empty or contain \"=\", \",\", \";\", \" \", \"\\t\", \"\\r\", \"\\n\", \"\\013\", or \"\\014\""));
    }
    let mut spec = CookieSpec {
        name,
        value: if raw {
            value
        } else {
            raw_url_encode(value.as_bytes())
        },
        expires: None,
        path: String::new(),
        domain: String::new(),
        secure: false,
        httponly: false,
        samesite: None,
    };
    match ctx.arg(2) {
        Some(PhpValue::Array(opts)) => {
            for (k, v) in opts.iter() {
                match k.to_string().to_ascii_lowercase().as_str() {
                    "expires" => spec.expires = Some(v.to_int()).filter(|e| *e != 0),
                    "path" => spec.path = v.to_php_string(),
                    "domain" => spec.domain = v.to_php_string(),
                    "secure" => spec.secure = v.to_bool(),
                    "httponly" => spec.httponly = v.to_bool(),
                    "samesite" => spec.samesite = Some(v.to_php_string()).filter(|s| !s.is_empty()),
                    other => {
                        return Err(iso.throw_error(
                            "ValueError",
                            &format!("setcookie(): option \"{other}\" is invalid"),
                        ));
                    }
                }
            }
        }
        _ => {
            spec.expires = Some(arg_int(ctx, 2, 0)).filter(|e| *e != 0);
            spec.path = arg_str(iso, ctx, 3)?;
            spec.domain = arg_str(iso, ctx, 4)?;
            spec.secure = arg_bool(ctx, 5, false);
            spec.httponly = arg_bool(ctx, 6, false);
        }
    }
    for part in [&spec.value, &spec.path, &spec.domain] {
        if part.contains([',', ';', ' ', '\t', '\r', '\n']) && raw {
            return Err(iso.throw_error("ValueError", "setrawcookie(): Argument #2 ($value) cannot contain \",\", \";\", \" \", \"\\t\", \"\\r\", \"\\n\", \"\\013\", or \"\\014\""));
        }
        if part.contains(['\r', '\n', ';']) {
            return Err(iso.throw_error(
                "ValueError",
                "setcookie(): cookie attributes cannot contain \";\", \"\\r\", or \"\\n\"",
            ));
        }
    }
    if iso.response.headers_sent {
        iso.warn("Cannot modify header information - headers already sent")?;
        return Ok(PhpValue::Bool(false));
    }
    iso.response.cookies.push(spec);
    Ok(PhpValue::Bool(true))
}

fn setcookie(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    cookie_impl(iso, ctx, false)
}

fn setrawcookie(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    cookie_impl(iso, ctx, true)
}

/// Serializes a cookie into a `Set-Cookie` header value.
pub fn cookie_header(c: &CookieSpec) -> String {
    let mut s = format!(
        "{}={}",
        c.name,
        if c.value.is_empty() {
            "deleted"
        } else {
            &c.value
        }
    );
    let expires = if c.value.is_empty() {
        Some(1)
    } else {
        c.expires
    };
    if let Some(e) = expires {
        let zone = crate::date::Zone::Fixed(0);
        s.push_str(&format!(
            "; expires={}",
            crate::date::format_date("D, d M Y H:i:s \\G\\M\\T", e, 0, zone)
        ));
        let max_age = (e - crate::date::now_ts().0).max(0);
        s.push_str(&format!("; Max-Age={max_age}"));
    }
    if !c.path.is_empty() {
        s.push_str(&format!("; path={}", c.path));
    }
    if !c.domain.is_empty() {
        s.push_str(&format!("; domain={}", c.domain));
    }
    if c.secure {
        s.push_str("; secure");
    }
    if c.httponly {
        s.push_str("; HttpOnly");
    }
    if let Some(ss) = &c.samesite {
        s.push_str(&format!("; SameSite={ss}"));
    }
    s
}

// ----- URL encoding -----

pub fn url_encode(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() * 3);
    for &c in b {
        match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(c as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{c:02X}")),
        }
    }
    out
}

pub fn raw_url_encode(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() * 3);
    for &c in b {
        match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(c as char)
            }
            _ => out.push_str(&format!("%{c:02X}")),
        }
    }
    out
}

pub fn url_decode_bytes(s: &[u8], plus: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'+' if plus => out.push(b' '),
            b'%' if i + 2 < s.len()
                && s[i + 1].is_ascii_hexdigit()
                && s[i + 2].is_ascii_hexdigit() =>
            {
                let h = std::str::from_utf8(&s[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                    .unwrap_or(b'%');
                out.push(h);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    out
}

fn urlencode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(url_encode(&crate::arg_bytes(iso, ctx, 0)?)))
}

fn rawurlencode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(raw_url_encode(&crate::arg_bytes(iso, ctx, 0)?)))
}

fn urldecode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(bytes_val(&url_decode_bytes(
        &crate::arg_bytes(iso, ctx, 0)?,
        true,
    )))
}

fn rawurldecode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(bytes_val(&url_decode_bytes(
        &crate::arg_bytes(iso, ctx, 0)?,
        false,
    )))
}

fn build_query(
    iso: &mut RequestIsolate,
    out: &mut Vec<String>,
    prefix: Option<&str>,
    data: &PhpValue,
    num_prefix: &str,
    raw: bool,
) -> Result<(), VmSignal> {
    if iso.limits.stack_exhausted() {
        return Err(iso.fatal("http_build_query(): nesting level too deep"));
    }
    let entries: Vec<(ArrayKey, PhpValue)> = match data {
        PhpValue::Array(a) => a.iter().map(|(k, v)| (k, v.clone())).collect(),
        PhpValue::Object(id) => iso
            .object_properties(*id, true)
            .into_iter()
            .map(|(key, value)| (ArrayKey::from(key), value))
            .collect(),
        _ => return Ok(()),
    };
    let enc = |s: &[u8]| {
        if raw {
            raw_url_encode(s)
        } else {
            url_encode(s)
        }
    };
    for (k, v) in entries {
        let key = match (&k, prefix) {
            (ArrayKey::Int(i), None) => format!("{num_prefix}{i}"),
            (k, None) => k.to_string(),
            (k, Some(p)) => format!("{p}[{k}]"),
        };
        match &v {
            PhpValue::Null => {}
            PhpValue::Array(_) | PhpValue::Object(_) => {
                build_query(iso, out, Some(&key), &v, num_prefix, raw)?
            }
            PhpValue::Bool(b) => out.push(format!(
                "{}={}",
                enc(key.as_bytes()),
                if *b { 1 } else { 0 }
            )),
            other => {
                let s = iso.to_bytes_string(other)?;
                out.push(format!("{}={}", enc(key.as_bytes()), enc(s.as_bytes())));
            }
        }
    }
    Ok(())
}

fn http_build_query(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = ctx.arg_or_null(0);
    let num_prefix = arg_str(iso, ctx, 1)?;
    let sep = match ctx.arg(2) {
        None | Some(PhpValue::Null) => "&".to_string(),
        Some(_) => arg_str(iso, ctx, 2)?,
    };
    let raw = arg_int(ctx, 3, 1) == 2;
    let mut parts = Vec::new();
    build_query(iso, &mut parts, None, &data, &num_prefix, raw)?;
    Ok(str_val(parts.join(&sep)))
}

/// Parses `a=1&b[]=2&c[x]=3` into nested PHP arrays (`$_GET`, `$_POST`, `parse_str`).
pub fn parse_query_into(out: &mut PhpArray, query: &[u8]) {
    for pair in query.split(|&c| c == b'&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.iter().position(|&c| c == b'=') {
            Some(p) => (&pair[..p], &pair[p + 1..]),
            None => (pair, &b""[..]),
        };
        let key = url_decode_bytes(k, true);
        let val = bytes_val(&url_decode_bytes(v, true));
        insert_bracketed(out, &String::from_utf8_lossy(&key), val);
    }
}

/// Inserts `name[a][]` style keys; top-level `.`/space become `_` as in PHP.
pub fn insert_bracketed(out: &mut PhpArray, name: &str, val: PhpValue) {
    let (base, rest) = match name.find('[') {
        Some(p) if name[p..].contains(']') => (&name[..p], &name[p..]),
        _ => (name, ""),
    };
    if base.is_empty() {
        return;
    }
    let base: String = base
        .chars()
        .map(|c| if c == '.' || c == ' ' { '_' } else { c })
        .collect();
    let mut segs: Vec<Option<String>> = Vec::new();
    let mut r = rest;
    while let Some(stripped) = r.strip_prefix('[') {
        let Some(close) = stripped.find(']') else {
            break;
        };
        let seg = &stripped[..close];
        segs.push(if seg.is_empty() {
            None
        } else {
            Some(seg.to_string())
        });
        r = &stripped[close + 1..];
        if segs.len() >= 64 {
            break;
        }
    }
    fn put(arr: &mut PhpArray, key: Option<ArrayKey>, segs: &[Option<String>], val: PhpValue) {
        if segs.is_empty() {
            match key {
                Some(k) => arr.insert(k, val),
                None => arr.push(val),
            }
            return;
        }
        let slot = match key {
            Some(k) => arr.get_or_insert_null(k),
            None => arr.push_get_mut(),
        };
        if !matches!(slot, PhpValue::Array(_)) {
            *slot = PhpValue::empty_array();
        }
        if let Some(inner) = slot.as_array_mut() {
            let next = segs[0].as_deref().map(ArrayKey::from_str_canonical);
            put(inner, next, &segs[1..], val);
        }
    }
    put(out, Some(ArrayKey::from_str_canonical(&base)), &segs, val);
}

fn parse_str(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = crate::arg_bytes(iso, ctx, 0)?;
    let mut out = PhpArray::new();
    parse_query_into(&mut out, &s);
    ctx.set_out_arg(1, arr_val(out));
    Ok(PhpValue::Null)
}

/// PHP `parse_url` components.
#[derive(Default, Debug)]
pub struct UrlParts {
    pub scheme: Option<String>,
    pub host: Option<String>,
    pub port: Option<i64>,
    pub user: Option<String>,
    pub pass: Option<String>,
    pub path: Option<String>,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

pub fn php_parse_url(url: &str) -> Option<UrlParts> {
    let mut p = UrlParts::default();
    let mut rest = url;
    if let Some(i) = rest.find('#') {
        p.fragment = Some(rest[i + 1..].to_string());
        rest = &rest[..i];
    }
    if let Some(i) = rest.find('?') {
        p.query = Some(rest[i + 1..].to_string());
        rest = &rest[..i];
    }
    if let Some(colon) = rest.find(':') {
        let scheme = &rest[..colon];
        let valid = !scheme.is_empty()
            && scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
        let after = &rest[colon + 1..];
        let looks_like_port = !after.is_empty()
            && after
                .chars()
                .take_while(|c| *c != '/')
                .all(|c| c.is_ascii_digit());
        if valid && (!looks_like_port || after.starts_with("//")) {
            p.scheme = Some(scheme.to_string());
            rest = after;
        }
    }
    if let Some(auth_rest) = rest.strip_prefix("//") {
        let end = auth_rest.find('/').unwrap_or(auth_rest.len());
        let authority = &auth_rest[..end];
        rest = &auth_rest[end..];
        let hostport = match authority.rfind('@') {
            Some(at) => {
                let userinfo = &authority[..at];
                match userinfo.split_once(':') {
                    Some((u, pw)) => {
                        p.user = Some(u.to_string());
                        p.pass = Some(pw.to_string());
                    }
                    None => p.user = Some(userinfo.to_string()),
                }
                &authority[at + 1..]
            }
            None => authority,
        };
        let (host, port) = if hostport.starts_with('[') {
            {
                let c = hostport.find(']')?;
                (&hostport[..=c], hostport[c + 1..].strip_prefix(':'))
            }
        } else {
            match hostport.rsplit_once(':') {
                Some((h, port)) => (h, Some(port)),
                None => (hostport, None),
            }
        };
        if let Some(port) = port.filter(|s| !s.is_empty()) {
            let n: i64 = port.parse().ok()?;
            if !(0..=65535).contains(&n) {
                return None;
            }
            p.port = Some(n);
        }
        if !host.is_empty() {
            p.host = Some(host.to_string());
        } else if p.scheme.as_deref().is_some_and(|s| s != "file") {
            return None;
        }
    } else if p.scheme.is_none()
        && let Some((h, port)) = rest.split_once(':')
        && !h.contains('/')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        p.host = Some(h.to_string());
        p.port = port.parse().ok();
        rest = "";
    }
    if !rest.is_empty() {
        p.path = Some(rest.to_string());
    }
    Some(p)
}

fn parse_url(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let url = arg_str(iso, ctx, 0)?;
    let comp = arg_int(ctx, 1, -1);
    let Some(p) = php_parse_url(&url) else {
        return Ok(PhpValue::Bool(false));
    };
    let s = |o: &Option<String>| o.as_ref().map(str_val).unwrap_or(PhpValue::Null);
    if comp >= 0 {
        return Ok(match comp {
            0 => s(&p.scheme),
            1 => s(&p.host),
            2 => p.port.map(PhpValue::Int).unwrap_or(PhpValue::Null),
            3 => s(&p.user),
            4 => s(&p.pass),
            5 => s(&p.path),
            6 => s(&p.query),
            7 => s(&p.fragment),
            _ => return Err(iso.throw_error("ValueError", "parse_url(): Argument #2 ($component) must be a valid URL component identifier, 8 given")),
        });
    }
    let mut out = PhpArray::new();
    let mut put = |k: &str, v: &Option<String>| {
        if let Some(v) = v {
            out.insert(k, str_val(v));
        }
    };
    put("scheme", &p.scheme);
    put("host", &p.host);
    if let Some(port) = p.port {
        out.insert("port", PhpValue::Int(port));
    }
    let mut put = |k: &str, v: &Option<String>| {
        if let Some(v) = v {
            out.insert(k, str_val(v));
        }
    };
    put("user", &p.user);
    put("pass", &p.pass);
    put("path", &p.path);
    put("query", &p.query);
    put("fragment", &p.fragment);
    Ok(arr_val(out))
}

// ----- filter -----

const FILTER_CALLBACK: i64 = 1024;
const FILTER_VALIDATE_MAC: i64 = 276;
const FILTER_SANITIZE_ENCODED: i64 = 514;
const FILTER_SANITIZE_ADD_SLASHES: i64 = 523;
const FILTER_FLAG_ALLOW_FRACTION: i64 = 4096;
const FILTER_FLAG_ALLOW_THOUSAND: i64 = 8192;
const FILTER_FLAG_IPV4: i64 = 1_048_576;
const FILTER_FLAG_IPV6: i64 = 2_097_152;
const FILTER_FLAG_NO_RES_RANGE: i64 = 4_194_304;
const FILTER_FLAG_NO_PRIV_RANGE: i64 = 8_388_608;
const FILTER_REQUIRE_ARRAY: i64 = 16_777_216;
const FILTER_REQUIRE_SCALAR: i64 = 33_554_432;
const FILTER_FORCE_ARRAY: i64 = 67_108_864;
const FILTER_NULL_ON_FAILURE: i64 = 134_217_728;

const FILTER_IDS: &[(&str, i64)] = &[
    ("int", 257),
    ("boolean", 258),
    ("float", 259),
    ("validate_regexp", 272),
    ("validate_domain", 277),
    ("validate_url", 273),
    ("validate_email", 274),
    ("validate_ip", 275),
    ("validate_mac", 276),
    ("string", 513),
    ("stripped", 513),
    ("encoded", 514),
    ("special_chars", 515),
    ("full_special_chars", 522),
    ("unsafe_raw", 516),
    ("email", 517),
    ("url", 518),
    ("number_int", 519),
    ("number_float", 520),
    ("add_slashes", 523),
    ("callback", 1024),
];

fn email_valid(s: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^[A-Za-z0-9!#$%&'*+/=?^_`{|}~-]+(?:\.[A-Za-z0-9!#$%&'*+/=?^_`{|}~-]+)*@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$")
            .expect("static email regex")
    });
    s.len() <= 320 && s.split('@').next().is_some_and(|l| l.len() <= 64) && re.is_match(s)
}

fn url_valid(s: &str) -> bool {
    let Some(p) = php_parse_url(s) else {
        return false;
    };
    let Some(scheme) = p.scheme else { return false };
    if s.chars()
        .any(|c| c.is_whitespace() || (c as u32) < 0x20 || (c as u32) > 0x7e)
    {
        return false;
    }
    match scheme.as_str() {
        "mailto" | "news" | "file" | "urn" | "data" | "tel" => true,
        _ => p.host.is_some_and(|h| {
            !h.is_empty()
                && (h.starts_with('[')
                    || h.split('.').all(|l| {
                        !l.is_empty()
                            && l.len() <= 63
                            && l.chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                            && !l.starts_with('-')
                            && !l.ends_with('-')
                    }))
        }),
    }
}

fn mac_valid(s: &str) -> bool {
    let hex = |c: u8| c.is_ascii_hexdigit();
    let b = s.as_bytes();
    match b.len() {
        17 => {
            let sep = b[2];
            if sep != b':' && sep != b'-' {
                return false;
            }
            (0..6).all(|i| hex(b[i * 3]) && hex(b[i * 3 + 1]) && (i == 5 || b[i * 3 + 2] == sep))
        }
        14 => (0..3).all(|i| {
            hex(b[i * 5])
                && hex(b[i * 5 + 1])
                && hex(b[i * 5 + 2])
                && hex(b[i * 5 + 3])
                && (i == 2 || b[i * 5 + 4] == b'.')
        }),
        _ => false,
    }
}

fn ipv4_reserved(a: std::net::Ipv4Addr) -> bool {
    a.is_unspecified()
        || a.is_loopback()
        || a.is_link_local()
        || a.is_broadcast()
        || a.octets()[0] >= 240
}

fn ipv6_reserved(a: std::net::Ipv6Addr) -> bool {
    a.is_unspecified() || a.is_loopback() || a.is_unicast_link_local()
}

fn ip_valid(s: &str, flags: i64) -> bool {
    let v4 = s.parse::<std::net::Ipv4Addr>().ok();
    let v6 = s.parse::<std::net::Ipv6Addr>().ok();
    let want4 = flags & FILTER_FLAG_IPV4 != 0;
    let want6 = flags & FILTER_FLAG_IPV6 != 0;
    let addr_ok = match (want4, want6) {
        (true, false) => v4.is_some(),
        (false, true) => v6.is_some(),
        _ => v4.is_some() || v6.is_some(),
    };
    if !addr_ok {
        return false;
    }
    if flags & FILTER_FLAG_NO_PRIV_RANGE != 0
        && (v4.is_some_and(|a| a.is_private()) || v6.is_some_and(|a| a.is_unique_local()))
    {
        return false;
    }
    if flags & FILTER_FLAG_NO_RES_RANGE != 0
        && (v4.is_some_and(ipv4_reserved) || v6.is_some_and(ipv6_reserved))
    {
        return false;
    }
    true
}

fn int_valid(s: &str) -> Option<i64> {
    let t = s.trim_matches(|c: char| c.is_ascii_whitespace());
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if digits.is_empty()
        || !digits.chars().all(|c| c.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    t.parse().ok()
}

/// Core of `filter_var`; `None` means validation failure.
pub fn apply_filter(
    iso: &mut RequestIsolate,
    v: &PhpValue,
    filter: i64,
    flags: i64,
    options: Option<&PhpArray>,
) -> Result<Option<PhpValue>, VmSignal> {
    let opt = |k: &str| options.and_then(|o| o.get_str(k)).cloned();
    if matches!(v, PhpValue::Array(_) | PhpValue::Object(_)) && filter != 516 {
        return Ok(None);
    }
    let s = match v {
        PhpValue::Bool(true) => "1".to_string(),
        PhpValue::Bool(false) => String::new(),
        PhpValue::Null => String::new(),
        other => iso.to_str(other)?,
    };
    Ok(match filter {
        257 => int_valid(&s)
            .filter(|n| {
                opt("min_range").is_none_or(|m| *n >= m.to_int())
                    && opt("max_range").is_none_or(|m| *n <= m.to_int())
            })
            .map(PhpValue::Int),
        258 => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Some(PhpValue::Bool(true)),
            "0" | "false" | "off" | "no" | "" => Some(PhpValue::Bool(false)),
            _ => None,
        },
        259 => {
            let mut t = s.trim().to_string();
            if flags & FILTER_FLAG_ALLOW_THOUSAND != 0 {
                t = t.replace(',', "");
            }
            if let Some(d) = opt("decimal") {
                t = t.replace(&d.to_php_string(), ".");
            }
            if !t.is_empty() && phc_vm::ops::is_numeric_str(&t) && !t.contains(['x', 'X']) {
                t.parse::<f64>().ok().map(PhpValue::Float)
            } else {
                None
            }
        }
        272 => {
            let pat = opt("regexp").map(|p| p.to_php_string()).unwrap_or_default();
            match crate::regex::compile(&pat) {
                Ok(c) if c.regex.is_match(&s).unwrap_or(false) => Some(str_val(&s)),
                _ => None,
            }
        }
        273 => url_valid(&s).then(|| str_val(&s)),
        274 => email_valid(&s).then(|| str_val(&s)),
        275 => ip_valid(&s, flags).then(|| str_val(&s)),
        FILTER_VALIDATE_MAC => mac_valid(&s).then(|| str_val(&s)),
        277 => (!s.is_empty()
            && s.len() <= 253
            && s.split('.').all(|l| !l.is_empty() && l.len() <= 63))
        .then(|| str_val(&s)),
        FILTER_SANITIZE_ENCODED => Some(str_val(url_encode(s.as_bytes()))),
        513 => Some(str_val(
            crate::strings::html_escape(&strip_tags_simple(&s), 3, true)
                .replace("&lt;", "")
                .replace("&gt;", ""),
        )),
        515 => {
            let mut out = String::new();
            for c in s.chars() {
                match c {
                    '&' => out.push_str("&#38;"),
                    '"' => out.push_str("&#34;"),
                    '\'' => out.push_str("&#39;"),
                    '<' => out.push_str("&#60;"),
                    '>' => out.push_str("&#62;"),
                    c if (c as u32) < 32 => out.push_str(&format!("&#{};", c as u32)),
                    c => out.push(c),
                }
            }
            Some(str_val(out))
        }
        522 => Some(str_val(crate::strings::html_escape(&s, 3, true))),
        517 => Some(str_val(
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-=?^_`{|}~@.[]".contains(*c))
                .collect::<String>(),
        )),
        518 => Some(str_val(
            s.chars()
                .filter(|c| c.is_ascii_graphic())
                .collect::<String>(),
        )),
        519 => Some(str_val(
            s.chars()
                .filter(|c| c.is_ascii_digit() || *c == '+' || *c == '-')
                .collect::<String>(),
        )),
        520 => Some(str_val(
            s.chars()
                .filter(|c| {
                    c.is_ascii_digit()
                        || *c == '+'
                        || *c == '-'
                        || (*c == '.' && flags & FILTER_FLAG_ALLOW_FRACTION != 0)
                        || (*c == ',' && flags & FILTER_FLAG_ALLOW_THOUSAND != 0)
                })
                .collect::<String>(),
        )),
        FILTER_SANITIZE_ADD_SLASHES => Some(str_val(
            s.replace('\\', "\\\\")
                .replace('\'', "\\'")
                .replace('"', "\\\""),
        )),
        _ => Some(match v {
            PhpValue::Array(_) | PhpValue::Object(_) => return Ok(None),
            _ => str_val(&s),
        }),
    })
}

fn strip_tags_simple(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

fn filter_opts(
    ctx: &CallContext,
    i: usize,
) -> (i64, Option<PhpArray>, Option<PhpValue>, Option<PhpValue>) {
    match ctx.arg(i) {
        Some(PhpValue::Array(a)) => {
            let flags = a.get_str("flags").map(PhpValue::to_int).unwrap_or(0);
            let (opts, default, callback) = match a.get_str("options") {
                Some(PhpValue::Array(o)) => {
                    let default = o.get_str("default").cloned();
                    (Some((**o).clone()), default, None)
                }
                Some(cb) => (None, None, Some(cb.clone())),
                None => (None, None, None),
            };
            (flags, opts, default, callback)
        }
        Some(v) => (v.to_int(), None, None, None),
        None => (0, None, None, None),
    }
}

fn filter_fail(flags: i64, default: Option<PhpValue>) -> PhpValue {
    default.unwrap_or(if flags & FILTER_NULL_ON_FAILURE != 0 {
        PhpValue::Null
    } else {
        PhpValue::Bool(false)
    })
}

fn apply_filter_value(
    iso: &mut RequestIsolate,
    v: &PhpValue,
    filter: i64,
    flags: i64,
    opts: Option<&PhpArray>,
    default: Option<PhpValue>,
    callback: Option<&PhpValue>,
) -> Result<PhpValue, VmSignal> {
    if filter == FILTER_CALLBACK {
        return match callback {
            Some(cb) => iso.call_callable(cb, vec![v.clone()]),
            None => Ok(filter_fail(flags, default)),
        };
    }
    let is_array = matches!(v, PhpValue::Array(_));
    if flags & FILTER_REQUIRE_SCALAR != 0 && (is_array || matches!(v, PhpValue::Object(_))) {
        return Ok(filter_fail(flags, default));
    }
    if flags & FILTER_REQUIRE_ARRAY != 0 && !is_array {
        return Ok(filter_fail(flags, default));
    }
    if flags & FILTER_FORCE_ARRAY != 0 || (is_array && flags & FILTER_REQUIRE_ARRAY != 0) {
        let child_flags =
            flags & !(FILTER_REQUIRE_ARRAY | FILTER_FORCE_ARRAY | FILTER_REQUIRE_SCALAR);
        let mut out = PhpArray::new();
        if let PhpValue::Array(arr) = v {
            for (k, item) in arr.iter() {
                let r = apply_filter(iso, item, filter, child_flags, opts)?;
                out.insert(
                    k.clone(),
                    r.unwrap_or_else(|| filter_fail(child_flags, default.clone())),
                );
            }
        } else {
            let r = apply_filter(iso, v, filter, child_flags, opts)?;
            out.push(r.unwrap_or_else(|| filter_fail(child_flags, default)));
        }
        return Ok(arr_val(out));
    }
    Ok(apply_filter(iso, v, filter, flags, opts)?.unwrap_or_else(|| filter_fail(flags, default)))
}

fn filter_var(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let v = ctx.arg_or_null(0);
    let filter = arg_int(ctx, 1, 516);
    let (flags, opts, default, callback) = filter_opts(ctx, 2);
    apply_filter_value(
        iso,
        &v,
        filter,
        flags,
        opts.as_ref(),
        default,
        callback.as_ref(),
    )
}

fn parse_filter_spec(
    v: &PhpValue,
) -> (
    i64,
    i64,
    Option<PhpArray>,
    Option<PhpValue>,
    Option<PhpValue>,
) {
    match v {
        PhpValue::Array(a) => {
            let filter = a.get_str("filter").map(PhpValue::to_int).unwrap_or(516);
            let flags = a.get_str("flags").map(PhpValue::to_int).unwrap_or(0);
            let (opts, default, callback) = match a.get_str("options") {
                Some(PhpValue::Array(o)) => {
                    let default = o.get_str("default").cloned();
                    (Some((**o).clone()), default, None)
                }
                Some(cb) => (None, None, Some(cb.clone())),
                None => (None, None, None),
            };
            (filter, flags, opts, default, callback)
        }
        other => (other.to_int(), 0, None, None, None),
    }
}

fn filter_array_data(
    iso: &mut RequestIsolate,
    data: &PhpArray,
    spec: &PhpValue,
    add_empty: bool,
) -> Result<PhpValue, VmSignal> {
    let mut out = PhpArray::new();
    match spec {
        PhpValue::Array(defs) => {
            for (k, def) in defs.iter() {
                let (filter, flags, opts, default, callback) = parse_filter_spec(def);
                match data.get(&k) {
                    Some(v) => {
                        let r = apply_filter_value(
                            iso,
                            v,
                            filter,
                            flags,
                            opts.as_ref(),
                            default,
                            callback.as_ref(),
                        )?;
                        out.insert(k.clone(), r);
                    }
                    None if add_empty => {
                        out.insert(k.clone(), PhpValue::Null);
                    }
                    None => {}
                }
            }
        }
        other => {
            let filter = other.to_int();
            for (k, v) in data.iter() {
                let r = apply_filter_value(iso, v, filter, 0, None, None, None)?;
                out.insert(k.clone(), r);
            }
        }
    }
    Ok(arr_val(out))
}

fn filter_var_array(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_array(iso, ctx, 0, "filter_var_array")?;
    let spec = ctx.arg_or_null(1);
    let add_empty = arg_bool(ctx, 2, true);
    let spec = if matches!(spec, PhpValue::Null) {
        PhpValue::Int(516)
    } else {
        spec
    };
    filter_array_data(iso, &data, &spec, add_empty)
}

fn input_array(iso: &RequestIsolate, ty: i64) -> Option<PhpValue> {
    let name = match ty {
        0 => "_POST",
        1 => "_GET",
        2 => "_COOKIE",
        4 => "_ENV",
        5 => "_SERVER",
        _ => return None,
    };
    iso.superglobals.get(name).cloned()
}

fn filter_input(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let ty = arg_int(ctx, 0, 1);
    let name = arg_str(iso, ctx, 1)?;
    let filter = arg_int(ctx, 2, 516);
    let (flags, opts, default, callback) = filter_opts(ctx, 3);
    let Some(PhpValue::Array(arr)) = input_array(iso, ty) else {
        return Ok(PhpValue::Null);
    };
    let Some(v) = arr.get_str(&name).cloned() else {
        return Ok(if flags & FILTER_NULL_ON_FAILURE != 0 {
            PhpValue::Bool(false)
        } else {
            PhpValue::Null
        });
    };
    apply_filter_value(
        iso,
        &v,
        filter,
        flags,
        opts.as_ref(),
        default,
        callback.as_ref(),
    )
}

fn filter_input_array(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let ty = arg_int(ctx, 0, 1);
    let spec = ctx.arg_or_null(1);
    let add_empty = arg_bool(ctx, 2, true);
    let Some(PhpValue::Array(arr)) = input_array(iso, ty) else {
        return Ok(PhpValue::Null);
    };
    let spec = if matches!(spec, PhpValue::Null) {
        PhpValue::Int(516)
    } else {
        spec
    };
    filter_array_data(iso, &arr, &spec, add_empty)
}

fn filter_has_var(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let ty = arg_int(ctx, 0, 1);
    let name = arg_str(iso, ctx, 1)?;
    Ok(PhpValue::Bool(
        matches!(input_array(iso, ty), Some(PhpValue::Array(a)) if a.get_str(&name).is_some()),
    ))
}

fn filter_id(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let name = arg_str(iso, ctx, 0)?;
    Ok(FILTER_IDS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(&name))
        .map(|(_, id)| PhpValue::Int(*id))
        .unwrap_or(PhpValue::Bool(false)))
}

fn filter_list(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(arr_val(PhpArray::from_vec(
        FILTER_IDS.iter().map(|(n, _)| str_val(*n)).collect(),
    )))
}

// ----- version_compare -----

fn canon_version(v: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut last_digit: Option<bool> = None;
    for c in v.chars() {
        if matches!(c, '.' | '-' | '_' | '+') {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            last_digit = None;
            continue;
        }
        let d = c.is_ascii_digit();
        if last_digit.is_some_and(|l| l != d) && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        cur.push(c);
        last_digit = Some(d);
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn special_rank(s: &str) -> i32 {
    let l = s.to_ascii_lowercase();
    match l.as_str() {
        "dev" => 0,
        "alpha" | "a" => 1,
        "beta" | "b" => 2,
        "rc" | "c" => 3,
        "#" => 4,
        "pl" | "p" => 5,
        _ => -1,
    }
}

pub fn php_version_compare(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (pa, pb) = (canon_version(a), canon_version(b));
    let n = pa.len().max(pb.len());
    for i in 0..n {
        let o = match (pa.get(i), pb.get(i)) {
            (Some(x), Some(y)) => {
                let (dx, dy) = (
                    x.chars().all(|c| c.is_ascii_digit()),
                    y.chars().all(|c| c.is_ascii_digit()),
                );
                match (dx, dy) {
                    (true, true) => x
                        .parse::<u64>()
                        .unwrap_or(0)
                        .cmp(&y.parse::<u64>().unwrap_or(0)),
                    (true, false) => special_rank("#").cmp(&special_rank(y)),
                    (false, true) => special_rank(x).cmp(&special_rank("#")),
                    (false, false) => special_rank(x).cmp(&special_rank(y)),
                }
            }
            (Some(x), None) => {
                if x.chars().all(|c| c.is_ascii_digit()) {
                    Ordering::Greater
                } else {
                    special_rank(x).cmp(&special_rank("#"))
                }
            }
            (None, Some(y)) => {
                if y.chars().all(|c| c.is_ascii_digit()) {
                    Ordering::Less
                } else {
                    special_rank("#").cmp(&special_rank(y))
                }
            }
            (None, None) => Ordering::Equal,
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

fn version_compare(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    use std::cmp::Ordering::*;
    let a = arg_str(iso, ctx, 0)?;
    let b = arg_str(iso, ctx, 1)?;
    let o = php_version_compare(&a, &b);
    match ctx.arg(2) {
        None | Some(PhpValue::Null) => Ok(PhpValue::Int(match o {
            Less => -1,
            Equal => 0,
            Greater => 1,
        })),
        Some(_) => {
            let op = arg_str(iso, ctx, 2)?;
            let r = match op.as_str() {
                "<" | "lt" => o == Less,
                "<=" | "le" => o != Greater,
                ">" | "gt" => o == Greater,
                ">=" | "ge" => o != Less,
                "==" | "eq" => o == Equal,
                "!=" | "<>" | "ne" => o != Equal,
                _ => return Err(iso.throw_error("ValueError", "version_compare(): Argument #3 ($operator) must be a valid comparison operator")),
            };
            Ok(PhpValue::Bool(r))
        }
    }
}

// ----- runtime info -----

fn php_sapi_name(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(if iso.is_cli { "cli" } else { "phc" }))
}

const EXTENSIONS: &[&str] = &[
    "Core",
    "standard",
    "date",
    "calendar",
    "pcre",
    "json",
    "hash",
    "random",
    "filter",
    "ctype",
    "mbstring",
    "session",
    "PDO",
    "pdo_sqlite",
    "pdo_pgsql",
    "mysqli",
    "SPL",
    "Reflection",
    "curl",
    "libxml",
    "dom",
    "xml",
    "SimpleXML",
    "gd",
    "zlib",
    "tokenizer",
    "fileinfo",
    "openssl",
    "iconv",
    #[cfg(feature = "xsl3")]
    "xsl",
    #[cfg(feature = "ndx")]
    "ndx",
    "yaml",
];

fn phpversion(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    match ctx.arg(0) {
        None | Some(PhpValue::Null) => Ok(str_val(crate::constants::PHP_VERSION)),
        Some(_) => {
            let e = arg_str(iso, ctx, 0)?;
            Ok(if EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(&e)) {
                str_val(crate::constants::PHP_VERSION)
            } else {
                PhpValue::Bool(false)
            })
        }
    }
}

fn extension_loaded(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let e = arg_str(iso, ctx, 0)?;
    Ok(PhpValue::Bool(
        EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(&e)),
    ))
}

fn get_loaded_extensions(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if arg_bool(ctx, 0, false) {
        return Ok(PhpValue::empty_array());
    }
    Ok(arr_val(PhpArray::from_vec(
        EXTENSIONS.iter().map(str_val).collect(),
    )))
}

fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "localhost".into())
}

fn php_uname(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mode = arg_str(iso, ctx, 0)?;
    Ok(str_val(match mode.as_str() {
        "s" => crate::constants::os_name().to_string(),
        "n" => host_name(),
        "m" => std::env::consts::ARCH.to_string(),
        "r" | "v" => String::new(),
        _ => format!(
            "{} {} {}",
            crate::constants::os_name(),
            host_name(),
            std::env::consts::ARCH
        ),
    }))
}

fn gethostname(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(host_name()))
}

fn getmypid(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(std::process::id() as i64))
}

fn get_current_user(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(
        crate::fs::env_lookup(iso, "USER").unwrap_or_else(|| "phc".into()),
    ))
}

fn sys_getloadavg(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let Ok(s) = std::fs::read_to_string("/proc/loadavg") else {
        return Ok(PhpValue::Bool(false));
    };
    let v: Vec<PhpValue> = s
        .split_whitespace()
        .take(3)
        .filter_map(|x| x.parse().ok().map(PhpValue::Float))
        .collect();
    if v.len() != 3 {
        return Ok(PhpValue::Bool(false));
    }
    Ok(arr_val(PhpArray::from_vec(v)))
}

fn memory_get_usage(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if arg_bool(ctx, 0, false) {
        iso.reconcile_memory_accounting();
    }
    Ok(PhpValue::Int(
        iso.reported_memory_usage() as i64 + 2 * 1024 * 1024,
    ))
}

fn bounded_sleep(iso: &mut RequestIsolate, d: std::time::Duration) {
    let d = match iso.limits.deadline {
        Some(dl) => d.min(dl.saturating_duration_since(std::time::Instant::now())),
        None => d,
    };
    std::thread::sleep(d);
}

fn sleep(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_int(ctx, 0, 0);
    if s < 0 {
        return Err(iso.throw_error(
            "ValueError",
            "sleep(): Argument #1 ($seconds) must be greater than or equal to 0",
        ));
    }
    bounded_sleep(iso, std::time::Duration::from_secs(s as u64));
    Ok(PhpValue::Int(0))
}

fn usleep(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let us = arg_int(ctx, 0, 0).max(0);
    bounded_sleep(iso, std::time::Duration::from_micros(us as u64));
    Ok(PhpValue::Null)
}

fn setlocale(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    // PHC has a fixed C locale.
    for index in 1..ctx.args.len() {
        if matches!(arg_str(iso, ctx, index)?.as_str(), "C" | "POSIX" | "0") {
            return Ok(str_val("C"));
        }
    }
    Ok(PhpValue::Bool(false))
}

fn set_include_path(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    // The resolver searches the working directory and the current script directory.
    Ok(if arg_str(iso, ctx, 0)? == "." {
        str_val(".")
    } else {
        PhpValue::Bool(false)
    })
}

fn get_include_path(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(str_val("."))
}

const DEBUG_BACKTRACE_PROVIDE_OBJECT: i64 = 1;
const DEBUG_BACKTRACE_IGNORE_ARGS: i64 = 2;

fn debug_backtrace(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let options = ctx
        .arg(0)
        .map(PhpValue::to_int)
        .unwrap_or(DEBUG_BACKTRACE_PROVIDE_OBJECT);
    let limit = ctx.arg(1).map(PhpValue::to_int).unwrap_or(0);
    let provide_object = options & DEBUG_BACKTRACE_PROVIDE_OBJECT != 0;
    let ignore_args = options & DEBUG_BACKTRACE_IGNORE_ARGS != 0;
    let mut out = PhpArray::new();
    for (count, f) in iso.frames.iter().skip(1).rev().enumerate() {
        if limit > 0 && count as i64 >= limit {
            break;
        }
        let mut e = PhpArray::new();
        if let Some(name) = &f.function_name {
            e.insert("function", str_val(name));
        }
        if let Some(c) = &f.class {
            e.insert("class", str_val(c));
            e.insert(
                "type",
                str_val(if f.this_obj.is_some() { "->" } else { "::" }),
            );
        }
        if provide_object && let Some(id) = f.this_obj {
            e.insert("object", PhpValue::Object(id));
        }
        if !ignore_args {
            e.insert("args", arr_val(iso.trace_arguments(f)));
        }
        e.insert("file", str_val(f.caller.display_file().as_ref()));
        e.insert("line", PhpValue::Int(f.caller_line.into()));
        out.push(arr_val(e));
    }
    Ok(arr_val(out))
}

fn escapeshellarg(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    Ok(str_val(format!("'{}'", s.replace('\'', "'\\''"))))
}

fn mail(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let to = arg_str(iso, ctx, 0)?;
    iso.record_diagnostic(format!(
        "mail(): no local MTA in PHC; message to {to} not sent"
    ));
    Ok(PhpValue::Bool(false))
}

fn gethostbyname(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    use std::net::ToSocketAddrs;
    let host = arg_str(iso, ctx, 0)?;
    if !iso.sandbox.allow_network {
        return Ok(str_val(host));
    }
    Ok(match (host.as_str(), 0).to_socket_addrs() {
        Ok(mut it) => it
            .find(|a| a.is_ipv4())
            .map(|a| str_val(a.ip().to_string()))
            .unwrap_or_else(|| str_val(&host)),
        Err(_) => str_val(host),
    })
}

fn ip2long(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    Ok(s.parse::<std::net::Ipv4Addr>()
        .map(|ip| PhpValue::Int(u32::from(ip) as i64))
        .unwrap_or(PhpValue::Bool(false)))
}

fn long2ip(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let n = arg_int(ctx, 0, 0) as u32;
    Ok(str_val(std::net::Ipv4Addr::from(n).to_string()))
}

#[cfg(test)]
mod tests {
    use phc_vm::{RequestIsolate, ScriptCache};
    use std::sync::Arc;

    #[test]
    fn gc_functions_report_and_collect_cycles() {
        let reg = Arc::new(crate::default_registry());
        let mut iso = RequestIsolate::new(reg, ScriptCache::new());
        let out = iso.execute_source(
            "<?php
            $initial = gc_enabled() ? '1' : '0';
            gc_disable();
            $disabled = gc_enabled() ? '1' : '0';
            gc_enable();
            $reenabled = gc_enabled() ? '1' : '0';

            $a = new stdClass();
            $b = new stdClass();
            $a->b = $b;
            $b->a = $a;
            unset($a, $b);

            $before = gc_status();
            $c1 = gc_collect_cycles();
            $after = gc_status();
            $c2 = gc_collect_cycles();

            $keys = implode(',', array_keys($after));
            echo \"$initial:$disabled:$reenabled|$c1:$c2|{$before['runs']}->{$after['runs']}|{$after['collected']}|$keys\";",
            None,
        );
        assert_eq!(out.exit_code, 0, "{out:?}");
        let text = String::from_utf8(iso.take_output()).expect("utf8");
        assert_eq!(
            text,
            "1:0:1|2:0|0->1|2|runs,collected,threshold,roots,running,protected,full,buffer_size"
        );
    }

    #[test]
    fn gc_disable_still_allows_explicit_collect_cycles() {
        let reg = Arc::new(crate::default_registry());
        let mut iso = RequestIsolate::new(reg, ScriptCache::new());
        let out = iso.execute_source(
            "<?php
            gc_disable();
            $a = new stdClass();
            $a->self = $a;
            unset($a);
            $c = gc_collect_cycles();
            $st = gc_status();
            echo (gc_enabled() ? 'on' : 'off') . ':' . $c . ':' . $st['runs'] . ':' . $st['collected'];",
            None,
        );
        assert_eq!(out.exit_code, 0, "{out:?}");
        assert_eq!(iso.take_output(), b"off:1:1:1");
    }
}
