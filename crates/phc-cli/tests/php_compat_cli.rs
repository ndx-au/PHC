#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn phc_bin() -> &'static str {
    env!("CARGO_BIN_EXE_phc")
}

#[test]
fn cli_flag_r_evaluates_code() {
    let out = Command::new(phc_bin())
        .args(["-n", "-r", "echo 1 + 2;"])
        .output()
        .expect("run phc -r");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "3");
}

#[test]
fn cli_flag_f_and_positional_file() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("hello.php");
    std::fs::write(&script, "<?php echo 'hi:' . ($argv[1] ?? 'none');").unwrap();

    let out = Command::new(phc_bin())
        .args(["-n", "-f", script.to_str().unwrap(), "world"])
        .output()
        .expect("run phc -f");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi:world");

    let out2 = Command::new(phc_bin())
        .args(["-n", script.to_str().unwrap(), "direct"])
        .output()
        .expect("run phc script.php");
    assert!(out2.status.success());
    assert_eq!(String::from_utf8_lossy(&out2.stdout), "hi:direct");
}

#[test]
fn cli_flag_l_valid_and_invalid_syntax() {
    let dir = tempfile::tempdir().unwrap();
    let valid = dir.path().join("valid.php");
    std::fs::write(&valid, "<?php $x = 1 + 2; echo $x;\n").unwrap();

    let ok = Command::new(phc_bin())
        .args(["-n", "-l", valid.to_str().unwrap()])
        .output()
        .expect("run phc -l valid");
    assert!(ok.status.success());
    assert!(String::from_utf8_lossy(&ok.stdout).contains("No syntax errors detected"));

    // Known-bad control: syntax-invalid PHP file must exit non-zero with a parse diagnostic.
    let invalid = dir.path().join("broken.php");
    std::fs::write(&invalid, "<?php function ( { echo ;;;\n").unwrap();
    let bad = Command::new(phc_bin())
        .args(["-n", "-l", invalid.to_str().unwrap()])
        .output()
        .expect("run phc -l invalid");
    assert!(!bad.status.success());
    assert_eq!(bad.status.code(), Some(255));
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&bad.stdout),
        String::from_utf8_lossy(&bad.stderr)
    );
    assert!(
        combined.contains("Parse error") && combined.contains("Errors parsing"),
        "unexpected lint output: {combined}"
    );
}

#[test]
fn cli_flag_m_v_and_ini() {
    let m = Command::new(phc_bin())
        .args(["-n", "-m"])
        .output()
        .expect("run phc -m");
    assert!(m.status.success());
    let m_out = String::from_utf8_lossy(&m.stdout);
    assert!(m_out.contains("[PHP Modules]"), "got: {m_out}");
    assert!(m_out.contains("[Zend Modules]"), "got: {m_out}");

    let v = Command::new(phc_bin())
        .args(["-v"])
        .output()
        .expect("run phc -v");
    assert!(v.status.success());
    let v_out = String::from_utf8_lossy(&v.stdout);
    assert!(v_out.contains("PHP 8.4"), "got: {v_out}");
    assert!(v_out.contains("PHC"), "got: {v_out}");
    assert!(v_out.contains(env!("CARGO_PKG_VERSION")), "got: {v_out}");
    let version = Command::new(phc_bin()).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        concat!("phc ", env!("CARGO_PKG_VERSION"))
    );

    let ini = Command::new(phc_bin())
        .args(["-n", "--ini"])
        .output()
        .expect("run phc --ini");
    assert!(ini.status.success());
    let ini_out = String::from_utf8_lossy(&ini.stdout);
    assert!(
        ini_out.contains("Loaded Configuration File:"),
        "got: {ini_out}"
    );
    assert!(ini_out.contains("(none)"), "got: {ini_out}");
}

#[test]
fn cli_php_ini_loading_and_d_override_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let ini_file = dir.path().join("php.ini");
    std::fs::write(
        &ini_file,
        r#"
; Comment line
[PHP]
memory_limit = 64M
date.timezone = "Australia/Sydney"
display_errors = Off
custom.flag = On
"#,
    )
    .unwrap();

    // --ini reports the loaded file
    let show = Command::new(phc_bin())
        .args(["-c", ini_file.to_str().unwrap(), "--ini"])
        .output()
        .expect("run phc -c --ini");
    assert!(show.status.success());
    let show_out = String::from_utf8_lossy(&show.stdout);
    assert!(
        show_out.contains(ini_file.to_str().unwrap()),
        "got: {show_out}"
    );

    // -d overrides php.ini
    let out = Command::new(phc_bin())
        .args([
            "-c",
            ini_file.to_str().unwrap(),
            "-d",
            "memory_limit=32M",
            "-r",
            "echo ini_get('memory_limit') . '|' . ini_get('date.timezone') . '|' . ini_get('custom.flag');",
        ])
        .output()
        .expect("run phc -c -d -r");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "32M|Australia/Sydney|1"
    );
}

#[test]
fn cli_malformed_ini_and_invalid_d_fail_deterministically() {
    let dir = tempfile::tempdir().unwrap();
    let bad_ini = dir.path().join("bad.ini");
    std::fs::write(&bad_ini, "[UnclosedSection\nmemory_limit = 32M\n").unwrap();

    let out = Command::new(phc_bin())
        .args(["-c", bad_ini.to_str().unwrap(), "-r", "echo 1;"])
        .output()
        .expect("run phc with bad ini");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("malformed section header"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out2 = Command::new(phc_bin())
        .args(["-n", "-d", "=bad", "-r", "echo 1;"])
        .output()
        .expect("run phc with bad -d");
    assert!(!out2.status.success());
    assert!(
        String::from_utf8_lossy(&out2.stderr).contains("invalid -d directive"),
        "stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
}

#[test]
fn cli_flag_s_builtin_server() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.php"), "<?php echo 'served-ok';").unwrap();

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);

    let mut child = Command::new(phc_bin())
        .args(["-S", &addr.to_string(), "-t", dir.path().to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn phc -S");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut response = String::new();
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(addr) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let req =
                format!("GET /index.php HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(req.as_bytes());
            let _ = stream.read_to_string(&mut response);
            if !response.is_empty() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let _ = child.kill();
    let _ = child.wait();

    assert!(
        response.contains("200 OK") && response.contains("served-ok"),
        "unexpected HTTP response: {response}"
    );
}

#[test]
fn cli_host_can_disable_process_creation() {
    for (options, expected) in [
        (vec!["-n"], "allowed"),
        (vec!["-n", "-d", "phc.allow_proc_open=0"], "denied"),
    ] {
        let output=Command::new(phc_bin()).args(options).args(["-r","ini_set('phc.allow_proc_open','1'); echo @popen('echo hi','r') === false ? 'denied' : 'allowed';"]).output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
}
