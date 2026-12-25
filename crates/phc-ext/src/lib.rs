#![forbid(unsafe_code)]

//! Native PHP standard library for PHC, written in safe Rust (no Zend C API).
//!
//! Every module registers plain `fn` pointers into an [`ExtensionRegistry`]. Modules that need
//! per-request hooks (sessions, PDO) implement [`PhcExtension`].

pub mod arrays;
pub mod constants;
pub mod crypto;
pub mod date;
pub mod finfo;
pub mod fs;
pub mod gd;
pub mod http;
pub mod json;
#[cfg(feature = "markdown-xml")]
pub mod markdown;
pub mod math;
pub mod mysqli;
#[cfg(feature = "ndx")]
pub mod ndx;
pub mod net;
pub mod openssl;
pub mod pack;
pub mod pdo;
pub mod pdo_driver;
pub mod proc;
pub mod regex;
pub mod serialize;
pub mod session;
pub mod spl;
mod spl_list;
pub mod strings;
pub mod tokenizer;
pub mod verification;
pub mod xml;
mod xml_sax;
#[cfg(feature = "xsl3")]
pub mod xsl;
pub mod yaml;
pub mod zlib;

use phc_value::{PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate, VmSignal};
use std::sync::Arc;

/// Registry with the VM core plus the full PHC standard library.
pub fn default_registry() -> ExtensionRegistry {
    let mut reg = phc_vm::core_registry();
    constants::register(&mut reg);
    strings::register(&mut reg);
    arrays::register(&mut reg);
    math::register(&mut reg);
    json::register(&mut reg);
    regex::register(&mut reg);
    crypto::register(&mut reg);
    date::register(&mut reg);
    finfo::register(&mut reg);
    fs::register(&mut reg);
    spl::register(&mut reg);
    xml::register(&mut reg);
    xml_sax::register(&mut reg);
    #[cfg(feature = "xsl3")]
    xsl::register(&mut reg);
    #[cfg(feature = "markdown-xml")]
    markdown::register(&mut reg);
    yaml::register(&mut reg);
    zlib::register(&mut reg);
    tokenizer::register(&mut reg);
    gd::register(&mut reg);
    http::register(&mut reg);
    serialize::register(&mut reg);
    #[cfg(feature = "ndx")]
    ndx::register(&mut reg);
    net::register(&mut reg);
    openssl::register(&mut reg);
    pack::register(&mut reg);
    pdo::register(&mut reg);
    proc::register(&mut reg);
    mysqli::register(&mut reg);
    reg.add_module(Arc::new(session::SessionModule));
    for (name, positions) in [
        ("preg_match", &[2][..]),
        ("preg_match_all", &[2][..]),
        ("preg_replace", &[4][..]),
        ("preg_replace_callback", &[4][..]),
        ("str_replace", &[3][..]),
        ("str_ireplace", &[3][..]),
        ("parse_str", &[1][..]),
        ("flock", &[2][..]),
        ("headers_sent", &[0, 1][..]),
        ("headers_sent_info", &[0, 1][..]),
        ("similar_text", &[2][..]),
        ("fsockopen", &[2, 3][..]),
        ("stream_socket_client", &[1, 2][..]),
        ("settype", &[0][..]),
        ("array_walk", &[0][..]),
        ("array_walk_recursive", &[0][..]),
        ("array_push", &[0][..]),
        ("array_pop", &[0][..]),
        ("array_shift", &[0][..]),
        ("array_unshift", &[0][..]),
        ("array_splice", &[0][..]),
        ("shuffle", &[0][..]),
        ("sort", &[0][..]),
        ("rsort", &[0][..]),
        ("asort", &[0][..]),
        ("arsort", &[0][..]),
        ("ksort", &[0][..]),
        ("krsort", &[0][..]),
        ("usort", &[0][..]),
        ("uasort", &[0][..]),
        ("uksort", &[0][..]),
        ("natsort", &[0][..]),
        ("natcasesort", &[0][..]),
    ] {
        reg.register_reference_parameters(name, positions, None);
    }
    reg.register_reference_parameters("sscanf", &[], Some(2));
    reg.register_reference_parameters("xml_parse_into_struct", &[2, 3], None);
    reg.register_reference_parameters("openssl_encrypt", &[5], None);
    reg.register_reference_parameters("openssl_pkey_export", &[1], None);
    reg.register_reference_parameters("openssl_sign", &[1], None);
    reg.register_reference_parameters("curl_multi_exec", &[1], None);
    reg.register_reference_parameters("curl_multi_info_read", &[1], None);
    reg.register_reference_parameters("proc_open", &[2], None);
    reg
}

// ----- argument helpers shared by all modules -----

pub(crate) type NativeResult = Result<PhpValue, VmSignal>;

/// String argument (objects use `__toString`, null becomes "").
pub(crate) fn arg_str(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    i: usize,
) -> Result<String, VmSignal> {
    match ctx.arg(i) {
        None | Some(PhpValue::Null) => Ok(String::new()),
        Some(PhpValue::String(s)) => Ok(s.to_string()),
        Some(v @ PhpValue::Array(_)) => {
            let _ = v;
            Err(iso.throw_error(
                "TypeError",
                &format!("Argument #{} must be of type string, array given", i + 1),
            ))
        }
        Some(v) => {
            let v = v.clone();
            iso.to_str(&v)
        }
    }
}

/// Byte view of a string argument.
pub(crate) fn arg_bytes<'a>(
    iso: &mut RequestIsolate,
    ctx: &'a CallContext,
    i: usize,
) -> Result<std::borrow::Cow<'a, [u8]>, VmSignal> {
    use std::borrow::Cow;
    match ctx.arg(i) {
        None | Some(PhpValue::Null) => Ok(Cow::Borrowed(&[])),
        Some(PhpValue::String(s)) => Ok(Cow::Borrowed(s.as_bytes())),
        Some(PhpValue::Array(_)) => Err(iso.throw_error(
            "TypeError",
            &format!("Argument #{} must be of type string, array given", i + 1),
        )),
        Some(v) => Ok(Cow::Owned(iso.to_bytes_string(v)?.into_bytes())),
    }
}

pub(crate) fn arg_int(ctx: &CallContext, i: usize, default: i64) -> i64 {
    match ctx.arg(i) {
        None | Some(PhpValue::Null) => default,
        Some(v) => v.to_int(),
    }
}

pub(crate) fn arg_float(ctx: &CallContext, i: usize, default: f64) -> f64 {
    match ctx.arg(i) {
        None | Some(PhpValue::Null) => default,
        Some(v) => v.to_float(),
    }
}

pub(crate) fn arg_bool(ctx: &CallContext, i: usize, default: bool) -> bool {
    match ctx.arg(i) {
        None => default,
        Some(v) => v.to_bool(),
    }
}

/// Array argument; anything else is a PHP 8 `TypeError`.
pub(crate) fn arg_array(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    i: usize,
    fname: &str,
) -> Result<Arc<PhpArray>, VmSignal> {
    match ctx.arg(i) {
        Some(PhpValue::Array(a)) => Ok(Arc::clone(a)),
        other => {
            let given = other
                .map(|v| iso.value_type_for_error(v))
                .unwrap_or_else(|| "null".to_string());
            Err(iso.throw_error(
                "TypeError",
                &format!(
                    "{fname}(): Argument #{} must be of type array, {given} given",
                    i + 1
                ),
            ))
        }
    }
}

pub(crate) fn str_val(s: impl AsRef<str>) -> PhpValue {
    PhpValue::from_string(s.as_ref())
}

pub(crate) fn bytes_val(b: &[u8]) -> PhpValue {
    PhpValue::from_string(b)
}

pub(crate) fn arr_val(a: PhpArray) -> PhpValue {
    PhpValue::from_array(a)
}

pub(crate) fn value_error(iso: &mut RequestIsolate, msg: &str) -> VmSignal {
    iso.throw_error("ValueError", msg)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod byte_tests {
    use super::*;
    #[test]
    fn string_arguments_borrow_the_original_storage() {
        let mut iso = RequestIsolate::new(
            std::sync::Arc::new(default_registry()),
            phc_vm::ScriptCache::new(),
        );
        let ctx = CallContext::new(
            vec![
                PhpValue::from_string([255, 0]),
                PhpValue::from_string([128; 32]),
                PhpValue::Int(42),
            ],
            false,
            1,
        );
        for i in 0..2 {
            let Some(PhpValue::String(s)) = ctx.arg(i) else {
                panic!()
            };
            let Ok(std::borrow::Cow::Borrowed(bytes)) = arg_bytes(&mut iso, &ctx, i) else {
                panic!()
            };
            assert!(std::ptr::eq(bytes, s.as_bytes()));
        }
        assert!(matches!(arg_bytes(&mut iso,&ctx,2),Ok(std::borrow::Cow::Owned(v)) if v==b"42"));
    }
}
