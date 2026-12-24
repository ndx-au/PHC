#![forbid(unsafe_code)]

use phc_vm::{RequestIsolate, ScriptCache};
use std::sync::Arc;

fn run_php(code: &str, is_cli: bool) -> String {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    iso.is_cli = is_cli;
    iso.sandbox.allow_proc_open = is_cli;
    let src = format!("<?php {code}");
    let _ = iso.execute_source(&src, None);
    String::from_utf8_lossy(&iso.take_output()).into_owned()
}

#[test]
fn finfo_and_mime_content_type_detect_formats() {
    let dir = tempfile::tempdir().unwrap();
    let png_path = dir.path().join("test.png");
    std::fs::write(&png_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
    let txt_path = dir.path().join("hello.txt");
    std::fs::write(&txt_path, b"hello world\n").unwrap();

    let code = format!(
        r#"
$f = finfo_open(FILEINFO_MIME_TYPE);
echo finfo_file($f, '{}') . "\n";
echo finfo_buffer($f, "\xFF\xD8\xFF\xE0") . "\n";
echo mime_content_type('{}') . "\n";
$obj = new finfo(FILEINFO_MIME);
echo $obj->buffer("hello world") . "\n";
finfo_close($f);
"#,
        png_path.display(),
        txt_path.display()
    );
    let out = run_php(&code, true);
    assert_eq!(
        out,
        "image/png\nimage/jpeg\ntext/plain\ntext/plain; charset=us-ascii\n"
    );
}

#[test]
fn gd_alpha_webp_and_rotate() {
    let dir = tempfile::tempdir().unwrap();
    let webp_path = dir.path().join("out.webp");
    let code = format!(
        r#"
$im = imagecreatetruecolor(10, 4);
echo (imagealphablending($im, false) ? 'AB1' : 'AB0') . ',';
echo (imagesavealpha($im, true) ? 'SA1' : 'SA0') . ',';
$col = imagecolorallocatealpha($im, 10, 20, 30, 64);
echo $col . ',';
$rot = imagerotate($im, 90, 0);
echo imagesx($rot) . 'x' . imagesy($rot) . ',';
imagewebp($im, '{}');
$loaded = imagecreatefromwebp('{}');
echo imagesx($loaded) . 'x' . imagesy($loaded);
"#,
        webp_path.display(),
        webp_path.display()
    );
    let out = run_php(&code, true);
    let expected_col = (64i64 << 24) | (10 << 16) | (20 << 8) | 30;
    assert_eq!(out, format!("AB1,SA1,{expected_col},4x10,10x4"));
}

#[test]
fn simplexml_import_dom_and_libxml_errors() {
    let out = run_php(
        r#"
$doc = new DOMDocument();
$doc->loadXML('<root><item>ok</item></root>');
$sxe = simplexml_import_dom($doc);
echo (string)$sxe->item . "\n";

$prev = libxml_use_internal_errors(true);
echo ($prev ? '1' : '0') . "\n";
$bad = simplexml_load_string('<unclosed>');
echo ($bad === false ? 'FALSE' : 'OK') . "\n";
$last = libxml_get_last_error();
echo ($last instanceof LibXMLError ? 'ERR_OBJ' : 'NO_ERR') . "\n";
echo count(libxml_get_errors()) . "\n";
libxml_clear_errors();
echo (libxml_get_last_error() === false ? 'CLEARED' : 'STILL');
"#,
        true,
    );
    assert_eq!(out, "ok\n0\nFALSE\nERR_OBJ\n1\nCLEARED");
}

#[test]
fn mysqli_prepared_statement_api_and_validation() {
    let out = run_php(
        r#"
$m = mysqli_init();
$stmt = $m->prepare('SELECT ? + ?');
echo ($stmt instanceof mysqli_stmt ? 'STMT_OK' : 'STMT_FAIL') . "\n";
echo $stmt->param_count . "\n";
echo ($stmt->bind_param('ii', 1, 2) ? 'BIND_OK' : 'BIND_FAIL') . "\n";
try {
    $stmt->bind_param('i', 1);
    echo "UNEXPECTED\n";
} catch (ValueError $e) {
    echo "MISMATCH_CAUGHT\n";
}
echo ($stmt->close() ? 'CLOSE_OK' : 'CLOSE_FAIL');
"#,
        true,
    );
    assert_eq!(out, "STMT_OK\n2\nBIND_OK\nMISMATCH_CAUGHT\nCLOSE_OK");
}

#[test]
fn proc_open_and_popen_work_in_cli_and_fail_closed_in_server_sandbox() {
    // Opted-in CLI workflow
    let cli_out = run_php(
        r#"
$p = popen('printf popen-ok', 'r');
echo fread($p, 64) . "\n";
pclose($p);

$pipes = [];
$proc = proc_open(['sh', '-c', 'printf proc-ok'], [1 => ['pipe', 'w']], $pipes);
echo fread($pipes[1], 64) . "\n";
fclose($pipes[1]);
$status = proc_get_status($proc);
echo (is_int($status['pid']) && $status['pid'] > 0 ? 'PID_OK' : 'PID_BAD') . "\n";
echo proc_close($proc);
"#,
        true,
    );
    assert_eq!(cli_out, "popen-ok\nproc-ok\nPID_OK\n0");

    // Known-bad control: default server sandbox (is_cli = false) MUST fail closed
    let server_out = run_php(
        r#"
$p = @popen('echo should-not-run', 'r');
$pipes = [];
$proc = @proc_open('echo should-not-run', [1 => ['pipe', 'w']], $pipes);
echo ($p === false ? 'POPEN_DENIED' : 'POPEN_ALLOWED') . '|' . ($proc === false ? 'PROC_DENIED' : 'PROC_ALLOWED');
"#,
        false,
    );
    assert_eq!(server_out, "POPEN_DENIED|PROC_DENIED");
}

#[test]
fn explicitly_restricted_cli_ignores_ini_grants() {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    iso.is_cli = true;
    iso.ini.insert("phc.allow_proc_open".into(), "1".into());
    iso.ini.insert("allow_url_fopen".into(), "0".into());
    iso.execute_source(
        r#"<?php
    echo json_encode([ini_set('phc.allow_proc_open','1'),ini_set('PHC.future','1'),
        ini_set('allow_url_fopen','1'),ini_get('allow_url_fopen'),
        @popen('echo hi','r'), @proc_open('echo hi',[], $pipes)]);"#,
        None,
    );
    assert_eq!(iso.take_output(), br#"[false,false,false,"0",false,false]"#);
    assert!(!iso.ini.contains_key("PHC.future"));
}

#[cfg(not(feature = "ndx"))]
#[test]
fn no_ndx_symbols() {
    assert_eq!(
        run_php(
            "echo json_encode([extension_loaded('ndx'),function_exists('phc_ndx_call'),function_exists('phc_ndx_invoke'),class_exists('PhcNdxException')]);",
            true
        ),
        "[false,false,false,false]"
    );
}
