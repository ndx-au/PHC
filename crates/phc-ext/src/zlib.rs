//! zlib family (`gzdecode`, `gzinflate`, `gzcompress`, …). Drupal caches and
//! archive extraction go through these, so a single `gzinflate` stub is not enough.

use crate::{NativeResult, arg_bytes, arg_int, bytes_val};
use flate2::Compression;
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use phc_value::PhpValue;
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate};
use std::io::{Read, Write};

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("gzdecode", gzdecode),
        ("gzencode", gzencode),
        ("gzinflate", gzinflate),
        ("gzdeflate", gzdeflate),
        ("gzuncompress", gzuncompress),
        ("gzcompress", gzcompress),
        ("zlib_decode", gzuncompress),
        ("zlib_encode", gzcompress),
    ];
    for (n, f) in fns {
        reg.register_function(n, *f);
    }
}

fn decode<D: Read>(d: D, max: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    d.take(max.saturating_add(1) as u64)
        .read_to_end(&mut out)
        .ok()?;
    if out.len() > max {
        return None;
    }
    Some(out)
}

fn gzdecode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let max = arg_int(ctx, 1, 0).max(0) as usize;
    let budget = iso
        .remaining_memory()
        .saturating_div(4)
        .min(32 * 1024 * 1024);
    let max = if max == 0 { budget } else { max.min(budget) };
    match decode(GzDecoder::new(data.as_slice()), max) {
        Some(b) => Ok(bytes_val(&b)),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn gzencode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let level = arg_int(ctx, 1, -1);
    let mut enc = GzEncoder::new(Vec::new(), level_of(level));
    if enc.write_all(&data).is_err() {
        return Ok(PhpValue::Bool(false));
    }
    match enc.finish() {
        Ok(b) => Ok(bytes_val(&b)),
        Err(_) => Ok(PhpValue::Bool(false)),
    }
}

fn gzinflate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let max = arg_int(ctx, 1, 0).max(0) as usize;
    let budget = iso
        .remaining_memory()
        .saturating_div(4)
        .min(32 * 1024 * 1024);
    let max = if max == 0 { budget } else { max.min(budget) };
    match decode(DeflateDecoder::new(data.as_slice()), max) {
        Some(b) => Ok(bytes_val(&b)),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn gzdeflate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let mut enc = DeflateEncoder::new(Vec::new(), level_of(arg_int(ctx, 1, -1)));
    if enc.write_all(&data).is_err() {
        return Ok(PhpValue::Bool(false));
    }
    match enc.finish() {
        Ok(b) => Ok(bytes_val(&b)),
        Err(_) => Ok(PhpValue::Bool(false)),
    }
}

fn gzuncompress(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let max = arg_int(ctx, 1, 0).max(0) as usize;
    let budget = iso
        .remaining_memory()
        .saturating_div(4)
        .min(32 * 1024 * 1024);
    let max = if max == 0 { budget } else { max.min(budget) };
    match decode(ZlibDecoder::new(data.as_slice()), max) {
        Some(b) => Ok(bytes_val(&b)),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn gzcompress(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let mut enc = ZlibEncoder::new(Vec::new(), level_of(arg_int(ctx, 1, -1)));
    if enc.write_all(&data).is_err() {
        return Ok(PhpValue::Bool(false));
    }
    match enc.finish() {
        Ok(b) => Ok(bytes_val(&b)),
        Err(_) => Ok(PhpValue::Bool(false)),
    }
}

fn level_of(level: i64) -> Compression {
    if (0..=9).contains(&level) {
        Compression::new(level as u32)
    } else {
        Compression::default()
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    #[test]
    fn decompression_stops_reading_at_the_output_budget() {
        struct CountingRead {
            remaining: usize,
            read: std::rc::Rc<std::cell::Cell<usize>>,
        }
        impl Read for CountingRead {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.remaining);
                buf[..n].fill(b'x');
                self.remaining -= n;
                self.read.set(self.read.get() + n);
                Ok(n)
            }
        }
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        assert!(
            decode(
                CountingRead {
                    remaining: 1_000_000,
                    read: count.clone()
                },
                64
            )
            .is_none()
        );
        assert_eq!(count.get(), 65);
        assert_eq!(
            decode(std::io::Cursor::new(b"small"), 64).unwrap(),
            b"small"
        );
    }
}
