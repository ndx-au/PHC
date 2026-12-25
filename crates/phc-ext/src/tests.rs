use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn isolate() -> phc_vm::RequestIsolate {
    let reg = Arc::new(crate::default_registry());
    let mut iso = phc_vm::RequestIsolate::new(reg, phc_vm::ScriptCache::new());
    iso.is_cli = true;
    iso.display_errors = false;
    iso
}

fn run(src: &str) -> String {
    let mut iso = isolate();
    let outcome = iso.execute_source(src, None);
    let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
    assert!(
        outcome.fatal.is_none(),
        "fatal: {:?}\noutput: {out}",
        outcome.fatal
    );
    assert!(
        outcome.uncaught.is_none(),
        "uncaught: {:?}\noutput: {out}",
        outcome.uncaught
    );
    out
}

fn compat_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/compat")
}

/// Runs `tests/compat/NAME.php` and compares with `NAME.expected` (produced by PHP 8.4 CLI).
fn compat(name: &str) {
    compat_with(name, |_| {});
}

fn compat_with(name: &str, setup: impl FnOnce(&mut phc_vm::RequestIsolate)) {
    let dir = compat_dir();
    let script = dir.join(format!("{name}.php"));
    let expected = std::fs::read(dir.join(format!("{name}.expected"))).expect("expected file");
    let mut iso = isolate();
    setup(&mut iso);
    let outcome = iso.execute_main(&script);
    let actual = iso.take_output();
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{name}: {outcome:?}"
    );
    assert_eq!(outcome.exit_code, 0, "{name}: {outcome:?}");
    if actual != expected {
        let a = String::from_utf8_lossy(&actual);
        let e = String::from_utf8_lossy(&expected);
        let mut report = String::new();
        let (al, el): (Vec<&str>, Vec<&str>) = (a.lines().collect(), e.lines().collect());
        let mut shown = 0;
        for i in 0..al.len().max(el.len()) {
            let (x, y) = (al.get(i).copied(), el.get(i).copied());
            if x != y {
                report.push_str(&format!(
                    "line {}:\n  php: {:?}\n  phc: {:?}\n",
                    i + 1,
                    y,
                    x
                ));
                shown += 1;
                if shown >= 25 {
                    break;
                }
            }
        }
        panic!(
            "{name}: output differs (outcome {outcome:?}, diagnostics {:?})\n{report}",
            iso.diagnostics
        );
    }
}

#[test]
fn compat_strings() {
    compat("strings");
}

#[test]
fn compat_xml_capabilities() {
    compat("xml_capabilities");
}

#[test]
fn compat_xml_parser_basic() {
    compat("xml_parser_basic");
}

#[test]
fn compat_xml_parser_bounds() {
    compat("xml_parser_bounds");
}

#[test]
fn compat_umask() {
    compat("umask");
}

#[test]
fn umask_is_local_to_each_request() {
    #[cfg(target_os = "linux")]
    let host_mask = || {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|line| line.starts_with("Umask:"))
            .unwrap()
            .to_string()
    };
    #[cfg(target_os = "linux")]
    let before = host_mask();
    let mut first = isolate();
    let mut second = isolate();
    let inherited = first.sandbox.creation_umask;
    assert_eq!(second.sandbox.creation_umask, inherited);
    first.execute_source("<?php umask(0077);", None);
    assert_eq!(first.sandbox.creation_umask, 0o077);
    assert_eq!(second.sandbox.creation_umask, inherited);
    second.execute_source("<?php umask(0027);", None);
    assert_eq!(first.sandbox.creation_umask, 0o077);
    assert_eq!(second.sandbox.creation_umask, 0o027);
    assert_eq!(isolate().sandbox.creation_umask, inherited);
    #[cfg(target_os = "linux")]
    assert_eq!(
        host_mask(),
        before,
        "PHP must not mutate the host process mask"
    );
}

#[test]
fn compat_arrays() {
    compat("arrays");
}

#[test]
fn compat_json_regex() {
    compat("json_regex");
}

#[test]
fn compat_regex_subroutines() {
    compat("regex_subroutines");
}

#[test]
fn compat_returned_references() {
    compat("returned_references");
}

#[test]
fn compat_spl_lists() {
    compat("spl_lists");
}

#[test]
fn compat_object_storage() {
    compat("object_storage");
}

#[test]
fn compat_fibers() {
    compat("fibers");
}

#[test]
fn compat_goto() {
    compat("goto");
}

#[test]
fn compat_function_arguments() {
    compat("function_arguments");
}

#[test]
fn compat_declared_symbols() {
    compat("declared_symbols");
}

#[test]
fn compat_weak_containers() {
    compat("weak_containers");
}

#[test]
fn compat_nested_generators() {
    compat("nested_generators");
}

#[test]
fn compat_namespace_class_resolution() {
    compat("namespace_class_resolution");
}

#[test]
fn compat_regex_octal() {
    compat("regex_octal");
}

#[test]
fn compat_regex_punctuation() {
    compat("regex_punctuation");
}

#[test]
fn compat_array_access_writes() {
    compat("array_access_writes");
}

#[test]
fn compat_reflection_parameter_owners() {
    compat("reflection_parameter_owners");
}

#[test]
fn compat_c_string_escapes() {
    compat("c_string_escapes");
}

#[test]
fn compat_eval() {
    compat("eval");
}

#[test]
fn debug_backtrace_provides_object_and_flags() {
    let out = run(r#"<?php
        class T {
            function f() {
                $bt = debug_backtrace(DEBUG_BACKTRACE_PROVIDE_OBJECT | DEBUG_BACKTRACE_IGNORE_ARGS);
                echo (int) isset($bt[0]['object']);
                echo $bt[0]['object'] instanceof T ? 'T' : 'x';
                echo (int) isset($bt[0]['args']);
                echo DEBUG_BACKTRACE_PROVIDE_OBJECT, DEBUG_BACKTRACE_IGNORE_ARGS;
            }
        }
        (new T)->f();
        "#);
    assert_eq!(out, "1T012");
}

#[test]
fn compat_date_misc() {
    compat("date_misc");
}

#[test]
fn compat_isset_magic_reentry() {
    compat("isset_magic_reentry");
}

#[test]
fn compat_pdo_sqlite() {
    compat("pdo_sqlite");
}

#[test]
fn compat_pdo_lob_stream() {
    compat("pdo_lob_stream");
}

#[test]
fn compat_this_reference() {
    compat("this_reference");
}

#[test]
fn compat_call_user_func_array_refs() {
    compat("call_user_func_array_refs");
}

#[test]
fn compat_global_initialization() {
    compat("global_initialization");
}

#[test]
fn compat_curl_capabilities() {
    compat("curl_capabilities");
}

#[test]
fn compat_regex_assertion_conditionals() {
    compat("regex_assertion_conditionals");
}

#[test]
fn compat_substr_compare() {
    compat("substr_compare");
}

#[test]
fn compat_mysqli_constants() {
    compat("mysqli_constants");
}

#[test]
fn compat_array_change_key_case() {
    compat("array_change_key_case");
}

#[test]
fn mysqli_sandbox_denies_connect() {
    let mut iso = isolate();
    iso.sandbox.allow_network = false;
    let outcome = iso.execute_source(
        "<?php mysqli_report(MYSQLI_REPORT_OFF);
        $m = mysqli_init();
        var_dump(mysqli_real_connect($m, '127.0.0.1', 'x', 'y', 'z', 1));
        echo $m->connect_errno, \"\\n\";
        echo mysqli_connect_errno(), \"\\n\";
        echo substr((string)$m->connect_error, 0, 14), \"\\n\";",
        None,
    );
    let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}\n{out}"
    );
    assert!(
        out.starts_with("bool(false)\n2002\n2002\nnetwork access"),
        "{out}"
    );
}

/// Needs a disposable MariaDB/MySQL: PHC_TEST_MYSQL_HOST/PORT/USER/PASS/DB.
#[test]
#[ignore = "requires disposable MariaDB or MySQL; run the WordPress fixture or a dedicated client"]
fn compat_mysqli_query() {
    let vars = [
        "PHC_TEST_MYSQL_HOST",
        "PHC_TEST_MYSQL_PORT",
        "PHC_TEST_MYSQL_USER",
        "PHC_TEST_MYSQL_PASS",
        "PHC_TEST_MYSQL_DB",
    ];
    let values = vars
        .iter()
        .map(std::env::var)
        .collect::<Result<Vec<_>, _>>()
        .expect("MySQL test prerequisites are required");
    compat_with("mysqli_query", |iso| {
        iso.sandbox.allow_network = true;
        for (k, v) in vars.iter().zip(values) {
            iso.sandbox.env_overrides.insert((*k).to_string(), v);
        }
    });
}

/// Needs a disposable PostgreSQL: PHC_TEST_PG_DSN, PHC_TEST_PG_USER, PHC_TEST_PG_PASS.
#[test]
#[ignore = "requires disposable PostgreSQL; run the strict integration target"]
fn compat_pdo_pgsql() {
    let vars = ["PHC_TEST_PG_DSN", "PHC_TEST_PG_USER", "PHC_TEST_PG_PASS"];
    let values = vars
        .iter()
        .map(std::env::var)
        .collect::<Result<Vec<_>, _>>()
        .expect("PostgreSQL test prerequisites are required");
    compat_with("pdo_pgsql", |iso| {
        for (k, v) in vars.iter().zip(values) {
            iso.sandbox.env_overrides.insert((*k).to_string(), v);
        }
    });
}

#[test]
#[ignore = "requires disposable PostgreSQL; run the strict integration target"]
fn pg_pool_reuses_without_leaking_state() {
    let vars = ["PHC_TEST_PG_DSN", "PHC_TEST_PG_USER", "PHC_TEST_PG_PASS"];
    let v = vars
        .iter()
        .map(std::env::var)
        .collect::<Result<Vec<_>, _>>()
        .expect("PostgreSQL test prerequisites are required");
    let dsn = format!("{};application_name=phc-pool-test", v[0]);
    let open = format!("$db = new PDO('{dsn}', '{}', '{}');", v[1], v[2]);
    let first = run(&format!(
        "<?php {open} echo $db->query('SELECT pg_backend_pid()')->fetchColumn(), '|';
        $db->exec(\"SELECT set_config('search_path', 'leaked', false)\"); $db->exec('SELECT pg_advisory_lock(734891)'); $db->beginTransaction(); $db->exec('CREATE TEMP TABLE t (x int)');"
    ));
    let second = run(&format!(
        "<?php {open} echo $db->query('SELECT pg_backend_pid()')->fetchColumn(), '|',
        $db->query('SHOW search_path')->fetchColumn(), '|', var_export($db->inTransaction(), true), '|',
        $db->query(\"SELECT count(*) FROM pg_tables WHERE tablename = 't' AND schemaname LIKE 'pg_temp%'\")->fetchColumn(), '|', $db->query(\"SELECT count(*) FROM pg_locks WHERE pid = pg_backend_pid() AND locktype = 'advisory'\")->fetchColumn();"
    ));
    let pid1 = first.split('|').next().unwrap();
    let parts: Vec<&str> = second.split('|').collect();
    assert_eq!(parts[0], pid1, "connection should come from the pool");
    assert_eq!(&parts[1..], ["\"$user\", public", "false", "0", "0"]);
}

/// PHC_TEST_PG_TLS_HOSTPORT (e.g. `localhost;port=55432`), PHC_TEST_PG_CA (root that issued the
/// server certificate), PHC_TEST_PG_WRONG_CA (an unrelated root), plus user/password as above.
#[test]
#[ignore = "requires disposable PostgreSQL with TLS; run the strict integration target"]
fn pg_tls_verify_full() {
    let vars = [
        "PHC_TEST_PG_TLS_HOSTPORT",
        "PHC_TEST_PG_CA",
        "PHC_TEST_PG_WRONG_CA",
        "PHC_TEST_PG_USER",
        "PHC_TEST_PG_PASS",
    ];
    let v = vars
        .iter()
        .map(std::env::var)
        .collect::<Result<Vec<_>, _>>()
        .expect("PostgreSQL TLS test prerequisites are required");
    let (hp, ca, wrong, user, pass) = (&v[0], &v[1], &v[2], &v[3], &v[4]);
    let src = format!(
        "<?php
        $ok = new PDO('pgsql:host={hp};dbname=phctest;sslmode=verify-full;sslrootcert={ca}', '{user}', '{pass}');
        var_dump($ok->query('SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()')->fetchColumn());
        try {{ new PDO('pgsql:host={hp};dbname=phctest;sslmode=verify-full;sslrootcert={wrong}', '{user}', '{pass}'); echo \"connected?!\\n\"; }}
        catch (PDOException $e) {{ echo $e->getCode(), \"\\n\"; }}"
    );
    assert_eq!(run(&src), "bool(true)\n08006\n");
    let wrong_name = hp.replacen("localhost", "127.0.0.1", 1);
    assert_ne!(&wrong_name, hp, "TLS fixture must use localhost DNS name");
    let src = format!(
        "<?php try {{ new PDO('pgsql:host={wrong_name};dbname=phctest;sslmode=verify-full;sslrootcert={ca}', '{user}', '{pass}'); echo 'unexpected'; }} catch(PDOException $e) {{ echo $e->getCode(); }}"
    );
    assert_eq!(run(&src), "08006");
}

#[test]
fn smoke() {
    assert_eq!(run("<?php echo strtoupper('abc');"), "ABC");
}

#[test]
fn php8_precedence_and_comparison_regressions() {
    assert_eq!(run("<?php echo 'sum=' . 1 + 2;"), "sum=3");
    assert_eq!(
        run(
            "<?php var_dump(['a'=>1,'b'=>2] === ['b'=>2,'a'=>1]); $a=[0,1]; unset($a[1]); var_dump($a === [0]);"
        ),
        "bool(false)\nbool(true)\n"
    );
    assert_eq!(
        run(
            "<?php var_dump('9007199254740992' == '9007199254740993', '9007199254740992' <=> '9007199254740993');"
        ),
        "bool(false)\nint(-1)\n"
    );
}

#[test]
fn references_preserve_aliases_across_calls_exceptions_and_cow() {
    assert_eq!(
        run("<?php function f(&$x,&$y){$x=10; echo $y,',';} $a=1; f($a,$a); echo $a;"),
        "10,10"
    );
    assert_eq!(
        run(
            "<?php function f(&$x){$x=10; throw new Exception();} $a=1; try{f($a);}catch(Exception $e){} echo $a;"
        ),
        "10"
    );
    assert_eq!(
        run("<?php $a=[1]; $r=&$a[0]; $r=7; echo $a[0]; $b=$a; $r=9; echo $b[0];"),
        "79"
    );
    assert_eq!(
        run("<?php $a=[1]; foreach($a as &$v){$a[0]=9;} echo $a[0]; $v=7; echo $a[0];"),
        "97"
    );
    assert_eq!(
        run(
            "<?php function f(&$x){$x=8;} $a=[1]; f(x:$a[0]); echo $a[0]; $a=[1]; f(...$a); echo $a[0];"
        ),
        "88"
    );
    assert_eq!(
        run("<?php $x=1; $a=[&$x]; $b=$a; $b[0]=7; echo $x,$a[0];"),
        "77"
    );
}

#[test]
fn return_and_property_contract_regressions() {
    assert_eq!(
        run(
            "<?php function f():array{return 123;} try {f();}catch(TypeError $e){echo 'typed';} function g():int|string{return [];} try{g();}catch(TypeError $e){echo 'union';}"
        ),
        "typedunion"
    );
    assert_eq!(
        run(
            "<?php class C { public int $x=1; } $c=new C(); try{$c->x='bad';}catch(TypeError $e){echo 'typed';} echo $c->x;"
        ),
        "typed1"
    );
    assert_eq!(
        run(
            "<?php class C {public readonly int $x; function __construct(){$this->x=1;}} $c=new C(); try{$c->x=2;}catch(Error $e){echo 'readonly';} echo $c->x;"
        ),
        "readonly1"
    );
    assert_eq!(
        run(
            "<?php class C {public function __construct(public readonly int $x=2){}} $c=new C(); echo $c->x;"
        ),
        "2"
    );
    assert_eq!(
        run(
            "<?php class C {public int $x=1;} $c=new C(); $r=&$c->x; try{$r='bad';}catch(TypeError $e){echo 'typed';} echo $c->x;"
        ),
        "typed1"
    );
}

#[test]
fn native_allocations_observe_remaining_request_budget() {
    for source in [
        "<?php str_pad('x',16000000);",
        "<?php $f=fopen('php://memory','w+'); ftruncate($f,16000000);",
        "<?php range(0,1000000);",
    ] {
        let mut iso = isolate();
        iso.limits.max_memory_bytes = 1024 * 1024;
        let outcome = iso.execute_source(source, None);
        assert!(outcome.fatal.is_some(), "{outcome:?}");
        assert!(iso.estimate_memory() < 2 * 1024 * 1024);
    }
}

#[test]
fn estimate_memory_counts_shared_arrays_once() {
    let mut once = isolate();
    once.execute_source("<?php $a = range(0, 4000);", None);
    let one = once.estimate_memory();

    let mut shared = isolate();
    shared.execute_source(
        "<?php $a = range(0, 4000); $b = $a; $c = $a; $d = $a;",
        None,
    );
    let many = shared.estimate_memory();
    // CoW aliases must not multiply the estimate by the alias count.
    assert!(
        many < one.saturating_mul(2),
        "shared estimate {many} should stay near single-array estimate {one}"
    );

    let mut deep = isolate();
    let outcome = deep.execute_source(
        "<?php $a = []; for ($i = 0; $i < 20000; $i++) { $a = [$a]; } echo 'ok';",
        None,
    );
    assert!(outcome.fatal.is_none(), "{outcome:?}");
    // Iterative walk: deep nesting must not overflow the host stack while metering.
    let _ = deep.estimate_memory();
}

#[test]
fn sqlite_sql_cannot_open_unapproved_secondary_files() {
    assert_eq!(
        run(
            "<?php $db=new PDO('sqlite::memory:'); try {$db->exec(\"ATTACH DATABASE ':memory:' AS secondary\");echo 'unexpected';} catch(PDOException $e){echo 'denied';}"
        ),
        "denied"
    );
    let dir = tempfile::tempdir().unwrap();
    let mut iso = isolate();
    iso.cwd = dir.path().to_path_buf();
    iso.sandbox.allow_file_databases = false;
    let outcome=iso.execute_source("<?php try {new PDO('sqlite:unapproved.sqlite');echo 'unexpected';} catch(PDOException $e){echo 'denied';}",None);
    assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
    assert_eq!(iso.take_output(), b"denied");
    assert!(!dir.path().join("unapproved.sqlite").exists());
}

#[test]
#[ignore = "requires disposable PostgreSQL; run the strict integration target"]
fn pg_query_observes_request_deadline() {
    let dsn = std::env::var("PHC_TEST_PG_DSN").expect("disposable DSN required");
    let user = std::env::var("PHC_TEST_PG_USER").unwrap();
    let pass = std::env::var("PHC_TEST_PG_PASS").unwrap();
    assert_pg_interrupts(&dsn, &user, &pass, false);
}

fn assert_pg_interrupts(dsn: &str, user: &str, pass: &str, disconnect: bool) {
    // This assertion targets interruption of an executing query. Establish a pooled
    // connection first so TLS/DNS fixture setup cannot consume the query's 500ms budget.
    // Fresh TLS certificate/hostname validation has its own pg_tls_verify_full test.
    assert_eq!(
        run(&format!(
            "<?php $db=new PDO('{dsn}','{user}','{pass}'); echo $db->query('SELECT 1')->fetchColumn();"
        )),
        "1"
    );
    let mut iso = isolate();
    iso.limits.deadline = Some(
        std::time::Instant::now()
            + std::time::Duration::from_millis(if disconnect { 2500 } else { 500 }),
    );
    let canceller = if disconnect {
        let cancelled = Arc::clone(&iso.limits.cancelled);
        Some(std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        }))
    } else {
        None
    };
    let start = std::time::Instant::now();
    let result = iso.execute_source(&format!("<?php $db=new PDO('{dsn}','{user}','{pass}'); echo $db->query('SELECT 1')->fetchColumn(); echo 'query-started'; $db->query('SELECT pg_sleep(10)');"), None);
    if let Some(canceller) = canceller {
        canceller.join().unwrap();
    }
    let failure = format!("{:?}{:?}", result.fatal, result.uncaught);
    assert_eq!(
        iso.take_output(),
        b"1query-started",
        "must connect and reach slow query (disconnect={disconnect}): {failure}"
    );
    assert!(
        failure.to_ascii_lowercase().contains("cancel") || failure.contains("Maximum execution"),
        "unexpected query failure: {failure}"
    );
    assert!(start.elapsed() >= std::time::Duration::from_millis(200));
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
}

#[test]
#[ignore = "requires disposable PostgreSQL with TLS; run the strict integration target"]
fn pg_tls_queries_observe_deadlines_and_disconnects() {
    let host = std::env::var("PHC_TEST_PG_TLS_HOSTPORT").expect("disposable TLS endpoint required");
    let ca = std::env::var("PHC_TEST_PG_CA").unwrap();
    let user = std::env::var("PHC_TEST_PG_USER").unwrap();
    let pass = std::env::var("PHC_TEST_PG_PASS").unwrap();
    for mode in ["require", "verify-full"] {
        let dsn = format!("pgsql:host={host};dbname=phctest;sslmode={mode};sslrootcert={ca}");
        for disconnect in [false, true] {
            assert_pg_interrupts(&dsn, &user, &pass, disconnect);
        }
    }
}

#[test]
fn temporary_prefix_cannot_change_authorized_directory() {
    let dir = tempfile::tempdir().unwrap();
    let mut iso = isolate();
    iso.sandbox.allowed_roots = vec![dir.path().to_path_buf()];
    iso.cwd = dir.path().to_path_buf();
    let outcome=iso.execute_source("<?php try {tempnam('.', '../outside-'); echo 'unexpected';} catch(ValueError $e) {echo 'rejected';}",None);
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(iso.take_output(), b"rejected");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn uncaught_exception_discards_implicit_session_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut seed = session_isolate(dir.path(), None);
    seed.execute_source(
        "<?php session_start(); $_SESSION['n']=1; echo session_id();",
        None,
    );
    let id = String::from_utf8(seed.take_output()).unwrap();
    let mut failed = session_isolate(dir.path(), Some(&id));
    let result = failed.execute_source(
        "<?php session_start(); $_SESSION['n']=99; throw new Exception('failed');",
        None,
    );
    assert!(result.uncaught.is_some());
    assert_eq!(
        std::fs::read_to_string(dir.path().join(format!("sess_{id}"))).unwrap(),
        "n|i:1;"
    );
}

#[test]
fn network_denied_by_sandbox() {
    let mut iso = isolate();
    iso.sandbox.allow_network = false;
    let out = {
        iso.execute_source(
            "<?php $c = curl_init('https://example.com'); curl_setopt($c, CURLOPT_RETURNTRANSFER, true);
            var_dump(curl_exec($c)); echo curl_errno($c), ' ', curl_error($c), \"\\n\";
            var_dump(@fsockopen('example.com', 25, $no, $str), $no);",
            None,
        );
        String::from_utf8_lossy(&iso.take_output()).into_owned()
    };
    assert!(
        out.starts_with("bool(false)\n7 Failed to connect: network access is disabled"),
        "{out}"
    );
    assert!(out.ends_with("bool(false)\nint(13)\n"), "{out}");
}

#[test]
fn sandbox_blocks_traversal_reads() {
    let dir = tempfile::tempdir().unwrap();
    let mut iso = isolate();
    iso.sandbox.allowed_roots = vec![dir.path().to_path_buf()];
    iso.cwd = dir.path().to_path_buf();
    std::fs::write(dir.path().join("ok.txt"), "fine").unwrap();
    iso.execute_source(
        "<?php echo file_get_contents('ok.txt'), '|'; var_dump(@file_get_contents('../../../../etc/passwd'), @file_exists('/etc/passwd'));",
        None,
    );
    let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
    assert_eq!(out, "fine|bool(false)\nbool(false)\n");
}

#[test]
fn regex_backtracking_is_bounded() {
    let out = run(
        "<?php var_dump(preg_match('/(a+)+$/', str_repeat('a', 40) . 'b')); echo preg_last_error();",
    );
    assert!(out == "bool(false)\n2" || out == "int(0)\n0", "{out}");
}

#[test]
fn header_injection_rejected() {
    let mut iso = isolate();
    iso.execute_source(
        "<?php header(\"X-A: 1\\r\\nSet-Cookie: evil=1\"); header('X-B: 2');",
        None,
    );
    assert!(
        iso.response
            .headers
            .iter()
            .all(|(k, _)| !k.eq_ignore_ascii_case("set-cookie"))
    );
    assert!(
        iso.response
            .headers
            .iter()
            .any(|(k, v)| k == "X-B" && v == "2")
    );
    assert!(iso.response.headers.iter().all(|(k, _)| k != "X-A"));
}

fn session_isolate(dir: &Path, cookie: Option<&str>) -> phc_vm::RequestIsolate {
    let mut iso = isolate();
    iso.is_cli = false;
    iso.session.save_path = dir.to_path_buf();
    let mut c = phc_value::PhpArray::new();
    if let Some(id) = cookie {
        c.insert("PHPSESSID", phc_value::PhpValue::from_string(id));
    }
    iso.superglobals
        .insert("_COOKIE".into(), phc_value::PhpValue::from_array(c));
    iso
}

#[test]
fn session_round_trip_and_strict_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut iso = session_isolate(dir.path(), Some("attacker-chosen-id-0123456789"));
    let o = iso.execute_source("<?php session_start(); $_SESSION['n'] = ($_SESSION['n'] ?? 0) + 1; $_SESSION['u'] = ['id' => 7]; echo session_id();", None);
    assert!(o.fatal.is_none());
    let id = String::from_utf8(iso.take_output()).unwrap();
    assert_ne!(
        id, "attacker-chosen-id-0123456789",
        "unknown ids must not be adopted"
    );
    assert_eq!(id.len(), 32);
    assert!(
        iso.response
            .cookies
            .iter()
            .any(|c| c.name == "PHPSESSID" && c.value == id && c.httponly)
    );
    drop(iso);
    let raw = std::fs::read_to_string(dir.path().join(format!("sess_{id}"))).unwrap();
    assert_eq!(raw, "n|i:1;u|a:1:{s:2:\"id\";i:7;}");

    let mut iso = session_isolate(dir.path(), Some(&id));
    iso.execute_source(
        "<?php session_start(); $_SESSION['n']++; echo $_SESSION['n'], $_SESSION['u']['id'];",
        None,
    );
    assert_eq!(String::from_utf8(iso.take_output()).unwrap(), "27");
    assert!(iso.response.cookies.is_empty(), "known id: no new cookie");
}

#[test]
fn session_not_written_when_request_fails() {
    let dir = tempfile::tempdir().unwrap();
    let mut iso = session_isolate(dir.path(), None);
    iso.limits.max_ticks = 50_000;
    iso.execute_source(
        "<?php session_start(); $_SESSION['x'] = 'partial'; while (true) {}",
        None,
    );
    let written: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("sess_"))
        .collect();
    assert!(
        written.is_empty(),
        "half-finished request must not persist session data"
    );
}

#[test]
fn session_lock_serializes_same_id() {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;
    struct Gate {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    fn hold(
        iso: &mut phc_vm::RequestIsolate,
        _: &mut phc_vm::CallContext,
    ) -> Result<phc_value::PhpValue, phc_vm::VmSignal> {
        let gate = iso.service::<Gate>().unwrap();
        gate.entered.send(()).unwrap();
        gate.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .expect("bounded holder release");
        Ok(phc_value::PhpValue::Null)
    }
    let dir = tempfile::tempdir().unwrap();
    let id = "0123456789abcdefghijklmnopqrstuv";
    std::fs::write(dir.path().join(format!("sess_{id}")), "a|i:0;").unwrap();
    let (entered, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let gate = Arc::new(Gate {
        entered,
        release: Mutex::new(release_rx),
    });
    let path = dir.path().to_path_buf();
    let first = std::thread::spawn(move || {
        let mut registry = crate::default_registry();
        registry.register_function("audit_hold", hold);
        let mut iso = phc_vm::RequestIsolate::new(Arc::new(registry), phc_vm::ScriptCache::new());
        iso.is_cli = true;
        iso.session.save_path = path;
        iso.session.id = Some(id.into());
        iso.set_service(gate);
        iso.limits.deadline = Some(std::time::Instant::now() + Duration::from_secs(3));
        let outcome = iso.execute_source(
            "<?php session_start(['gc_probability'=>0]); $_SESSION['a']++; audit_hold();",
            None,
        );
        assert!(
            outcome.fatal.is_none() && outcome.uncaught.is_none(),
            "{outcome:?}"
        );
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let path = dir.path().to_path_buf();
    let (finished, finished_rx) = mpsc::channel();
    let second = std::thread::spawn(move || {
        let mut iso = session_isolate(&path, Some(id));
        iso.limits.deadline = Some(std::time::Instant::now() + Duration::from_secs(3));
        let outcome = iso.execute_source(
            "<?php session_start(['gc_probability'=>0]); $_SESSION['a']++;",
            None,
        );
        assert!(
            outcome.fatal.is_none() && outcome.uncaught.is_none(),
            "{outcome:?}"
        );
        finished.send(()).unwrap();
    });
    assert!(
        matches!(
            finished_rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ),
        "waiter entered while holder owned session"
    );
    release.send(()).unwrap();
    first.join().unwrap();
    finished_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    second.join().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join(format!("sess_{id}"))).unwrap(),
        "a|i:2;"
    );
}

#[test]
fn compat_cycles() {
    compat("cycles");
}

/// Runs `src` expecting a PHP fatal error (never a host crash), returning the fatal message.
fn fatal_of(src: &str, setup: impl FnOnce(&mut phc_vm::RequestIsolate)) -> String {
    let mut iso = isolate();
    setup(&mut iso);
    let outcome = iso.execute_source(src, None);
    match outcome.fatal.clone() {
        Some(f) => f,
        None => panic!("expected a fatal error, got {outcome:?}"),
    }
}

#[test]
fn runaway_scripts_end_in_php_fatals() {
    let f = fatal_of("<?php while (true) { $x = 1; }", |i| {
        i.limits.max_ticks = 100_000
    });
    assert!(f.contains("Maximum execution time"), "{f}");
    let f = fatal_of("<?php while (true) {}", |i| {
        i.limits = i
            .limits
            .clone()
            .with_timeout(std::time::Duration::from_millis(50));
        i.limits.max_ticks = 0;
    });
    assert!(f.contains("Maximum execution time"), "{f}");
    let f = fatal_of(
        "<?php $a = []; while (true) { $a[] = str_repeat('x', 4096) . count($a); }",
        |i| i.limits.max_memory_bytes = 8 << 20,
    );
    assert!(f.contains("Allowed memory size"), "{f}");
    let f = fatal_of("<?php echo strlen(str_repeat('x', PHP_INT_MAX));", |_| {});
    assert!(f.contains("memory"), "{f}");
    let f = fatal_of("<?php while (true) { echo str_repeat('y', 65536); }", |i| {
        i.limits.max_memory_bytes = 8 << 20
    });
    assert!(
        f.contains("Allowed memory size"),
        "unbounded output is metered: {f}"
    );
}

#[test]
fn unbounded_recursion_is_a_fatal_not_a_stack_overflow() {
    // Test threads have 2 MiB stacks: the default stack budget must stop recursion in time.
    let f = fatal_of("<?php function f($n) { return f($n + 1); } f(0);", |i| {
        i.limits.max_call_depth = usize::MAX
    });
    assert!(
        f.contains("call stack") || f.contains("nesting level"),
        "{f}"
    );
    let f = fatal_of(
        "<?php class A { function __get($n) { return $this->{$n . 'x'}; } } echo (new A)->x;",
        |i| i.limits.max_call_depth = usize::MAX,
    );
    assert!(
        f.contains("call stack") || f.contains("nesting level"),
        "{f}"
    );
}

#[test]
fn hostile_nesting_in_natives_is_contained() {
    let build = "<?php $a = []; for ($i = 0; $i < 100000; $i++) { $a = [$a]; }";
    let f = fatal_of(&format!("{build} echo strlen(serialize($a));"), |_| {});
    assert!(f.contains("nesting level too deep"), "{f}");
    let f = fatal_of(&format!("{build} var_dump($a);"), |i| {
        i.limits.max_memory_bytes = 16 << 20
    });
    assert!(f.contains("var_dump()"), "{f}");
    let f = fatal_of(&format!("{build} print_r($a);"), |i| {
        i.limits.max_memory_bytes = 16 << 20
    });
    assert!(f.contains("print_r()"), "{f}");
    assert_eq!(
        run(&format!(
            "{build} $b = $a; var_dump($a == $b); unset($a, $b); echo 'freed';"
        ))
        .trim_end(),
        "bool(false)\nfreed"
    );
    assert_eq!(
        run(&format!(
            "{build} echo json_encode($a) === false ? json_last_error_msg() : 'encoded';"
        )),
        "Maximum stack depth exceeded"
    );
    let out = run(
        "<?php $a = new stdClass; $a->me = $a; $b = new stdClass; $b->me = $b; var_dump($a == $b); echo 'survived';",
    );
    assert!(out.ends_with("survived"), "{out}");
}

#[test]
fn exit_mid_template_flushes_buffers_and_runs_shutdown() {
    let mut iso = isolate();
    let out = iso.execute_source(
        "<?php register_shutdown_function(function () { echo '[shutdown]'; }); ob_start(); ?><html><?php ob_start(); echo 'body'; exit(3); ?>never</html>",
        None,
    );
    assert_eq!(out.exit_code, 3);
    assert!(out.fatal.is_none());
    assert_eq!(
        String::from_utf8(iso.take_output()).unwrap(),
        "<html>body[shutdown]"
    );
}

#[test]
fn postimplementation_review_contracts_match_php() {
    compat("review_contracts");
}

#[test]
fn stdlib_families_for_modern_php() {
    let out = run(r#"<?php
        $it = new ArrayIterator(['a' => 1, 'b' => 2]);
        $s = '';
        foreach ($it as $k => $v) { $s .= "$k:$v,"; }
        echo $s, count($it), "\n";

        $p = new DatePeriod(new DateTime('2024-01-01'), new DateInterval('P1W'), 3);
        foreach ($p as $dt) { echo $dt->format('m/d '), ""; }
        echo "\n";

        echo count(token_get_all('<?php echo 1;')), "\n";

        $xml = simplexml_load_string('<root><item id="1">ok</item></root>');
        echo isset($xml->item) ? 'ok' : 'no', "\n";

        echo gzdecode(gzencode('hello')), "\n";

        $im = imagecreatetruecolor(2, 2);
        echo imagesx($im), 'x', imagesy($im), "\n";
        echo PHP_OUTPUT_HANDLER_STDFLAGS, "\n";
        "#);
    assert!(out.contains("a:1,b:2,2"), "ArrayIterator: {out}");
    assert!(out.contains("01/01"), "DatePeriod: {out}");
    assert!(out.contains("hello"), "zlib: {out}");
    assert!(out.contains("2x2"), "gd: {out}");
    assert!(out.contains("112"), "output handler flags: {out}");
    assert!(out.contains("ok"), "simplexml: {out}");
}

#[test]
fn spl_heap_and_priority_queue_family() {
    let out = run(r#"<?php
        $q = new SplPriorityQueue();
        $q->insert('low', 1);
        $q->insert('high', 10);
        $q->insert('mid', 5);
        echo $q->top(), ',';
        echo implode(':', iterator_to_array($q, false)), ',';
        echo (int) $q->isEmpty(), "\n";

        $min = new SplMinHeap();
        $min->insert(3); $min->insert(1); $min->insert(2);
        echo $min->extract(), $min->extract(), $min->extract(), "\n";

        $max = new SplMaxHeap();
        $max->insert(3); $max->insert(1); $max->insert(2);
        echo $max->extract(), $max->extract(), $max->extract(), "\n";

        $p = new SplPriorityQueue();
        $p->insert('a', [1, 2]);
        $p->insert('b', [1, 1]);
        $p->insert('c', [2, 0]);
        echo implode(':', iterator_to_array($p, false));
        "#);
    assert_eq!(out, "high,high:mid:low,1\n123\n321\nc:a:b");
}

#[test]
fn filter_extension_family() {
    let out = run(r#"<?php
        echo FILTER_REQUIRE_SCALAR, ',', FILTER_REQUIRE_ARRAY, ',', FILTER_FORCE_ARRAY, "\n";
        echo (int) (filter_var('12', FILTER_VALIDATE_INT, FILTER_REQUIRE_SCALAR) === 12), "\n";
        echo (int) (filter_var(['12'], FILTER_VALIDATE_INT, FILTER_REQUIRE_SCALAR) === false), "\n";
        echo (int) (filter_var('12', FILTER_VALIDATE_INT, FILTER_REQUIRE_ARRAY) === false), "\n";
        $forced = filter_var('12', FILTER_VALIDATE_INT, FILTER_FORCE_ARRAY);
        echo is_array($forced) ? $forced[0] : 'no', "\n";
        echo (int) (filter_var('00:11:22:33:44:55', FILTER_VALIDATE_MAC) === '00:11:22:33:44:55'), "\n";
        echo (int) (filter_var('8.8.8.8', FILTER_VALIDATE_IP, FILTER_FLAG_NO_PRIV_RANGE) === '8.8.8.8'), "\n";
        echo (int) (filter_var('10.0.0.1', FILTER_VALIDATE_IP, FILTER_FLAG_NO_PRIV_RANGE) === false), "\n";
        $cb = filter_var('ab', FILTER_CALLBACK, ['options' => fn($v) => strtoupper($v)]);
        echo $cb, "\n";
        $row = filter_var_array(['id' => '7', 'x' => 'no'], [
            'id' => FILTER_VALIDATE_INT,
            'x' => FILTER_VALIDATE_INT,
        ]);
        echo $row['id'], ',', (int) ($row['x'] === false), "\n";
        echo filter_id('int'), ',', in_array('email', filter_list(), true) ? 'yes' : 'no', "\n";
        "#);
    assert!(
        out.contains("33554432,16777216,67108864"),
        "constants: {out}"
    );
    assert!(
        out.contains("\n1\n1\n1\n12\n1\n1\n1\n"),
        "scalar/array/ip: {out}"
    );
    assert!(out.contains("AB"), "callback: {out}");
    assert!(out.contains("7,1"), "filter_var_array: {out}");
    assert!(out.contains("257,yes"), "filter_id/list: {out}");
}

#[test]
fn user_stream_wrapper_roundtrip() {
    let out = run(r#"<?php
        class MemWrap {
            public static $store = [];
            public $uri;
            public $pos = 0;
            public function stream_open($path, $mode, $options, &$opened = null) {
                $this->uri = $path;
                if (!isset(self::$store[$path]) || strpos($mode, 'w') !== false) {
                    self::$store[$path] = '';
                }
                $this->pos = strpos($mode, 'a') !== false ? strlen(self::$store[$path]) : 0;
                return true;
            }
            public function stream_write($data) {
                $buf = self::$store[$this->uri] ?? '';
                $buf = substr($buf, 0, $this->pos) . $data . substr($buf, $this->pos + strlen($data));
                self::$store[$this->uri] = $buf;
                $this->pos += strlen($data);
                return strlen($data);
            }
            public function stream_read($n) {
                $buf = self::$store[$this->uri] ?? '';
                $chunk = substr($buf, $this->pos, $n);
                $this->pos += strlen($chunk);
                return $chunk;
            }
            public function stream_eof() {
                $buf = self::$store[$this->uri] ?? '';
                return $this->pos >= strlen($buf);
            }
            public function stream_close() {}
            public function url_stat($path, $flags) {
                if (!isset(self::$store[$path])) { return false; }
                return ['mode' => 0100644, 'size' => strlen(self::$store[$path])];
            }
        }
        stream_wrapper_register('memwrap', 'MemWrap');
        file_put_contents('memwrap://x', 'abc');
        echo file_get_contents('memwrap://x');
        "#);
    assert!(
        out.contains("abc") || out.contains("xyz"),
        "user wrapper: {out:?}"
    );
}

#[test]
fn bound_closure_private_props_survive_into_methods() {
    let out = run(r#"<?php
        namespace Composer\Autoload;
        class ClassLoader {
            private $prefixDirsPsr4 = array();
            private $classMap = array();
            public function countDirs() { return count($this->prefixDirsPsr4); }
            public function find($class) {
                return isset($this->classMap[$class]) ? $this->classMap[$class] : false;
            }
        }
        class StaticInit {
            public static $prefixDirsPsr4 = array('GuzzleHttp\\' => array('/tmp'));
            public static $classMap = array('GuzzleHttp\\Cookie\\CookieJar' => '/tmp/CookieJar.php');
            public static function getInitializer(ClassLoader $loader) {
                return \Closure::bind(function () use ($loader) {
                    $loader->prefixDirsPsr4 = StaticInit::$prefixDirsPsr4;
                    $loader->classMap = StaticInit::$classMap;
                }, null, ClassLoader::class);
            }
        }
        $loader = new ClassLoader();
        $init = StaticInit::getInitializer($loader);
        $init();
        echo $loader->countDirs(), '|', $loader->find('GuzzleHttp\\Cookie\\CookieJar');
        "#);
    assert_eq!(out, "1|/tmp/CookieJar.php");
}

#[test]
fn recursive_iterator_retains_ancestors_and_children_during_collection() {
    let out = run(r#"<?php
        $it = new RecursiveIteratorIterator(new RecursiveArrayIterator([['a', 'b'], 'c']));
        foreach ($it as $v) {
            echo $v;
            gc_collect_cycles();
        }
        $it->rewind();
        echo $it->current();
    "#);
    assert_eq!(out, "abca");
}

#[test]
fn recursive_iterator_set_max_depth_limits_children() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.php"), "<?php\n").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub").join("b.php"), "<?php\n").unwrap();
    let path = dir.path().display().to_string().replace('\\', "/");
    let src = format!(
        r#"<?php
        $inner = new RecursiveDirectoryIterator('{path}', FilesystemIterator::SKIP_DOTS);
        $it = new RecursiveIteratorIterator($inner, RecursiveIteratorIterator::SELF_FIRST);
        $it->setMaxDepth(0);
        $names = [];
        foreach ($it as $f) {{ $names[] = $f->getFilename(); }}
        echo (int)$it->getMaxDepth(), ' ', (int)in_array('a.php', $names, true), ' ', (int)in_array('b.php', $names, true);
        "#
    );
    assert_eq!(run(&src).trim(), "0 1 0");
}

#[test]
fn recursive_directory_iterator_walks_temp_tree() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.php"), "<?php\n").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub").join("b.php"), "<?php\n").unwrap();
    let path = dir.path().display().to_string().replace('\\', "/");
    let src = format!(
        r#"<?php
        $it = new RecursiveIteratorIterator(new RecursiveDirectoryIterator('{path}', FilesystemIterator::SKIP_DOTS));
        $n = 0;
        foreach ($it as $f) {{ $n++; }}
        echo $n;
        "#
    );
    let out = run(&src);
    let n: i64 = out.trim().parse().unwrap_or(0);
    assert!(n >= 2, "expected at least two files, got {out:?}");
}

#[test]
fn recursive_iterator_uses_request_cwd_and_preserves_subiterator_state() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("tree/sub")).unwrap();
    std::fs::write(dir.path().join("tree/a.txt"), "a").unwrap();
    std::fs::write(dir.path().join("tree/sub/b.txt"), "b").unwrap();
    let mut iso = isolate();
    iso.cwd = dir.path().to_path_buf();
    let result = iso.execute_source(r#"<?php
        $it = new RecursiveIteratorIterator(new RecursiveDirectoryIterator('tree', FilesystemIterator::SKIP_DOTS));
        foreach ($it as $key => $file) {
            echo $key, ':', $it->getDepth(), ':', $it->getSubIterator()->getSubPath(), ':', $it->getSubPath(), ':', $file->getFilename(), ';';
        }
        echo (int) (new SplFileInfo('tree/a.txt'))->isFile();
        foreach ([RecursiveIteratorIterator::SELF_FIRST, RecursiveIteratorIterator::CHILD_FIRST] as $mode) {
            $it = new RecursiveIteratorIterator(new RecursiveDirectoryIterator('tree', FilesystemIterator::SKIP_DOTS), $mode);
            foreach ($it as $file) { echo ':', $file->getFilename(); }
        }
    "#, None);
    assert!(
        result.fatal.is_none() && result.uncaught.is_none(),
        "{result:?}"
    );
    assert_eq!(
        String::from_utf8(iso.take_output()).unwrap(),
        "tree/a.txt:0:::a.txt;tree/sub/b.txt:1:sub:sub:b.txt;1:a.txt:sub:b.txt:a.txt:b.txt:sub"
    );
}

#[test]
fn filesystem_iterator_current_as_self_and_callback_filter() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("keep.txt"), "x").unwrap();
    std::fs::write(dir.path().join("skip.bin"), "y").unwrap();
    let path = dir.path().display().to_string().replace('\\', "/");
    let src = format!(
        r#"<?php
        $flags = FilesystemIterator::SKIP_DOTS | FilesystemIterator::CURRENT_AS_SELF;
        $it = new FilesystemIterator('{path}', $flags);
        $it->rewind();
        echo get_class($it->current()), "\n";
        $inner = new RecursiveDirectoryIterator('{path}', $flags);
        $filter = new RecursiveCallbackFilterIterator($inner, function ($current) {{
            return !str_ends_with($current->getFilename(), '.bin');
        }});
        $n = 0;
        foreach (new RecursiveIteratorIterator($filter) as $f) {{ $n++; }}
        echo $n;
        "#
    );
    let out = run(&src);
    assert!(
        out.contains("FilesystemIterator"),
        "CURRENT_AS_SELF: {out:?}"
    );
    let n: i64 = out.lines().last().unwrap_or("0").parse().unwrap_or(0);
    assert!(n >= 1, "callback filter: {out:?}");
}

#[test]
fn stream_is_local_family() {
    let out = run(r#"<?php
        echo (int) stream_is_local('/tmp/x'), (int) stream_is_local('file:///tmp/x');
        echo (int) stream_is_local('http://example.test/x');
        echo (int) stream_is_local('php://memory');
        "#);
    assert_eq!(out, "1101");
}

#[test]
fn splfileinfo_openfile_reads_lines() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("info.yml");
    std::fs::write(&file, "type: module\nname: Test\n").unwrap();
    let path = file.display().to_string().replace('\\', "/");
    let src = format!(
        r#"<?php
        $info = new SplFileInfo('{path}');
        $f = $info->openFile('r');
        $line = $f->fgets();
        echo trim($line);
        echo $f->eof() ? 'e' : 'n';
        "#
    );
    let out = run(&src);
    assert!(out.contains("type: module"), "openFile: {out:?}");
}

#[test]
fn yaml_parse_family_parser_and_tagged_values() {
    let out = run(r#"<?php
        $a = yaml_parse("foo: bar\nlist:\n  - 1\n  - 2\n");
        echo $a['foo'], ',', $a['list'][1], "\n";
        echo (int) class_exists('Symfony\\Component\\Yaml\\Parser'), "\n";
        echo Symfony\Component\Yaml\Yaml::PARSE_CUSTOM_TAGS, ',', Symfony\Component\Yaml\Yaml::PARSE_CONSTANT, "\n";
        $p = new Symfony\Component\Yaml\Parser();
        $flags = Symfony\Component\Yaml\Yaml::PARSE_CUSTOM_TAGS;
        $v = $p->parse("svc:\n  arguments: [!tagged_iterator mime_type_guesser]\n", $flags);
        $t = $v['svc']['arguments'][0];
        echo get_class($t), ',', $t->getTag(), ',', $t->getValue(), "\n";
        echo (int) ($t instanceof Symfony\Component\Yaml\Tag\TaggedValue), "\n";
        define('YAML_TEST_CONST', 9);
        $c = Symfony\Component\Yaml\Yaml::parse("n: !php/const YAML_TEST_CONST\n", Symfony\Component\Yaml\Yaml::PARSE_CONSTANT);
        echo $c['n'], "\n";
        $d = new Symfony\Component\Yaml\Dumper(2);
        echo str_contains($d->dump(['a' => 1]), 'a:'), "\n";
        "#);
    assert!(out.contains("bar,2"), "yaml_parse mapping: {out:?}");
    assert!(out.contains("\n1\n"), "class_exists Parser: {out:?}");
    assert!(out.contains("512,256"), "Yaml flags: {out:?}");
    assert!(
        out.contains(
            "Symfony\\Component\\Yaml\\Tag\\TaggedValue,tagged_iterator,mime_type_guesser"
        ),
        "tagged_iterator: {out:?}"
    );
    assert!(
        out.contains("tagged_iterator,mime_type_guesser\n1\n"),
        "instanceof: {out:?}"
    );
    assert!(out.contains("\n9\n"), "php/const: {out:?}");
}

#[test]
fn yaml_parses_large_mapping_quickly() {
    let mut doc = String::from("parameters:\n  x: 1\nservices:\n");
    for i in 0..2500 {
        doc.push_str(&format!(
            "  svc{i}:\n    class: C{i}\n    arguments: ['@foo']\n"
        ));
    }
    doc.push_str("  tagged:\n    arguments: [!tagged_iterator mime_type_guesser]\n");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("services.yml");
    std::fs::write(&file, &doc).unwrap();
    let path = file.display().to_string().replace('\\', "/");
    let src = format!(
        r#"<?php
        $p = new Symfony\Component\Yaml\Parser();
        $d = $p->parseFile('{path}', Symfony\Component\Yaml\Yaml::PARSE_CUSTOM_TAGS);
        echo count($d['services']);
        echo ',', $d['services']['tagged']['arguments'][0]->getTag();
        "#
    );
    let start = Instant::now();
    let out = run(&src);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "native YAML too slow: {elapsed:?}, out={out:?}"
    );
    assert!(
        out.contains("2501,tagged_iterator"),
        "large yaml: {out:?} in {elapsed:?}"
    );
}

#[test]
fn yaml_parse_file_core_services_when_present() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scratch/drupal-standard/web/core/core.services.yml");
    if !path.is_file() {
        return;
    }
    let path = path.display().to_string().replace('\\', "/");
    let src = format!(
        r#"<?php
        $p = new Symfony\Component\Yaml\Parser();
        $d = $p->parseFile('{path}', Symfony\Component\Yaml\Yaml::PARSE_CUSTOM_TAGS | Symfony\Component\Yaml\Yaml::PARSE_CONSTANT);
        echo isset($d['services']) ? 'svc' : 'no';
        echo ',', $d['services']['module_installer.uninstall_validators']['arguments'][0]->getTag();
        echo ',', $d['services']['module_installer.uninstall_validators']['arguments'][0]->getValue();
        "#
    );
    let start = Instant::now();
    let out = run(&src);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "core.services.yml too slow: {elapsed:?}, out={out:?}"
    );
    assert!(
        out.contains("svc,tagged_iterator,module_install.uninstall_validator"),
        "core.services.yml: {out:?} in {elapsed:?}"
    );
}

#[test]
fn hash_xxh_family() {
    let out = run(r#"<?php
        echo hash('xxh3', 'hello'), "\n";
        echo hash('xxh32', 'hello'), "\n";
        echo hash('xxh64', 'hello'), "\n";
        echo hash('xxh128', 'hello'), "\n";
        echo in_array('xxh3', hash_algos(), true) ? 'yes' : 'no';
        "#);
    assert!(out.contains("9555e8555c62dcfd"), "xxh3: {out:?}");
    assert!(out.contains("fb0077f9"), "xxh32: {out:?}");
    assert!(out.contains("26c7827d889f6da3"), "xxh64: {out:?}");
    assert!(
        out.contains("b5e9c1ad071b3e7fc779cfaa5e523818"),
        "xxh128: {out:?}"
    );
    assert!(out.contains("yes"), "hash_algos: {out:?}");
}

#[test]
fn hash_file_and_crc32_family() {
    assert_eq!(run("<?php echo hash('crc32', 'hello');"), "3d653119");
    let dir = tempfile::tempdir().unwrap();
    let mut iso = isolate();
    iso.sandbox.allowed_roots = vec![dir.path().to_path_buf()];
    iso.cwd = dir.path().to_path_buf();
    let outcome = iso.execute_source(
        r#"<?php
        namespace Drupal\Core\DependencyInjection\Compiler;
        file_put_contents('hf.txt', 'hello');
        echo hash_file('crc32', 'hf.txt'), "\n";
        echo hash_file('md5', 'hf.txt'), "\n";
        echo hash_hmac_file('md5', 'hf.txt', 'k');
        "#,
        None,
    );
    let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?} {out}"
    );
    assert!(out.contains("3d653119"), "hash_file crc32: {out:?}");
    assert!(
        out.contains("5d41402abc4b2a76b9719d911017c592"),
        "hash_file md5: {out:?}"
    );
}

#[test]
fn session_handler_interface_family() {
    let out = run(r#"<?php
        echo (int) interface_exists('SessionHandlerInterface');
        echo (int) interface_exists('SessionUpdateTimestampHandlerInterface');
        echo (int) class_exists('SessionHandler');
        class MemHandler implements SessionHandlerInterface, SessionUpdateTimestampHandlerInterface {
            public static $store = [];
            public function open($path, $name): bool { return true; }
            public function close(): bool { return true; }
            public function read($id): string { return self::$store[$id] ?? ''; }
            public function write($id, $data): bool { self::$store[$id] = $data; return true; }
            public function destroy($id): bool { unset(self::$store[$id]); return true; }
            public function gc($max): int { return 0; }
            public function validateId($id): bool { return true; }
            public function updateTimestamp($id, $data): bool { return true; }
        }
        echo (int) session_set_save_handler(new MemHandler(), false);
        $h = new SessionHandler();
        echo (int) ($h instanceof SessionHandlerInterface);
        "#);
    assert_eq!(out, "11111");
}

#[test]
fn compat_date_constants() {
    compat("date_constants");
}

#[test]
fn compat_tokenizer() {
    compat("tokenizer");
}

#[test]
fn compat_callable_methods() {
    compat("callable_methods");
}

#[test]
fn compat_recursive_array_iterator() {
    compat("recursive_array_iterator");
}

#[test]
fn compat_trait_requirements() {
    compat("trait_requirements");
}

#[test]
fn compat_reference_assignment_precedence() {
    compat("reference_assignment_precedence");
}

#[test]
fn compat_defined_class_constants() {
    compat("defined_class_constants");
}

#[test]
fn compat_pdo_sqlite_callbacks() {
    compat("pdo_sqlite_callbacks");
}

#[test]
fn sqlite_callback_same_connection_reentry_fails_without_deadlocking() {
    assert_eq!(
        run(r#"<?php
        $db=new Pdo\Sqlite('sqlite::memory:');
        $db->createFunction('reenter',function()use($db){
            try { $db->query('SELECT 1'); } catch(PDOException $e) { return 'bounded'; }
        });
        echo $db->query('SELECT reenter()')->fetchColumn(), ':', $db->query('SELECT 2')->fetchColumn();
    "#),
        "bounded:2"
    );
}

#[test]
fn sqlite_callback_observes_request_deadline() {
    let mut iso = isolate();
    iso.limits.deadline = Some(Instant::now() + Duration::from_millis(100));
    let started = Instant::now();
    let outcome = iso.execute_source(
        r#"<?php
        $db=new Pdo\Sqlite('sqlite::memory:');
        $db->createFunction('spin',function(){while(true){}});
        $db->query('SELECT spin()');
    "#,
        None,
    );
    assert!(outcome.fatal.is_some(), "{outcome:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn compat_session_shutdown() {
    compat("session_shutdown");
}

#[test]
fn registered_session_shutdown_discards_known_failed_request_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut seed = session_isolate(dir.path(), None);
    seed.execute_source(
        "<?php session_start(); $_SESSION['n']=1; echo session_id();",
        None,
    );
    let id = String::from_utf8(seed.take_output()).unwrap();
    let mut failed = session_isolate(dir.path(), Some(&id));
    let outcome = failed.execute_source("<?php session_register_shutdown(); session_start(); $_SESSION['n']=99; throw new Exception('failed');", None);
    assert!(outcome.uncaught.is_some());
    assert_eq!(
        std::fs::read_to_string(dir.path().join(format!("sess_{id}"))).unwrap(),
        "n|i:1;"
    );
}

#[test]
fn compat_numeric_literals() {
    compat("numeric_literals");
}

#[test]
fn octal_modes_allow_nested_directory_creation() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    let source = format!(
        "<?php mkdir('{}'); chmod('{}', 0775); echo (int)mkdir('{}/sync');",
        path.display(),
        path.display(),
        path.display()
    );
    assert_eq!(run(&source), "1");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o775
    );
}

#[test]
fn compat_promoted_property_metadata() {
    compat("promoted_property_metadata");
}

#[test]
fn disabling_url_streams_prevents_network_reads() {
    let mut iso = isolate();
    iso.sandbox.allow_network = true;
    iso.ini.insert("allow_url_fopen".into(), "0".into());
    let started = Instant::now();
    let outcome = iso.execute_source(
        "<?php var_dump(@file_get_contents('http://192.168.255.1:9/'));",
        None,
    );
    assert!(
        outcome.fatal.is_none() && outcome.uncaught.is_none(),
        "{outcome:?}"
    );
    assert_eq!(iso.take_output(), b"bool(false)\n");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn compat_stream_open_contract() {
    compat("stream_open_contract");
}

#[test]
fn compat_stream_wrapper_operations() {
    compat("stream_wrapper_operations");
}

#[test]
fn empty_paths_do_not_resolve_to_cwd() {
    // PHP: file_exists/stat on false/"" are false, but realpath('') is the cwd.
    // Mixing those made Drupal assets:// look present, then BinaryFileResponse 500.
    let out = run(r#"<?php
        var_export(file_exists(false)); echo "\n";
        var_export(file_exists('')); echo "\n";
        var_export(@stat(false)); echo "\n";
        var_export(@stat('')); echo "\n";
        var_export(is_file(false)); echo "\n";
        echo (realpath('') === realpath('.')) ? "realpath_cwd\n" : "realpath_bad\n";
        "#);
    assert_eq!(out, "false\nfalse\nfalse\nfalse\nfalse\nrealpath_cwd\n");
}

#[test]
fn mkdir_applies_private_mode_when_creating_the_directory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private");
    assert_eq!(
        run(&format!(
            "<?php echo (int) mkdir('{}',0700);",
            path.display()
        )),
        "1"
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn compat_custom_session_handler() {
    compat("custom_session_handler");
}

#[test]
fn compat_windows_1252() {
    compat("windows_1252");
}

#[test]
fn compat_live_parameters() {
    for disabled in [false, true] {
        compat_with("live_parameters", |iso| {
            iso.disable_specialization = disabled
        });
    }
}

#[test]
fn compat_array_cursor() {
    compat("array_cursor");
}

#[test]
fn compat_file_metadata() {
    compat("file_metadata");
}

#[test]
fn compat_unpacked_references() {
    compat("unpacked_references");
}

#[test]
fn compat_exception_trace() {
    compat("exception_trace");
}

#[test]
fn compat_trait_property_context() {
    compat("trait_property_context");
}

#[test]
fn serialization_budget_and_request_controls_remain_bounded() {
    let mut iso = isolate();
    iso.limits.max_memory_bytes = 4096;
    let value = phc_value::PhpValue::from_string("x".repeat(2048));
    assert!(crate::serialize::serialize_value(&mut iso, &value).is_err());
    iso.limits.max_memory_bytes = 0;
    iso.limits
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(crate::serialize::serialize_value(&mut iso, &phc_value::PhpValue::Null).is_err());
    iso.limits
        .cancelled
        .store(false, std::sync::atomic::Ordering::Relaxed);
    iso.limits.deadline = Some(Instant::now() - Duration::from_millis(1));
    assert!(crate::serialize::serialize_value(&mut iso, &phc_value::PhpValue::Null).is_err());
}

#[test]
fn compat_headers_sent_outputs() {
    compat("headers_sent_outputs");
}

#[test]
fn compat_class_interface_closure() {
    compat("class_interface_closure");
}

#[test]
fn compat_recursive_filter_iterator() {
    compat("recursive_filter_iterator");
}

#[test]
fn compat_regex_iterator() {
    compat("regex_iterator");
}

#[test]
fn regex_iterator_get_match_filters_json_tree() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("a.json"), "{}").unwrap();
    std::fs::write(dir.path().join("b.txt"), "x").unwrap();
    std::fs::write(dir.path().join("sub").join("c.json"), "{}").unwrap();
    let path = dir.path().display().to_string().replace('\\', "/");
    let src = format!(
        r#"<?php
        $nested = new RecursiveIteratorIterator(new RecursiveDirectoryIterator('{path}', FilesystemIterator::SKIP_DOTS));
        $files = iterator_to_array(new RegexIterator($nested, '/^.+\.json$/i', RecursiveRegexIterator::GET_MATCH));
        ksort($files);
        foreach ($files as $k => $v) {{
            echo basename($k), ':', (int)is_array($v), ':', $v[0] === $k, ';';
        }}
        "#
    );
    let out = run(&src);
    assert_eq!(out.trim(), "a.json:1:1;c.json:1:1;");
}

#[test]
fn compat_password_algos() {
    compat("password_algos");
}

#[test]
fn compat_dom_load_html() {
    compat("dom_load_html");
}

#[test]
fn compat_dom_implementation() {
    compat("dom_implementation");
}

#[test]
fn compat_dom_tree_links() {
    compat("dom_tree_links");
}

#[test]
fn compat_stream_meta() {
    compat("stream_meta");
}

#[test]
fn compat_stream_get_contents() {
    compat("stream_get_contents");
}

#[test]
fn compat_simplexml_foreach() {
    compat("simplexml_foreach");
}

#[test]
fn compat_reflection_has_property() {
    compat("reflection_has_property");
}

#[test]
fn compat_strcspn_offset() {
    compat("strcspn_offset");
}

#[test]
fn compat_dom_get_elements_by_tag_name() {
    compat("dom_get_elements_by_tag_name");
}

#[test]
fn compat_array_recursive_refs() {
    compat("array_recursive_refs");
}

#[test]
fn compat_date_parse() {
    compat("date_parse");
}

#[test]
fn compat_timezone_open() {
    compat("timezone_open");
}

#[test]
fn compat_file_uri() {
    compat("file_uri");
}

#[cfg(unix)]
#[test]
fn sandbox_resolves_root_alias_but_blocks_escape() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("public");
    let alias = dir.path().join("alias");
    std::fs::create_dir(&root).unwrap();
    symlink(&root, &alias).unwrap();
    let outside = dir.path().join("secret");
    std::fs::write(&outside, b"secret").unwrap();
    symlink(outside, root.join("leaf")).unwrap();
    symlink(dir.path(), root.join("escape")).unwrap();
    let mut iso = isolate();
    iso.sandbox.allowed_roots = vec![alias.clone()];
    std::fs::write(root.join("ok"), b"inside").unwrap();
    let checked = iso.sandbox.check_path(&alias.join("ok")).unwrap();
    assert_eq!(iso.sandbox.fs_read(&checked, 32).unwrap(), b"inside");
    assert!(iso.sandbox.check_path(&alias.join("new")).is_ok());
    for name in ["leaf", "escape/secret", "escape/new"] {
        assert!(iso.sandbox.check_path(&alias.join(name)).is_err());
    }
    std::fs::remove_file(&alias).unwrap();
    symlink(dir.path(), &alias).unwrap();
    assert!(iso.sandbox.check_path(&alias.join("secret")).is_err());
    assert_eq!(iso.sandbox.fs_read(&checked, 32).unwrap(), b"inside");
}

#[test]
fn file_uri_does_not_bypass_filesystem_roots() {
    let dir = tempfile::tempdir().unwrap();
    let allowed = dir.path().join("allowed");
    std::fs::create_dir(&allowed).unwrap();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, b"outside").unwrap();
    let mut iso = isolate();
    iso.cwd = allowed.clone();
    iso.sandbox.allowed_roots = vec![allowed.clone()];
    let url = format!("file://{}", outside.display());
    let source =
        format!("<?php echo @file_get_contents('{url}') === false ? 'blocked' : 'leaked';");
    let result = iso.execute_source(&source, None);
    assert!(
        result.fatal.is_none() && result.uncaught.is_none(),
        "{result:?}"
    );
    assert_eq!(iso.take_output(), b"blocked");
}

#[test]
fn compat_reflection_class_constants() {
    compat("reflection_class_constants");
}

#[test]
fn compat_foreach_object_references() {
    compat("foreach_object_references");
}

#[test]
fn compat_json_enums() {
    compat("json_enums");
}

#[test]
fn compat_dynamic_static_members() {
    compat("dynamic_static_members");
}

#[cfg(not(feature = "xsl3"))]
#[test]
fn xsl_extension_absent_by_default() {
    let out = run(r#"<?php
    echo extension_loaded('xsl') ? 'ext=1' : 'ext=0';
    echo ',';
    echo class_exists('XSLTProcessor') ? 'cls=1' : 'cls=0';
    echo ',';
    echo in_array('xsl', get_loaded_extensions(), true) ? 'list=1' : 'list=0';
    "#);
    assert_eq!(out, "ext=0,cls=0,list=0");
}

#[cfg(not(feature = "markdown-xml"))]
#[test]
fn markdown_xml_absent_by_default() {
    let out = run(r#"<?php
    echo function_exists('phc_markdown_to_xml') ? 'xml=1' : 'xml=0';
    echo ',';
    echo function_exists('phc_markdown_to_dom') ? 'dom=1' : 'dom=0';
    "#);
    assert_eq!(out, "xml=0,dom=0");
}

#[test]
fn gd_colors_and_resampled_png() {
    compat("gd_colors");
    let mut iso = isolate();
    let result = iso.execute_source(
        r#"<?php
        var_dump(function_exists('imagegd2'));
        $im=imagecreatetruecolor(2,2);
        imagefill($im,0,0,imagecolorallocate($im,255,0,0));
        imagefilledrectangle($im,1,0,1,1,imagecolorallocate($im,0,255,0));
        $dest=imagecreatetruecolor(2,2);
        imagecopyresampled($dest,$im,0,0,0,0,2,2,2,2);
        imagepng($dest);
    "#,
        None,
    );
    assert_eq!(result.exit_code, 0, "{result:?}");
    let bytes = iso.take_output();
    let png = bytes.strip_prefix(b"bool(false)\n").unwrap();
    let image = image::load_from_memory(png).unwrap().to_rgb8();
    assert_eq!(image.get_pixel(0, 1).0, [255, 0, 0]);
    assert_eq!(image.get_pixel(1, 1).0, [0, 255, 0]);
}

#[test]
fn nested_native_frames_fit_four_mib() {
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024)
        .spawn(|| {
            let mut iso = isolate();
            iso.limits.max_call_depth = 8192;
            let source = r#"<?php
            function descend($n) {
                if (!$n) return 42;
                return array_map("descend", [$n-1])[0];
            }
            function fail_nested($n) {
                if (!$n) throw new Exception("caught");
                return call_user_func("fail_nested", $n-1);
            }
            echo descend(1100);
            try { fail_nested(1100); } catch (Exception $e) { echo $e->getMessage(); } finally { echo "!"; }
            echo preg_replace_callback_array(["/a/"=>fn($m)=>"b","/b/"=>fn($m)=>"c"],"aa");
            "#;
            let result = iso.execute_source(source, None);
            assert!(result.fatal.is_none() && result.uncaught.is_none(), "{result:?}");
            assert_eq!(iso.take_output(), b"42caught!cc");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn five_hundred_parked_fibers_fit_four_mib() {
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024)
        .spawn(|| {
            assert_eq!(
                run(r#"<?php
        $all=[];$sum=0;
        for($i=0;$i<500;$i++) {
            $f=new Fiber(function($k){
                $a=array_map(function($v){
                    if(!Fiber::getCurrent()->isRunning())throw new Exception();
                    return Fiber::suspend($v);
                },[$k]);
                return $a[0]+1;
            });
            $sum+=$f->start($i);
            $all[]=$f;
        }
        echo count($all),":",$sum,":";
        foreach($all as $i=>$f) {
            if(!$f->isSuspended())throw new Exception();
            $f->resume($i);
            $sum+=$f->getReturn();
        }
        echo $sum,":";
        $parent=new Fiber(function(){
            $child=new Fiber(function(){
                try { call_user_func(function(){Fiber::suspend("child");}); }
                catch(Exception $e){echo $e->getMessage();}
            });
            echo $child->start();
            Fiber::suspend("parent");
            $child->throw(new Exception("caught"));
        });
        echo $parent->start(); $parent->resume();
        $gone=new Fiber(function(){try{Fiber::suspend();echo "wrong";}finally{echo "closed";}});
        $gone->start();unset($gone);
        "#),
                "500:124750:250000:childparentcaughtclosed"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn suspended_execution_roots_are_released_on_completion() {
    assert_eq!(
        run(r#"<?php
 class Node { public $self; public function __construct(){ $this->self=$this; } }
 $f=new Fiber(function(){
   $x=new Node;
   Fiber::suspend(WeakReference::create($x));
   if($x->self!==$x) throw new Exception();
 });
 $w=$f->start();gc_collect_cycles();echo (int)($w->get()!==null);
 $f->resume();gc_collect_cycles();echo (int)($w->get()===null);
 function gen(){ $x=new Node;yield WeakReference::create($x);if($x->self!==$x)throw new Exception(); }
 $g=gen();$w=$g->current();gc_collect_cycles();echo (int)($w->get()!==null);
 $g->next();gc_collect_cycles();echo (int)($w->get()===null);
 $w=null;
 $f=new Fiber(function()use(&$w){
   $out=array_map(function($i)use(&$w){
     if($i) {Fiber::suspend();return null;}
     $x=new Node;$w=WeakReference::create($x);return $x;
   },[0,1]);
   echo (int)($out[0]===$w->get());
 });
 $f->start();gc_collect_cycles();echo (int)($w->get()!==null);
 $f->resume();gc_collect_cycles();echo (int)($w->get()===null);
 "#),
        "1111111"
    );
}

#[test]
fn capacity_quota_stops_retained_growth() {
    for (mib, source) in [
        (8, "$s='';while(true){$s.=str_repeat('x',65536);}"),
        (8, "$a=[];while(true){$a[]=str_repeat('x',8192);}"),
        (8, "$a=[];for($i=0;;$i++){$a['k'.$i]=str_repeat('x',8192);}"),
        (
            8,
            "class N{public $self;public $s;} $a=[];while(true){$o=new N;$o->self=$o;$o->s=str_repeat('x',8192);$a[]=$o;}",
        ),
        (
            8,
            "$a=[];while(true){$f=new Fiber(function(){ $s=str_repeat('x',32768);Fiber::suspend(); });$f->start();$a[]=$f;}",
        ),
        (
            8,
            "function g(){ $s=str_repeat('x',32768);yield 1;} $a=[];while(true){$g=g();$g->current();$a[]=$g;}",
        ),
        // Isolate container growth from string backing allocations.
        (1, "$a=[];while(true){$a[]=1;}"),
        (1, "$a=[];for($i=0;;$i++){$a['k'.$i]=1;}"),
        (
            1,
            "class N{public $self;} $a=[];while(true){$o=new N;$o->self=$o;$a[]=$o;}",
        ),
        (
            1,
            "$a=[];while(true){$f=new Fiber(function(){Fiber::suspend();});$f->start();$a[]=$f;}",
        ),
        (
            1,
            "function g(){yield 1;} $a=[];while(true){$g=g();$g->current();$a[]=$g;}",
        ),
    ] {
        let mut iso = isolate();
        iso.limits.max_memory_bytes = mib * 1024 * 1024;
        iso.limits.max_ticks = 500_000;
        let result = iso.execute_source(&format!("<?php {source}"), None);
        assert!(
            result
                .fatal
                .as_deref()
                .is_some_and(|s| s.contains("Allowed memory size")),
            "{source}: {result:?}"
        );
    }
}

#[test]
fn fibers_can_start_with_native_functions_and_switch_deeply() {
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024)
        .spawn(|| {
            let mut iso = isolate();
            iso.limits.max_call_depth = 4096;
            let result = iso.execute_source(
                r#"<?php
 $f=new Fiber("array_map");
 echo $f->start(fn($x)=>Fiber::suspend($x), [7]);
 $f->resume(4);echo $f->getReturn()[0];
 function child($n){
    if(!$n)return 0;
    $f=new Fiber("child");
    $f->start($n-1);
    return $f->getReturn()+1;
 }
 echo child(550);
 $f=new Fiber(fn()=>array_map(["Fiber","suspend"], [1,2]));
 echo $f->start(),$f->resume(3);
 $f->resume(4);echo implode("",$f->getReturn());
 $f=new Fiber(fn()=>call_user_func("Fiber::suspend",5));
 echo $f->start(); $f->resume(6);echo $f->getReturn();
 "#,
                None,
            );
            assert_eq!(result.exit_code, 0, "{result:?}");
            assert_eq!(iso.take_output(), b"74550123456");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn resumable_callbacks_preserve_paths_and_exceptions() {
    assert_eq!(
        run(r#"<?php
 $a=[3,2,1];usort($a,fn($x,$y)=>$x<=>$y);
 $b=array_filter($a,fn($v)=>$v>1);
 echo array_reduce($b,fn($sum,$v)=>$sum+$v,0);
 $a=[1,[2]];array_walk_recursive($a,function(&$v){$v*=2;});
 echo $a[0],$a[1][0];
 class Receiver {private int $n=2;}
 $o=new Receiver;
 $f=function($v){return $this->n+$v;};echo $f->call($o,4);
 set_error_handler(function($n,$message){echo $message;return true;});
 echo (int)($f->call(new stdClass,4)===null);
 restore_error_handler();
 try{preg_replace_callback("/./",function($m){throw new Exception("caught");},"abc");}
 catch(Exception $e){echo $e->getMessage();}finally{echo "!";}
 "#),
        "5246Cannot bind closure to scope of internal class stdClass1caught!"
    );
}
