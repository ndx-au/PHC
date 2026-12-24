//! `json_encode` / `json_decode` with PHP's escaping rules, error codes and `JsonException`.

use crate::{NativeResult, arg_bytes, arg_int, arr_val, str_val};
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate, VmSignal};
use std::fmt::Write;

const HEX_TAG: i64 = 1;
const HEX_AMP: i64 = 2;
const HEX_APOS: i64 = 4;
const HEX_QUOT: i64 = 8;
const FORCE_OBJECT: i64 = 16;
const NUMERIC_CHECK: i64 = 32;
const UNESCAPED_SLASHES: i64 = 64;
const PRETTY_PRINT: i64 = 128;
const UNESCAPED_UNICODE: i64 = 256;
const PARTIAL_OUTPUT: i64 = 512;
const PRESERVE_ZERO_FRACTION: i64 = 1024;
const OBJECT_AS_ARRAY: i64 = 1;
const BIGINT_AS_STRING: i64 = 2;
const INVALID_UTF8_IGNORE: i64 = 1_048_576;
const INVALID_UTF8_SUBSTITUTE: i64 = 2_097_152;
const THROW_ON_ERROR: i64 = 4_194_304;

#[derive(Default)]
pub struct JsonState {
    pub last_error: i64,
}

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_function("json_encode", json_encode);
    reg.register_function("json_decode", json_decode);
    reg.register_function("json_last_error", json_last_error);
    reg.register_function("json_last_error_msg", json_last_error_msg);
    reg.register_function("json_validate", json_validate);
}

fn error_message(code: i64) -> &'static str {
    match code {
        0 => "No error",
        1 => "Maximum stack depth exceeded",
        2 => "State mismatch (invalid or malformed JSON)",
        3 => "Control character error, possibly incorrectly encoded",
        4 => "Syntax error",
        5 => "Malformed UTF-8 characters, possibly incorrectly encoded",
        6 => "Recursion detected",
        7 => "Inf and NaN cannot be JSON encoded",
        8 => "Type is not supported",
        11 => "Non-backed enums have no default serialization",
        _ => "Unknown error",
    }
}

fn finish(
    iso: &mut RequestIsolate,
    flags: i64,
    code: i64,
    ok: PhpValue,
    fail: PhpValue,
) -> NativeResult {
    if code != 0 && flags & THROW_ON_ERROR != 0 {
        let id = iso.create_exception("JsonException", error_message(code), code);
        return Err(VmSignal::Throw(id));
    }
    if flags & THROW_ON_ERROR == 0 {
        iso.ext_state.get_mut::<JsonState>().last_error = code;
    }
    Ok(if code == 0 { ok } else { fail })
}

// ----- encode -----

struct Encoder {
    flags: i64,
    depth_limit: usize,
    error: i64,
    stack: Vec<ObjectId>,
}

impl Encoder {
    fn indent(&self, out: &mut String, level: usize) {
        if self.flags & PRETTY_PRINT != 0 {
            out.push('\n');
            for _ in 0..level {
                out.push_str("    ");
            }
        }
    }

    fn encode(
        &mut self,
        iso: &mut RequestIsolate,
        v: &PhpValue,
        level: usize,
        out: &mut String,
    ) -> Result<(), VmSignal> {
        if level > self.depth_limit || iso.limits.stack_exhausted() {
            self.error = 1;
            return Ok(());
        }
        match v {
            PhpValue::Null => out.push_str("null"),
            PhpValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            PhpValue::Int(i) => write!(out, "{i}").expect("writing to a String"),
            PhpValue::Float(f) => self.encode_float(*f, out),
            PhpValue::String(s) => {
                if self.flags & NUMERIC_CHECK != 0
                    && let Some((n, true)) = s.as_str().and_then(phc_vm::ops::parse_numeric_prefix)
                {
                    return self.encode(iso, &n.to_value(), level, out);
                }
                self.encode_string(s, out);
            }
            PhpValue::Array(a) => {
                let as_list = a.is_list() && self.flags & FORCE_OBJECT == 0;
                out.push(if as_list { '[' } else { '{' });
                for (i, (key, v)) in a.iter().enumerate() {
                    self.entry_start(out, level, i);
                    if !as_list {
                        match key {
                            ArrayKey::Str(k) => self.encode_string(&k, out),
                            ArrayKey::Int(k) => {
                                write!(out, "\"{k}\"").expect("writing to a String");
                            }
                        }
                        self.separator(out);
                    }
                    self.encode(iso, v, level + 1, out)?;
                }
                if !a.is_empty() {
                    self.indent(out, level);
                }
                out.push(if as_list { ']' } else { '}' });
            }
            PhpValue::Object(id) => {
                let id = *id;
                let class = iso.object_class_lower(id);
                if iso.instance_of(&class, "jsonserializable") {
                    if self.stack.contains(&id) {
                        self.error = 6;
                        return Ok(());
                    }
                    self.stack.push(id);
                    let data = iso.call_method(id, "jsonSerialize", Vec::new())?;
                    let r = self.encode(iso, &data, level, out);
                    self.stack.pop();
                    return r;
                }
                if iso.class_def(&class).is_some_and(|c| c.is_enum) {
                    if iso
                        .class_def(&class)
                        .is_some_and(|c| c.enum_backing.is_some())
                    {
                        let value = iso.get_prop(id, "value");
                        return self.encode(iso, &value, level, out);
                    }
                    self.error = 11;
                    out.push('0');
                    return Ok(());
                }
                if self.stack.contains(&id) {
                    self.error = 6;
                    out.push_str("null");
                    return Ok(());
                }
                if class == "closure" {
                    self.error = 8;
                    return Ok(());
                }
                self.stack.push(id);
                out.push('{');
                let count = iso.arena.get(id).map_or(0, |o| o.property_span());
                let mut written = 0;
                for index in 0..count {
                    let Some((name, value)) = iso.public_property_at(id, index) else {
                        continue;
                    };
                    self.entry_start(out, level, written);
                    self.encode_string(name, out);
                    self.separator(out);
                    self.encode(iso, &value, level + 1, out)?;
                    written += 1;
                }
                if written > 0 {
                    self.indent(out, level);
                }
                out.push('}');
                self.stack.pop();
            }
            PhpValue::Closure(_) | PhpValue::Resource(_) => {
                self.error = 8;
            }
        }
        Ok(())
    }

    fn entry_start(&self, out: &mut String, level: usize, i: usize) {
        if i > 0 {
            out.push(',');
        }
        self.indent(out, level + 1);
    }

    fn separator(&self, out: &mut String) {
        out.push(':');
        if self.flags & PRETTY_PRINT != 0 {
            out.push(' ');
        }
    }

    fn encode_float(&mut self, f: f64, out: &mut String) {
        if !f.is_finite() {
            self.error = 7;
            out.push('0');
            return;
        }
        let mut s = phc_value::php_float_repr(f).replace('E', "e");
        if self.flags & PRESERVE_ZERO_FRACTION != 0 && !s.contains(['.', 'e']) {
            s.push_str(".0");
        }
        out.push_str(&s);
    }

    fn encode_string(&mut self, s: &(impl AsRef<[u8]> + ?Sized), out: &mut String) {
        let bytes = s.as_ref();
        let text: std::borrow::Cow<'_, str> = match std::str::from_utf8(bytes) {
            Ok(t) => std::borrow::Cow::Borrowed(t),
            Err(_) => {
                if self.flags & INVALID_UTF8_SUBSTITUTE != 0 {
                    std::borrow::Cow::Owned(String::from_utf8_lossy(bytes).into_owned())
                } else if self.flags & INVALID_UTF8_IGNORE != 0 {
                    std::borrow::Cow::Owned(String::from_utf8_lossy(bytes).replace('\u{FFFD}', ""))
                } else {
                    self.error = 5;
                    out.push_str("null");
                    return;
                }
            }
        };
        out.push('"');
        for c in text.chars() {
            match c {
                '"' if self.flags & HEX_QUOT != 0 => out.push_str("\\u0022"),
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '/' if self.flags & UNESCAPED_SLASHES == 0 => out.push_str("\\/"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                '<' if self.flags & HEX_TAG != 0 => out.push_str("\\u003C"),
                '>' if self.flags & HEX_TAG != 0 => out.push_str("\\u003E"),
                '&' if self.flags & HEX_AMP != 0 => out.push_str("\\u0026"),
                '\'' if self.flags & HEX_APOS != 0 => out.push_str("\\u0027"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c if (c as u32) >= 0x80 && self.flags & UNESCAPED_UNICODE == 0 => {
                    let mut buf = [0u16; 2];
                    for unit in c.encode_utf16(&mut buf) {
                        out.push_str(&format!("\\u{unit:04x}"));
                    }
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }
}

/// Encodes a value with PHP semantics; returns (json, error_code).
pub fn encode_value(
    iso: &mut RequestIsolate,
    v: &PhpValue,
    flags: i64,
    depth: usize,
) -> Result<(String, i64), VmSignal> {
    let mut enc = Encoder {
        flags,
        depth_limit: depth,
        error: 0,
        stack: Vec::new(),
    };
    let capacity = match v {
        PhpValue::Array(a) => a.len().saturating_mul(32),
        PhpValue::String(s) => s.len(),
        _ => 128,
    };
    let mut out = String::with_capacity(capacity.min(1024 * 1024));
    enc.encode(iso, v, 0, &mut out)?;
    Ok((out, enc.error))
}

fn json_encode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let v = ctx.arg_or_null(0);
    let flags = arg_int(ctx, 1, 0);
    let depth = arg_int(ctx, 2, 512).max(0) as usize;
    let (s, err) = encode_value(iso, &v, flags, depth)?;
    let output = PhpValue::String(s.into());
    if err != 0 && flags & PARTIAL_OUTPUT != 0 {
        return finish(iso, flags & !THROW_ON_ERROR, err, output.clone(), output);
    }
    finish(iso, flags, err, output, PhpValue::Bool(false))
}

// ----- decode -----

struct Decoder<'a> {
    s: &'a [u8],
    pos: usize,
    assoc: bool,
    bigint_string: bool,
    max_depth: usize,
}

type DecodeResult = Result<PhpValue, i64>;

impl Decoder<'_> {
    fn ws(&mut self) {
        while self.pos < self.s.len() && matches!(self.s[self.pos], b' ' | b'\t' | b'\n' | b'\r') {
            self.pos += 1;
        }
    }

    fn value(&mut self, iso: &mut RequestIsolate, depth: usize) -> DecodeResult {
        if depth > self.max_depth || iso.limits.stack_exhausted() {
            return Err(1);
        }
        self.ws();
        let Some(&c) = self.s.get(self.pos) else {
            return Err(4);
        };
        match c {
            b'{' => self.object(iso, depth),
            b'[' => self.array(iso, depth),
            b'"' => self.string().map(|text| PhpValue::String(text.into())),
            b't' => self.lit(b"true", PhpValue::Bool(true)),
            b'f' => self.lit(b"false", PhpValue::Bool(false)),
            b'n' => self.lit(b"null", PhpValue::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(4),
        }
    }

    fn lit(&mut self, word: &[u8], v: PhpValue) -> DecodeResult {
        if self.s[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(v)
        } else {
            Err(4)
        }
    }

    fn number(&mut self) -> DecodeResult {
        let start = self.pos;
        if self.s.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let int_start = self.pos;
        while self.pos < self.s.len() && self.s[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let int_digits = &self.s[int_start..self.pos];
        if int_digits.is_empty() || (int_digits.len() > 1 && int_digits[0] == b'0') {
            return Err(4);
        }
        let mut is_float = false;
        if self.s.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            let f = self.pos;
            while self.pos < self.s.len() && self.s[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if f == self.pos {
                return Err(4);
            }
        }
        if matches!(self.s.get(self.pos), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.s.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let f = self.pos;
            while self.pos < self.s.len() && self.s[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if f == self.pos {
                return Err(4);
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.pos]).map_err(|_| 4)?;
        if !is_float {
            if let Ok(i) = text.parse::<i64>() {
                return Ok(PhpValue::Int(i));
            }
            if self.bigint_string {
                return Ok(str_val(text));
            }
        }
        text.parse::<f64>().map(PhpValue::Float).map_err(|_| 4)
    }

    fn hex4(&mut self) -> Result<u32, i64> {
        let h = self.s.get(self.pos..self.pos + 4).ok_or(4)?;
        let v = u32::from_str_radix(std::str::from_utf8(h).map_err(|_| 4)?, 16).map_err(|_| 4)?;
        self.pos += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, i64> {
        self.pos += 1;
        // Unescaped strings can be copied once at their final size.
        let start = self.pos;
        while let Some(&byte) = self.s.get(self.pos) {
            if byte == b'"' {
                let raw = &self.s[start..self.pos];
                self.pos += 1;
                return std::str::from_utf8(raw).map(str::to_owned).map_err(|_| 5);
            }
            if byte == b'\\' || byte < 0x20 {
                break;
            }
            self.pos += 1;
        }
        let mut out = self.s[start..self.pos].to_vec();
        loop {
            let Some(&c) = self.s.get(self.pos) else {
                return Err(4);
            };
            self.pos += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.s.get(self.pos) else {
                        return Err(4);
                    };
                    self.pos += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp) {
                                if self.s.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                    self.pos += 2;
                                    let lo = self.hex4()?;
                                    if !(0xDC00..0xE000).contains(&lo) {
                                        return Err(10);
                                    }
                                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                } else {
                                    return Err(10);
                                }
                            }
                            let ch = char::from_u32(cp).ok_or(10)?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(4),
                    }
                }
                c if c < 0x20 => return Err(3),
                c => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| 5)
    }

    fn array(&mut self, iso: &mut RequestIsolate, depth: usize) -> DecodeResult {
        self.pos += 1;
        let mut out = PhpArray::new();
        self.ws();
        if self.s.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(arr_val(out));
        }
        loop {
            let v = self.value(iso, depth + 1)?;
            out.push(v);
            self.ws();
            match self.s.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(arr_val(out));
                }
                _ => return Err(4),
            }
        }
    }

    fn object(&mut self, iso: &mut RequestIsolate, depth: usize) -> DecodeResult {
        self.pos += 1;
        let mut entries: Vec<(String, PhpValue)> = Vec::new();
        self.ws();
        if self.s.get(self.pos) == Some(&b'}') {
            self.pos += 1;
        } else {
            loop {
                self.ws();
                if self.s.get(self.pos) != Some(&b'"') {
                    return Err(4);
                }
                let k = self.string()?;
                self.ws();
                if self.s.get(self.pos) != Some(&b':') {
                    return Err(4);
                }
                self.pos += 1;
                let v = self.value(iso, depth + 1)?;
                entries.push((k, v));
                self.ws();
                match self.s.get(self.pos) {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(4),
                }
            }
        }
        if self.assoc {
            let mut out = PhpArray::with_capacity(entries.len());
            for (k, v) in entries {
                out.insert(ArrayKey::from_str_canonical(&k), v);
            }
            Ok(arr_val(out))
        } else {
            let id = phc_vm::builtins::new_plain_object(iso, "stdClass");
            if let Some(o) = iso.arena.get_mut(id) {
                for (k, v) in entries {
                    o.initialize_property(k, v);
                }
            }
            Ok(PhpValue::Object(id))
        }
    }
}

pub fn decode_value(
    iso: &mut RequestIsolate,
    text: &[u8],
    assoc: bool,
    depth: usize,
    flags: i64,
) -> Result<PhpValue, i64> {
    let mut d = Decoder {
        s: text,
        pos: 0,
        assoc,
        bigint_string: flags & BIGINT_AS_STRING != 0,
        max_depth: depth,
    };
    if std::str::from_utf8(text).is_err() {
        return Err(5);
    }
    let v = d.value(iso, 1)?;
    d.ws();
    if d.pos != text.len() {
        return Err(4);
    }
    Ok(v)
}

fn json_decode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let text = arg_bytes(iso, ctx, 0)?;
    let flags = arg_int(ctx, 3, 0);
    let assoc = match ctx.arg(1) {
        None | Some(PhpValue::Null) => flags & OBJECT_AS_ARRAY != 0,
        Some(v) => v.to_bool(),
    };
    let depth = arg_int(ctx, 2, 512).max(1) as usize;
    if text.is_empty() {
        return finish(iso, flags, 4, PhpValue::Null, PhpValue::Null);
    }
    match decode_value(iso, &text, assoc, depth, flags) {
        Ok(v) => finish(iso, flags, 0, v, PhpValue::Null),
        Err(code) => finish(iso, flags, code, PhpValue::Null, PhpValue::Null),
    }
}

fn json_validate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let text = arg_bytes(iso, ctx, 0)?;
    let result = decode_value(iso, &text, true, 512, 0);
    let error = result.err().unwrap_or(0);
    iso.ext_state.get_mut::<JsonState>().last_error = error;
    Ok(PhpValue::Bool(error == 0))
}

fn json_last_error(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(
        iso.ext_state.get_mut::<JsonState>().last_error,
    ))
}

fn json_last_error_msg(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let code = iso.ext_state.get_mut::<JsonState>().last_error;
    Ok(str_val(error_message(code)))
}
