#![forbid(unsafe_code)]

use phc_vm::{RequestIsolate, ScriptCache};
use std::sync::Arc;

fn run_php(code: &str) -> String {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    let src = format!("<?php {code}");
    let _ = iso.execute_source(&src, None);
    String::from_utf8_lossy(&iso.take_output()).into_owned()
}

#[test]
fn openssl_aes_cbc_ctr_gcm_roundtrip_and_tamper_controls() {
    let out = run_php(
        r#"
$methods = openssl_get_cipher_methods();
echo (in_array('aes-256-cbc', $methods) && in_array('aes-256-gcm', $methods)) ? "METHODS_OK\n" : "METHODS_FAIL\n";
echo openssl_cipher_iv_length('aes-256-cbc') . ',' . openssl_cipher_iv_length('aes-256-gcm') . "\n";

$key = str_repeat('k', 32);
$iv16 = str_repeat('i', 16);
$ct = openssl_encrypt('hello world', 'aes-256-cbc', $key, 0, $iv16);
echo openssl_decrypt($ct, 'aes-256-cbc', $key, 0, $iv16) . "\n";

// Known-bad control: tampered CBC ciphertext must fail
$raw = openssl_encrypt('hello world', 'aes-256-cbc', $key, OPENSSL_RAW_DATA, $iv16);
$raw = substr($raw, 0, -1) . chr(ord(substr($raw, -1)) ^ 0xff);
$bad_cbc = openssl_decrypt($raw, 'aes-256-cbc', $key, OPENSSL_RAW_DATA, $iv16);
echo ($bad_cbc === false ? "CBC_TAMPER_REJECTED\n" : "CBC_TAMPER_FAIL\n");

// GCM with AAD and tag
$iv12 = str_repeat('n', 12);
$tag = '';
$gcm_ct = openssl_encrypt('secret payload', 'aes-256-gcm', $key, OPENSSL_RAW_DATA, $iv12, $tag, 'aad-header');
echo strlen($tag) . "\n";
echo openssl_decrypt($gcm_ct, 'aes-256-gcm', $key, OPENSSL_RAW_DATA, $iv12, $tag, 'aad-header') . "\n";

// Known-bad control: tampered GCM tag must fail closed
$bad_tag = chr(ord(substr($tag, 0, 1)) ^ 0x01) . substr($tag, 1);
$bad_gcm = openssl_decrypt($gcm_ct, 'aes-256-gcm', $key, OPENSSL_RAW_DATA, $iv12, $bad_tag, 'aad-header');
echo ($bad_gcm === false ? "GCM_TAMPER_REJECTED\n" : "GCM_TAMPER_FAIL\n");
"#,
    );
    assert_eq!(
        out,
        "METHODS_OK\n16,12\nhello world\nCBC_TAMPER_REJECTED\n16\nsecret payload\nGCM_TAMPER_REJECTED\n"
    );
}

#[test]
fn openssl_pkey_sign_verify_and_forged_signature_control() {
    let out = run_php(
        r#"
$key = openssl_pkey_new(['private_key_type' => OPENSSL_KEYTYPE_EC]);
$pem = '';
$exported = openssl_pkey_export($key, $pem);
echo ($exported && str_contains($pem, 'BEGIN PRIVATE KEY')) ? "EXPORT_OK\n" : "EXPORT_FAIL\n";

$priv = openssl_pkey_get_private($pem);
$details = openssl_pkey_get_details($priv);
echo $details['bits'] . ',' . $details['type'] . "\n";
$pub = openssl_pkey_get_public($details['key']);

$sig = '';
$ok = openssl_sign('important message', $sig, $priv, OPENSSL_ALGO_SHA256);
echo ($ok ? "SIGN_OK\n" : "SIGN_FAIL\n");
echo openssl_verify('important message', $sig, $pub, OPENSSL_ALGO_SHA256) . "\n";

// Known-bad control: forged/mismatched message must return 0
echo openssl_verify('tampered message', $sig, $pub, OPENSSL_ALGO_SHA256) . "\n";
"#,
    );
    assert_eq!(out, "EXPORT_OK\n256,3\nSIGN_OK\n1\n0\n");
}

#[test]
fn openssl_x509_parse_reads_real_certificate() {
    // Generate a self-signed cert via openssl CLI if available, or parse a minimal valid DER/PEM fixture
    let output = std::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-keyout",
            "/dev/null",
            "-subj",
            "/CN=phc.example.test/O=PHC",
            "-days",
            "1",
        ])
        .output();
    let Ok(output) = output else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let cert_pem = String::from_utf8_lossy(&output.stdout).into_owned();
    let code = format!(
        r#"
$pem = <<<'PEM'
{cert_pem}
PEM;
$info = openssl_x509_parse($pem);
echo $info['subject']['CN'] . '|' . $info['subject']['O'] . '|' . ($info['validTo_time_t'] > $info['validFrom_time_t'] ? 'VALID_RANGE' : 'BAD');
"#
    );
    let out = run_php(&code);
    assert_eq!(out, "phc.example.test|PHC|VALID_RANGE");
}
