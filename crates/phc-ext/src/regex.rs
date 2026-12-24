//! PCRE-compatible `preg_*` functions on `fancy-regex` (backtracking, lookaround, backrefs).
//!
//! Patterns are translated from PCRE syntax and cached process-wide; the backtrack limit maps
//! to `PREG_BACKTRACK_LIMIT_ERROR` instead of hanging the worker (ReDoS containment).

use crate::{NativeResult, arg_int, arg_str, arr_val, str_val};
use fancy_regex::{Captures, Regex, RegexBuilder};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate, VmSignal};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

const OFFSET_CAPTURE: i64 = 256;
const UNMATCHED_AS_NULL: i64 = 512;
const SET_ORDER: i64 = 2;
const SPLIT_NO_EMPTY: i64 = 1;
const SPLIT_DELIM_CAPTURE: i64 = 2;
const SPLIT_OFFSET_CAPTURE: i64 = 4;
const BACKTRACK_LIMIT: usize = 1_000_000;
const CACHE_CAP: usize = 4096;

#[derive(Default)]
pub struct PregState {
    pub last_error: i64,
}

pub struct Compiled {
    pub regex: Regex,
    pub names: Vec<Option<String>>,
}

fn cache() -> &'static Mutex<HashMap<String, Arc<Compiled>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Compiled>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_function("preg_match", preg_match);
    reg.register_function("preg_match_all", preg_match_all);
    reg.register_function("preg_replace", preg_replace);
    reg.register_function("preg_replace_callback", preg_replace_callback);
    reg.register_function("preg_replace_callback_array", preg_replace_callback_array);
    reg.register_function("preg_split", preg_split);
    reg.register_function("preg_quote", preg_quote);
    reg.register_function("preg_grep", preg_grep);
    reg.register_function("preg_last_error", preg_last_error);
    reg.register_function("preg_last_error_msg", preg_last_error_msg);
}

/// Splits `/body/flags` and translates PCRE syntax to fancy-regex syntax.
pub fn translate(pattern: &str) -> Result<String, String> {
    let p = pattern.trim_start();
    let mut chars = p.chars();
    let Some(delim) = chars.next() else {
        return Err("Empty regular expression".into());
    };
    if delim.is_alphanumeric() || delim == '\\' {
        return Err("Delimiter must not be alphanumeric, backslash, or NUL".into());
    }
    let end_delim = match delim {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        d => d,
    };
    let rest = &p[delim.len_utf8()..];
    let end = if end_delim == delim {
        let mut idx = None;
        let mut escaped = false;
        for (i, c) in rest.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if c == '\\' {
                escaped = true;
            } else if c == end_delim {
                idx = Some(i);
                break;
            }
        }
        idx
    } else {
        rest.rfind(end_delim)
    };
    let Some(end) = end else {
        return Err(format!("No ending delimiter '{end_delim}' found"));
    };
    let body = &rest[..end];
    let flags = &rest[end + end_delim.len_utf8()..];

    let mut inline = String::new();
    let mut multiline = false;
    let mut dollar_end_only = false;
    let mut anchored = false;
    for f in flags.chars() {
        match f {
            'i' => inline.push('i'),
            'm' => {
                inline.push('m');
                multiline = true;
            }
            's' => inline.push('s'),
            'x' => inline.push('x'),
            'U' => inline.push('U'),
            'u' | 'S' | 'X' | 'J' => {}
            'D' => dollar_end_only = true,
            'A' => anchored = true,
            '\n' | '\r' | ' ' => {}
            other => return Err(format!("Unknown modifier '{other}'")),
        }
    }

    let mut out = String::with_capacity(body.len() + 16);
    if !inline.is_empty() {
        out.push_str(&format!("(?{inline})"));
    }
    if anchored {
        out.push_str("\\G(?:");
    }
    let b: Vec<char> = body.chars().collect();
    let mut i = 0;
    let mut in_class = false;
    let mut assertion_conditions = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c == '\\' && i + 1 < b.len() {
            let n = b[i + 1];
            if n == '0' {
                // PCRE's leading-zero escapes are octal literals, not backreferences.
                // Normalize them before fancy-regex parses character classes.
                let mut end = i + 2;
                while end < b.len() && end < i + 4 && matches!(b[end], '0'..='7') {
                    end += 1;
                }
                let digits: String = b[i + 1..end].iter().collect();
                let value = u32::from_str_radix(&digits, 8).expect("octal digits");
                out.push_str(&format!("\\x{value:02X}"));
                i = end;
                continue;
            }
            match (n, in_class) {
                // PCRE treats these escaped punctuation marks literally. In
                // fancy-regex they are word-boundary assertions outside a class.
                ('<' | '>', _) => out.push(n),
                ('Z', false) => out.push_str("(?=\\n?\\z)"),
                ('h', _) => out.push_str(if in_class { " \\t" } else { "[ \\t]" }),
                ('H', false) => out.push_str("[^ \\t]"),
                ('R', false) => out.push_str("(?:\\r\\n|\\n|\\r)"),
                ('e', _) => out.push_str("\\x1b"),
                ('/', _) => out.push('/'),
                _ => {
                    out.push(c);
                    out.push(n);
                }
            }
            i += 2;
            continue;
        }
        if in_class {
            match c {
                ']' => {
                    in_class = false;
                    out.push(']');
                }
                '[' if b.get(i + 1) == Some(&':') => {
                    let close = b[i..].iter().collect::<String>().find(":]");
                    match close {
                        Some(off) => {
                            let seg: String = b[i..i + off + 2].iter().collect();
                            out.push_str(&seg);
                            i += seg.chars().count();
                            continue;
                        }
                        None => out.push_str("\\["),
                    }
                }
                '[' => out.push_str("\\["),
                '&' | '~' if b.get(i + 1) == Some(&c) => {
                    out.push('\\');
                    out.push(c);
                }
                '-' if b.get(i + 1) == Some(&'-') => out.push_str("\\-"),
                _ => out.push(c),
            }
            i += 1;
            continue;
        }
        if c == '(' {
            let condition = i >= 2
                && b[i - 2..i] == ['(', '?']
                && b.get(i + 1) == Some(&'?')
                && (matches!(b.get(i + 2), Some('=' | '!'))
                    || (b.get(i + 2) == Some(&'<') && matches!(b.get(i + 3), Some('=' | '!'))));
            assertion_conditions.push(condition);
            if b.get(i + 1) == Some(&'?')
                && b.get(i + 2) == Some(&'(')
                && b.get(i + 3) == Some(&'?')
                && (matches!(b.get(i + 4), Some('=' | '!'))
                    || (b.get(i + 4) == Some(&'<') && matches!(b.get(i + 5), Some('=' | '!'))))
            {
                // fancy-regex expects a complete lookaround expression inside
                // its condition: (?(?=a)b|c) becomes (?((?=a))b|c).
                out.push_str("(?(");
                i += 2;
                continue;
            }
        } else if c == ')' && assertion_conditions.pop().unwrap_or(false) {
            out.push(')');
        }
        match c {
            '(' if b.get(i + 1) == Some(&'?') && b.get(i + 2) == Some(&'&') => {
                let Some(close) = b[i + 3..].iter().position(|&x| x == ')') else {
                    return Err("Unterminated named subroutine call".into());
                };
                let end = i + 3 + close;
                let name: String = b[i + 3..end].iter().collect();
                out.push_str(&format!("\\g<{name}>"));
                assertion_conditions.pop();
                i = end + 1;
                continue;
            }
            '[' => {
                in_class = true;
                out.push('[');
                if b.get(i + 1) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                if b.get(i + 1) == Some(&']') {
                    out.push_str("\\]");
                    i += 1;
                }
            }
            '$' if !multiline && !dollar_end_only => out.push_str("(?=\\n?\\z)"),
            '$' if dollar_end_only && !multiline => out.push_str("\\z"),
            '(' if b.get(i + 1) == Some(&'?')
                && b.get(i + 2) == Some(&'P')
                && b.get(i + 3) == Some(&'=') =>
            {
                let close = b[i..].iter().position(|&x| x == ')').map(|p| p + i);
                match close {
                    Some(cl) => {
                        let name: String = b[i + 4..cl].iter().collect();
                        out.push_str(&format!("\\k<{name}>"));
                        assertion_conditions.pop();
                        i = cl + 1;
                        continue;
                    }
                    None => out.push('('),
                }
            }
            '(' if b.get(i + 1) == Some(&'?')
                && b.get(i + 2) == Some(&'P')
                && b.get(i + 3) == Some(&'<') =>
            {
                out.push_str("(?<");
                i += 4;
                continue;
            }
            _ => out.push(c),
        }
        i += 1;
    }
    if anchored {
        out.push(')');
    }
    Ok(out)
}

pub fn compile(pattern: &str) -> Result<Arc<Compiled>, String> {
    if let Ok(guard) = cache().lock()
        && let Some(c) = guard.get(pattern)
    {
        return Ok(Arc::clone(c));
    }
    let translated = translate(pattern)?;
    let regex = RegexBuilder::new(&translated)
        .backtrack_limit(BACKTRACK_LIMIT)
        .build()
        .map_err(|e| format!("Compilation failed: {e}"))?;
    let names = regex
        .capture_names()
        .map(|n| n.map(str::to_string))
        .collect();
    let compiled = Arc::new(Compiled { regex, names });
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= CACHE_CAP {
        guard.clear();
    }
    guard.insert(pattern.to_string(), Arc::clone(&compiled));
    Ok(compiled)
}

fn compile_or_warn(
    iso: &mut RequestIsolate,
    fname: &str,
    pattern: &str,
) -> Result<Option<Arc<Compiled>>, VmSignal> {
    match compile(pattern) {
        Ok(c) => Ok(Some(c)),
        Err(e) => {
            iso.warn(&format!("{fname}(): {e}"))?;
            iso.ext_state.get_mut::<PregState>().last_error = 1;
            Ok(None)
        }
    }
}

fn set_error(iso: &mut RequestIsolate, code: i64) {
    iso.ext_state.get_mut::<PregState>().last_error = code;
}

fn byte_offset_to_php(_subject: &str, byte_off: usize) -> i64 {
    byte_off as i64
}

fn php_offset_to_byte(subject: &str, php_off: i64) -> usize {
    if php_off <= 0 {
        return 0;
    }
    let mut count = 0i64;
    for (i, c) in subject.char_indices() {
        if count >= php_off {
            return i;
        }
        count += c.len_utf8() as i64;
    }
    subject.len()
}

fn group_value(subject: &str, caps: &Captures<'_, str>, g: usize, flags: i64) -> PhpValue {
    let m = caps.get(g);
    let text = match m {
        Some(m) => str_val(m.as_str()),
        None if flags & UNMATCHED_AS_NULL != 0 => PhpValue::Null,
        None => str_val(""),
    };
    if flags & OFFSET_CAPTURE != 0 {
        let off = m
            .map(|m| byte_offset_to_php(subject, m.start()))
            .unwrap_or(-1);
        arr_val(PhpArray::from_vec(vec![text, PhpValue::Int(off)]))
    } else {
        text
    }
}

fn captures_to_array(
    c: &Compiled,
    subject: &str,
    caps: &Captures<'_, str>,
    flags: i64,
    trim: bool,
) -> PhpArray {
    let mut last = caps.len();
    if trim && flags & UNMATCHED_AS_NULL == 0 {
        while last > 1 && caps.get(last - 1).is_none() {
            last -= 1;
        }
    }
    let mut out = PhpArray::new();
    for g in 0..last {
        let v = group_value(subject, caps, g, flags);
        if let Some(Some(name)) = c.names.get(g) {
            out.insert(ArrayKey::Str(name.as_str().into()), v.clone());
        }
        out.insert(ArrayKey::Int(g as i64), v);
    }
    out
}

fn preg_match(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let pattern = arg_str(iso, ctx, 0)?;
    let bytes = crate::arg_bytes(iso, ctx, 1)?;
    // PCRE without /u matches individual bytes. Use the byte engine for
    // non-ASCII subjects when it supports the pattern.
    if !bytes.is_ascii()
        && !pattern
            .chars()
            .rev()
            .take_while(char::is_ascii_alphabetic)
            .any(|c| c == 'u')
        && let Ok(source) = translate(&pattern)
        && let Ok(re) = regex::bytes::RegexBuilder::new(&source)
            .unicode(false)
            .build()
    {
        let flags = arg_int(ctx, 3, 0);
        let offset = arg_int(ctx, 4, 0);
        let pos = if offset < 0 {
            bytes.len().saturating_sub(offset.unsigned_abs() as usize)
        } else {
            offset as usize
        };
        let caps = (pos <= bytes.len())
            .then(|| re.captures_at(&bytes, pos))
            .flatten();
        let found = caps.is_some();
        if ctx.len() > 2 {
            let mut out = PhpArray::new();
            if let Some(caps) = caps {
                let mut last = caps.len();
                if flags & UNMATCHED_AS_NULL == 0 {
                    while last > 0 && caps.get(last - 1).is_none() {
                        last -= 1;
                    }
                }
                for (i, name) in re.capture_names().take(last).enumerate() {
                    let m = caps.get(i);
                    let mut v = match m {
                        Some(m) => crate::bytes_val(m.as_bytes()),
                        None if flags & UNMATCHED_AS_NULL != 0 => PhpValue::Null,
                        None => str_val(""),
                    };
                    if flags & OFFSET_CAPTURE != 0 {
                        v = arr_val(PhpArray::from_vec(vec![
                            v,
                            PhpValue::Int(m.map_or(-1, |m| m.start() as i64)),
                        ]));
                    }
                    if let Some(key) = name {
                        out.insert(key, v.clone());
                    }
                    out.insert(i as i64, v);
                }
            }
            ctx.set_out_arg(2, arr_val(out));
        }
        set_error(iso, 0);
        return Ok(PhpValue::Int(i64::from(found)));
    }
    let Ok(subject) = std::str::from_utf8(&bytes) else {
        set_error(iso, 4);
        return Ok(PhpValue::Bool(false));
    };
    let flags = arg_int(ctx, 3, 0);
    let offset = php_offset_to_byte(subject, arg_int(ctx, 4, 0));
    let Some(c) = compile_or_warn(iso, "preg_match", &pattern)? else {
        return Ok(PhpValue::Bool(false));
    };
    match c.regex.captures_from_pos(subject, offset) {
        Ok(Some(caps)) => {
            if ctx.len() > 2 {
                ctx.set_out_arg(
                    2,
                    arr_val(captures_to_array(&c, subject, &caps, flags, true)),
                );
            }
            set_error(iso, 0);
            Ok(PhpValue::Int(1))
        }
        Ok(None) => {
            if ctx.len() > 2 {
                ctx.set_out_arg(2, PhpValue::empty_array());
            }
            set_error(iso, 0);
            Ok(PhpValue::Int(0))
        }
        Err(_) => {
            set_error(iso, 2);
            Ok(PhpValue::Bool(false))
        }
    }
}

/// Iterates all non-overlapping matches, advancing past empty matches by one char.
fn for_each_match(
    c: &Compiled,
    subject: &str,
    start: usize,
    limit: Option<usize>,
    mut f: impl FnMut(&Captures<'_, str>) -> Result<(), VmSignal>,
) -> Result<Result<usize, ()>, VmSignal> {
    let mut pos = start;
    let mut count = 0;
    while pos <= subject.len() {
        if limit.is_some_and(|l| count >= l) {
            break;
        }
        let caps = match c.regex.captures_from_pos(subject, pos) {
            Ok(Some(caps)) => caps,
            Ok(None) => break,
            Err(_) => return Ok(Err(())),
        };
        let Some(m) = caps.get(0) else { break };
        f(&caps)?;
        count += 1;
        pos = if m.end() == m.start() {
            match subject[m.end()..].chars().next() {
                Some(ch) => m.end() + ch.len_utf8(),
                None => break,
            }
        } else {
            m.end()
        };
    }
    Ok(Ok(count))
}

fn preg_match_all(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let pattern = arg_str(iso, ctx, 0)?;
    let bytes = crate::arg_bytes(iso, ctx, 1)?;
    let Ok(subject) = std::str::from_utf8(&bytes) else {
        set_error(iso, 4);
        return Ok(PhpValue::Bool(false));
    };
    let flags = arg_int(ctx, 3, 0);
    let offset = php_offset_to_byte(subject, arg_int(ctx, 4, 0));
    let Some(c) = compile_or_warn(iso, "preg_match_all", &pattern)? else {
        return Ok(PhpValue::Bool(false));
    };
    let ngroups = c.regex.captures_len();
    let mut sets: Vec<PhpArray> = Vec::new();
    let mut columns: Vec<PhpArray> = vec![PhpArray::new(); ngroups];
    let res = for_each_match(&c, subject, offset, None, |caps| {
        if flags & SET_ORDER != 0 {
            sets.push(captures_to_array(&c, subject, caps, flags, true));
        } else {
            for (g, col) in columns.iter_mut().enumerate() {
                col.push(group_value(subject, caps, g, flags));
            }
        }
        Ok(())
    })?;
    let Ok(count) = res else {
        set_error(iso, 2);
        return Ok(PhpValue::Bool(false));
    };
    if ctx.len() > 2 {
        let out = if flags & SET_ORDER != 0 {
            PhpArray::from_vec(sets.into_iter().map(arr_val).collect())
        } else {
            let mut out = PhpArray::new();
            for (g, col) in columns.into_iter().enumerate() {
                let v = arr_val(col);
                if let Some(Some(name)) = c.names.get(g) {
                    out.insert(ArrayKey::Str(name.as_str().into()), v.clone());
                }
                out.insert(ArrayKey::Int(g as i64), v);
            }
            out
        };
        ctx.set_out_arg(2, arr_val(out));
    }
    set_error(iso, 0);
    Ok(PhpValue::Int(count as i64))
}

/// Expands `$1`, `\1`, `${1}` and `$0` references in a replacement string.
fn expand_replacement(rep: &str, caps: &Captures<'_, str>) -> String {
    let b = rep.as_bytes();
    let mut out = String::with_capacity(rep.len());
    let mut i = 0;
    let group = |n: usize| caps.get(n).map(|m| m.as_str()).unwrap_or("");
    while i < b.len() {
        let c = b[i];
        if (c == b'$' || c == b'\\') && i + 1 < b.len() {
            if c == b'$'
                && b[i + 1] == b'{'
                && let Some(close) = rep[i + 2..].find('}')
                && let Ok(n) = rep[i + 2..i + 2 + close].parse::<usize>()
            {
                out.push_str(group(n));
                i += close + 3;
                continue;
            }
            if b[i + 1].is_ascii_digit() {
                let mut j = i + 1;
                while j < b.len() && j < i + 3 && b[j].is_ascii_digit() {
                    j += 1;
                }
                let n: usize = rep[i + 1..j].parse().unwrap_or(0);
                out.push_str(group(n));
                i = j;
                continue;
            }
            if c == b'\\' && b[i + 1] == b'\\' {
                out.push('\\');
                i += 2;
                continue;
            }
        }
        let ch = rep[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn replace_in(
    iso: &mut RequestIsolate,
    patterns: &[String],
    reps: &[String],
    subject: &str,
    limit: Option<usize>,
    count: &mut i64,
    fname: &str,
) -> Result<Option<String>, VmSignal> {
    let mut cur = subject.to_string();
    for (pi, pat) in patterns.iter().enumerate() {
        let Some(c) = compile_or_warn(iso, fname, pat)? else {
            return Ok(None);
        };
        let mut out = String::with_capacity(cur.len());
        let mut last = 0;
        let src = cur.clone();
        let res = for_each_match(&c, &src, 0, limit, |caps| {
            let Some(m) = caps.get(0) else { return Ok(()) };
            out.push_str(&src[last..m.start()]);
            let rep = reps.get(pi).map(String::as_str).unwrap_or("");
            out.push_str(&expand_replacement(rep, caps));
            last = m.end();
            *count += 1;
            Ok(())
        })?;
        if res.is_err() {
            set_error(iso, 2);
            return Ok(None);
        }
        out.push_str(&src[last..]);
        cur = out;
    }
    Ok(Some(cur))
}

fn preg_replace(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let fname = "preg_replace";
    let pat_arg = ctx.arg_or_null(0);
    let patterns: Vec<String> = match &pat_arg {
        PhpValue::Array(a) => a.values().map(PhpValue::to_php_string).collect(),
        v => vec![iso.to_str(v)?],
    };
    let rep_arg = ctx.arg_or_null(1);
    let replacer = match &rep_arg {
        PhpValue::Array(a) => a.values().map(PhpValue::to_php_string).collect::<Vec<_>>(),
        v => vec![iso.to_str(v)?; patterns.len()],
    };
    let limit = match arg_int(ctx, 3, -1) {
        n if n < 0 => None,
        n => Some(n as usize),
    };
    let mut count = 0i64;
    let subject = ctx.arg_or_null(2);
    let result = match &subject {
        PhpValue::Array(items) => {
            let mut out = PhpArray::new();
            for (k, v) in items.iter() {
                let s = iso.to_str(v)?;
                if let Some(r) =
                    replace_in(iso, &patterns, &replacer, &s, limit, &mut count, fname)?
                {
                    out.insert(k.clone(), str_val(r));
                }
            }
            arr_val(out)
        }
        v => {
            let s = iso.to_str(v)?;
            match replace_in(iso, &patterns, &replacer, &s, limit, &mut count, fname)? {
                Some(r) => str_val(r),
                None => PhpValue::Null,
            }
        }
    };
    if ctx.len() > 4 {
        ctx.set_out_arg(4, PhpValue::Int(count));
    }
    Ok(result)
}

fn preg_replace_callback(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let cb = ctx.arg_or_null(1);
    let patterns = match ctx.arg_or_null(0) {
        PhpValue::Array(a) => a
            .values()
            .map(|v| (v.to_php_string(), cb.clone()))
            .collect(),
        v => vec![(iso.to_str(&v)?, cb)],
    };
    Replacement::start(iso, ctx, patterns, 2)
}
fn preg_replace_callback_array(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = crate::arg_array(iso, ctx, 0, "preg_replace_callback_array")?;
    let patterns = a
        .iter()
        .map(|(k, v)| (k.to_php_value().to_php_string(), v.clone()))
        .collect();
    Replacement::start(iso, ctx, patterns, 1)
}

struct Replacement {
    patterns: Vec<(Arc<Compiled>, PhpValue)>,
    subject_arg: usize,
    subject: usize,
    pattern: usize,
    src: String,
    out: String,
    last: usize,
    pos: usize,
    matches: usize,
    count: i64,
}
impl Replacement {
    fn start(
        iso: &mut RequestIsolate,
        ctx: &mut CallContext,
        raw: Vec<(String, PhpValue)>,
        subject_arg: usize,
    ) -> NativeResult {
        let mut patterns = vec![];
        let name = if subject_arg == 1 {
            "preg_replace_callback_array"
        } else {
            "preg_replace_callback"
        };
        for (pattern, cb) in raw {
            let Some(compiled) = compile_or_warn(iso, name, &pattern)? else {
                return Ok(PhpValue::Null);
            };
            patterns.push((compiled, cb));
        }
        ctx.scratch.push(PhpValue::empty_array());
        Self {
            patterns,
            subject_arg,
            subject: 0,
            pattern: 0,
            src: String::new(),
            out: String::new(),
            last: 0,
            pos: 0,
            matches: 0,
            count: 0,
        }
        .advance(iso, ctx)
    }
    fn advance(mut self, iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
        let arg = self.subject_arg;
        let limit = usize::try_from(arg_int(ctx, arg + 1, -1)).unwrap_or(usize::MAX);
        let flags = arg_int(ctx, arg + 3, 0);
        let subject = ctx.arg_or_null(arg);
        loop {
            let key = match &subject {
                PhpValue::Array(a) => {
                    let Some((key, v)) = a.get_index(self.subject) else {
                        break;
                    };
                    if self.pattern == 0 && self.matches == 0 {
                        self.src = iso.to_str(v)?;
                    }
                    Some(key)
                }
                v => {
                    if self.pattern == 0 && self.matches == 0 {
                        self.src = iso.to_str(v)?;
                    }
                    None
                }
            };
            while let Some((c, cb)) = self.patterns.get(self.pattern) {
                if self.pos <= self.src.len() && self.matches < limit {
                    let caps = match c.regex.captures_from_pos(self.src.as_str(), self.pos) {
                        Ok(caps) => caps,
                        Err(_) => {
                            set_error(iso, 2);
                            return Ok(PhpValue::Null);
                        }
                    };
                    if let Some(caps) = caps
                        && let Some(m) = caps.get(0)
                    {
                        self.out.push_str(&self.src[self.last..m.start()]);
                        self.last = m.end();
                        self.pos = m.end()
                            + if m.start() == m.end() {
                                self.src[m.end()..].chars().next().map_or(1, char::len_utf8)
                            } else {
                                0
                            };
                        self.matches += 1;
                        self.count += 1;
                        let groups = arr_val(captures_to_array(c, &self.src, &caps, flags, true));
                        return ctx.invoke(cb.clone(), vec![groups], move |iso, ctx, answer| {
                            self.out.push_str(&iso.to_str(&answer?.0)?);
                            self.advance(iso, ctx)
                        });
                    }
                }
                self.out.push_str(&self.src[self.last..]);
                self.src = std::mem::take(&mut self.out);
                self.pattern += 1;
                self.matches = 0;
                self.last = 0;
                self.pos = 0;
            }
            let Some(key) = key else { break };
            ctx.scratch[0]
                .as_array_mut()
                .unwrap()
                .insert(key, str_val(std::mem::take(&mut self.src)));
            self.subject += 1;
            self.pattern = 0;
        }
        if ctx.len() > arg + 2 {
            ctx.set_out_arg(arg + 2, PhpValue::Int(self.count));
        }
        set_error(iso, 0);
        Ok(if matches!(subject, PhpValue::Array(_)) {
            ctx.scratch.pop().unwrap()
        } else {
            str_val(self.src)
        })
    }
}

fn preg_split(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let pattern = arg_str(iso, ctx, 0)?;
    let bytes = crate::arg_bytes(iso, ctx, 1)?;
    let Ok(subject) = std::str::from_utf8(&bytes) else {
        set_error(iso, 4);
        return Ok(PhpValue::Bool(false));
    };
    let limit = match arg_int(ctx, 2, -1) {
        n if n <= 0 => None,
        n => Some(n as usize),
    };
    let flags = arg_int(ctx, 3, 0);
    let Some(c) = compile_or_warn(iso, "preg_split", &pattern)? else {
        return Ok(PhpValue::Bool(false));
    };
    let mut pieces: Vec<(String, usize)> = Vec::new();
    let mut last = 0;
    let no_empty = flags & SPLIT_NO_EMPTY != 0;
    let push = |pieces: &mut Vec<(String, usize)>, s: &str, off: usize| {
        if !(no_empty && s.is_empty()) {
            pieces.push((s.to_string(), off));
        }
    };
    let mut pos = 0;
    loop {
        if limit.is_some_and(|l| pieces.len() + 1 >= l) {
            break;
        }
        let caps = match c.regex.captures_from_pos(subject, pos) {
            Ok(Some(caps)) => caps,
            Ok(None) => break,
            Err(_) => {
                set_error(iso, 2);
                return Ok(PhpValue::Bool(false));
            }
        };
        let Some(m) = caps.get(0) else { break };
        if m.end() == m.start() {
            if m.start() >= subject.len() {
                break;
            }
            if m.start() == last {
                let next = m.start()
                    + subject[m.start()..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                if no_empty || m.start() == 0 {
                    pos = next;
                    continue;
                }
            }
        }
        push(&mut pieces, &subject[last..m.start()], last);
        if flags & SPLIT_DELIM_CAPTURE != 0 {
            for g in 1..caps.len() {
                if let Some(gm) = caps.get(g) {
                    push(&mut pieces, gm.as_str(), gm.start());
                }
            }
        }
        last = m.end();
        pos = if m.end() == m.start() {
            m.end() + subject[m.end()..].chars().next().map_or(1, char::len_utf8)
        } else {
            m.end()
        };
        if pos > subject.len() {
            break;
        }
    }
    push(&mut pieces, &subject[last.min(subject.len())..], last);
    let items = pieces
        .into_iter()
        .map(|(s, off)| {
            if flags & SPLIT_OFFSET_CAPTURE != 0 {
                arr_val(PhpArray::from_vec(vec![
                    str_val(s),
                    PhpValue::Int(byte_offset_to_php(subject, off)),
                ]))
            } else {
                str_val(s)
            }
        })
        .collect();
    set_error(iso, 0);
    Ok(arr_val(PhpArray::from_vec(items)))
}

fn preg_quote(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let delim = match ctx.arg(1) {
        None | Some(PhpValue::Null) => None,
        Some(_) => arg_str(iso, ctx, 1)?.chars().next(),
    };
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if ".\\+*?[^]$(){}=!<>|:-#/".contains(c) && (c != '/' || delim == Some('/'))
            || Some(c) == delim
        {
            out.push('\\');
            out.push(c);
        } else if c == '\0' {
            out.push_str("\\000");
        } else {
            out.push(c);
        }
    }
    Ok(str_val(out))
}

fn preg_grep(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let pattern = arg_str(iso, ctx, 0)?;
    let input = crate::arg_array(iso, ctx, 1, "preg_grep")?;
    let invert = arg_int(ctx, 2, 0) & 1 != 0;
    let Some(c) = compile_or_warn(iso, "preg_grep", &pattern)? else {
        return Ok(PhpValue::Bool(false));
    };
    let mut out = PhpArray::new();
    for (k, v) in input.iter() {
        let s = iso.to_str(v)?;
        let matched = c.regex.is_match(&s).unwrap_or(false);
        if matched != invert {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(arr_val(out))
}

fn preg_last_error(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(
        iso.ext_state.get_mut::<PregState>().last_error,
    ))
}

fn preg_last_error_msg(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(
        match iso.ext_state.get_mut::<PregState>().last_error {
            0 => "No error",
            1 => "Internal error",
            2 => "Backtrack limit exhausted",
            3 => "Recursion limit exhausted",
            4 => "Malformed UTF-8 characters, possibly incorrectly encoded",
            _ => "Unknown error",
        },
    ))
}
