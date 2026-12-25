#![forbid(unsafe_code)]

use crate::{NativeResult, arg_bytes, arg_int, arg_str, str_val};
use phc_value::{ObjectId, PhpValue, ResourceId};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate};
use std::any::Any;

pub const FILEINFO_NONE: i64 = 0;
pub const FILEINFO_MIME_TYPE: i64 = 16;
pub const FILEINFO_MIME_ENCODING: i64 = 1024;
pub const FILEINFO_MIME: i64 = 1040;

struct FinfoState {
    flags: i64,
}

impl PhpResource for FinfoState {
    fn estimated_bytes(&self) -> usize {
        16
    }
    fn resource_type(&self) -> &'static str {
        "file_info"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    for (name, val) in [
        ("FILEINFO_NONE", FILEINFO_NONE),
        ("FILEINFO_MIME_TYPE", FILEINFO_MIME_TYPE),
        ("FILEINFO_MIME_ENCODING", FILEINFO_MIME_ENCODING),
        ("FILEINFO_MIME", FILEINFO_MIME),
    ] {
        reg.register_constant(name, PhpValue::Int(val));
    }

    reg.register_function("finfo_open", finfo_open);
    reg.register_function("finfo_file", finfo_file);
    reg.register_function("finfo_buffer", finfo_buffer);
    reg.register_function("finfo_close", finfo_close);
    reg.register_function("mime_content_type", mime_content_type);

    let mut cls = ClassDef::new("finfo");
    cls.add_native_method("__construct", finfo_construct);
    cls.add_native_method("file", finfo_method_file);
    cls.add_native_method("buffer", finfo_method_buffer);
    reg.register_class(cls);
}

fn detect_mime(bytes: &[u8], filename: Option<&str>) -> (&'static str, &'static str) {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return ("image/png", "binary");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return ("image/jpeg", "binary");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return ("image/gif", "binary");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return ("image/webp", "binary");
    }
    if bytes.starts_with(b"%PDF-") {
        return ("application/pdf", "binary");
    }
    if bytes.starts_with(&[0x50, 0x4b, 0x03, 0x04]) {
        return ("application/zip", "binary");
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return ("application/gzip", "binary");
    }

    let trimmed = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |i| &bytes[i..]);
    if trimmed.starts_with(b"<?xml") {
        return ("text/xml", detect_text_encoding(bytes));
    }
    if trimmed.starts_with(b"<!DOCTYPE html")
        || trimmed.starts_with(b"<!doctype html")
        || trimmed.starts_with(b"<html")
        || trimmed.starts_with(b"<HTML")
    {
        return ("text/html", detect_text_encoding(bytes));
    }
    if trimmed.starts_with(b"<svg") {
        return ("image/svg+xml", detect_text_encoding(bytes));
    }
    if let Some(name) = filename {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".json") {
            return ("application/json", detect_text_encoding(bytes));
        }
        if lower.ends_with(".css") {
            return ("text/css", detect_text_encoding(bytes));
        }
        if lower.ends_with(".js") {
            return ("text/javascript", detect_text_encoding(bytes));
        }
        if lower.ends_with(".html") || lower.ends_with(".htm") {
            return ("text/html", detect_text_encoding(bytes));
        }
        if lower.ends_with(".xml") {
            return ("text/xml", detect_text_encoding(bytes));
        }
    }

    if bytes.is_empty() {
        return ("application/x-empty", "binary");
    }
    if !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok() {
        return ("text/plain", detect_text_encoding(bytes));
    }
    ("application/octet-stream", "binary")
}

fn detect_text_encoding(bytes: &[u8]) -> &'static str {
    if bytes.iter().all(|b| b.is_ascii()) {
        "us-ascii"
    } else {
        "utf-8"
    }
}

fn format_result(mime: &str, encoding: &str, flags: i64) -> String {
    if (flags & FILEINFO_MIME) == FILEINFO_MIME {
        format!("{mime}; charset={encoding}")
    } else if (flags & FILEINFO_MIME_TYPE) != 0 {
        mime.to_string()
    } else if (flags & FILEINFO_MIME_ENCODING) != 0 {
        encoding.to_string()
    } else {
        mime.to_string()
    }
}

fn get_finfo_flags(iso: &RequestIsolate, val: Option<&PhpValue>) -> Option<i64> {
    let rid: ResourceId = match val {
        Some(PhpValue::Resource(id)) => *id,
        Some(PhpValue::Object(oid)) => iso.object_resource(*oid)?,
        _ => return None,
    };
    iso.resources
        .get_downcast::<FinfoState>(rid)
        .map(|s| s.flags)
}

fn finfo_open(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let flags = arg_int(ctx, 0, FILEINFO_NONE);
    let rid = iso.resources.insert(FinfoState { flags });
    let oid: ObjectId = iso.create_object("finfo")?;
    if let Some(o) = iso.arena.get_mut(oid) {
        o.set_native_resource(Some(rid));
    }
    Ok(PhpValue::Object(oid))
}

fn finfo_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let flags = arg_int(ctx, 0, FILEINFO_NONE);
    let rid = iso.resources.insert(FinfoState { flags });
    if let Some(oid) = this
        && let Some(o) = iso.arena.get_mut(oid)
    {
        o.set_native_resource(Some(rid));
    }
    Ok(PhpValue::Null)
}

fn finfo_file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let base_flags = get_finfo_flags(iso, ctx.arg(0)).unwrap_or(FILEINFO_NONE);
    let path = arg_str(iso, ctx, 1)?;
    let flags = arg_int(ctx, 2, base_flags);
    let Ok(bytes) = std::fs::read(&path) else {
        iso.warn(&format!("finfo_file({path}): Failed to open stream"))?;
        return Ok(PhpValue::Bool(false));
    };
    let (mime, enc) = detect_mime(&bytes, Some(&path));
    Ok(str_val(format_result(mime, enc, flags)))
}

fn finfo_buffer(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let base_flags = get_finfo_flags(iso, ctx.arg(0)).unwrap_or(FILEINFO_NONE);
    let bytes = arg_bytes(iso, ctx, 1)?;
    let flags = arg_int(ctx, 2, base_flags);
    let (mime, enc) = detect_mime(&bytes, None);
    Ok(str_val(format_result(mime, enc, flags)))
}

fn finfo_close(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    // PHP 8 finfo objects own their state until destruction.
    Ok(PhpValue::Bool(get_finfo_flags(iso, ctx.arg(0)).is_some()))
}

fn finfo_method_file(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let base_flags = this
        .and_then(|oid| get_finfo_flags(iso, Some(&PhpValue::Object(oid))))
        .unwrap_or(FILEINFO_NONE);
    let path = arg_str(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, base_flags);
    let Ok(bytes) = std::fs::read(&path) else {
        iso.warn(&format!("finfo::file({path}): Failed to open stream"))?;
        return Ok(PhpValue::Bool(false));
    };
    let (mime, enc) = detect_mime(&bytes, Some(&path));
    Ok(str_val(format_result(mime, enc, flags)))
}

fn finfo_method_buffer(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let base_flags = this
        .and_then(|oid| get_finfo_flags(iso, Some(&PhpValue::Object(oid))))
        .unwrap_or(FILEINFO_NONE);
    let bytes = arg_bytes(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, base_flags);
    let (mime, enc) = detect_mime(&bytes, None);
    Ok(str_val(format_result(mime, enc, flags)))
}

fn mime_content_type(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let path = arg_str(iso, ctx, 0)?;
    let Ok(bytes) = std::fs::read(&path) else {
        iso.warn(&format!("mime_content_type({path}): Failed to open stream"))?;
        return Ok(PhpValue::Bool(false));
    };
    let (mime, _) = detect_mime(&bytes, Some(&path));
    Ok(str_val(mime))
}
