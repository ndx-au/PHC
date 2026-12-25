use std::path::Path;
use std::process::{Command, Output};

fn cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_phc"))
        .current_dir(root)
        .args(args)
        .output()
        .expect("start phc")
}

#[test]
fn checked_in_compatibility_corpus_runs_through_cli_discovery() {
    // Exercise discovery itself: a newly added fixture must run even when no
    // per-fixture Rust wrapper has been registered. Prerequisite skips remain
    // explicit; missing expectations and execution failures are fatal.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = cli(&root, &["compat-test", "tests/compat"]);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("0 failed"));
}

#[test]
fn missing_oracles_fail_unless_partial_is_explicit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ok.php"), "<?php echo 'ok';").unwrap();
    std::fs::write(dir.path().join("ok.expected"), "ok").unwrap();
    std::fs::write(dir.path().join("missing.php"), "<?php echo 'unverified';").unwrap();
    assert!(!cli(dir.path(), &["compat-test", "."]).status.success());
    let partial = cli(dir.path(), &["compat-test", ".", "--allow-partial"]);
    assert!(partial.status.success());
    assert!(String::from_utf8_lossy(&partial.stdout).contains("1 skipped"));
}

#[test]
fn fatal_after_matching_output_fails_and_nonzero_exit_is_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("case.php");
    std::fs::write(&path, "<?php echo 'complete'; undefined_function_xyz();").unwrap();
    std::fs::write(path.with_extension("expected"), "complete").unwrap();
    assert!(!cli(dir.path(), &["compat-test", "."]).status.success());
    std::fs::write(&path, "<?php echo 'complete'; exit(7);").unwrap();
    assert!(!cli(dir.path(), &["compat-test", "."]).status.success());
    std::fs::write(path.with_extension("exit"), "7").unwrap();
    assert!(cli(dir.path(), &["compat-test", "."]).status.success());
}

#[test]
fn deliberate_diagnostic_mismatch_fails_independently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("warn.php");
    std::fs::write(
        &path,
        "<?php echo \"ok\\n\"; trigger_error('actual-warning', E_USER_WARNING);\n",
    )
    .unwrap();
    std::fs::write(path.with_extension("expected"), "ok\n").unwrap();
    // Wrong oracle: stdout matches, diagnostics must still fail the run.
    std::fs::write(
        path.with_extension("stderr"),
        "PHP Warning: wrong-warning in <fixture> on line 1\n",
    )
    .unwrap();
    let output = cli(dir.path(), &["compat-test", "."]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("diagnostics differ")
            || String::from_utf8_lossy(&output.stdout).contains("diagnostics differ")
            || String::from_utf8_lossy(&output.stderr).contains("FAIL"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn failed_reference_never_creates_an_oracle() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("case.php"), "<?php").unwrap();
    // A failing reference binary must not create an oracle file.
    let result = cli(
        dir.path(),
        &["compat-test", ".", "--generate-with", "false"],
    );
    assert!(!result.status.success());
    assert!(!dir.path().join("case.expected").exists());
}

#[test]
fn separate_processes_serialize_session_updates() {
    let dir = tempfile::tempdir().unwrap();
    let id = "0123456789abcdefghijklmnopqrstuv";
    std::fs::write(dir.path().join(format!("sess_{id}")), "n|i:0;").unwrap();
    let script = dir.path().join("increment.php");
    std::fs::write(&script,"<?php session_save_path($argv[1]); session_id($argv[2]); session_start(['gc_probability'=>0]); $n=$_SESSION['n']; usleep(200000); $_SESSION['n']=$n+1;").unwrap();
    let mut children = Vec::new();
    for _ in 0..2 {
        children.push(
            Command::new(env!("CARGO_BIN_EXE_phc"))
                .args(["run", "--timeout", "3"])
                .arg(&script)
                .arg(dir.path())
                .arg(id)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    for child in &mut children {
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if std::time::Instant::now() > deadline {
                for c in &mut children {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                panic!("session lock deadline exceeded");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join(format!("sess_{id}"))).unwrap(),
        "n|i:2;"
    );
}

#[test]
#[ignore = "requires PHP reference binary; exercised in differential CI"]
fn reference_generation_resolves_relative_fixture_paths() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("relative")).unwrap();
    std::fs::write(
        dir.path().join("relative/case.php"),
        "<?php echo 'reference';",
    )
    .unwrap();
    let result = cli(
        dir.path(),
        &["compat-test", "relative", "--generate-with", "php"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        std::fs::read(dir.path().join("relative/case.expected")).unwrap(),
        b"reference"
    );
}

#[test]
fn analyzer_accepts_eval_and_rejects_invalid_roots() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("case.php"), "<?php eval('echo 1;');").unwrap();
    let check = cli(dir.path(), &["check", ".", "--json"]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );
    let report: serde_json::Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(report["unsupported_functions"].as_array().unwrap().len(), 0);
    assert!(!cli(dir.path(), &["check", "missing"]).status.success());
    assert!(
        !cli(dir.path(), &["compat-test", "missing"])
            .status
            .success()
    );
}

#[cfg(unix)]
#[test]
fn unreadable_subtree_cannot_silently_pass() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ok.php"), "<?php").unwrap();
    std::fs::write(dir.path().join("ok.expected"), "").unwrap();
    let hidden = dir.path().join("unreadable");
    std::fs::create_dir(&hidden).unwrap();
    std::fs::write(hidden.join("case.php"), "<?php").unwrap();
    std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o000)).unwrap();
    let inaccessible = std::fs::read_dir(&hidden).is_err();
    let compat = cli(dir.path(), &["compat-test", "."]);
    let check = cli(dir.path(), &["check", ".", "--json"]);
    std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(inaccessible, "run this test as an unprivileged user");
    assert!(!compat.status.success());
    assert!(!check.status.success());
}

#[cfg(feature = "ndx")]
#[test]
fn ndx_cli_has_no_authority() {
    let output = cli(
        Path::new("."),
        &[
            "run",
            "-r",
            r#"try { phc_ndx_invoke("change","1","{}"); } catch(PhcNdxException $e) {echo $e->getCategory(),(int)$e->isAmbiguous();} try { phc_ndx_call("lookup"); } catch (PhcNdxException $e) { echo json_encode([extension_loaded("ndx"),$e instanceof RuntimeException,$e->getCategory(),$e->getWireCode(),$e->isRetryable(),$e->isAmbiguous()]); }"#,
        ],
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        r#"policy0[true,true,"policy",null,false,false]"#,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn http_disabled_listener_errors() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("phc.toml");
    std::fs::write(&file, "[http]\nenabled=false").unwrap();
    for (args, message) in [
        (vec![], "all listeners disabled"),
        (vec!["--listen", "127.0.0.1:0"], "--listen conflicts"),
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_phc"))
            .arg("serve")
            .arg(&file)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(78));
        assert!(String::from_utf8_lossy(&output.stderr).contains(message));
    }
}

#[test]
fn config_diagnostics_and_effective_cli_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("phc.toml");
    std::fs::write(&file, "[runtime]\nworkers=2\n[http]\nmax_in_flight=2\n").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_phc"))
        .args(["check", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["capacity"]["workers"], 2);
    assert_eq!(result["supervision"]["enforcement"], "none");
    for workers in ["0", "3"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_phc"))
            .args(["serve", "--config"])
            .arg(&file)
            .args(["--workers", workers])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(78));
    }
}
