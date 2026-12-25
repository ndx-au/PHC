#![forbid(unsafe_code)]

use crate::{NativeResult, arg_bool, arg_bytes, arg_int, arg_str, arr_val, bytes_val, str_val};
use aes::{Aes128, Aes192, Aes256};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use cbc::cipher::block_padding::{NoPadding, Pkcs7};
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, StreamCipher};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, PhpResource, RequestIsolate};
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair,
    UnparsedPublicKey,
};
use std::any::Any;
use std::collections::VecDeque;
use x509_parser::prelude::*;

type Aes128CbcEnc = cbc::Encryptor<Aes128>;
type Aes128CbcDec = cbc::Decryptor<Aes128>;
type Aes192CbcEnc = cbc::Encryptor<Aes192>;
type Aes192CbcDec = cbc::Decryptor<Aes192>;
type Aes256CbcEnc = cbc::Encryptor<Aes256>;
type Aes256CbcDec = cbc::Decryptor<Aes256>;

type Aes128Ctr = ctr::Ctr128BE<Aes128>;
type Aes192Ctr = ctr::Ctr128BE<Aes192>;
type Aes256Ctr = ctr::Ctr128BE<Aes256>;

pub const OPENSSL_RAW_DATA: i64 = 1;
pub const OPENSSL_ZERO_PADDING: i64 = 2;
pub const OPENSSL_KEYTYPE_RSA: i64 = 0;
pub const OPENSSL_KEYTYPE_DSA: i64 = 1;
pub const OPENSSL_KEYTYPE_DH: i64 = 2;
pub const OPENSSL_KEYTYPE_EC: i64 = 3;
pub const OPENSSL_ALGO_SHA1: i64 = 1;
pub const OPENSSL_ALGO_SHA256: i64 = 7;
pub const OPENSSL_ALGO_SHA384: i64 = 8;
pub const OPENSSL_ALGO_SHA512: i64 = 9;

#[derive(Default)]
struct OpenSslState {
    errors: VecDeque<String>,
}

enum StoredKey {
    EcP256Private {
        pkcs8_der: Vec<u8>,
        pub_bytes: Vec<u8>,
    },
    EcP256Public {
        pub_bytes: Vec<u8>,
    },
}

impl PhpResource for StoredKey {
    fn estimated_bytes(&self) -> usize {
        match self {
            StoredKey::EcP256Private {
                pkcs8_der,
                pub_bytes,
            } => pkcs8_der.len() + pub_bytes.len(),
            StoredKey::EcP256Public { pub_bytes } => pub_bytes.len(),
        }
    }
    fn resource_type(&self) -> &'static str {
        "OpenSSLAsymmetricKey"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn get_stored_key(iso: &RequestIsolate, id: phc_value::ResourceId) -> Option<&StoredKey> {
    iso.resources
        .get(id)
        .and_then(|r| r.as_any().downcast_ref::<StoredKey>())
}

fn push_error(iso: &mut RequestIsolate, msg: impl Into<String>) {
    iso.ext_state
        .get_mut::<OpenSslState>()
        .errors
        .push_back(msg.into());
}

pub fn register(reg: &mut ExtensionRegistry) {
    for (name, val) in [
        ("OPENSSL_RAW_DATA", OPENSSL_RAW_DATA),
        ("OPENSSL_ZERO_PADDING", OPENSSL_ZERO_PADDING),
        ("OPENSSL_KEYTYPE_RSA", OPENSSL_KEYTYPE_RSA),
        ("OPENSSL_KEYTYPE_DSA", OPENSSL_KEYTYPE_DSA),
        ("OPENSSL_KEYTYPE_DH", OPENSSL_KEYTYPE_DH),
        ("OPENSSL_KEYTYPE_EC", OPENSSL_KEYTYPE_EC),
        ("OPENSSL_ALGO_SHA1", OPENSSL_ALGO_SHA1),
        ("OPENSSL_ALGO_SHA256", OPENSSL_ALGO_SHA256),
        ("OPENSSL_ALGO_SHA384", OPENSSL_ALGO_SHA384),
        ("OPENSSL_ALGO_SHA512", OPENSSL_ALGO_SHA512),
    ] {
        reg.register_constant(name, PhpValue::Int(val));
    }

    reg.register_function("openssl_get_cipher_methods", openssl_get_cipher_methods);
    reg.register_function("openssl_cipher_iv_length", openssl_cipher_iv_length);
    reg.register_function("openssl_encrypt", openssl_encrypt);
    reg.register_function("openssl_decrypt", openssl_decrypt);
    reg.register_function("openssl_pkey_new", openssl_pkey_new);
    reg.register_function("openssl_pkey_export", openssl_pkey_export);
    reg.register_function("openssl_pkey_get_private", openssl_pkey_get_private);
    reg.register_function("openssl_pkey_get_public", openssl_pkey_get_public);
    reg.register_function("openssl_pkey_get_details", openssl_pkey_get_details);
    reg.register_function("openssl_sign", openssl_sign);
    reg.register_function("openssl_verify", openssl_verify);
    reg.register_function("openssl_x509_parse", openssl_x509_parse);
    reg.register_function("openssl_error_string", openssl_error_string);
}

const CIPHERS: &[&str] = &[
    "aes-128-cbc",
    "aes-192-cbc",
    "aes-256-cbc",
    "aes-128-ctr",
    "aes-192-ctr",
    "aes-256-ctr",
    "aes-128-gcm",
    "aes-256-gcm",
];

fn openssl_get_cipher_methods(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let aliases = arg_bool(ctx, 0, false);
    let mut arr = PhpArray::new();
    for &c in CIPHERS {
        arr.push(str_val(c));
        if aliases {
            arr.push(str_val(c.to_ascii_uppercase()));
        }
    }
    Ok(arr_val(arr))
}

fn cipher_iv_len(method: &str) -> Option<usize> {
    match method.to_ascii_lowercase().as_str() {
        "aes-128-cbc" | "aes-192-cbc" | "aes-256-cbc" | "aes-128-ctr" | "aes-192-ctr"
        | "aes-256-ctr" => Some(16),
        "aes-128-gcm" | "aes-256-gcm" => Some(12),
        _ => None,
    }
}

fn openssl_cipher_iv_length(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let method = arg_str(iso, ctx, 0)?;
    match cipher_iv_len(&method) {
        Some(n) => Ok(PhpValue::Int(n as i64)),
        None => {
            iso.warn("openssl_cipher_iv_length(): Unknown cipher algorithm")?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn fit_bytes(src: &[u8], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let n = src.len().min(len);
    out[..n].copy_from_slice(&src[..n]);
    out
}

fn openssl_encrypt(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let method = arg_str(iso, ctx, 1)?.to_ascii_lowercase();
    let key_raw = arg_bytes(iso, ctx, 2)?;
    let options = arg_int(ctx, 3, 0);
    let iv_raw = arg_bytes(iso, ctx, 4)?;
    let aad = arg_bytes(iso, ctx, 6)?;
    let tag_length = arg_int(ctx, 7, 16).clamp(4, 16) as usize;

    let zero_pad = (options & OPENSSL_ZERO_PADDING) != 0;
    let raw_data = (options & OPENSSL_RAW_DATA) != 0;

    let mut out_tag: Option<Vec<u8>> = None;
    let ct: Vec<u8> = match method.as_str() {
        "aes-128-cbc" => {
            let k = fit_bytes(&key_raw, 16);
            let iv = fit_bytes(&iv_raw, 16);
            if zero_pad {
                if data.len() % 16 != 0 {
                    push_error(iso, "data not multiple of block length");
                    return Ok(PhpValue::Bool(false));
                }
                Aes128CbcEnc::new_from_slices(&k, &iv)
                    .unwrap()
                    .encrypt_padded_vec_mut::<NoPadding>(&data)
            } else {
                Aes128CbcEnc::new_from_slices(&k, &iv)
                    .unwrap()
                    .encrypt_padded_vec_mut::<Pkcs7>(&data)
            }
        }
        "aes-192-cbc" => {
            let k = fit_bytes(&key_raw, 24);
            let iv = fit_bytes(&iv_raw, 16);
            if zero_pad {
                if data.len() % 16 != 0 {
                    push_error(iso, "data not multiple of block length");
                    return Ok(PhpValue::Bool(false));
                }
                Aes192CbcEnc::new_from_slices(&k, &iv)
                    .unwrap()
                    .encrypt_padded_vec_mut::<NoPadding>(&data)
            } else {
                Aes192CbcEnc::new_from_slices(&k, &iv)
                    .unwrap()
                    .encrypt_padded_vec_mut::<Pkcs7>(&data)
            }
        }
        "aes-256-cbc" => {
            let k = fit_bytes(&key_raw, 32);
            let iv = fit_bytes(&iv_raw, 16);
            if zero_pad {
                if data.len() % 16 != 0 {
                    push_error(iso, "data not multiple of block length");
                    return Ok(PhpValue::Bool(false));
                }
                Aes256CbcEnc::new_from_slices(&k, &iv)
                    .unwrap()
                    .encrypt_padded_vec_mut::<NoPadding>(&data)
            } else {
                Aes256CbcEnc::new_from_slices(&k, &iv)
                    .unwrap()
                    .encrypt_padded_vec_mut::<Pkcs7>(&data)
            }
        }
        "aes-128-ctr" => {
            let k = fit_bytes(&key_raw, 16);
            let iv = fit_bytes(&iv_raw, 16);
            let mut buf = data.into_owned();
            Aes128Ctr::new_from_slices(&k, &iv)
                .unwrap()
                .apply_keystream(&mut buf);
            buf
        }
        "aes-192-ctr" => {
            let k = fit_bytes(&key_raw, 24);
            let iv = fit_bytes(&iv_raw, 16);
            let mut buf = data.into_owned();
            Aes192Ctr::new_from_slices(&k, &iv)
                .unwrap()
                .apply_keystream(&mut buf);
            buf
        }
        "aes-256-ctr" => {
            let k = fit_bytes(&key_raw, 32);
            let iv = fit_bytes(&iv_raw, 16);
            let mut buf = data.into_owned();
            Aes256Ctr::new_from_slices(&k, &iv)
                .unwrap()
                .apply_keystream(&mut buf);
            buf
        }
        "aes-128-gcm" => {
            let k = fit_bytes(&key_raw, 16);
            let iv = fit_bytes(&iv_raw, 12);
            let cipher = Aes128Gcm::new_from_slice(&k).unwrap();
            let nonce = Nonce::from_slice(&iv);
            let Ok(mut combined) = cipher.encrypt(
                nonce,
                Payload {
                    msg: &data,
                    aad: &aad,
                },
            ) else {
                push_error(iso, "aes-128-gcm encryption failed");
                return Ok(PhpValue::Bool(false));
            };
            let split = combined.len().saturating_sub(16);
            let tag = combined.split_off(split);
            out_tag = Some(tag[..tag_length.min(tag.len())].to_vec());
            combined
        }
        "aes-256-gcm" => {
            let k = fit_bytes(&key_raw, 32);
            let iv = fit_bytes(&iv_raw, 12);
            let cipher = Aes256Gcm::new_from_slice(&k).unwrap();
            let nonce = Nonce::from_slice(&iv);
            let Ok(mut combined) = cipher.encrypt(
                nonce,
                Payload {
                    msg: &data,
                    aad: &aad,
                },
            ) else {
                push_error(iso, "aes-256-gcm encryption failed");
                return Ok(PhpValue::Bool(false));
            };
            let split = combined.len().saturating_sub(16);
            let tag = combined.split_off(split);
            out_tag = Some(tag[..tag_length.min(tag.len())].to_vec());
            combined
        }
        _ => {
            iso.warn("openssl_encrypt(): Unknown cipher algorithm")?;
            push_error(iso, "unknown cipher algorithm");
            return Ok(PhpValue::Bool(false));
        }
    };

    if let Some(tag) = out_tag {
        ctx.set_out_arg(5, bytes_val(&tag));
    }
    if raw_data {
        Ok(bytes_val(&ct))
    } else {
        Ok(str_val(BASE64.encode(&ct)))
    }
}

fn openssl_decrypt(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data_in = arg_bytes(iso, ctx, 0)?;
    let method = arg_str(iso, ctx, 1)?.to_ascii_lowercase();
    let key_raw = arg_bytes(iso, ctx, 2)?;
    let options = arg_int(ctx, 3, 0);
    let iv_raw = arg_bytes(iso, ctx, 4)?;
    let tag_raw = arg_bytes(iso, ctx, 5)?;
    let aad = arg_bytes(iso, ctx, 6)?;

    let zero_pad = (options & OPENSSL_ZERO_PADDING) != 0;
    let raw_data = (options & OPENSSL_RAW_DATA) != 0;

    let ct = if raw_data {
        data_in.into_owned()
    } else {
        match BASE64.decode(&data_in) {
            Ok(b) => b,
            Err(_) => {
                push_error(iso, "invalid base64 ciphertext");
                return Ok(PhpValue::Bool(false));
            }
        }
    };

    let pt: Result<Vec<u8>, ()> = match method.as_str() {
        "aes-128-cbc" => {
            let k = fit_bytes(&key_raw, 16);
            let iv = fit_bytes(&iv_raw, 16);
            if zero_pad {
                Aes128CbcDec::new_from_slices(&k, &iv)
                    .unwrap()
                    .decrypt_padded_vec_mut::<NoPadding>(&ct)
                    .map_err(|_| ())
            } else {
                Aes128CbcDec::new_from_slices(&k, &iv)
                    .unwrap()
                    .decrypt_padded_vec_mut::<Pkcs7>(&ct)
                    .map_err(|_| ())
            }
        }
        "aes-192-cbc" => {
            let k = fit_bytes(&key_raw, 24);
            let iv = fit_bytes(&iv_raw, 16);
            if zero_pad {
                Aes192CbcDec::new_from_slices(&k, &iv)
                    .unwrap()
                    .decrypt_padded_vec_mut::<NoPadding>(&ct)
                    .map_err(|_| ())
            } else {
                Aes192CbcDec::new_from_slices(&k, &iv)
                    .unwrap()
                    .decrypt_padded_vec_mut::<Pkcs7>(&ct)
                    .map_err(|_| ())
            }
        }
        "aes-256-cbc" => {
            let k = fit_bytes(&key_raw, 32);
            let iv = fit_bytes(&iv_raw, 16);
            if zero_pad {
                Aes256CbcDec::new_from_slices(&k, &iv)
                    .unwrap()
                    .decrypt_padded_vec_mut::<NoPadding>(&ct)
                    .map_err(|_| ())
            } else {
                Aes256CbcDec::new_from_slices(&k, &iv)
                    .unwrap()
                    .decrypt_padded_vec_mut::<Pkcs7>(&ct)
                    .map_err(|_| ())
            }
        }
        "aes-128-ctr" => {
            let k = fit_bytes(&key_raw, 16);
            let iv = fit_bytes(&iv_raw, 16);
            let mut buf = ct;
            Aes128Ctr::new_from_slices(&k, &iv)
                .unwrap()
                .apply_keystream(&mut buf);
            Ok(buf)
        }
        "aes-192-ctr" => {
            let k = fit_bytes(&key_raw, 24);
            let iv = fit_bytes(&iv_raw, 16);
            let mut buf = ct;
            Aes192Ctr::new_from_slices(&k, &iv)
                .unwrap()
                .apply_keystream(&mut buf);
            Ok(buf)
        }
        "aes-256-ctr" => {
            let k = fit_bytes(&key_raw, 32);
            let iv = fit_bytes(&iv_raw, 16);
            let mut buf = ct;
            Aes256Ctr::new_from_slices(&k, &iv)
                .unwrap()
                .apply_keystream(&mut buf);
            Ok(buf)
        }
        "aes-128-gcm" => {
            if tag_raw.len() != 16 {
                push_error(iso, "invalid GCM authentication tag length");
                return Ok(PhpValue::Bool(false));
            }
            let k = fit_bytes(&key_raw, 16);
            let iv = fit_bytes(&iv_raw, 12);
            let cipher = Aes128Gcm::new_from_slice(&k).unwrap();
            let nonce = Nonce::from_slice(&iv);
            let mut combined = ct;
            combined.extend_from_slice(&tag_raw);
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: &combined,
                        aad: &aad,
                    },
                )
                .map_err(|_| ())
        }
        "aes-256-gcm" => {
            if tag_raw.len() != 16 {
                push_error(iso, "invalid GCM authentication tag length");
                return Ok(PhpValue::Bool(false));
            }
            let k = fit_bytes(&key_raw, 32);
            let iv = fit_bytes(&iv_raw, 12);
            let cipher = Aes256Gcm::new_from_slice(&k).unwrap();
            let nonce = Nonce::from_slice(&iv);
            let mut combined = ct;
            combined.extend_from_slice(&tag_raw);
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: &combined,
                        aad: &aad,
                    },
                )
                .map_err(|_| ())
        }
        _ => {
            iso.warn("openssl_decrypt(): Unknown cipher algorithm")?;
            push_error(iso, "unknown cipher algorithm");
            return Ok(PhpValue::Bool(false));
        }
    };

    match pt {
        Ok(bytes) => Ok(bytes_val(&bytes)),
        Err(()) => {
            push_error(iso, "decryption failed");
            Ok(PhpValue::Bool(false))
        }
    }
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    let b64 = BASE64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn decode_pem(input: &str) -> Option<(String, Vec<u8>)> {
    let mut lines = input.lines();
    let header = lines.find(|l| l.trim().starts_with("-----BEGIN "))?.trim();
    let label = header
        .strip_prefix("-----BEGIN ")?
        .strip_suffix("-----")?
        .to_string();
    let end_marker = format!("-----END {label}-----");
    let mut b64 = String::new();
    for line in lines {
        let t = line.trim();
        if t == end_marker {
            break;
        }
        b64.push_str(t);
    }
    let der = BASE64.decode(b64.as_bytes()).ok()?;
    Some((label, der))
}

/// Wrap raw uncompressed P-256 public key bytes (65 bytes: 0x04 || X || Y) into SPKI DER.
fn p256_spki_der(pub_bytes: &[u8]) -> Vec<u8> {
    // Fixed ASN.1 SPKI prefix for id-ecPublicKey + prime256v1 (26 bytes)
    const PREFIX: &[u8] = &[
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    let mut out = Vec::with_capacity(PREFIX.len() + pub_bytes.len());
    out.extend_from_slice(PREFIX);
    out.extend_from_slice(pub_bytes);
    out
}

fn extract_p256_pub_from_spki(der: &[u8]) -> Option<Vec<u8>> {
    if der.len() == 91 && der[25] == 0x00 && der[26] == 0x04 {
        return Some(der[26..].to_vec());
    }
    None
}

fn openssl_pkey_new(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let rng = SystemRandom::new();
    let Ok(pkcs8) = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng) else {
        push_error(iso, "failed to generate EC P-256 keypair");
        return Ok(PhpValue::Bool(false));
    };
    let Ok(kp) = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
    else {
        push_error(iso, "failed to parse generated keypair");
        return Ok(PhpValue::Bool(false));
    };
    let pub_bytes = kp.public_key().as_ref().to_vec();
    let id = iso.resources.insert(StoredKey::EcP256Private {
        pkcs8_der: pkcs8.as_ref().to_vec(),
        pub_bytes,
    });
    Ok(PhpValue::Resource(id))
}

fn openssl_pkey_export(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Resource(id)) = ctx.arg(0).cloned() else {
        push_error(iso, "expected OpenSSLAsymmetricKey resource");
        return Ok(PhpValue::Bool(false));
    };
    let pem = match get_stored_key(iso, id) {
        Some(StoredKey::EcP256Private { pkcs8_der, .. }) => encode_pem("PRIVATE KEY", pkcs8_der),
        _ => {
            push_error(iso, "cannot export public or invalid key as private key");
            return Ok(PhpValue::Bool(false));
        }
    };
    ctx.set_out_arg(1, str_val(pem));
    Ok(PhpValue::Bool(true))
}

fn openssl_pkey_get_private(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if let Some(PhpValue::Resource(id)) = ctx.arg(0).cloned()
        && get_stored_key(iso, id).is_some()
    {
        return Ok(PhpValue::Resource(id));
    }
    let pem = arg_str(iso, ctx, 0)?;
    let Some((_, der)) = decode_pem(&pem) else {
        push_error(iso, "invalid private key PEM");
        return Ok(PhpValue::Bool(false));
    };
    let rng = SystemRandom::new();
    let Ok(kp) = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &der, &rng) else {
        push_error(iso, "unsupported or invalid PKCS#8 private key");
        return Ok(PhpValue::Bool(false));
    };
    let pub_bytes = kp.public_key().as_ref().to_vec();
    let id = iso.resources.insert(StoredKey::EcP256Private {
        pkcs8_der: der,
        pub_bytes,
    });
    Ok(PhpValue::Resource(id))
}

fn openssl_pkey_get_public(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if let Some(PhpValue::Resource(id)) = ctx.arg(0).cloned() {
        let pub_bytes = match get_stored_key(iso, id) {
            Some(StoredKey::EcP256Private { pub_bytes, .. })
            | Some(StoredKey::EcP256Public { pub_bytes }) => Some(pub_bytes.clone()),
            None => None,
        };
        if let Some(pub_bytes) = pub_bytes {
            let new_id = iso.resources.insert(StoredKey::EcP256Public { pub_bytes });
            return Ok(PhpValue::Resource(new_id));
        }
    }
    let pem = arg_str(iso, ctx, 0)?;
    let Some((_, der)) = decode_pem(&pem) else {
        push_error(iso, "invalid public key PEM");
        return Ok(PhpValue::Bool(false));
    };
    if let Some(pub_bytes) = extract_p256_pub_from_spki(&der) {
        let id = iso.resources.insert(StoredKey::EcP256Public { pub_bytes });
        return Ok(PhpValue::Resource(id));
    }
    // Also allow extracting public key from an X.509 certificate
    if let Ok((_, cert)) = X509Certificate::from_der(&der) {
        let spki = cert.public_key().raw;
        if let Some(pub_bytes) = extract_p256_pub_from_spki(spki) {
            let id = iso.resources.insert(StoredKey::EcP256Public { pub_bytes });
            return Ok(PhpValue::Resource(id));
        }
    }
    push_error(iso, "unsupported or invalid public key");
    Ok(PhpValue::Bool(false))
}

fn openssl_pkey_get_details(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Resource(id)) = ctx.arg(0).cloned() else {
        push_error(iso, "expected OpenSSLAsymmetricKey resource");
        return Ok(PhpValue::Bool(false));
    };
    let pub_bytes = match get_stored_key(iso, id) {
        Some(StoredKey::EcP256Private { pub_bytes, .. })
        | Some(StoredKey::EcP256Public { pub_bytes }) => pub_bytes.clone(),
        None => {
            push_error(iso, "invalid key resource");
            return Ok(PhpValue::Bool(false));
        }
    };
    let spki = p256_spki_der(&pub_bytes);
    let pub_pem = encode_pem("PUBLIC KEY", &spki);
    let mut details = PhpArray::new();
    details.insert(ArrayKey::from_str_canonical("bits"), PhpValue::Int(256));
    details.insert(ArrayKey::from_str_canonical("key"), str_val(pub_pem));
    details.insert(
        ArrayKey::from_str_canonical("type"),
        PhpValue::Int(OPENSSL_KEYTYPE_EC),
    );
    Ok(arr_val(details))
}

fn openssl_sign(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let pkcs8_der = match ctx.arg(2).cloned() {
        Some(PhpValue::Resource(id)) => match get_stored_key(iso, id) {
            Some(StoredKey::EcP256Private { pkcs8_der, .. }) => Some(pkcs8_der.clone()),
            _ => None,
        },
        Some(PhpValue::String(s)) => s.as_str().and_then(decode_pem).map(|(_, d)| d),
        _ => None,
    };
    let Some(pkcs8_der) = pkcs8_der else {
        push_error(iso, "invalid private key for openssl_sign");
        return Ok(PhpValue::Bool(false));
    };
    let rng = SystemRandom::new();
    let Ok(kp) = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8_der, &rng) else {
        push_error(iso, "failed to load private key");
        return Ok(PhpValue::Bool(false));
    };
    let Ok(sig) = kp.sign(&rng, &data) else {
        push_error(iso, "signing failed");
        return Ok(PhpValue::Bool(false));
    };
    ctx.set_out_arg(1, bytes_val(sig.as_ref()));
    Ok(PhpValue::Bool(true))
}

fn openssl_verify(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let data = arg_bytes(iso, ctx, 0)?;
    let sig = arg_bytes(iso, ctx, 1)?;
    let pub_bytes = match ctx.arg(2).cloned() {
        Some(PhpValue::Resource(id)) => match get_stored_key(iso, id) {
            Some(StoredKey::EcP256Private { pub_bytes, .. })
            | Some(StoredKey::EcP256Public { pub_bytes }) => Some(pub_bytes.clone()),
            None => None,
        },
        Some(PhpValue::String(s)) => s
            .as_str()
            .and_then(decode_pem)
            .and_then(|(_, d)| extract_p256_pub_from_spki(&d)),
        _ => None,
    };
    let Some(pub_bytes) = pub_bytes else {
        push_error(iso, "invalid public key for openssl_verify");
        return Ok(PhpValue::Int(-1));
    };
    let key = UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &pub_bytes);
    match key.verify(&data, &sig) {
        Ok(()) => Ok(PhpValue::Int(1)),
        Err(_) => Ok(PhpValue::Int(0)),
    }
}

fn x509_name_to_array(name: &X509Name<'_>) -> PhpArray {
    let mut arr = PhpArray::new();
    for rdn in name.iter() {
        for attr in rdn.iter() {
            let key = oid_short_name(attr.attr_type());
            if let Ok(val) = attr.as_str() {
                arr.insert(ArrayKey::from_str_canonical(&key), str_val(val));
            }
        }
    }
    arr
}

fn oid_short_name(oid: &x509_parser::der_parser::oid::Oid<'_>) -> String {
    match oid.to_id_string().as_str() {
        "2.5.4.3" => "CN".to_string(),
        "2.5.4.6" => "C".to_string(),
        "2.5.4.7" => "L".to_string(),
        "2.5.4.8" => "ST".to_string(),
        "2.5.4.10" => "O".to_string(),
        "2.5.4.11" => "OU".to_string(),
        other => other.to_string(),
    }
}

fn openssl_x509_parse(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let input = arg_str(iso, ctx, 0)?;
    let der = if input.contains("-----BEGIN ") {
        match decode_pem(&input) {
            Some((_, d)) => d,
            None => {
                push_error(iso, "invalid X.509 PEM");
                return Ok(PhpValue::Bool(false));
            }
        }
    } else {
        input.into_bytes()
    };

    let Ok((_, cert)) = X509Certificate::from_der(&der) else {
        push_error(iso, "failed to parse X.509 certificate");
        return Ok(PhpValue::Bool(false));
    };

    let mut out = PhpArray::new();
    out.insert(
        ArrayKey::from_str_canonical("name"),
        str_val(format!("/{}", cert.subject())),
    );
    out.insert(
        ArrayKey::from_str_canonical("subject"),
        arr_val(x509_name_to_array(cert.subject())),
    );
    out.insert(
        ArrayKey::from_str_canonical("issuer"),
        arr_val(x509_name_to_array(cert.issuer())),
    );
    out.insert(
        ArrayKey::from_str_canonical("version"),
        PhpValue::Int(cert.version().0 as i64),
    );
    out.insert(
        ArrayKey::from_str_canonical("serialNumber"),
        str_val(cert.serial.to_str_radix(10)),
    );
    out.insert(
        ArrayKey::from_str_canonical("serialNumberHex"),
        str_val(
            cert.raw_serial_as_string()
                .replace(':', "")
                .to_ascii_uppercase(),
        ),
    );
    out.insert(
        ArrayKey::from_str_canonical("validFrom_time_t"),
        PhpValue::Int(cert.validity().not_before.timestamp()),
    );
    out.insert(
        ArrayKey::from_str_canonical("validTo_time_t"),
        PhpValue::Int(cert.validity().not_after.timestamp()),
    );

    let mut exts = PhpArray::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        let entries: Vec<String> = san
            .value
            .general_names
            .iter()
            .map(|gn| match gn {
                GeneralName::DNSName(d) => format!("DNS:{d}"),
                GeneralName::IPAddress(ip) => format!("IP:{}", hex::encode(ip)),
                GeneralName::RFC822Name(e) => format!("email:{e}"),
                GeneralName::URI(u) => format!("URI:{u}"),
                other => format!("{other:?}"),
            })
            .collect();
        exts.insert(
            ArrayKey::from_str_canonical("subjectAltName"),
            str_val(entries.join(", ")),
        );
    }
    out.insert(ArrayKey::from_str_canonical("extensions"), arr_val(exts));

    Ok(arr_val(out))
}

fn openssl_error_string(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    match iso.ext_state.get_mut::<OpenSslState>().errors.pop_front() {
        Some(msg) => Ok(str_val(msg)),
        None => Ok(PhpValue::Bool(false)),
    }
}
