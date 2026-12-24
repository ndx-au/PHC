//! Security regressions independent of the PHP reference corpus.
use std::sync::Arc;

fn isolate() -> phc_vm::RequestIsolate {
    let mut iso = phc_vm::RequestIsolate::new(
        Arc::new(phc_ext::default_registry()),
        phc_vm::ScriptCache::new(),
    );
    iso.display_errors = false;
    iso
}

#[test]
fn runtime_user_info_respects_environment_policy_and_overrides() {
    let mut iso = isolate();
    iso.sandbox.env_allowlist = Some(vec![]);
    let outcome = iso.execute_source("<?php echo get_current_user();", None);
    assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
    assert_eq!(iso.take_output(), b"phc");
    iso.sandbox
        .env_overrides
        .insert("USER".into(), "application-user".into());
    iso.execute_source("<?php echo get_current_user();", None);
    assert_eq!(iso.take_output(), b"application-user");
    iso.sandbox.env_overrides.clear();
    iso.sandbox.env_allowlist = Some(vec!["USER".into()]);
    iso.execute_source("<?php echo get_current_user();", None);
    assert_eq!(
        iso.take_output(),
        std::env::var("USER")
            .unwrap_or_else(|_| "phc".into())
            .as_bytes()
    );
}

#[test]
fn deeply_nested_unserialize_respects_native_stack_budget() {
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024)
        .spawn(|| {
            let mut iso = isolate();
            iso.limits = iso.limits.clone().with_stack(4 * 1024 * 1024);
            iso.limits.stack_base = phc_vm::sapi::approx_stack_pointer();
            let wire = format!("{}N;{}", "a:1:{i:0;".repeat(4096), "}".repeat(4096));
            assert!(
                phc_ext::serialize::unserialize_bytes(
                    &mut iso,
                    wire.as_bytes(),
                    phc_ext::serialize::Allowed::None,
                )
                .unwrap()
                .is_none()
            );
            assert!(
                phc_ext::serialize::unserialize_bytes(
                    &mut iso,
                    b"a:1:{i:0;i:7;}",
                    phc_ext::serialize::Allowed::None,
                )
                .unwrap()
                .is_some()
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn compressed_payloads_reject_expansion_beyond_the_limit() {
    let mut iso = isolate();
    let outcome = iso.execute_source(
        "<?php $s=str_repeat('x', 4096); var_dump(gzdecode(gzencode($s), 32)); var_dump(gzinflate(gzdeflate($s), 32)); var_dump(gzuncompress(gzcompress($s), 32)); echo gzdecode(gzencode('ok'));",
        None,
    );
    assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
    assert_eq!(
        iso.take_output(),
        b"bool(false)\nbool(false)\nbool(false)\nok"
    );
}

#[test]
fn media_dimensions_are_rejected_before_allocation() {
    let mut iso = isolate();
    iso.limits.max_memory_bytes = 4 * 1024 * 1024;
    let outcome = iso.execute_source("<?php var_dump(imagecreatetruecolor(8192,8192)); $im=imagecreatetruecolor(8,8); var_dump($im instanceof GdImage); var_dump(imagecopyresampled($im,$im,0,0,0,0,2147483647,2147483647,8,8));",None);
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(iso.take_output(), b"bool(false)\nbool(true)\nbool(false)\n");
    // Valid GIF header advertises huge dimensions, without a corresponding pixel payload.
    let outcome = iso.execute_source(
        "<?php var_dump(imagecreatefromstring(hex2bin('474946383961ffffffff000000')));",
        None,
    );
    assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
    assert_eq!(iso.take_output(), b"bool(false)\n");
}

#[test]
fn yaml_depth_alias_expansion_and_object_cycles_are_bounded() {
    std::thread::Builder::new().stack_size(4 * 1024 * 1024).spawn(|| {
        let mut iso = isolate();
        iso.limits.max_memory_bytes = 8 * 1024 * 1024;
        let outcome = iso.execute_source("<?php try { yaml_parse(str_repeat('[',80).'0'.str_repeat(']',80)); echo 'bad'; } catch(Throwable $e) { echo 'depth'; } $v=new Symfony\\Component\\Yaml\\Tag\\TaggedValue('cycle',null); $v->value=$v; try { yaml_emit($v); echo 'bad'; } catch(Throwable $e) { echo '|cycle'; }",None);
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none(), "{outcome:?}");
        assert_eq!(iso.take_output(), b"depth|cycle");
        let outcome = iso.execute_source("<?php $s=\"a: &a [x,x,x,x,x,x,x,x,x,x]\\nb: &b [*a,*a,*a,*a,*a,*a,*a,*a,*a,*a]\\nc: &c [*b,*b,*b,*b,*b,*b,*b,*b,*b,*b]\\nd: &d [*c,*c,*c,*c,*c,*c,*c,*c,*c,*c]\\ne: [*d,*d,*d,*d,*d,*d,*d,*d,*d,*d]\"; try {yaml_parse($s); echo 'bad';} catch(Throwable $e){echo 'bounded';}",None);
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none(), "{outcome:?}");
        assert_eq!(iso.take_output(), b"bounded");
    }).unwrap().join().unwrap();
}

#[test]
fn xml_self_append_and_expanding_copies_are_bounded() {
    let mut iso = isolate();
    iso.limits.max_memory_bytes = 8 * 1024 * 1024;
    let outcome = iso.execute_source("<?php $d=new DOMDocument(); $a=$d->createElement('a'); var_dump($a->appendChild($a)); for($i=0;$i<200;$i++){ $p=$d->createElement('p'); if($p->appendChild($a)===false){echo 'bounded';break;} $a=$p; }",None);
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(iso.take_output(), b"bool(false)\nbounded");
}

#[test]
fn new_native_file_readers_preserve_sandbox_denial() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("inside");
    std::fs::create_dir(&root).unwrap();
    for name in ["outside.yml", "outside.xml", "outside.png"] {
        std::fs::write(dir.path().join(name), b"private fixture").unwrap();
    }
    let mut iso = isolate();
    iso.cwd = root.clone();
    iso.sandbox.allowed_roots = vec![root];
    iso.sandbox.env_allowlist = Some(vec![]);
    iso.sandbox.allow_network = false;
    let outcome = iso.execute_source("<?php var_dump(@yaml_parse_file('../outside.yml'), @simplexml_load_file('../outside.xml'), @imagecreatefrompng('../outside.png'), getenv('HOME'), @fsockopen('example.invalid',80));",None);
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(
        iso.take_output(),
        b"bool(false)\nbool(false)\nbool(false)\nbool(false)\nbool(false)\n"
    );
}

#[test]
fn oversized_session_serialization_keeps_existing_storage() {
    let dir = tempfile::tempdir().unwrap();
    let mut iso = isolate();
    iso.session.save_path = dir.path().into();
    iso.ini.insert("session.gc_probability".into(), "0".into());
    let id = "01234567890123456789012345678901";
    let path = dir.path().join(format!("sess_{id}"));
    std::fs::write(&path, b"n|i:1;").unwrap();
    iso.superglobals.insert(
        "_COOKIE".into(),
        phc_value::PhpValue::from_array({
            let mut a = phc_value::PhpArray::new();
            a.insert("PHPSESSID", phc_value::PhpValue::from_string(id));
            a
        }),
    );
    let _ = iso.execute_source("<?php session_start(); $_SESSION['big']=str_repeat('x',17*1024*1024); session_write_close();",None);
    assert_eq!(std::fs::read(path).unwrap(), b"n|i:1;");
}

#[test]
fn yaml_streaming_stops_at_budget_before_parsing_the_tail() {
    let mut iso = isolate();
    iso.limits.max_memory_bytes = 8 * 1024 * 1024;
    let outcome = iso.execute_source(r#"<?php
        $raw = '[' . str_repeat('[],', 20000) . '"unterminated';
        try { yaml_parse($raw); echo 'bad'; }
        catch (Throwable $e) { echo str_contains($e->getMessage(), 'budget exceeded') ? 'early-budget' : $e->getMessage(); }
        echo '|', yaml_parse('value: ok')['value'];
    "#, None);
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(iso.take_output(), b"early-budget|ok");
}

#[test]
fn yaml_streaming_preserves_alias_tags_unicode_and_errors() {
    let mut iso = isolate();
    let outcome = iso.execute_source(r#"<?php
        $v=yaml_parse("a: &a [1, '雪']\nb: *a\nc: !!str 123\nd: !tag {key: value}\n");
        echo $v['b'][1], '|', gettype($v['c']), '|', $v['d']->getValue()['key'];
        $text=yaml_emit($v); $copy=yaml_parse($text); echo '|', $copy['d']->getTag();
        echo '|', gettype(yaml_parse('id: 0123')['id']);
        foreach (["a: 1\na: 2", "---\na: 1\n---\nb: 2", "x: &x [*x]"] as $raw) {
            try {yaml_parse($raw); echo '|bad';} catch(Throwable $e) {echo '|reject';}
        }
        try {Symfony\Component\Yaml\Yaml::parse("a: &a [1]\nb: *a", Symfony\Component\Yaml\Yaml::PARSE_EXCEPTION_ON_ALIAS); echo '|bad';}
        catch(Throwable $e) {echo '|no-alias';}
    "#, None);
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(
        String::from_utf8(iso.take_output()).unwrap(),
        "雪|string|value|tag|string|reject|reject|reject|no-alias"
    );
}

#[test]
fn image_metadata_reads_fixed_headers_without_native_decoder() {
    let mut iso = isolate();
    let outcome = iso.execute_source(
        r#"<?php
        // Metadata remains readable even when the advertised pixel dimensions
        // exceed decode limits. No ancillary text/profile decompressor runs.
        $png=hex2bin('89504e470d0a1a0a0000000d49484452ffffffffffffffff080200000000000000');
        $size=getimagesizefromstring($png);
        echo $size[0], '|', $size[1], '|', $size['mime'];
        var_dump(imagecreatefromstring($png));
        var_dump(getimagesizefromstring("\xff\xd8\xff\xe1\x00\x01"));
        $im=imagecreatetruecolor(2,2); ob_start(); imagepng($im); $encoded=ob_get_clean();
        echo getimagesizefromstring($encoded)[0];
    "#,
        None,
    );
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(
        iso.take_output(),
        b"4294967295|4294967295|image/pngbool(false)\nbool(false)\n2"
    );
}

#[test]
fn yaml_binary_tag_preserves_php_bytes_and_rejects_bad_base64() {
    let mut iso = isolate();
    let outcome = iso.execute_source(r#"<?php
        $v=yaml_parse("plural: !!binary QGNvdW50IHBsYWNlA0Bjb3VudCBwbGFjZXM=\nbytes: !!binary /wAB\n");
        echo bin2hex($v['plural']), '|', bin2hex($v['bytes']);
        try {yaml_parse('v: !!binary **'); echo '|bad';}catch(Throwable $e){echo '|reject';}
    "#, None);
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(
        iso.take_output(),
        b"40636f756e7420706c6163650340636f756e7420706c61636573|ff0001|reject"
    );
}

#[test]
fn bundled_sqlite_contains_upstream_native_memory_fixes() {
    // Version and ordinary behaviour are enough: never run a native overflow
    // payload against the shared test process.
    assert!(
        rusqlite::version_number() >= 3_051_003,
        "SQLite {}",
        rusqlite::version()
    );
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let result: String = conn
        .query_row("SELECT concat_ws('-', 'a', NULL, 'b')", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(result, "a-b");
}

#[test]
fn native_depth_and_recovery_on_worker_stacks() {
    use phc_value::{PhpArray, PhpValue};
    for mib in [8, 4] {
        let size = mib * 1024 * 1024;
        std::thread::Builder::new()
            .stack_size(size)
            .spawn(move || {
                let mut iso = isolate();
                iso.limits = iso.limits.clone().with_stack(size);
                iso.limits.stack_base = phc_vm::sapi::approx_stack_pointer();
                let depth = 32768;
                let json = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
                assert!(matches!(
                    phc_ext::json::decode_value(&mut iso, json.as_bytes(), true, depth + 1, 0),
                    Err(1)
                ));
                let mut v = PhpValue::Int(1);
                for _ in 0..depth {
                    let mut a = PhpArray::new();
                    a.push(v);
                    v = PhpValue::from_array(a);
                }
                assert_eq!(
                    phc_ext::json::encode_value(&mut iso, &v, 0, depth + 1)
                        .unwrap()
                        .1,
                    1
                );
                assert!(phc_ext::serialize::serialize_value(&mut iso, &v).is_err());
                drop(v);
                let out = iso.execute_source(
                    r#"<?php
                $d=new DOMDocument();
                echo (int)@$d->loadXML(str_repeat('<n>',2000).str_repeat('</n>',2000));
                echo (int)$d->loadXML(str_repeat('<n>',96).'<leaf/>'.str_repeat('</n>',96));
                $xp=new DOMXPath($d);
                echo (int)($xp->query(str_repeat('(',2000).'//leaf'.str_repeat(')',2000))===false);
                echo $xp->query('//leaf')->length;
                echo preg_match('/^(a+)+$/',str_repeat('a',1024));
                $db=new PDO('sqlite::memory:');
                echo $db->query('SELECT 7')->fetchColumn();
                echo imagesx(imagecreatetruecolor(3,2));
                echo json_encode(unserialize(serialize([42])));
            "#,
                    None,
                );
                assert!(out.fatal.is_none() && out.uncaught.is_none(), "{out:?}");
                assert_eq!(iso.take_output(), b"0111173[42]");
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
