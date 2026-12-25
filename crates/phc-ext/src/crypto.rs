//! Hashing, password hashing, randomness and encodings. Binary results are binary-safe PHP
//! strings.

use crate::{
    NativeResult, arg_bool, arg_bytes, arg_int, arg_str, arr_val, bytes_val, str_val, value_error,
};
use base64::Engine;
use hmac::{Hmac, Mac};
use phc_value::{PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate, VmSignal};
use rand::RngCore;
use sha2::Digest;

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("password_hash", password_hash),
        ("password_verify", password_verify),
        ("password_needs_rehash", password_needs_rehash),
        ("password_get_info", password_get_info),
        ("password_algos", password_algos),
        ("random_bytes", random_bytes),
        ("openssl_random_pseudo_bytes", random_bytes),
        ("bin2hex", bin2hex),
        ("hex2bin", hex2bin),
        ("md5", md5),
        ("sha1", sha1),
        ("crc32", crc32),
        ("hash", hash),
        ("hash_file", hash_file),
        ("hash_hmac", hash_hmac),
        ("hash_hmac_file", hash_hmac_file),
        ("hash_equals", hash_equals),
        ("hash_algos", hash_algos),
        ("hash_hmac_algos", |_, _| {
            Ok(arr_val(PhpArray::from_vec(
                ["md5", "sha1", "sha224", "sha256", "sha384", "sha512"]
                    .into_iter()
                    .map(str_val)
                    .collect(),
            )))
        }),
        ("base64_encode", base64_encode),
        ("base64_decode", base64_decode),
        ("uniqid", uniqid),
        ("str_rot13", str_rot13),
    ];
    for (name, f) in fns {
        reg.register_function(name, *f);
    }
}

/// PHP `hash('crc32')` is CRC-32/BZIP2 stored little-endian (`hash('crc32b')` is IEEE CRC-32 BE).
fn crc32_bzip2(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    !crc
}

fn digest(algo: &str, data: &[u8]) -> Option<Vec<u8>> {
    Some(match algo {
        "md5" => md5::Md5::digest(data).to_vec(),
        "sha1" => sha1::Sha1::digest(data).to_vec(),
        "sha224" => sha2::Sha224::digest(data).to_vec(),
        "sha256" => sha2::Sha256::digest(data).to_vec(),
        "sha384" => sha2::Sha384::digest(data).to_vec(),
        "sha512" => sha2::Sha512::digest(data).to_vec(),
        "sha512/256" => sha2::Sha512_256::digest(data).to_vec(),
        "crc32b" => crc32fast::hash(data).to_be_bytes().to_vec(),
        "crc32" => crc32_bzip2(data).to_le_bytes().to_vec(),
        "xxh32" => xxhash_rust::xxh32::xxh32(data, 0).to_be_bytes().to_vec(),
        "xxh64" => xxhash_rust::xxh64::xxh64(data, 0).to_be_bytes().to_vec(),
        "xxh3" => xxhash_rust::xxh3::xxh3_64(data).to_be_bytes().to_vec(),
        "xxh128" => xxhash_rust::xxh3::xxh3_128(data).to_be_bytes().to_vec(),
        _ => return None,
    })
}

fn hmac(algo: &str, key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    macro_rules! run {
        ($t:ty) => {{
            let mut m = <Hmac<$t>>::new_from_slice(key).ok()?;
            m.update(data);
            m.finalize().into_bytes().to_vec()
        }};
    }
    Some(match algo {
        "md5" => run!(md5::Md5),
        "sha1" => run!(sha1::Sha1),
        "sha224" => run!(sha2::Sha224),
        "sha256" => run!(sha2::Sha256),
        "sha384" => run!(sha2::Sha384),
        "sha512" => run!(sha2::Sha512),
        _ => return None,
    })
}

fn out(raw: bool, bytes: Vec<u8>) -> PhpValue {
    if raw {
        bytes_val(&bytes)
    } else {
        str_val(hex::encode(bytes))
    }
}

fn hash(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let algo = arg_str(iso, ctx, 0)?.to_ascii_lowercase();
    let data = arg_bytes(iso, ctx, 1)?;
    let raw = arg_bool(ctx, 2, false);
    match digest(&algo, &data) {
        Some(d) => Ok(out(raw, d)),
        None => Err(value_error(
            iso,
            "hash(): Argument #1 ($algo) must be a valid hashing algorithm",
        )),
    }
}

fn read_hash_file(
    iso: &mut RequestIsolate,
    fname: &str,
    path: &str,
) -> Result<Option<Vec<u8>>, VmSignal> {
    let Some(p) = crate::fs::checked(iso, fname, path)? else {
        return Ok(None);
    };
    match iso.sandbox.fs_read(&p, iso.remaining_memory() / 8) {
        Ok(b) => Ok(Some(b)),
        Err(e) => {
            iso.warn(&format!("{fname}({path}): {e}"))?;
            Ok(None)
        }
    }
}

fn hash_file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let algo = arg_str(iso, ctx, 0)?.to_ascii_lowercase();
    let path = arg_str(iso, ctx, 1)?;
    let raw = arg_bool(ctx, 2, false);
    if digest(&algo, b"").is_none() {
        return Err(value_error(
            iso,
            "hash_file(): Argument #1 ($algo) must be a valid hashing algorithm",
        ));
    }
    let Some(data) = read_hash_file(iso, "hash_file", &path)? else {
        return Ok(PhpValue::Bool(false));
    };
    match digest(&algo, &data) {
        Some(d) => Ok(out(raw, d)),
        None => Err(value_error(
            iso,
            "hash_file(): Argument #1 ($algo) must be a valid hashing algorithm",
        )),
    }
}

fn hash_hmac_file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let algo = arg_str(iso, ctx, 0)?.to_ascii_lowercase();
    let path = arg_str(iso, ctx, 1)?;
    let key = arg_bytes(iso, ctx, 2)?;
    let raw = arg_bool(ctx, 3, false);
    if hmac(&algo, b"", b"").is_none() {
        return Err(value_error(
            iso,
            "hash_hmac_file(): Argument #1 ($algo) must be a valid cryptographic hashing algorithm",
        ));
    }
    let Some(data) = read_hash_file(iso, "hash_hmac_file", &path)? else {
        return Ok(PhpValue::Bool(false));
    };
    match hmac(&algo, &key, &data) {
        Some(d) => Ok(out(raw, d)),
        None => Err(value_error(
            iso,
            "hash_hmac_file(): Argument #1 ($algo) must be a valid cryptographic hashing algorithm",
        )),
    }
}

fn hash_hmac(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let algo = arg_str(iso, ctx, 0)?.to_ascii_lowercase();
    let data = arg_bytes(iso, ctx, 1)?;
    let key = arg_bytes(iso, ctx, 2)?;
    let raw = arg_bool(ctx, 3, false);
    match hmac(&algo, &key, &data) {
        Some(d) => Ok(out(raw, d)),
        None => Err(value_error(
            iso,
            "hash_hmac(): Argument #1 ($algo) must be a valid cryptographic hashing algorithm",
        )),
    }
}

fn hash_algos(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(arr_val(PhpArray::from_vec(
        [
            "md5",
            "sha1",
            "sha224",
            "sha256",
            "sha384",
            "sha512",
            "sha512/256",
            "crc32",
            "crc32b",
            "xxh32",
            "xxh64",
            "xxh3",
            "xxh128",
        ]
        .into_iter()
        .map(str_val)
        .collect(),
    )))
}

/// Constant-time comparison (length is not secret, as in PHP).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hash_equals(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    for i in 0..2 {
        if !matches!(ctx.arg(i), Some(PhpValue::String(_))) {
            let t = ctx
                .arg(i)
                .map(|v| iso.value_type_for_error(v))
                .unwrap_or_else(|| "null".into());
            let which = if i == 0 {
                "#1 ($known_string)"
            } else {
                "#2 ($user_string)"
            };
            return Err(iso.throw_error(
                "TypeError",
                &format!("hash_equals(): Argument {which} must be of type string, {t} given"),
            ));
        }
    }
    let a = arg_bytes(iso, ctx, 0)?;
    let b = arg_bytes(iso, ctx, 1)?;
    Ok(PhpValue::Bool(constant_time_eq(&a, &b)))
}

fn md5(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    Ok(out(
        arg_bool(ctx, 1, false),
        md5::Md5::digest(&data).to_vec(),
    ))
}

fn sha1(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    Ok(out(
        arg_bool(ctx, 1, false),
        sha1::Sha1::digest(&data).to_vec(),
    ))
}

fn crc32(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(
        crc32fast::hash(&arg_bytes(iso, ctx, 0)?) as i64
    ))
}

fn random_bytes(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let n = arg_int(ctx, 0, 0);
    if n < 1 {
        return Err(value_error(
            iso,
            "random_bytes(): Argument #1 ($length) must be greater than 0",
        ));
    }
    if n as usize > iso.limits.max_memory_bytes {
        return Err(iso.fatal("Allowed memory size exhausted (random_bytes)"));
    }
    iso.check_budget((n as usize).saturating_mul(6))?;
    let mut buf = vec![0u8; n as usize];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    Ok(bytes_val(&buf))
}

fn bin2hex(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(hex::encode(arg_bytes(iso, ctx, 0)?)))
}

fn hex2bin(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_bytes(iso, ctx, 0)?;
    match hex::decode(s) {
        Ok(b) => Ok(bytes_val(&b)),
        Err(_) => {
            iso.warn("hex2bin(): Input string must be hexadecimal string")?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn base64_encode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(
        base64::engine::general_purpose::STANDARD.encode(arg_bytes(iso, ctx, 0)?),
    ))
}

fn base64_decode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let input = arg_bytes(iso, ctx, 0)?;
    let strict = arg_bool(ctx, 1, false);
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/');
    let mut cleaned = Vec::new();
    let encoded = if input.iter().all(|&b| valid(b) || b == b'=') {
        input.as_ref()
    } else {
        for &b in input.iter() {
            if valid(b) || b == b'=' {
                cleaned.push(b)
            } else if strict && !b.is_ascii_whitespace() {
                return Ok(PhpValue::Bool(false));
            }
        }
        &cleaned
    };
    let engine = &base64::engine::general_purpose::STANDARD;
    let result = if strict && encoded.contains(&b'=') {
        engine.decode(encoded)
    } else {
        let mut unpadded = std::borrow::Cow::Borrowed(encoded);
        if encoded.contains(&b'=') {
            unpadded.to_mut().retain(|&b| b != b'=');
        }
        let len = unpadded.len();
        let usable = if !strict && len % 4 == 1 {
            len - 1
        } else {
            len
        };
        base64::engine::general_purpose::STANDARD_NO_PAD.decode(&unpadded[..usable])
    };
    Ok(result
        .map(|v| PhpValue::String(phc_value::PhpString::from_vec(v)))
        .unwrap_or(PhpValue::Bool(false)))
}

fn uniqid(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let prefix = arg_str(iso, ctx, 0)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut s = format!("{prefix}{:08x}{:05x}", now.as_secs(), now.subsec_micros());
    if arg_bool(ctx, 1, false) {
        s.push_str(&format!(".{:08}", rand::random::<u32>() % 100_000_000));
    }
    Ok(str_val(s))
}

fn str_rot13(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    Ok(str_val(
        s.chars()
            .map(|c| match c {
                'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
                'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
                _ => c,
            })
            .collect::<String>(),
    ))
}

// ----- password hashing -----

/// Algorithms `password_hash` accepts, in PHP 8.4 `password_algos()` order.
const PASSWORD_ALGOS: &[&str] = &["2y", "argon2i", "argon2id"];

enum Algo {
    Bcrypt,
    Argon2i,
    Argon2id,
}

fn password_algos(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(arr_val(PhpArray::from_vec(
        PASSWORD_ALGOS.iter().copied().map(str_val).collect(),
    )))
}

fn parse_algo(iso: &mut RequestIsolate, v: &PhpValue) -> Result<Algo, VmSignal> {
    match v {
        PhpValue::Null => Ok(Algo::Bcrypt),
        PhpValue::Int(1) => Ok(Algo::Bcrypt),
        PhpValue::Int(2) => Ok(Algo::Argon2i),
        PhpValue::Int(3) => Ok(Algo::Argon2id),
        PhpValue::String(s) => match s.as_str().unwrap_or_default() {
            "2y" | "1" => Ok(Algo::Bcrypt),
            "argon2i" => Ok(Algo::Argon2i),
            "argon2id" => Ok(Algo::Argon2id),
            _ => Err(value_error(
                iso,
                "password_hash(): Argument #2 ($algo) must be a valid password hashing algorithm",
            )),
        },
        _ => Err(value_error(
            iso,
            "password_hash(): Argument #2 ($algo) must be a valid password hashing algorithm",
        )),
    }
}

fn option_int(opts: &PhpValue, key: &str) -> Option<i64> {
    match opts {
        PhpValue::Array(a) => a.get_str(key).map(PhpValue::to_int),
        _ => None,
    }
}

fn password_hash(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let pw = arg_bytes(iso, ctx, 0)?;
    let algo = parse_algo(iso, &ctx.arg_or_null(1))?;
    let opts = ctx.arg_or_null(2);
    match algo {
        Algo::Bcrypt => {
            let cost = option_int(&opts, "cost").unwrap_or(12);
            if !(4..=31).contains(&cost) {
                return Err(value_error(
                    iso,
                    "password_hash(): Argument #3 ($options) must contain a \"cost\" value between 4 and 31",
                ));
            }
            if cost > 14 {
                return Err(value_error(
                    iso,
                    "password_hash(): cost exceeds PHC native work budget",
                ));
            }
            let truncated = &pw[..pw.len().min(72)];
            match bcrypt::hash_with_result(truncated, cost as u32) {
                Ok(h) => Ok(str_val(h.format_for_version(bcrypt::Version::TwoY))),
                Err(e) => Err(iso.throw_error("Error", &format!("password_hash(): {e}"))),
            }
        }
        Algo::Argon2i | Algo::Argon2id => {
            use argon2::password_hash::{PasswordHasher, SaltString, rand_core::OsRng};
            let m = option_int(&opts, "memory_cost").unwrap_or(65536) as u32;
            let t = option_int(&opts, "time_cost").unwrap_or(4) as u32;
            let p = option_int(&opts, "threads").unwrap_or(1) as u32;
            if m > 65536 || t > 5 || p > 4 {
                return Err(value_error(
                    iso,
                    "password_hash(): parameters exceed PHC native work budget",
                ));
            }
            iso.check_budget((m as usize).saturating_mul(1024))?;
            let variant = if matches!(algo, Algo::Argon2i) {
                argon2::Algorithm::Argon2i
            } else {
                argon2::Algorithm::Argon2id
            };
            let params = argon2::Params::new(m, t, p, None)
                .map_err(|e| value_error(iso, &format!("password_hash(): {e}")))?;
            let a2 = argon2::Argon2::new(variant, argon2::Version::V0x13, params);
            let salt = SaltString::generate(&mut OsRng);
            match a2.hash_password(&pw, &salt) {
                Ok(h) => Ok(str_val(h.to_string())),
                Err(e) => Err(iso.throw_error("Error", &format!("password_hash(): {e}"))),
            }
        }
    }
}

/// Verifies a password against a bcrypt (`$2y$`/`$2a$`/`$2b$`) or argon2 hash.
pub fn verify_password(pw: &[u8], hash: &str) -> bool {
    if hash.starts_with("$2") {
        if hash
            .split('$')
            .nth(2)
            .and_then(|c| c.parse::<u32>().ok())
            .is_none_or(|c| c > 14)
        {
            return false;
        }
        let truncated = &pw[..pw.len().min(72)];
        return bcrypt::verify(truncated, hash).unwrap_or(false);
    }
    if hash.starts_with("$argon2") {
        use argon2::password_hash::{PasswordHash, PasswordVerifier};
        return PasswordHash::new(hash)
            .map(|parsed| {
                if parsed.params.get_decimal("m").is_none_or(|n| n > 65536)
                    || parsed.params.get_decimal("t").is_none_or(|n| n > 5)
                    || parsed.params.get_decimal("p").is_none_or(|n| n > 4)
                {
                    return false;
                }
                argon2::Argon2::default()
                    .verify_password(pw, &parsed)
                    .is_ok()
            })
            .unwrap_or(false);
    }
    false
}

fn password_verify(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let pw = arg_bytes(iso, ctx, 0)?;
    let hash = arg_str(iso, ctx, 1)?;
    Ok(PhpValue::Bool(verify_password(&pw, &hash)))
}

fn hash_info(hash: &str) -> (Option<&'static str>, Option<i64>) {
    if let Some(rest) = hash
        .strip_prefix("$2y$")
        .or_else(|| hash.strip_prefix("$2b$"))
        .or_else(|| hash.strip_prefix("$2a$"))
    {
        return (Some("2y"), rest.get(..2).and_then(|c| c.parse().ok()));
    }
    if hash.starts_with("$argon2id$") {
        return (Some("argon2id"), None);
    }
    if hash.starts_with("$argon2i$") {
        return (Some("argon2i"), None);
    }
    (None, None)
}

fn password_needs_rehash(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let hash = arg_str(iso, ctx, 0)?;
    let want = match parse_algo(iso, &ctx.arg_or_null(1))? {
        Algo::Bcrypt => "2y",
        Algo::Argon2i => "argon2i",
        Algo::Argon2id => "argon2id",
    };
    let (algo, cost) = hash_info(&hash);
    if algo != Some(want) {
        return Ok(PhpValue::Bool(true));
    }
    if want == "2y" {
        let want_cost = option_int(&ctx.arg_or_null(2), "cost").unwrap_or(12);
        return Ok(PhpValue::Bool(cost != Some(want_cost)));
    }
    Ok(PhpValue::Bool(false))
}

fn password_get_info(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let hash = arg_str(iso, ctx, 0)?;
    let (algo, cost) = hash_info(&hash);
    let mut out = PhpArray::new();
    out.insert("algo", algo.map(str_val).unwrap_or(PhpValue::Null));
    out.insert(
        "algoName",
        str_val(match algo {
            Some("2y") => "bcrypt",
            Some(a) => a,
            None => "unknown",
        }),
    );
    let mut options = PhpArray::new();
    if let Some(c) = cost {
        options.insert("cost", PhpValue::Int(c));
    }
    out.insert("options", arr_val(options));
    Ok(arr_val(out))
}
