#![forbid(unsafe_code)]

use phc_vm::{RequestIsolate, ScriptCache};
use std::sync::Arc;

fn run(source: &str) -> String {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    iso.sandbox.allow_proc_open = true;
    let outcome = iso.execute_source(&format!("<?php {source}"), None);
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{:?}",
        iso.diagnostics
    );
    String::from_utf8(iso.take_output()).unwrap()
}

#[test]
fn documented_capabilities_have_registered_entry_points() {
    let registry = phc_ext::default_registry();
    let reported = run(
        "foreach(get_loaded_extensions() as $e) { if(extension_loaded(strtoupper($e))) echo $e, ','; }",
    );
    let mut actual = reported.split_terminator(',').collect::<Vec<_>>();
    let mut expected = Vec::new();
    let mut total = 0;
    for line in include_str!("../../../docs/compatibility/extension-matrix.md").lines() {
        let fields = line.split('|').map(str::trim).collect::<Vec<_>>();
        if !matches!(fields.get(2), Some(&"implemented" | &"partial")) {
            continue;
        }
        let name = fields[1];
        let enabled = (name != "xsl" || cfg!(feature = "xsl3"))
            && (name != "ndx" || cfg!(feature = "ndx"))
            && (name != "markdown-xml" || cfg!(feature = "markdown-xml"));
        let witness = fields[4].trim_matches('`');
        let present = if let Some(class) = witness.strip_prefix("class ") {
            registry.has_class(class)
        } else {
            registry.has_function(witness)
        };
        assert_eq!(present, enabled, "{name}: {witness}");
        if enabled {
            if name != "markdown-xml" {
                expected.push(name);
            }
            total += fields[3].parse::<usize>().unwrap();
        }
    }
    if cfg!(feature = "ndx-ingress") {
        total += 1;
        assert!(registry.has_function("phc_ndx_peer"));
    }
    expected.sort();
    actual.sort();
    assert_eq!(actual, expected);
    assert_eq!(total, registry.functions.len());
}

#[test]
fn unsupported_operations_do_not_report_success() {
    assert_eq!(
        run(r#"
    $ch=curl_init();
    echo json_encode([function_exists('srand'),function_exists('header_register_callback'),
        function_exists('mysqli_stmt_bind_result'),function_exists('xml_set_notation_decl_handler'),
        curl_setopt($ch,999999,1),curl_setopt_array($ch,[999999=>1]),
        mb_internal_encoding('unknown'),iconv('unknown','UTF-8','abc'),
        bin2hex(iconv('ISO-8859-1','UTF-8',"\xe9")),pclose(popen('exit 7','r'))]);
    "#),
        r#"[false,false,false,false,false,false,false,false,"c3a9",7]"#
    );
}

#[test]
fn flush_commits_web_headers_and_preserves_user_buffers() {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    iso.is_cli = false;
    let outcome = iso.execute_source(
        r#"<?php
        header('X-Test: before');
        http_response_code(201);
        ob_start();
        echo 'kept';
        flush();
        $sent = headers_sent($file, $line);
        @header_remove();
        @header('X-Test: after');
        $changed = @http_response_code(202);
        $body = ob_get_clean();
        echo json_encode([$sent, $file, $line, $changed, http_response_code(), $body]);
        "#,
        None,
    );
    assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
    assert_eq!(iso.take_output(), br#"[true,"",0,false,201,"kept"]"#);
    assert_eq!(iso.response.headers, [("X-Test".into(), "before".into())]);
    assert_eq!(
        run(
            "ob_start(); echo 'abc'; flush(); $s=headers_sent(); echo (int)$s; echo ob_get_clean();"
        ),
        "abc0"
    );
}

#[test]
fn real_file_locks_and_dom_id_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    assert_eq!(
        run(&format!(
            r#"
        $a=fopen('{0}','w'); $b=fopen('{0}','r');
        echo json_encode([flock($a,LOCK_EX),flock($b,LOCK_SH|LOCK_NB),flock($a,LOCK_UN),flock($b,LOCK_SH|LOCK_NB)]);
        $doc=new DOMDocument(); $doc->loadXML('<root><item key="a"/></root>');
        $item=$doc->getElementsByTagName('item')->item(0);
        $item->setIdAttribute('key',true);
        echo $doc->getElementById('a')->getAttribute('key');
        $item->setIdAttribute('key',false);
        echo (int)is_null($doc->getElementById('a'));
    "#,
            path.display()
        )),
        "[true,false,true,true]a1"
    );
}
