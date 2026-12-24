#![forbid(unsafe_code)]

use crate::{NativeResult, arg_bytes, arg_int, arg_str, arr_val, bytes_val, value_error};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate};

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_function("pack", php_pack);
    reg.register_function("unpack", php_unpack);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Count(usize),
    Star,
}

fn parse_repeat(bytes: &[u8], pos: &mut usize) -> Repeat {
    if *pos < bytes.len() && bytes[*pos] == b'*' {
        *pos += 1;
        return Repeat::Star;
    }
    let start = *pos;
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        *pos += 1;
    }
    if *pos == start {
        Repeat::Count(1)
    } else {
        let s = std::str::from_utf8(&bytes[start..*pos]).unwrap_or("1");
        Repeat::Count(s.parse::<usize>().unwrap_or(1))
    }
}

fn is_valid_code(c: u8) -> bool {
    matches!(
        c,
        b'a' | b'A'
            | b'Z'
            | b'h'
            | b'H'
            | b'c'
            | b'C'
            | b's'
            | b'S'
            | b'n'
            | b'v'
            | b'i'
            | b'I'
            | b'l'
            | b'L'
            | b'N'
            | b'V'
            | b'q'
            | b'Q'
            | b'J'
            | b'P'
            | b'f'
            | b'g'
            | b'G'
            | b'd'
            | b'e'
            | b'E'
            | b'x'
            | b'X'
            | b'@'
    )
}

fn php_pack(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let format = arg_str(iso, ctx, 0)?;
    let fbytes = format.as_bytes();
    let mut pos = 0usize;
    let mut arg_idx = 1usize;
    let mut out: Vec<u8> = Vec::new();

    while pos < fbytes.len() {
        let code = fbytes[pos];
        if code.is_ascii_whitespace() {
            pos += 1;
            continue;
        }
        if !is_valid_code(code) {
            return Err(value_error(
                iso,
                &format!("pack(): Invalid format type {}", code as char),
            ));
        }
        pos += 1;
        let repeat = parse_repeat(fbytes, &mut pos);

        match code {
            b'a' | b'A' | b'Z' => {
                if arg_idx >= ctx.args.len() {
                    return Err(value_error(
                        iso,
                        &format!("pack(): Type {}: too few arguments", code as char),
                    ));
                }
                let s = arg_bytes(iso, ctx, arg_idx)?;
                arg_idx += 1;
                let pad = if code == b'A' { b' ' } else { 0u8 };
                match repeat {
                    Repeat::Star => {
                        out.extend_from_slice(&s);
                        if code == b'Z' {
                            out.push(0);
                        }
                    }
                    Repeat::Count(n) => {
                        if code == b'Z' {
                            if n > 0 {
                                let copy_len = s.len().min(n - 1);
                                out.extend_from_slice(&s[..copy_len]);
                                out.resize(out.len() + (n - copy_len), 0);
                            }
                        } else {
                            let copy_len = s.len().min(n);
                            out.extend_from_slice(&s[..copy_len]);
                            out.resize(out.len() + (n - copy_len), pad);
                        }
                    }
                }
            }
            b'h' | b'H' => {
                if arg_idx >= ctx.args.len() {
                    return Err(value_error(
                        iso,
                        &format!("pack(): Type {}: too few arguments", code as char),
                    ));
                }
                let s = arg_bytes(iso, ctx, arg_idx)?;
                arg_idx += 1;
                let count = match repeat {
                    Repeat::Star => s.len(),
                    Repeat::Count(n) => n,
                };
                let mut i = 0usize;
                while i < count {
                    let n1 = hex_nibble(s.get(i).copied().unwrap_or(b'0'));
                    let n2 = if i + 1 < count {
                        hex_nibble(s.get(i + 1).copied().unwrap_or(b'0'))
                    } else {
                        0
                    };
                    let byte = if code == b'h' {
                        (n2 << 4) | n1
                    } else {
                        (n1 << 4) | n2
                    };
                    out.push(byte);
                    i += 2;
                }
            }
            b'x' => {
                let n = match repeat {
                    Repeat::Star => 0,
                    Repeat::Count(n) => n,
                };
                out.resize(out.len() + n, 0);
            }
            b'X' => {
                let n = match repeat {
                    Repeat::Star => 0,
                    Repeat::Count(n) => n,
                };
                if n > out.len() {
                    return Err(value_error(iso, "pack(): Type X: outside of string"));
                }
                out.truncate(out.len() - n);
            }
            b'@' => {
                let target = match repeat {
                    Repeat::Star => 0,
                    Repeat::Count(n) => n,
                };
                out.resize(target, 0);
            }
            _ => {
                let count = match repeat {
                    Repeat::Star => ctx.args.len().saturating_sub(arg_idx),
                    Repeat::Count(n) => n,
                };
                if arg_idx + count > ctx.args.len() {
                    return Err(value_error(
                        iso,
                        &format!("pack(): Type {}: too few arguments", code as char),
                    ));
                }
                for _ in 0..count {
                    pack_scalar(code, ctx, arg_idx, &mut out);
                    arg_idx += 1;
                }
            }
        }
    }

    Ok(bytes_val(&out))
}

fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

fn pack_scalar(code: u8, ctx: &CallContext, arg_idx: usize, out: &mut Vec<u8>) {
    match code {
        b'c' => out.push(arg_int(ctx, arg_idx, 0) as i8 as u8),
        b'C' => out.push(arg_int(ctx, arg_idx, 0) as u8),
        b's' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as i16).to_ne_bytes()),
        b'S' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u16).to_ne_bytes()),
        b'n' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u16).to_be_bytes()),
        b'v' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u16).to_le_bytes()),
        b'i' | b'l' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as i32).to_ne_bytes()),
        b'I' | b'L' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u32).to_ne_bytes()),
        b'N' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u32).to_be_bytes()),
        b'V' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u32).to_le_bytes()),
        b'q' => out.extend_from_slice(&arg_int(ctx, arg_idx, 0).to_ne_bytes()),
        b'Q' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u64).to_ne_bytes()),
        b'J' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u64).to_be_bytes()),
        b'P' => out.extend_from_slice(&(arg_int(ctx, arg_idx, 0) as u64).to_le_bytes()),
        b'f' => out.extend_from_slice(&(crate::arg_float(ctx, arg_idx, 0.0) as f32).to_ne_bytes()),
        b'g' => out.extend_from_slice(&(crate::arg_float(ctx, arg_idx, 0.0) as f32).to_le_bytes()),
        b'G' => out.extend_from_slice(&(crate::arg_float(ctx, arg_idx, 0.0) as f32).to_be_bytes()),
        b'd' => out.extend_from_slice(&crate::arg_float(ctx, arg_idx, 0.0).to_ne_bytes()),
        b'e' => out.extend_from_slice(&crate::arg_float(ctx, arg_idx, 0.0).to_le_bytes()),
        b'E' => out.extend_from_slice(&crate::arg_float(ctx, arg_idx, 0.0).to_be_bytes()),
        _ => {}
    }
}

fn scalar_size(code: u8) -> Option<usize> {
    match code {
        b'c' | b'C' => Some(1),
        b's' | b'S' | b'n' | b'v' => Some(2),
        b'i' | b'I' | b'l' | b'L' | b'N' | b'V' | b'f' | b'g' | b'G' => Some(4),
        b'q' | b'Q' | b'J' | b'P' | b'd' | b'e' | b'E' => Some(8),
        _ => None,
    }
}

fn unpack_scalar(code: u8, slice: &[u8]) -> PhpValue {
    match code {
        b'c' => PhpValue::Int(slice[0] as i8 as i64),
        b'C' => PhpValue::Int(slice[0] as i64),
        b's' => PhpValue::Int(i16::from_ne_bytes([slice[0], slice[1]]) as i64),
        b'S' => PhpValue::Int(u16::from_ne_bytes([slice[0], slice[1]]) as i64),
        b'n' => PhpValue::Int(u16::from_be_bytes([slice[0], slice[1]]) as i64),
        b'v' => PhpValue::Int(u16::from_le_bytes([slice[0], slice[1]]) as i64),
        b'i' | b'l' => {
            PhpValue::Int(i32::from_ne_bytes([slice[0], slice[1], slice[2], slice[3]]) as i64)
        }
        b'I' | b'L' => {
            PhpValue::Int(u32::from_ne_bytes([slice[0], slice[1], slice[2], slice[3]]) as i64)
        }
        b'N' => PhpValue::Int(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as i64),
        b'V' => PhpValue::Int(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as i64),
        b'q' => PhpValue::Int(i64::from_ne_bytes(slice[..8].try_into().unwrap())),
        b'Q' => PhpValue::Int(u64::from_ne_bytes(slice[..8].try_into().unwrap()) as i64),
        b'J' => PhpValue::Int(u64::from_be_bytes(slice[..8].try_into().unwrap()) as i64),
        b'P' => PhpValue::Int(u64::from_le_bytes(slice[..8].try_into().unwrap()) as i64),
        b'f' => PhpValue::Float(f32::from_ne_bytes(slice[..4].try_into().unwrap()) as f64),
        b'g' => PhpValue::Float(f32::from_le_bytes(slice[..4].try_into().unwrap()) as f64),
        b'G' => PhpValue::Float(f32::from_be_bytes(slice[..4].try_into().unwrap()) as f64),
        b'd' => PhpValue::Float(f64::from_ne_bytes(slice[..8].try_into().unwrap())),
        b'e' => PhpValue::Float(f64::from_le_bytes(slice[..8].try_into().unwrap())),
        b'E' => PhpValue::Float(f64::from_be_bytes(slice[..8].try_into().unwrap())),
        _ => PhpValue::Null,
    }
}

fn php_unpack(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let format = arg_str(iso, ctx, 0)?;
    let data = arg_bytes(iso, ctx, 1)?;
    let offset_raw = arg_int(ctx, 2, 0);
    if offset_raw < 0 || (offset_raw as usize) > data.len() {
        return Err(value_error(
            iso,
            "unpack(): Argument #3 ($offset) must be contained in argument #2 ($string)",
        ));
    }
    let mut input_pos = offset_raw as usize;
    let mut result = PhpArray::new();

    for segment in format.split('/') {
        if segment.is_empty() {
            continue;
        }
        let sbytes = segment.as_bytes();
        let code = sbytes[0];
        if !is_valid_code(code) {
            return Err(value_error(
                iso,
                &format!("unpack(): Invalid format type {}", code as char),
            ));
        }
        let mut fpos = 1usize;
        let repeat = parse_repeat(sbytes, &mut fpos);
        let name = &segment[fpos..];

        match code {
            b'a' | b'A' | b'Z' => {
                let len = match repeat {
                    Repeat::Star => data.len().saturating_sub(input_pos),
                    Repeat::Count(n) => {
                        if input_pos + n > data.len() {
                            iso.warn(&format!(
                                "unpack(): Type {}: not enough input values, need {} values but only {} were provided",
                                code as char,
                                n,
                                data.len().saturating_sub(input_pos)
                            ))?;
                            return Ok(PhpValue::Bool(false));
                        }
                        n
                    }
                };
                let slice = &data[input_pos..input_pos + len];
                input_pos += len;
                let trimmed = match code {
                    b'A' => {
                        let mut end = slice.len();
                        while end > 0
                            && matches!(slice[end - 1], b' ' | b'\0' | b'\t' | b'\r' | b'\n')
                        {
                            end -= 1;
                        }
                        &slice[..end]
                    }
                    b'Z' => match slice.iter().position(|&b| b == 0) {
                        Some(z) => &slice[..z],
                        None => slice,
                    },
                    _ => slice,
                };
                insert_unpack_key(&mut result, name, None, bytes_val(trimmed));
            }
            b'h' | b'H' => {
                let nibbles = match repeat {
                    Repeat::Star => data.len().saturating_sub(input_pos) * 2,
                    Repeat::Count(n) => {
                        let bytes_needed = n.div_ceil(2);
                        if input_pos + bytes_needed > data.len() {
                            iso.warn(&format!(
                                "unpack(): Type {}: not enough input values, need {} values but only {} were provided",
                                code as char,
                                bytes_needed,
                                data.len().saturating_sub(input_pos)
                            ))?;
                            return Ok(PhpValue::Bool(false));
                        }
                        n
                    }
                };
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let mut hex_out = String::with_capacity(nibbles);
                let mut remaining = nibbles;
                while remaining > 0 {
                    let byte = data[input_pos];
                    input_pos += 1;
                    let (first, second) = if code == b'h' {
                        (byte & 0x0f, (byte >> 4) & 0x0f)
                    } else {
                        ((byte >> 4) & 0x0f, byte & 0x0f)
                    };
                    hex_out.push(HEX[first as usize] as char);
                    remaining -= 1;
                    if remaining > 0 {
                        hex_out.push(HEX[second as usize] as char);
                        remaining -= 1;
                    }
                }
                insert_unpack_key(&mut result, name, None, PhpValue::from_string(hex_out));
            }
            b'x' => {
                let n = match repeat {
                    Repeat::Star => data.len().saturating_sub(input_pos),
                    Repeat::Count(n) => n,
                };
                if input_pos + n > data.len() {
                    iso.warn("unpack(): Type x: outside of string")?;
                    return Ok(PhpValue::Bool(false));
                }
                input_pos += n;
            }
            b'X' => {
                let n = match repeat {
                    Repeat::Star => 0,
                    Repeat::Count(n) => n,
                };
                if n > input_pos {
                    iso.warn("unpack(): Type X: outside of string")?;
                    return Ok(PhpValue::Bool(false));
                }
                input_pos -= n;
            }
            b'@' => {
                let target = match repeat {
                    Repeat::Star => 0,
                    Repeat::Count(n) => n,
                };
                if target > data.len() {
                    iso.warn("unpack(): Type @: outside of string")?;
                    return Ok(PhpValue::Bool(false));
                }
                input_pos = target;
            }
            _ => {
                let sz = scalar_size(code).ok_or_else(|| {
                    value_error(
                        iso,
                        &format!("unpack(): Invalid format type {}", code as char),
                    )
                })?;
                let count = match repeat {
                    Repeat::Star => data.len().saturating_sub(input_pos) / sz,
                    Repeat::Count(n) => {
                        if input_pos + n * sz > data.len() {
                            iso.warn(&format!(
                                "unpack(): Type {}: not enough input values, need {} values but only {} were provided",
                                code as char,
                                n * sz,
                                data.len().saturating_sub(input_pos)
                            ))?;
                            return Ok(PhpValue::Bool(false));
                        }
                        n
                    }
                };
                let numbered = matches!(repeat, Repeat::Star) || count > 1 || name.is_empty();
                for idx in 1..=count {
                    let val = unpack_scalar(code, &data[input_pos..input_pos + sz]);
                    input_pos += sz;
                    insert_unpack_key(
                        &mut result,
                        name,
                        if numbered { Some(idx) } else { None },
                        val,
                    );
                }
            }
        }
    }

    Ok(arr_val(result))
}

fn insert_unpack_key(result: &mut PhpArray, name: &str, idx: Option<usize>, val: PhpValue) {
    let key = match (name.is_empty(), idx) {
        (true, Some(i)) => ArrayKey::Int(i as i64),
        (true, None) => ArrayKey::Int(1),
        (false, Some(i)) => ArrayKey::from_str_canonical(&format!("{name}{i}")),
        (false, None) => ArrayKey::from_str_canonical(name),
    };
    result.insert(key, val);
}
