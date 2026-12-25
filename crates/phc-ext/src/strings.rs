//! String functions. Byte semantics follow PHP (`strlen("é") === 2`); `mb_*` work on chars.

use crate::{
    NativeResult, arg_array, arg_bool, arg_bytes, arg_int, arg_str, arr_val, bytes_val, str_val,
    value_error,
};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate, VmSignal};

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("strlen", strlen),
        ("substr", substr),
        ("substr_compare", substr_compare),
        ("strpos", strpos),
        ("stripos", stripos),
        ("strrpos", strrpos),
        ("strripos", strripos),
        ("strstr", strstr),
        ("stristr", stristr),
        ("strrchr", strrchr),
        ("str_contains", str_contains),
        ("str_starts_with", str_starts_with),
        ("str_ends_with", str_ends_with),
        ("str_replace", str_replace),
        ("str_ireplace", str_ireplace),
        ("substr_replace", substr_replace),
        ("substr_count", substr_count),
        ("strtolower", strtolower),
        ("strtoupper", strtoupper),
        ("ucfirst", ucfirst),
        ("lcfirst", lcfirst),
        ("ucwords", ucwords),
        ("trim", trim),
        ("ltrim", ltrim),
        ("rtrim", rtrim),
        ("chop", rtrim),
        ("explode", explode),
        ("implode", implode),
        ("join", implode),
        ("str_split", str_split),
        ("chunk_split", chunk_split),
        ("soundex", soundex),
        ("strtok", strtok),
        ("sscanf", sscanf),
        ("str_pad", str_pad),
        ("str_repeat", str_repeat),
        ("strrev", strrev),
        ("strcmp", strcmp),
        ("strcasecmp", strcasecmp),
        ("strncmp", strncmp),
        ("strncasecmp", strncasecmp),
        ("strnatcmp", strnatcmp),
        ("strnatcasecmp", strnatcasecmp),
        ("str_word_count", str_word_count),
        ("wordwrap", wordwrap),
        ("nl2br", nl2br),
        ("strip_tags", strip_tags),
        ("addslashes", addslashes),
        ("stripslashes", stripslashes),
        ("addcslashes", addcslashes),
        ("stripcslashes", stripcslashes),
        ("quotemeta", quotemeta),
        ("chr", chr),
        ("ord", ord),
        ("sprintf", sprintf),
        ("vsprintf", vsprintf),
        ("printf", printf),
        ("vprintf", vprintf),
        ("number_format", number_format),
        ("htmlspecialchars", htmlspecialchars),
        ("htmlspecialchars_decode", htmlspecialchars_decode),
        ("htmlentities", htmlspecialchars),
        ("html_entity_decode", html_entity_decode),
        ("strtr", strtr),
        ("similar_text", similar_text),
        ("levenshtein", levenshtein),
        ("lcg_value", lcg_value),
        ("mb_strlen", mb_strlen),
        ("mb_substr", mb_substr),
        ("mb_strtolower", mb_strtolower),
        ("mb_strtoupper", mb_strtoupper),
        ("mb_strpos", mb_strpos),
        ("mb_stripos", mb_stripos),
        ("mb_str_split", mb_str_split),
        ("mb_str_pad", mb_str_pad),
        ("mb_internal_encoding", mb_internal_encoding),
        ("mb_check_encoding", mb_check_encoding),
        ("mb_convert_case", mb_convert_case),
        ("mb_strwidth", mb_strlen),
        ("mb_strimwidth", mb_strimwidth),
        ("mb_convert_encoding", mb_convert_encoding),
        ("mb_substr_count", substr_count),
        ("utf8_encode", utf8_encode),
        ("utf8_decode", utf8_decode),
        ("iconv", iconv),
        ("ctype_digit", ctype_digit),
        ("ctype_alpha", ctype_alpha),
        ("ctype_alnum", ctype_alnum),
        ("ctype_upper", ctype_upper),
        ("ctype_lower", ctype_lower),
        ("ctype_space", ctype_space),
        ("ctype_xdigit", ctype_xdigit),
        ("ctype_punct", ctype_punct),
        ("is_string", is_string),
        ("is_int", is_int),
        ("is_integer", is_int),
        ("is_long", is_int),
        ("is_float", is_float),
        ("is_double", is_float),
        ("is_bool", is_bool),
        ("is_array", is_array),
        ("is_null", is_null),
        ("is_scalar", is_scalar),
        ("is_numeric", is_numeric),
        ("is_resource", is_resource),
        ("intval", intval),
        ("floatval", floatval),
        ("doubleval", floatval),
        ("strval", strval),
        ("boolval", boolval),
        ("settype", settype),
        ("str_word_count", str_word_count),
        ("ucwords", ucwords),
        ("strpbrk", strpbrk),
        ("strspn", strspn),
        ("strcspn", strcspn),
        ("count_chars", count_chars),
    ];
    for (name, f) in fns {
        reg.register_function(name, *f);
    }
}

// ----- helpers -----

fn b<'a>(
    iso: &mut RequestIsolate,
    ctx: &'a CallContext,
    i: usize,
) -> Result<std::borrow::Cow<'a, [u8]>, VmSignal> {
    arg_bytes(iso, ctx, i)
}

/// PHP offset normalization: negative counts from the end; clamps into [0, len].
fn norm_offset(offset: i64, len: usize) -> usize {
    if offset < 0 {
        len.saturating_sub(offset.unsigned_abs() as usize)
    } else {
        (offset as usize).min(len)
    }
}

fn find_bytes(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return (from <= hay.len()).then_some(from);
    }
    if from > hay.len() || needle.len() > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn rfind_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    if needle.is_empty() {
        return Some(hay.len());
    }
    hay.windows(needle.len()).rposition(|w| w == needle)
}

fn offset_error(iso: &mut RequestIsolate, fname: &str) -> VmSignal {
    value_error(
        iso,
        &format!("{fname}(): Argument #3 ($offset) must be contained in argument #1 ($haystack)"),
    )
}

// ----- basic -----

fn strlen(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if let Some(PhpValue::Array(_)) = ctx.arg(0) {
        return Err(iso.throw_error(
            "TypeError",
            "strlen(): Argument #1 ($string) must be of type string, array given",
        ));
    }
    Ok(PhpValue::Int(b(iso, ctx, 0)?.len() as i64))
}

pub(crate) fn substr_bytes(bytes: &[u8], start: i64, len: Option<i64>) -> &[u8] {
    let n = bytes.len();
    let s = norm_offset(start, n);
    let e = match len {
        None => n,
        Some(l) if l < 0 => n.saturating_sub(l.unsigned_abs() as usize),
        Some(l) => s.saturating_add(l as usize).min(n),
    };
    if e <= s { &[] } else { &bytes[s..e] }
}

fn substr(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let bytes = b(iso, ctx, 0)?;
    let start = arg_int(ctx, 1, 0);
    let len = match ctx.arg(2) {
        None | Some(PhpValue::Null) => None,
        Some(v) => Some(v.to_int()),
    };
    Ok(bytes_val(substr_bytes(&bytes, start, len)))
}

fn substr_compare(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut haystack = b(iso, ctx, 0)?;
    let mut needle = b(iso, ctx, 1)?;
    let offset = arg_int(ctx, 2, 0);
    let length = match ctx.arg(3) {
        None | Some(PhpValue::Null) => None,
        Some(value) => {
            let length = value.to_int();
            if length < 0 {
                return Err(value_error(
                    iso,
                    "substr_compare(): Argument #4 ($length) must be greater than or equal to 0",
                ));
            }
            if length == 0 {
                return Ok(PhpValue::Int(0));
            }
            Some(length as usize)
        }
    };
    if offset > haystack.len() as i64 {
        return Err(value_error(
            iso,
            "substr_compare(): Argument #3 ($offset) must be contained in argument #1 ($haystack)",
        ));
    }
    if arg_bool(ctx, 4, false) {
        haystack.to_mut().make_ascii_lowercase();
        needle.to_mut().make_ascii_lowercase();
    }
    let tail = &haystack[norm_offset(offset, haystack.len())..];
    let length = length.unwrap_or(tail.len().max(needle.len()));
    Ok(sign(
        tail[..length.min(tail.len())].cmp(&needle[..length.min(needle.len())]),
    ))
}

fn strpos_impl(iso: &mut RequestIsolate, ctx: &CallContext, ci: bool, fname: &str) -> NativeResult {
    let mut hay = b(iso, ctx, 0)?;
    let mut needle = b(iso, ctx, 1)?;
    if ci {
        hay.to_mut().make_ascii_lowercase();
        needle.to_mut().make_ascii_lowercase();
    }
    let off = arg_int(ctx, 2, 0);
    if off.unsigned_abs() as usize > hay.len() {
        return Err(offset_error(iso, fname));
    }
    let from = norm_offset(off, hay.len());
    Ok(find_bytes(&hay, &needle, from)
        .map(|p| PhpValue::Int(p as i64))
        .unwrap_or(PhpValue::Bool(false)))
}

fn strpos(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    strpos_impl(iso, ctx, false, "strpos")
}

fn stripos(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    strpos_impl(iso, ctx, true, "stripos")
}

fn strrpos_impl(iso: &mut RequestIsolate, ctx: &CallContext, ci: bool) -> NativeResult {
    let mut hay = b(iso, ctx, 0)?;
    let mut needle = b(iso, ctx, 1)?;
    if ci {
        hay.to_mut().make_ascii_lowercase();
        needle.to_mut().make_ascii_lowercase();
    }
    let off = arg_int(ctx, 2, 0);
    let res = if off >= 0 {
        let from = (off as usize).min(hay.len());
        rfind_bytes(&hay[from..], &needle).map(|p| p + from)
    } else {
        let end =
            (hay.len() as i64 + off + needle.len() as i64).clamp(0, hay.len() as i64) as usize;
        rfind_bytes(&hay[..end], &needle)
    };
    Ok(res
        .map(|p| PhpValue::Int(p as i64))
        .unwrap_or(PhpValue::Bool(false)))
}

fn strrpos(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    strrpos_impl(iso, ctx, false)
}

fn strripos(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    strrpos_impl(iso, ctx, true)
}

fn strstr_impl(iso: &mut RequestIsolate, ctx: &CallContext, ci: bool) -> NativeResult {
    let hay = b(iso, ctx, 0)?;
    let needle = b(iso, ctx, 1)?;
    let before = arg_bool(ctx, 2, false);
    let (h, n) = if ci {
        (
            hay.to_ascii_lowercase().into(),
            needle.to_ascii_lowercase().into(),
        )
    } else {
        (hay.clone(), needle)
    };
    Ok(match find_bytes(&h, &n, 0) {
        Some(p) if before => bytes_val(&hay[..p]),
        Some(p) => bytes_val(&hay[p..]),
        None => PhpValue::Bool(false),
    })
}

fn strstr(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    strstr_impl(iso, ctx, false)
}

fn stristr(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    strstr_impl(iso, ctx, true)
}

fn strrchr(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let hay = b(iso, ctx, 0)?;
    let needle = b(iso, ctx, 1)?;
    let Some(&c) = needle.first() else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(match hay.iter().rposition(|&x| x == c) {
        Some(p) => bytes_val(&hay[p..]),
        None => PhpValue::Bool(false),
    })
}

fn str_contains(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let hay = b(iso, ctx, 0)?;
    let needle = b(iso, ctx, 1)?;
    Ok(PhpValue::Bool(find_bytes(&hay, &needle, 0).is_some()))
}

fn str_starts_with(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let hay = b(iso, ctx, 0)?;
    let needle = b(iso, ctx, 1)?;
    Ok(PhpValue::Bool(hay.starts_with(&needle)))
}

fn str_ends_with(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let hay = b(iso, ctx, 0)?;
    let needle = b(iso, ctx, 1)?;
    Ok(PhpValue::Bool(hay.ends_with(&needle)))
}

// ----- replace -----

fn replace_bytes(
    subject: &[u8],
    search: &[u8],
    replace: &[u8],
    ci: bool,
    count: &mut i64,
) -> Vec<u8> {
    if search.is_empty() {
        return subject.to_vec();
    }
    let hay = if ci {
        subject.to_ascii_lowercase()
    } else {
        subject.to_vec()
    };
    let needle = if ci {
        search.to_ascii_lowercase()
    } else {
        search.to_vec()
    };
    let mut out = Vec::with_capacity(subject.len());
    let mut i = 0;
    while let Some(p) = find_bytes(&hay, &needle, i) {
        out.extend_from_slice(&subject[i..p]);
        out.extend_from_slice(replace);
        i = p + needle.len();
        *count += 1;
    }
    out.extend_from_slice(&subject[i..]);
    out
}

fn to_bytes_value<'a>(
    iso: &mut RequestIsolate,
    v: &'a PhpValue,
) -> Result<std::borrow::Cow<'a, [u8]>, VmSignal> {
    if let PhpValue::String(s) = v {
        return Ok(std::borrow::Cow::Borrowed(s.as_bytes()));
    }
    Ok(std::borrow::Cow::Owned(
        iso.to_bytes_string(v)?.into_bytes(),
    ))
}

fn str_replace_one(
    iso: &mut RequestIsolate,
    search: &PhpValue,
    replace: &PhpValue,
    subject: &PhpValue,
    ci: bool,
    count: &mut i64,
) -> Result<PhpValue, VmSignal> {
    let mut cur = to_bytes_value(iso, subject)?;
    match search {
        PhpValue::Array(searches) => {
            let replaces: Option<Vec<PhpValue>> = match replace {
                PhpValue::Array(r) => Some(r.values().cloned().collect()),
                _ => None,
            };
            let rep_scalar = match replace {
                PhpValue::Array(_) => std::borrow::Cow::Borrowed(&[][..]),
                other => to_bytes_value(iso, other)?,
            };
            for (i, s) in searches.values().enumerate() {
                let s = to_bytes_value(iso, s)?;
                let r = match &replaces {
                    Some(list) => match list.get(i) {
                        Some(v) => to_bytes_value(iso, v)?,
                        None => std::borrow::Cow::Borrowed(&[][..]),
                    },
                    None => rep_scalar.clone(),
                };
                cur = replace_bytes(&cur, &s, &r, ci, count).into();
            }
        }
        other => {
            let s = to_bytes_value(iso, other)?;
            let r = match replace {
                PhpValue::Array(_) => {
                    return Err(iso.throw_error(
                        "TypeError",
                        "str_replace(): Argument #2 ($replace) must be of type string when argument #1 ($search) is a string",
                    ));
                }
                v => to_bytes_value(iso, v)?,
            };
            cur = replace_bytes(&cur, &s, &r, ci, count).into();
        }
    }
    Ok(owned_bytes(cur.into_owned()))
}

fn str_replace_impl(iso: &mut RequestIsolate, ctx: &mut CallContext, ci: bool) -> NativeResult {
    let search = ctx.arg_or_null(0);
    let replace = ctx.arg_or_null(1);
    let subject = ctx.arg_or_null(2);
    let mut count = 0;
    let result = match &subject {
        PhpValue::Array(items) => {
            let mut out = PhpArray::with_capacity(items.len());
            for (k, v) in items.iter() {
                let nv = match v {
                    PhpValue::Array(_) => v.clone(),
                    _ => str_replace_one(iso, &search, &replace, v, ci, &mut count)?,
                };
                out.insert(k.clone(), nv);
            }
            arr_val(out)
        }
        _ => str_replace_one(iso, &search, &replace, &subject, ci, &mut count)?,
    };
    if ctx.len() > 3 {
        ctx.set_out_arg(3, PhpValue::Int(count));
    }
    Ok(result)
}

fn str_replace(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    str_replace_impl(iso, ctx, false)
}

fn str_ireplace(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    str_replace_impl(iso, ctx, true)
}

fn substr_replace(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    let rep = b(iso, ctx, 1)?;
    let n = s.len();
    let start = norm_offset(arg_int(ctx, 2, 0), n);
    let end = match ctx.arg(3) {
        None | Some(PhpValue::Null) => n,
        Some(v) => {
            let l = v.to_int();
            if l < 0 {
                n.saturating_sub(l.unsigned_abs() as usize).max(start)
            } else {
                start.saturating_add(l as usize).min(n)
            }
        }
    };
    let mut out = s[..start].to_vec();
    out.extend_from_slice(&rep);
    out.extend_from_slice(&s[end.max(start)..]);
    Ok(bytes_val(&out))
}

fn substr_count(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let hay = b(iso, ctx, 0)?;
    let needle = b(iso, ctx, 1)?;
    if needle.is_empty() {
        return Err(value_error(
            iso,
            "substr_count(): Argument #2 ($needle) cannot be empty",
        ));
    }
    let mut count = 0;
    let mut i = 0;
    while let Some(p) = find_bytes(&hay, &needle, i) {
        count += 1;
        i = p + needle.len();
    }
    Ok(PhpValue::Int(count))
}

// ----- case / trim -----

fn owned_bytes(v: Vec<u8>) -> PhpValue {
    PhpValue::String(phc_value::PhpString::from_vec(v))
}

fn strtolower(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(owned_bytes(arg_bytes(iso, ctx, 0)?.to_ascii_lowercase()))
}

fn strtoupper(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(owned_bytes(arg_bytes(iso, ctx, 0)?.to_ascii_uppercase()))
}

fn ucfirst(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut s = arg_bytes(iso, ctx, 0)?.into_owned();
    if let Some(f) = s.get_mut(0..1) {
        f.make_ascii_uppercase();
    }
    Ok(owned_bytes(s))
}

fn lcfirst(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut s = arg_bytes(iso, ctx, 0)?.into_owned();
    if let Some(f) = s.get_mut(0..1) {
        f.make_ascii_lowercase();
    }
    Ok(owned_bytes(s))
}

fn ucwords(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_bytes(iso, ctx, 0)?;
    let delims = match ctx.arg(1) {
        Some(_) => arg_bytes(iso, ctx, 1)?,
        None => b" \t\r\n\x0c\x0b".as_slice().into(),
    };
    let mut out = Vec::with_capacity(s.len());
    let mut up = true;
    for &c in s.iter() {
        if up {
            out.push(c.to_ascii_uppercase());
        } else {
            out.push(c);
        }
        up = delims.contains(&c);
    }
    Ok(owned_bytes(out))
}

fn char_mask(spec: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < spec.len() {
        if i + 3 < spec.len() && spec[i + 1] == b'.' && spec[i + 2] == b'.' {
            let (lo, hi) = (spec[i], spec[i + 3]);
            if lo <= hi {
                out.extend(lo..=hi);
            }
            i += 4;
        } else {
            out.push(spec[i]);
            i += 1;
        }
    }
    out
}

fn trim_impl(iso: &mut RequestIsolate, ctx: &CallContext, left: bool, right: bool) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    let mask = match ctx.arg(1) {
        Some(_) => char_mask(&b(iso, ctx, 1)?),
        None => b" \t\n\r\0\x0B".to_vec(),
    };
    let mut start = 0;
    let mut end = s.len();
    if left {
        while start < end && mask.contains(&s[start]) {
            start += 1;
        }
    }
    if right {
        while end > start && mask.contains(&s[end - 1]) {
            end -= 1;
        }
    }
    Ok(bytes_val(&s[start..end]))
}

fn trim(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    trim_impl(iso, ctx, true, true)
}

fn ltrim(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    trim_impl(iso, ctx, true, false)
}

fn rtrim(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    trim_impl(iso, ctx, false, true)
}

// ----- split / join -----

fn explode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let sep = b(iso, ctx, 0)?;
    let s = b(iso, ctx, 1)?;
    let limit = arg_int(ctx, 2, i64::MAX);
    if sep.is_empty() {
        return Err(value_error(
            iso,
            "explode(): Argument #1 ($separator) cannot be empty",
        ));
    }
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut i = 0;
    while let Some(p) = find_bytes(&s, &sep, i) {
        if limit > 0 && parts.len() as i64 >= limit - 1 {
            break;
        }
        parts.push(&s[i..p]);
        i = p + sep.len();
    }
    parts.push(&s[i..]);
    if limit < 0 {
        let keep = parts.len().saturating_sub(limit.unsigned_abs() as usize);
        parts.truncate(keep);
    }
    Ok(arr_val(PhpArray::from_vec(
        parts.into_iter().map(bytes_val).collect(),
    )))
}

fn implode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let (sep, arr) = match (ctx.arg(0).cloned(), ctx.arg(1).cloned()) {
        (Some(PhpValue::Array(a)), None) => (phc_value::PhpString::empty(), a),
        (Some(PhpValue::Array(a)), Some(s)) => (iso.to_bytes_string(&s)?, a),
        (Some(s), Some(PhpValue::Array(a))) => (iso.to_bytes_string(&s)?, a),
        _ => {
            return Err(iso.throw_error(
                "TypeError",
                "implode(): Argument #2 ($array) must be of type ?array, string given",
            ));
        }
    };
    let mut out = phc_value::PhpString::empty();
    for (i, v) in arr.values().enumerate() {
        if i > 0 {
            out.push_bytes(sep.as_bytes());
        }
        out.push_bytes(iso.to_bytes_string(v)?.as_bytes());
    }
    Ok(PhpValue::String(out))
}

fn str_split(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    let n = arg_int(ctx, 1, 1);
    if n < 1 {
        return Err(value_error(
            iso,
            "str_split(): Argument #2 ($length) must be greater than 0",
        ));
    }
    if s.is_empty() {
        return Ok(arr_val(PhpArray::from_vec(vec![str_val("")])));
    }
    Ok(arr_val(PhpArray::from_vec(
        s.chunks(n as usize).map(bytes_val).collect(),
    )))
}

fn sscanf(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let input = b(iso, ctx, 0)?;
    let fmt = b(iso, ctx, 1)?;
    let mut results: Vec<PhpValue> = Vec::new();
    let (mut i, mut f) = (0usize, 0usize);
    let mut failed = false;
    while f < fmt.len() {
        let c = fmt[f];
        if c.is_ascii_whitespace() {
            while i < input.len() && input[i].is_ascii_whitespace() {
                i += 1;
            }
            f += 1;
            continue;
        }
        if c != b'%' {
            if failed || input.get(i) != Some(&c) {
                failed = true;
                f += 1;
                continue;
            }
            i += 1;
            f += 1;
            continue;
        }
        f += 1;
        if fmt.get(f) == Some(&b'%') {
            if input.get(i) != Some(&b'%') {
                break;
            }
            i += 1;
            f += 1;
            continue;
        }
        let suppress = fmt.get(f) == Some(&b'*');
        if suppress {
            f += 1;
        }
        let mut width = 0usize;
        while f < fmt.len() && fmt[f].is_ascii_digit() {
            width = width * 10 + (fmt[f] - b'0') as usize;
            f += 1;
        }
        while f < fmt.len() && matches!(fmt[f], b'h' | b'l' | b'L') {
            f += 1;
        }
        let Some(&conv) = fmt.get(f) else { break };
        f += 1;
        let max = if width == 0 { usize::MAX } else { width };
        let mut set: Option<(bool, Vec<u8>)> = None;
        if conv == b'[' {
            let neg = fmt.get(f) == Some(&b'^');
            if neg {
                f += 1;
            }
            let start = f;
            if fmt.get(f) == Some(&b']') {
                f += 1;
            }
            while f < fmt.len() && fmt[f] != b']' {
                f += 1;
            }
            let spec = &fmt[start..f.min(fmt.len())];
            f += 1;
            let mut chars = Vec::new();
            let mut k = 0;
            while k < spec.len() {
                if k + 2 < spec.len() && spec[k + 1] == b'-' {
                    chars.extend(spec[k]..=spec[k + 2]);
                    k += 3;
                } else {
                    chars.push(spec[k]);
                    k += 1;
                }
            }
            set = Some((neg, chars));
        }
        if failed {
            if !suppress && conv != b'n' {
                results.push(PhpValue::Null);
            }
            continue;
        }
        if !matches!(conv, b'c' | b'[' | b'n') {
            while i < input.len() && input[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        let start = i;
        let value = match conv {
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => {
                let radix = match conv {
                    b'x' | b'X' => 16,
                    b'o' => 8,
                    _ => 10,
                };
                if i < input.len() && matches!(input[i], b'+' | b'-') && i - start < max {
                    i += 1;
                }
                while i < input.len() && i - start < max && (input[i] as char).is_digit(radix) {
                    i += 1;
                }
                let txt = String::from_utf8_lossy(&input[start..i]);
                i64::from_str_radix(&txt, radix).ok().map(PhpValue::Int)
            }
            b'f' | b'e' | b'E' | b'g' => {
                while i < input.len()
                    && i - start < max
                    && (input[i].is_ascii_digit()
                        || matches!(input[i], b'.' | b'-' | b'+' | b'e' | b'E'))
                {
                    i += 1;
                }
                String::from_utf8_lossy(&input[start..i])
                    .parse::<f64>()
                    .ok()
                    .map(PhpValue::Float)
            }
            b's' => {
                while i < input.len() && i - start < max && !input[i].is_ascii_whitespace() {
                    i += 1;
                }
                (i > start).then(|| bytes_val(&input[start..i]))
            }
            b'c' => {
                let n = if width == 0 { 1 } else { width };
                if i + n <= input.len() {
                    i += n;
                    Some(bytes_val(&input[start..i]))
                } else {
                    None
                }
            }
            b'[' => {
                let (neg, chars) = set.take().unwrap_or_default();
                while i < input.len() && i - start < max && (chars.contains(&input[i]) != neg) {
                    i += 1;
                }
                (i > start).then(|| bytes_val(&input[start..i]))
            }
            b'n' => Some(PhpValue::Int(i as i64)),
            _ => None,
        };
        match value {
            Some(v) => {
                if !suppress {
                    results.push(v);
                }
            }
            None => {
                failed = true;
                if !suppress {
                    results.push(PhpValue::Null);
                }
            }
        }
    }
    if ctx.len() > 2 {
        let empty = input.is_empty();
        let mut assigned = 0;
        for (n, v) in results.into_iter().enumerate() {
            if 2 + n < ctx.len() {
                if !v.is_null() {
                    assigned += 1;
                }
                ctx.set_out_arg(2 + n, v);
            }
        }
        return Ok(PhpValue::Int(if empty { -1 } else { assigned }));
    }
    if input.is_empty() {
        return Ok(PhpValue::Int(-1));
    }
    Ok(arr_val(PhpArray::from_vec(results)))
}

#[derive(Default)]
struct StrtokState {
    buf: Vec<u8>,
    pos: usize,
}

fn strtok(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let token = if ctx.len() >= 2 {
        let s = b(iso, ctx, 0)?;
        let t = b(iso, ctx, 1)?;
        *iso.ext_state.get_mut::<StrtokState>() = StrtokState {
            buf: s.into_owned(),
            pos: 0,
        };
        t
    } else {
        b(iso, ctx, 0)?
    };
    let st = iso.ext_state.get_mut::<StrtokState>();
    let is_delim = |c: &u8| token.contains(c);
    while st.pos < st.buf.len() && is_delim(&st.buf[st.pos]) {
        st.pos += 1;
    }
    if st.pos >= st.buf.len() {
        return Ok(PhpValue::Bool(false));
    }
    let start = st.pos;
    while st.pos < st.buf.len() && !is_delim(&st.buf[st.pos]) {
        st.pos += 1;
    }
    let tok = st.buf[start..st.pos].to_vec();
    if st.pos < st.buf.len() {
        st.pos += 1;
    }
    Ok(bytes_val(&tok))
}

fn soundex(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    const CODES: &[u8; 26] = b"01230120022455012623010202";
    let mut out = Vec::with_capacity(4);
    let mut last = 0u8;
    for c in s
        .iter()
        .filter(|c| c.is_ascii_alphabetic())
        .map(u8::to_ascii_uppercase)
    {
        let code = CODES[(c - b'A') as usize];
        if out.is_empty() {
            out.push(c);
            last = code;
        } else {
            if code != b'0' && code != last {
                out.push(code);
            }
            if c != b'H' && c != b'W' {
                last = code;
            }
        }
        if out.len() == 4 {
            break;
        }
    }
    if out.is_empty() {
        return Ok(str_val(""));
    }
    out.resize(4, b'0');
    Ok(bytes_val(&out))
}

fn chunk_split(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    let n = arg_int(ctx, 1, 76);
    if n < 1 {
        return Err(value_error(
            iso,
            "chunk_split(): Argument #2 ($length) must be greater than 0",
        ));
    }
    let end = match ctx.arg(2) {
        Some(_) => b(iso, ctx, 2)?,
        None => b"\r\n".as_slice().into(),
    };
    let mut out = Vec::with_capacity(s.len() + s.len() / n as usize * end.len() + end.len());
    for chunk in s.chunks(n as usize) {
        out.extend_from_slice(chunk);
        out.extend_from_slice(&end);
    }
    Ok(bytes_val(&out))
}

fn str_pad(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    let len = arg_int(ctx, 1, 0).max(0) as usize;
    let pad = match ctx.arg(2) {
        Some(_) => b(iso, ctx, 2)?,
        None => b" ".as_slice().into(),
    };
    let ty = arg_int(ctx, 3, 1); // STR_PAD_RIGHT
    if pad.is_empty() {
        return Err(value_error(
            iso,
            "str_pad(): Argument #3 ($pad_string) must be a non-empty string",
        ));
    }
    if len <= s.len() {
        return Ok(bytes_val(&s));
    }
    iso.reserve_native(len.saturating_mul(4))?;
    let total = len - s.len();
    let (l, r) = match ty {
        0 => (total, 0),
        2 => (total / 2, total - total / 2),
        _ => (0, total),
    };
    let mk = |n: usize| pad.iter().cycle().take(n).copied().collect::<Vec<u8>>();
    let mut out = mk(l);
    out.extend_from_slice(&s);
    out.extend(mk(r));
    Ok(bytes_val(&out))
}

fn str_repeat(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_bytes(iso, ctx, 0)?;
    let n = arg_int(ctx, 1, 0);
    if n < 0 {
        return Err(value_error(
            iso,
            "str_repeat(): Argument #2 ($times) must be greater than or equal to 0",
        ));
    }
    iso.reserve_native(s.len().saturating_mul(n as usize).saturating_mul(2))?;
    Ok(PhpValue::String(phc_value::PhpString::from_vec(
        s.repeat(n as usize),
    )))
}

fn strrev(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut s = b(iso, ctx, 0)?;
    s.to_mut().reverse();
    Ok(bytes_val(&s))
}

fn sign(o: std::cmp::Ordering) -> PhpValue {
    PhpValue::Int(match o {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    })
}

fn strcmp(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(sign(b(iso, ctx, 0)?.cmp(&b(iso, ctx, 1)?)))
}

fn strcasecmp(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(sign(
        b(iso, ctx, 0)?
            .to_ascii_lowercase()
            .cmp(&b(iso, ctx, 1)?.to_ascii_lowercase()),
    ))
}

fn strncmp(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let n = arg_int(ctx, 2, 0).max(0) as usize;
    let a = b(iso, ctx, 0)?;
    let c = b(iso, ctx, 1)?;
    Ok(sign(a[..n.min(a.len())].cmp(&c[..n.min(c.len())])))
}

fn strncasecmp(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let n = arg_int(ctx, 2, 0).max(0) as usize;
    let a = b(iso, ctx, 0)?.to_ascii_lowercase();
    let c = b(iso, ctx, 1)?.to_ascii_lowercase();
    Ok(sign(a[..n.min(a.len())].cmp(&c[..n.min(c.len())])))
}

/// Natural-order comparison (`strnatcmp`).
pub(crate) fn natcmp(a: &str, b: &str, ci: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (a, b) = if ci {
        (a.to_ascii_lowercase(), b.to_ascii_lowercase())
    } else {
        (a.to_string(), b.to_string())
    };
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let si = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na = a[si..i].trim_start_matches('0');
            let nb = b[sj..j].trim_start_matches('0');
            let o = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if o != Ordering::Equal {
                return o;
            }
        } else {
            let o = ab[i].cmp(&bb[j]);
            if o != Ordering::Equal {
                return o;
            }
            i += 1;
            j += 1;
        }
    }
    (ab.len() - i).cmp(&(bb.len() - j))
}

fn strnatcmp(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(sign(natcmp(
        &arg_str(iso, ctx, 0)?,
        &arg_str(iso, ctx, 1)?,
        false,
    )))
}

fn strnatcasecmp(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(sign(natcmp(
        &arg_str(iso, ctx, 0)?,
        &arg_str(iso, ctx, 1)?,
        true,
    )))
}

fn str_word_count(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let format = arg_int(ctx, 1, 0);
    let words: Vec<&str> = s
        .split(|c: char| !(c.is_ascii_alphabetic() || c == '\'' || c == '-'))
        .filter(|w| !w.is_empty())
        .collect();
    Ok(match format {
        0 => PhpValue::Int(words.len() as i64),
        _ => arr_val(PhpArray::from_vec(words.into_iter().map(str_val).collect())),
    })
}

fn wordwrap(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let width = arg_int(ctx, 1, 75).max(1) as usize;
    let brk = match ctx.arg(2) {
        Some(_) => arg_str(iso, ctx, 2)?,
        None => "\n".to_string(),
    };
    let cut = arg_bool(ctx, 3, false);
    let mut out = String::new();
    for (li, line) in s.split(brk.as_str()).enumerate() {
        if li > 0 {
            out.push_str(&brk);
        }
        let mut cur_len = 0;
        for (wi, word) in line.split(' ').enumerate() {
            let mut word = word.to_string();
            if wi > 0 {
                if cur_len + 1 + word.len() > width {
                    out.push_str(&brk);
                    cur_len = 0;
                } else {
                    out.push(' ');
                    cur_len += 1;
                }
            }
            while cut && word.len() > width {
                let (head, tail) = word.split_at(width);
                out.push_str(head);
                out.push_str(&brk);
                word = tail.to_string();
            }
            cur_len += word.len();
            out.push_str(&word);
        }
    }
    Ok(str_val(out))
}

fn nl2br(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let tag = if arg_bool(ctx, 1, true) {
        "<br />"
    } else {
        "<br>"
    };
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' if chars.peek() == Some(&'\n') => {
                chars.next();
                out.push_str(tag);
                out.push_str("\r\n");
            }
            '\n' if chars.peek() == Some(&'\r') => {
                chars.next();
                out.push_str(tag);
                out.push_str("\n\r");
            }
            '\n' | '\r' => {
                out.push_str(tag);
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    Ok(str_val(out))
}

fn strip_tags(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let allowed: Vec<String> = match ctx.arg(1).cloned() {
        Some(PhpValue::Array(a)) => a
            .values()
            .map(|v| v.to_php_string().to_ascii_lowercase())
            .collect(),
        Some(PhpValue::String(t)) => t
            .to_utf8_lossy()
            .split('>')
            .filter_map(|p| p.strip_prefix('<'))
            .map(|p| p.to_ascii_lowercase())
            .collect(),
        _ => Vec::new(),
    };
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '<' {
            let rest = &s[i..];
            let end = rest.find('>').map(|e| i + e + 1).unwrap_or(s.len());
            let tag = &s[i..end];
            let name: String = tag
                .trim_start_matches('<')
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            if !name.is_empty() && allowed.contains(&name) {
                out.push_str(tag);
            }
            while let Some(&(j, _)) = chars.peek() {
                if j >= end {
                    break;
                }
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    Ok(str_val(out))
}

fn addslashes(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\'' | '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\0' => out.push_str("\\0"),
            _ => out.push(c),
        }
    }
    Ok(str_val(out))
}

fn addcslashes(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let input = b(iso, ctx, 0)?;
    let spec = b(iso, ctx, 1)?;
    let mut mask = [false; 256];
    let mut i = 0;
    while i < spec.len() {
        if i + 3 < spec.len() && &spec[i + 1..i + 3] == b".." {
            let (lo, hi) = (spec[i], spec[i + 3]);
            if lo <= hi {
                for value in lo..=hi {
                    mask[value as usize] = true;
                }
            } else {
                iso.warn("addcslashes(): Invalid '..'-range, '..'-range needs to be incrementing")?;
                mask[lo as usize] = true;
                mask[hi as usize] = true;
                mask[b'.' as usize] = true;
            }
            i += 4;
        } else {
            mask[spec[i] as usize] = true;
            i += 1;
        }
    }
    iso.reserve_native(input.len().saturating_mul(4))?;
    let mut out = Vec::with_capacity(input.len());
    for &value in input.iter() {
        if !mask[value as usize] {
            out.push(value);
            continue;
        }
        out.push(b'\\');
        match value {
            b'\n' => out.push(b'n'),
            b'\r' => out.push(b'r'),
            b'\t' => out.push(b't'),
            11 => out.push(b'v'),
            8 => out.push(b'b'),
            12 => out.push(b'f'),
            7 => out.push(b'a'),
            0..=31 | 127..=255 => out.extend_from_slice(format!("{value:03o}").as_bytes()),
            _ => out.push(value),
        }
    }
    Ok(bytes_val(&out))
}

fn stripcslashes(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let input = b(iso, ctx, 0)?;
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] != b'\\' || i + 1 == input.len() {
            out.push(input[i]);
            i += 1;
            continue;
        }
        i += 1;
        let value = input[i];
        i += 1;
        match value {
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(11),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'a' => out.push(7),
            b'x' if i < input.len() && input[i].is_ascii_hexdigit() => {
                let mut value = 0u8;
                let mut digits = 0;
                while i < input.len() && digits < 2 && input[i].is_ascii_hexdigit() {
                    let digit = (input[i] as char).to_digit(16).unwrap() as u8;
                    value = value * 16 + digit;
                    i += 1;
                    digits += 1;
                }
                out.push(value);
            }
            b'0'..=b'7' => {
                let mut value = (value - b'0') as u16;
                let mut digits = 1;
                while i < input.len() && digits < 3 && matches!(input[i], b'0'..=b'7') {
                    value = value * 8 + (input[i] - b'0') as u16;
                    i += 1;
                    digits += 1;
                }
                out.push(value as u8);
            }
            _ => out.push(value),
        }
    }
    Ok(bytes_val(&out))
}

fn stripslashes(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('0') => out.push('\0'),
                Some(n) => out.push(n),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    Ok(str_val(out))
}

fn quotemeta(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let mut out = String::new();
    for c in s.chars() {
        if ".\\+*?[^]$()".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    Ok(str_val(out))
}

fn chr(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let n = arg_int(ctx, 0, 0).rem_euclid(256) as u8;
    Ok(bytes_val(&[n]))
}

fn ord(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(
        b(iso, ctx, 0)?.first().copied().unwrap_or(0) as i64
    ))
}

// ----- sprintf -----

/// PHP `sprintf` formatting engine.
pub fn php_sprintf(
    iso: &mut RequestIsolate,
    fmt: &str,
    args: &[PhpValue],
) -> Result<Vec<u8>, VmSignal> {
    let mut out = Vec::with_capacity(fmt.len() + 16);
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    let mut next_arg = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c != '%' {
            out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            i += 1;
            continue;
        }
        i += 1;
        if i >= chars.len() {
            return Err(value_error(
                iso,
                "Missing format specifier at end of string",
            ));
        }
        if chars[i] == '%' {
            out.push(b'%');
            i += 1;
            continue;
        }
        // argnum$
        let mut argnum: Option<usize> = None;
        let save = i;
        let mut n = 0usize;
        let mut has_digits = false;
        while i < chars.len() && chars[i].is_ascii_digit() {
            n = n * 10 + chars[i].to_digit(10).unwrap_or(0) as usize;
            i += 1;
            has_digits = true;
        }
        if has_digits && i < chars.len() && chars[i] == '$' {
            if n == 0 {
                return Err(value_error(
                    iso,
                    "Argument number specifier must be greater than zero and less than 2147483647",
                ));
            }
            argnum = Some(n - 1);
            i += 1;
        } else {
            i = save;
        }
        // flags
        let mut left = false;
        let mut plus = false;
        let mut pad = ' ';
        loop {
            match chars.get(i) {
                Some('-') => left = true,
                Some('+') => plus = true,
                Some('0') => pad = '0',
                Some(' ') => pad = ' ',
                Some('\'') => {
                    i += 1;
                    pad = chars.get(i).copied().unwrap_or(' ');
                }
                _ => break,
            }
            i += 1;
        }
        let mut width = 0usize;
        while i < chars.len() && chars[i].is_ascii_digit() {
            width = width * 10 + chars[i].to_digit(10).unwrap_or(0) as usize;
            i += 1;
        }
        let mut precision: Option<usize> = None;
        if chars.get(i) == Some(&'.') {
            i += 1;
            let mut p = 0usize;
            while i < chars.len() && chars[i].is_ascii_digit() {
                p = p * 10 + chars[i].to_digit(10).unwrap_or(0) as usize;
                i += 1;
            }
            precision = Some(p);
        }
        // length modifiers are ignored by PHP
        while matches!(chars.get(i), Some('l') | Some('h')) {
            i += 1;
        }
        let Some(&spec) = chars.get(i) else {
            return Err(value_error(
                iso,
                "Missing format specifier at end of string",
            ));
        };
        i += 1;
        let idx = argnum.unwrap_or_else(|| {
            let k = next_arg;
            next_arg += 1;
            k
        });
        let Some(arg) = args.get(idx).cloned() else {
            return Err(iso.throw_error(
                "ArgumentCountError",
                &format!(
                    "{} arguments are required, {} given",
                    idx + 2,
                    args.len() + 1
                ),
            ));
        };
        let body = match spec {
            'c' => vec![arg.to_int() as u8],
            's' => {
                let mut bytes = iso.to_bytes_string(&arg)?.into_bytes();
                if let Some(p) = precision {
                    bytes.truncate(p)
                }
                bytes
            }
            _ => match spec {
                'd' | 'i' => {
                    let v = arg.to_int();
                    let mut s = v.to_string();
                    if plus && v >= 0 {
                        s.insert(0, '+');
                    }
                    s
                }
                'u' => (arg.to_int() as u64).to_string(),
                'f' | 'F' => {
                    let v = arg.to_float();
                    let p = precision.unwrap_or(6);
                    let mut s = format!("{v:.p$}");
                    if plus && v >= 0.0 {
                        s.insert(0, '+');
                    }
                    s
                }
                'e' | 'E' => {
                    let v = arg.to_float();
                    let p = precision.unwrap_or(6);
                    let s = format!("{v:.p$e}");
                    let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
                    let exp: i32 = e.parse().unwrap_or(0);
                    let mut s = format!("{m}e{}{}", if exp < 0 { '-' } else { '+' }, exp.abs());
                    if spec == 'E' {
                        s = s.to_uppercase();
                    }
                    if plus && v >= 0.0 {
                        s.insert(0, '+');
                    }
                    s
                }
                'g' | 'G' => {
                    let v = arg.to_float();
                    let s = PhpValue::Float(v).to_php_string();
                    if spec == 'G' { s.to_uppercase() } else { s }
                }
                'x' => format!("{:x}", arg.to_int()),
                'X' => format!("{:X}", arg.to_int()),
                'o' => format!("{:o}", arg.to_int()),
                'b' => format!("{:b}", arg.to_int()),
                other => {
                    return Err(value_error(
                        iso,
                        &format!("Unknown format specifier \"{other}\""),
                    ));
                }
            }
            .into_bytes(),
        };
        let len = body.len();
        if len >= width {
            out.extend_from_slice(&body);
        } else if left {
            out.extend_from_slice(&body);
            let fill = if pad == '0' { ' ' } else { pad };
            out.extend(std::iter::repeat_n(fill as u8, width - len));
        } else if pad == '0' && (body.starts_with(b"-") || body.starts_with(b"+")) && spec != 's' {
            let (sgn, rest) = body.split_at(1);
            out.extend_from_slice(sgn);
            out.extend(std::iter::repeat_n(b'0', width - len));
            out.extend_from_slice(rest);
        } else {
            out.extend(std::iter::repeat_n(pad as u8, width - len));
            out.extend_from_slice(&body);
        }
    }
    Ok(out)
}

/// Rounds half away from zero with PHP's pre-rounding to 15 significant digits.
pub fn round_half_away(v: f64, places: i32) -> f64 {
    if !v.is_finite() {
        return v;
    }
    let m = 10f64.powi(places);
    let scaled = v * m;
    if !scaled.is_finite() {
        return v;
    }
    let pre: f64 = format!("{scaled:.14e}").parse().unwrap_or(scaled);
    let r = pre.round();
    let out = r / m;
    if out.is_finite() { out } else { v }
}

fn sprintf(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let fmt = arg_str(iso, ctx, 0)?;
    let args = ctx.args[1.min(ctx.args.len())..].to_vec();
    Ok(PhpValue::String(phc_value::PhpString::from_vec(
        php_sprintf(iso, &fmt, &args)?,
    )))
}

fn vsprintf(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let fmt = arg_str(iso, ctx, 0)?;
    let args: Vec<PhpValue> = arg_array(iso, ctx, 1, "vsprintf")?
        .values()
        .cloned()
        .collect();
    Ok(PhpValue::String(phc_value::PhpString::from_vec(
        php_sprintf(iso, &fmt, &args)?,
    )))
}

fn printf(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let PhpValue::String(s) = sprintf(iso, ctx)? else {
        unreachable!()
    };
    iso.output.write_bytes(s.as_bytes());
    Ok(PhpValue::Int(s.len() as i64))
}

fn vprintf(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let PhpValue::String(s) = vsprintf(iso, ctx)? else {
        unreachable!()
    };
    iso.output.write_bytes(s.as_bytes());
    Ok(PhpValue::Int(s.len() as i64))
}

pub fn format_number(v: f64, decimals: i64, dec_point: &str, thousands: &str) -> String {
    let decimals = decimals.clamp(0, 50);
    let rounded = round_half_away(v, decimals as i32);
    let s = format!("{:.*}", decimals as usize, rounded.abs());
    let (int_part, frac) = match s.split_once('.') {
        Some((a, f)) => (a.to_string(), Some(f.to_string())),
        None => (s.clone(), None),
    };
    let mut grouped = String::new();
    for (i, c) in int_part.chars().enumerate() {
        if i > 0 && (int_part.len() - i) % 3 == 0 {
            grouped.push_str(thousands);
        }
        grouped.push(c);
    }
    let mut out = String::new();
    if rounded < 0.0 && (rounded != 0.0) {
        out.push('-');
    }
    out.push_str(&grouped);
    if let Some(f) = frac {
        out.push_str(dec_point);
        out.push_str(&f);
    }
    out
}

fn number_format(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let v = ctx.arg_or_null(0).to_float();
    let decimals = arg_int(ctx, 1, 0);
    let dp = match ctx.arg(2) {
        Some(_) => arg_str(iso, ctx, 2)?,
        None => ".".to_string(),
    };
    let ts = match ctx.arg(3) {
        Some(_) => arg_str(iso, ctx, 3)?,
        None => ",".to_string(),
    };
    Ok(str_val(format_number(v, decimals, &dp, &ts)))
}

// ----- HTML -----

const ENT_COMPAT: i64 = 2;
const ENT_QUOTES: i64 = 3;
const ENT_HTML5: i64 = 48;

pub fn html_escape(s: &str, flags: i64, double_encode: bool) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let bytes = s.as_bytes();
    let mut i = 0;
    for (idx, c) in s.char_indices() {
        if idx < i {
            continue;
        }
        match c {
            '&' => {
                if !double_encode && let Some(len) = entity_len(&bytes[idx..]) {
                    out.push_str(&s[idx..idx + len]);
                    i = idx + len;
                    continue;
                }
                out.push_str("&amp;");
            }
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if flags & ENT_COMPAT != 0 => out.push_str("&quot;"),
            '\'' if flags & ENT_QUOTES == ENT_QUOTES => {
                out.push_str(if flags & ENT_HTML5 == ENT_HTML5 {
                    "&apos;"
                } else {
                    "&#039;"
                })
            }
            _ => out.push(c),
        }
        i = idx + c.len_utf8();
    }
    out
}

fn entity_len(b: &[u8]) -> Option<usize> {
    let end = b.iter().take(12).position(|&c| c == b';')?;
    let body = &b[1..end];
    let ok = if let Some(num) = body.strip_prefix(b"#") {
        if let Some(hex) = num.strip_prefix(b"x").or_else(|| num.strip_prefix(b"X")) {
            !hex.is_empty() && hex.iter().all(u8::is_ascii_hexdigit)
        } else {
            !num.is_empty() && num.iter().all(u8::is_ascii_digit)
        }
    } else {
        !body.is_empty() && body.iter().all(u8::is_ascii_alphanumeric)
    };
    ok.then_some(end + 1)
}

fn htmlspecialchars(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, ENT_QUOTES | 8);
    let double = arg_bool(ctx, 3, true);
    Ok(str_val(html_escape(&s, flags, double)))
}

pub fn html_decode(s: &str, flags: i64, all: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let tail = &rest[p..];
        let Some(len) = entity_len(tail.as_bytes()) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let name = &tail[1..len - 1];
        let decoded: Option<String> = match name {
            "amp" => Some("&".into()),
            "lt" => Some("<".into()),
            "gt" => Some(">".into()),
            "quot" if flags & ENT_COMPAT != 0 => Some("\"".into()),
            "#039" | "#39" | "apos" if flags & ENT_QUOTES == ENT_QUOTES => Some("'".into()),
            n if n.starts_with('#') && (all || n == "#34") => {
                let num = &n[1..];
                let cp = if let Some(h) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                    u32::from_str_radix(h, 16).ok()
                } else {
                    num.parse().ok()
                };
                cp.and_then(char::from_u32).map(String::from)
            }
            n if all => named_entity(n).map(String::from),
            _ => None,
        };
        match decoded {
            Some(d) => out.push_str(&d),
            None => out.push_str(&tail[..len]),
        }
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

fn htmlspecialchars_decode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, ENT_QUOTES | 8);
    Ok(str_val(html_decode(&s, flags, false)))
}

fn html_entity_decode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, ENT_QUOTES | 8);
    Ok(str_val(html_decode(&s, flags, true)))
}

fn strtr(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    if let Some(PhpValue::Array(map)) = ctx.arg(1).cloned() {
        let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for (k, v) in map.iter() {
            let key = iso.to_bytes_string(&k.to_php_value())?.into_bytes();
            if key.is_empty() {
                continue;
            }
            pairs.push((key, to_bytes_value(iso, v)?.into_owned()));
        }
        pairs.sort_by_key(|b| std::cmp::Reverse(b.0.len()));
        let mut out = Vec::with_capacity(s.len());
        let mut i = 0;
        'outer: while i < s.len() {
            for (k, v) in &pairs {
                if s[i..].starts_with(k) {
                    out.extend_from_slice(v);
                    i += k.len();
                    continue 'outer;
                }
            }
            out.push(s[i]);
            i += 1;
        }
        return Ok(bytes_val(&out));
    }
    let from = b(iso, ctx, 1)?;
    let to = b(iso, ctx, 2)?;
    let n = from.len().min(to.len());
    let out: Vec<u8> = s
        .iter()
        .map(|c| match from[..n].iter().rposition(|f| f == c) {
            Some(p) => to[p],
            None => *c,
        })
        .collect();
    Ok(bytes_val(&out))
}

fn similar_text(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    fn sim(a: &[u8], b: &[u8]) -> usize {
        if a.is_empty() || b.is_empty() {
            return 0;
        }
        let (mut max, mut pa, mut pb) = (0, 0, 0);
        for i in 0..a.len() {
            for j in 0..b.len() {
                let mut k = 0;
                while i + k < a.len() && j + k < b.len() && a[i + k] == b[j + k] {
                    k += 1;
                }
                if k > max {
                    max = k;
                    pa = i;
                    pb = j;
                }
            }
        }
        if max == 0 {
            return 0;
        }
        max + sim(&a[..pa], &b[..pb]) + sim(&a[pa + max..], &b[pb + max..])
    }
    let a = b(iso, ctx, 0)?;
    let c = b(iso, ctx, 1)?;
    let n = sim(&a, &c);
    if ctx.len() > 2 {
        let pct = if a.len() + c.len() == 0 {
            0.0
        } else {
            n as f64 * 2.0 * 100.0 / (a.len() + c.len()) as f64
        };
        ctx.set_out_arg(2, PhpValue::Float(pct));
    }
    Ok(PhpValue::Int(n as i64))
}

fn levenshtein(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = b(iso, ctx, 0)?;
    let c = b(iso, ctx, 1)?;
    let mut prev: Vec<usize> = (0..=c.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; c.len() + 1];
        for (j, cb) in c.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        prev = cur;
    }
    Ok(PhpValue::Int(prev[c.len()] as i64))
}

fn lcg_value(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(rand::random::<f64>()))
}

fn strpbrk(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    let set = b(iso, ctx, 1)?;
    Ok(match s.iter().position(|c| set.contains(c)) {
        Some(p) => bytes_val(&s[p..]),
        None => PhpValue::Bool(false),
    })
}

fn strspn(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(span_count(iso, ctx, true)? as i64))
}

fn strcspn(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(span_count(iso, ctx, false)? as i64))
}

fn span_count(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    in_set: bool,
) -> Result<usize, VmSignal> {
    let s = b(iso, ctx, 0)?;
    let set = b(iso, ctx, 1)?;
    let offset = arg_int(ctx, 2, 0);
    let length = match ctx.arg(3) {
        None | Some(PhpValue::Null) => None,
        Some(v) => Some(v.to_int()),
    };
    let slice = substr_bytes(&s, offset, length);
    Ok(slice
        .iter()
        .take_while(|c| set.contains(c) == in_set)
        .count())
}

fn count_chars(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = b(iso, ctx, 0)?;
    let mode = arg_int(ctx, 1, 0);
    let mut counts = [0i64; 256];
    for c in s.iter() {
        counts[*c as usize] += 1;
    }
    let mut out = PhpArray::new();
    for (i, n) in counts.iter().enumerate() {
        if mode == 0 || (mode == 1 && *n > 0) {
            out.insert(ArrayKey::Int(i as i64), PhpValue::Int(*n));
        }
    }
    Ok(arr_val(out))
}

// ----- multibyte -----

fn chars_of(iso: &mut RequestIsolate, ctx: &CallContext, i: usize) -> Result<Vec<char>, VmSignal> {
    Ok(arg_str(iso, ctx, i)?.chars().collect())
}

fn mb_strlen(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(arg_str(iso, ctx, 0)?.chars().count() as i64))
}

fn mb_substr(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let chars = chars_of(iso, ctx, 0)?;
    let n = chars.len();
    let s = norm_offset(arg_int(ctx, 1, 0), n);
    let e = match ctx.arg(2) {
        None | Some(PhpValue::Null) => n,
        Some(v) => {
            let l = v.to_int();
            if l < 0 {
                n.saturating_sub(l.unsigned_abs() as usize)
            } else {
                s.saturating_add(l as usize).min(n)
            }
        }
    };
    Ok(str_val(if e > s {
        chars[s..e].iter().collect::<String>()
    } else {
        String::new()
    }))
}

fn mb_strtolower(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(arg_str(iso, ctx, 0)?.to_lowercase()))
}

fn mb_strtoupper(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(arg_str(iso, ctx, 0)?.to_uppercase()))
}

fn mb_strpos_impl(iso: &mut RequestIsolate, ctx: &CallContext, ci: bool) -> NativeResult {
    let mut hay = arg_str(iso, ctx, 0)?;
    let mut needle = arg_str(iso, ctx, 1)?;
    if ci {
        hay = hay.to_lowercase();
        needle = needle.to_lowercase();
    }
    let off = norm_offset(arg_int(ctx, 2, 0), hay.chars().count());
    let byte_off = hay
        .char_indices()
        .nth(off)
        .map(|(i, _)| i)
        .unwrap_or(hay.len());
    Ok(match hay[byte_off..].find(&needle) {
        Some(p) => PhpValue::Int(hay[..byte_off + p].chars().count() as i64),
        None => PhpValue::Bool(false),
    })
}

fn mb_strpos(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    mb_strpos_impl(iso, ctx, false)
}

fn mb_stripos(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    mb_strpos_impl(iso, ctx, true)
}

fn mb_str_split(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let chars = chars_of(iso, ctx, 0)?;
    let n = arg_int(ctx, 1, 1).max(1) as usize;
    Ok(arr_val(PhpArray::from_vec(
        chars
            .chunks(n)
            .map(|c| str_val(c.iter().collect::<String>()))
            .collect(),
    )))
}

fn mb_str_pad(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    let len = arg_int(ctx, 1, 0).max(0) as usize;
    let pad: Vec<char> = match ctx.arg(2) {
        Some(_) => arg_str(iso, ctx, 2)?.chars().collect(),
        None => vec![' '],
    };
    let cur = s.chars().count();
    if len <= cur || pad.is_empty() {
        return Ok(str_val(s));
    }
    let total = len - cur;
    let (l, r) = match arg_int(ctx, 3, 1) {
        0 => (total, 0),
        2 => (total / 2, total - total / 2),
        _ => (0, total),
    };
    let mk = |n: usize| pad.iter().cycle().take(n).collect::<String>();
    Ok(str_val(format!("{}{}{}", mk(l), s, mk(r))))
}

fn mb_internal_encoding(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if ctx.arg(0).is_none_or(PhpValue::is_null) {
        return Ok(str_val("UTF-8"));
    }
    Ok(PhpValue::Bool(
        encoding(&arg_str(iso, ctx, 0)?) == Some(Encoding::Utf8),
    ))
}

fn mb_check_encoding(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let enc = if ctx.arg(1).is_none_or(PhpValue::is_null) {
        Some(Encoding::Utf8)
    } else {
        encoding(&arg_str(iso, ctx, 1)?)
    };
    let bytes = b(iso, ctx, 0)?;
    Ok(PhpValue::Bool(match enc {
        Some(Encoding::Utf8) => std::str::from_utf8(&bytes).is_ok(),
        Some(Encoding::Latin1 | Encoding::Windows1252) => true,
        Some(Encoding::Ascii) => bytes.is_ascii(),
        None => false,
    }))
}

fn mb_convert_case(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    Ok(str_val(match arg_int(ctx, 1, 0) {
        0 | 4 => s.to_uppercase(),
        1 | 5 => s.to_lowercase(),
        _ => {
            let mut out = String::new();
            let mut up = true;
            for c in s.chars() {
                if up {
                    out.extend(c.to_uppercase());
                } else {
                    out.extend(c.to_lowercase());
                }
                up = !c.is_alphanumeric() && c != '\'';
            }
            out
        }
    }))
}

fn mb_strimwidth(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let chars = chars_of(iso, ctx, 0)?;
    let start = norm_offset(arg_int(ctx, 1, 0), chars.len());
    let width = arg_int(ctx, 2, 0).max(0) as usize;
    let marker: Vec<char> = match ctx.arg(3) {
        Some(_) => arg_str(iso, ctx, 3)?.chars().collect(),
        None => Vec::new(),
    };
    let rest = &chars[start..];
    if rest.len() <= width {
        return Ok(str_val(rest.iter().collect::<String>()));
    }
    let keep = width.saturating_sub(marker.len());
    Ok(str_val(
        rest[..keep].iter().chain(marker.iter()).collect::<String>(),
    ))
}

#[derive(PartialEq)]
enum Encoding {
    Utf8,
    Latin1,
    Windows1252,
    Ascii,
}

fn encoding(name: &str) -> Option<Encoding> {
    match name.to_ascii_uppercase().as_str() {
        "UTF8" | "UTF-8" => Some(Encoding::Utf8),
        "ISO-8859-1" | "LATIN1" => Some(Encoding::Latin1),
        "CP1252" | "WINDOWS-1252" => Some(Encoding::Windows1252),
        "ASCII" | "US-ASCII" => Some(Encoding::Ascii),
        _ => None,
    }
}

// Only the C1 range differs from Latin-1. mbstring maps the five
// unassigned bytes to their control characters, while iconv rejects them.
const CP1252_C1: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

fn convert(bytes: &[u8], from: &str, to: &str, mb: bool) -> PhpValue {
    let text = match encoding(from) {
        Some(Encoding::Windows1252) => {
            let mut text = String::with_capacity(bytes.len());
            for &byte in bytes {
                let ch = if (0x80..=0x9f).contains(&byte) {
                    let ch = CP1252_C1[usize::from(byte - 0x80)];
                    if !mb && ch.is_control() {
                        return PhpValue::Bool(false);
                    }
                    ch
                } else {
                    char::from(byte)
                };
                text.push(ch);
            }
            text
        }
        Some(Encoding::Latin1) => bytes.iter().copied().map(char::from).collect::<String>(),
        Some(Encoding::Ascii) if !bytes.is_ascii() => return PhpValue::Bool(false),
        Some(_) => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => return PhpValue::Bool(false),
        },
        None => return PhpValue::Bool(false),
    };
    match encoding(to) {
        Some(Encoding::Utf8) => str_val(text),
        Some(Encoding::Ascii) if text.is_ascii() => str_val(text),
        Some(Encoding::Windows1252) => {
            let mut out = Vec::with_capacity(text.len());
            for ch in text.chars() {
                let byte = match ch as u32 {
                    0..=127 | 160..=255 => ch as u8,
                    _ if !mb && ch.is_control() => return PhpValue::Bool(false),
                    _ => match CP1252_C1.iter().position(|&c| c == ch) {
                        Some(i) => 0x80 + i as u8,
                        None if mb => b'?',
                        None => return PhpValue::Bool(false),
                    },
                };
                out.push(byte);
            }
            owned_bytes(out)
        }
        Some(Encoding::Latin1) => text
            .chars()
            .map(|c| u8::try_from(c as u32))
            .collect::<Result<Vec<_>, _>>()
            .map(owned_bytes)
            .unwrap_or(PhpValue::Bool(false)),
        _ => PhpValue::Bool(false),
    }
}

fn mb_convert_encoding(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let to = arg_str(iso, ctx, 1)?;
    let from = if ctx.arg(2).is_none_or(PhpValue::is_null) {
        "UTF-8".into()
    } else {
        arg_str(iso, ctx, 2)?
    };
    Ok(convert(&b(iso, ctx, 0)?, &from, &to, true))
}

fn iconv(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let from = arg_str(iso, ctx, 0)?;
    let to = arg_str(iso, ctx, 1)?;
    Ok(convert(&b(iso, ctx, 2)?, &from, &to, false))
}

fn utf8_encode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(convert(&b(iso, ctx, 0)?, "Latin1", "UTF-8", false))
}

fn utf8_decode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(owned_bytes(
        String::from_utf8_lossy(&b(iso, ctx, 0)?)
            .chars()
            .map(|c| u8::try_from(c as u32).unwrap_or(b'?'))
            .collect(),
    ))
}

// ----- ctype -----

fn ctype(ctx: &CallContext, f: fn(u8) -> bool) -> NativeResult {
    Ok(PhpValue::Bool(match ctx.arg(0) {
        Some(PhpValue::String(s)) => !s.is_empty() && s.as_bytes().iter().copied().all(f),
        Some(PhpValue::Int(i)) if (-128..=255).contains(i) => {
            let c = if *i < 0 { (*i + 256) as u8 } else { *i as u8 };
            f(c)
        }
        Some(PhpValue::Int(i)) => i.to_string().bytes().all(f),
        _ => false,
    }))
}

fn ctype_digit(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    ctype(ctx, |c| c.is_ascii_digit())
}
fn ctype_alpha(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    ctype(ctx, |c| c.is_ascii_alphabetic())
}
fn ctype_alnum(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    ctype(ctx, |c| c.is_ascii_alphanumeric())
}
fn ctype_upper(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    ctype(ctx, |c| c.is_ascii_uppercase())
}
fn ctype_lower(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    ctype(ctx, |c| c.is_ascii_lowercase())
}
fn ctype_space(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    ctype(ctx, |c| {
        matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
    })
}
fn ctype_xdigit(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    ctype(ctx, |c| c.is_ascii_hexdigit())
}
fn ctype_punct(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    ctype(ctx, |c| c.is_ascii_punctuation())
}

// ----- type predicates / conversions -----

fn is_string(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(matches!(
        ctx.arg(0),
        Some(PhpValue::String(_))
    )))
}
fn is_int(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(matches!(ctx.arg(0), Some(PhpValue::Int(_)))))
}
fn is_float(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(matches!(
        ctx.arg(0),
        Some(PhpValue::Float(_))
    )))
}
fn is_bool(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(matches!(
        ctx.arg(0),
        Some(PhpValue::Bool(_))
    )))
}
fn is_array(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(matches!(
        ctx.arg(0),
        Some(PhpValue::Array(_))
    )))
}
fn is_null(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(matches!(
        ctx.arg(0),
        None | Some(PhpValue::Null)
    )))
}
fn is_scalar(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(matches!(
        ctx.arg(0),
        Some(PhpValue::Int(_) | PhpValue::Float(_) | PhpValue::String(_) | PhpValue::Bool(_))
    )))
}
fn is_numeric(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(match ctx.arg(0) {
        Some(PhpValue::Int(_) | PhpValue::Float(_)) => true,
        Some(PhpValue::String(s)) => s.as_str().is_some_and(phc_vm::ops::is_numeric_str),
        _ => false,
    }))
}
fn is_resource(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(match ctx.arg(0) {
        Some(PhpValue::Resource(id)) => iso.resources.get(*id).is_some(),
        _ => false,
    }))
}

fn intval(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let base = arg_int(ctx, 1, 10);
    if base != 10
        && let Some(PhpValue::String(s)) = ctx.arg(0)
    {
        let t = s.as_str().unwrap_or_default().trim();
        let (neg, t) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        let (radix, digits) = match base {
            16 => (16, t.trim_start_matches("0x").trim_start_matches("0X")),
            8 => (8, t.trim_start_matches("0o").trim_start_matches("0O")),
            2 => (2, t.trim_start_matches("0b").trim_start_matches("0B")),
            0 => {
                if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                    (16, h)
                } else if let Some(bn) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
                    (2, bn)
                } else if t.starts_with('0') && t.len() > 1 {
                    (8, &t[1..])
                } else {
                    (10, t)
                }
            }
            n => (n.clamp(2, 36) as u32, t),
        };
        let valid: String = digits.chars().take_while(|c| c.is_digit(radix)).collect();
        let v = i64::from_str_radix(&valid, radix).unwrap_or(0);
        return Ok(PhpValue::Int(if neg { -v } else { v }));
    }
    Ok(PhpValue::Int(ctx.arg_or_null(0).to_int()))
}

fn floatval(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(ctx.arg_or_null(0).to_float()))
}

fn strval(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(arg_str(iso, ctx, 0)?))
}

fn boolval(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(ctx.arg_or_null(0).to_bool()))
}

fn settype(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let v = ctx.arg_or_null(0);
    let ty = arg_str(iso, ctx, 1)?.to_ascii_lowercase();
    let nv = match ty.as_str() {
        "int" | "integer" => PhpValue::Int(v.to_int()),
        "float" | "double" => PhpValue::Float(v.to_float()),
        "string" => PhpValue::String(iso.to_bytes_string(&v)?),
        "bool" | "boolean" => PhpValue::Bool(v.to_bool()),
        "array" => match v {
            PhpValue::Array(_) => v,
            PhpValue::Null => PhpValue::empty_array(),
            other => arr_val(PhpArray::from_vec(vec![other])),
        },
        "null" => PhpValue::Null,
        _ => {
            return Err(value_error(
                iso,
                "settype(): Argument #2 ($type) must be a valid type",
            ));
        }
    };
    ctx.set_out_arg(0, nv);
    Ok(PhpValue::Bool(true))
}

/// HTML 4 named entities (Latin-1, symbols, Greek) plus common HTML5 aliases.
fn named_entity(name: &str) -> Option<&'static str> {
    const LATIN1: [&str; 96] = [
        "nbsp", "iexcl", "cent", "pound", "curren", "yen", "brvbar", "sect", "uml", "copy", "ordf",
        "laquo", "not", "shy", "reg", "macr", "deg", "plusmn", "sup2", "sup3", "acute", "micro",
        "para", "middot", "cedil", "sup1", "ordm", "raquo", "frac14", "frac12", "frac34", "iquest",
        "Agrave", "Aacute", "Acirc", "Atilde", "Auml", "Aring", "AElig", "Ccedil", "Egrave",
        "Eacute", "Ecirc", "Euml", "Igrave", "Iacute", "Icirc", "Iuml", "ETH", "Ntilde", "Ograve",
        "Oacute", "Ocirc", "Otilde", "Ouml", "times", "Oslash", "Ugrave", "Uacute", "Ucirc",
        "Uuml", "Yacute", "THORN", "szlig", "agrave", "aacute", "acirc", "atilde", "auml", "aring",
        "aelig", "ccedil", "egrave", "eacute", "ecirc", "euml", "igrave", "iacute", "icirc",
        "iuml", "eth", "ntilde", "ograve", "oacute", "ocirc", "otilde", "ouml", "divide", "oslash",
        "ugrave", "uacute", "ucirc", "uuml", "yacute", "thorn", "yuml",
    ];
    if let Some(i) = LATIN1.iter().position(|n| *n == name) {
        const TABLE: &str = "\u{a0}¡¢£¤¥¦§¨©ª«¬\u{ad}®¯°±²³´µ¶·¸¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖ×ØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõö÷øùúûüýþÿ";
        let (start, c) = TABLE.char_indices().nth(i)?;
        return Some(&TABLE[start..start + c.len_utf8()]);
    }
    const GREEK: [&str; 24] = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
        "lambda", "mu", "nu", "xi", "omicron", "pi", "rho", "sigmaf", "sigma", "tau", "upsilon",
        "phi", "chi", "psi",
    ];
    if let Some(i) = GREEK.iter().position(|n| *n == name) {
        const LOWER: &str = "αβγδεζηθικλμνξοπρςστυφχψ";
        let (start, c) = LOWER.char_indices().nth(i)?;
        return Some(&LOWER[start..start + c.len_utf8()]);
    }
    Some(match name {
        "omega" => "ω",
        "Alpha" => "Α",
        "Beta" => "Β",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "OElig" => "Œ",
        "oelig" => "œ",
        "Scaron" => "Š",
        "scaron" => "š",
        "Yuml" => "Ÿ",
        "fnof" => "ƒ",
        "circ" => "ˆ",
        "tilde" => "˜",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "zwnj" => "\u{200c}",
        "zwj" => "\u{200d}",
        "lrm" => "\u{200e}",
        "rlm" => "\u{200f}",
        "ndash" => "–",
        "mdash" => "—",
        "lsquo" => "‘",
        "rsquo" => "’",
        "sbquo" => "‚",
        "ldquo" => "“",
        "rdquo" => "”",
        "bdquo" => "„",
        "dagger" => "†",
        "Dagger" => "‡",
        "bull" => "•",
        "hellip" => "…",
        "permil" => "‰",
        "prime" => "′",
        "Prime" => "″",
        "lsaquo" => "‹",
        "rsaquo" => "›",
        "oline" => "‾",
        "frasl" => "⁄",
        "euro" => "€",
        "trade" => "™",
        "larr" => "←",
        "uarr" => "↑",
        "rarr" => "→",
        "darr" => "↓",
        "harr" => "↔",
        "rArr" => "⇒",
        "lArr" => "⇐",
        "hArr" => "⇔",
        "forall" => "∀",
        "part" => "∂",
        "exist" => "∃",
        "empty" => "∅",
        "nabla" => "∇",
        "isin" => "∈",
        "notin" => "∉",
        "sum" => "∑",
        "minus" => "−",
        "radic" => "√",
        "infin" => "∞",
        "ne" => "≠",
        "equiv" => "≡",
        "le" => "≤",
        "ge" => "≥",
        "asymp" => "≈",
        "loz" => "◊",
        "spades" => "♠",
        "clubs" => "♣",
        "hearts" => "♥",
        "diams" => "♦",
        _ => return None,
    })
}
