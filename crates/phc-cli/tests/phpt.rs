#![forbid(unsafe_code)]

use std::process::Command;

fn phc_bin() -> &'static str {
    env!("CARGO_BIN_EXE_phc")
}

#[test]
fn phpt_sections_and_json_report() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. EXPECT + ARGS + ENV + STDIN + INI
    std::fs::write(
        dir.path().join("01_full_sections.phpt"),
        "\
--TEST--
Exercise INI, ARGS, ENV, STDIN, and EXPECT
--INI--
date.timezone=UTC
--ARGS--
alpha \"beta gamma\"
--ENV--
PHPT_CUSTOM_VAR=from_env
--STDIN--
hello stdin
--FILE--
<?php
echo ini_get('date.timezone'), \"\\n\";
echo $argv[1], '|', $argv[2], \"\\n\";
echo getenv('PHPT_CUSTOM_VAR'), '|', $_ENV['PHPT_CUSTOM_VAR'], \"\\n\";
echo trim(file_get_contents('php://stdin')), \"\\n\";
--EXPECT--
UTC
alpha|beta gamma
from_env|from_env
hello stdin
",
    )
    .unwrap();

    // 2. EXPECTF
    std::fs::write(
        dir.path().join("02_expectf.phpt"),
        "\
--TEST--
Exercise EXPECTF placeholders
--FILE--
<?php
echo \"id=42 hex=cafe name=phc rate=99.5%\\n\";
--EXPECTF--
id=%d hex=%x name=%s rate=%f%%
",
    )
    .unwrap();

    // 3. EXPECTREGEX
    std::fs::write(
        dir.path().join("03_expectregex.phpt"),
        "\
--TEST--
Exercise EXPECTREGEX matching
--FILE--
<?php
echo \"token: abc-1234\\n\";
--EXPECTREGEX--
token: [a-z]+-[0-9]{4}
",
    )
    .unwrap();

    // 4. SKIPIF
    std::fs::write(
        dir.path().join("04_skipif.phpt"),
        "\
--TEST--
Exercise SKIPIF handling
--SKIPIF--
<?php echo \"skip intentional skip\\n\";
--FILE--
<?php echo \"should not run\\n\";
--EXPECT--
should not run
",
    )
    .unwrap();

    let out = Command::new(phc_bin())
        .args(["compat-test", "--phpt", "--json"])
        .arg(dir.path())
        .output()
        .expect("run phc compat-test --phpt");

    assert!(
        out.status.success(),
        "expected success, stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON report");
    assert_eq!(json["total"], 4);
    assert_eq!(json["pass"], 3);
    assert_eq!(json["fail"], 0);
    assert_eq!(json["skip"], 1);
    assert_eq!(json["xfail"], 0);
    assert_eq!(json["ratchet_ok"], true);
}

#[test]
fn phpt_failure_and_xfail_ratchet() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("pass.phpt"),
        "--TEST--\nPass\n--FILE--\n<?php echo \"ok\\n\";\n--EXPECT--\nok\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fail.phpt"),
        "--TEST--\nFail\n--FILE--\n<?php echo \"actual\\n\";\n--EXPECT--\nexpected\n",
    )
    .unwrap();

    // Without xfail, exits non-zero
    let out = Command::new(phc_bin())
        .args(["compat-test", "--phpt"])
        .arg(dir.path())
        .output()
        .expect("run phc");
    assert!(!out.status.success());

    // With xfail baseline, exits 0
    let baseline = dir.path().join("baseline.json");
    std::fs::write(
        &baseline,
        r#"{
  "min_pass": 1,
  "expected_pass": ["pass.phpt"],
  "xfail": { "fail.phpt": "known issue" }
}"#,
    )
    .unwrap();

    let out_xfail = Command::new(phc_bin())
        .args(["compat-test", "--phpt", "--json", "--baseline"])
        .arg(&baseline)
        .arg(dir.path())
        .output()
        .expect("run phc with baseline");
    assert!(
        out_xfail.status.success(),
        "expected success with xfail, stderr: {}",
        String::from_utf8_lossy(&out_xfail.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out_xfail.stdout).unwrap();
    assert_eq!(json["pass"], 1);
    assert_eq!(json["xfail"], 1);
    assert_eq!(json["fail"], 0);
    assert_eq!(json["ratchet_ok"], true);

    // Baseline requiring min_pass: 2 trips ratchet
    let strict_baseline = dir.path().join("strict_baseline.json");
    std::fs::write(
        &strict_baseline,
        r#"{
  "min_pass": 2,
  "expected_pass": ["pass.phpt", "fail.phpt"],
  "xfail": { "fail.phpt": "known issue" }
}"#,
    )
    .unwrap();
    let out_ratchet = Command::new(phc_bin())
        .args(["compat-test", "--phpt", "--json", "--baseline"])
        .arg(&strict_baseline)
        .arg(dir.path())
        .output()
        .expect("run phc with strict baseline");
    assert!(!out_ratchet.status.success());
    let json_r: serde_json::Value = serde_json::from_slice(&out_ratchet.stdout).unwrap();
    assert_eq!(json_r["ratchet_ok"], false);
}

#[test]
fn checked_in_phpt_corpus_passes_ratchet() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let corpus = repo_root.join("tests/phpt");
    let baseline = corpus.join("baseline.json");

    let out = Command::new(phc_bin())
        .args(["compat-test", "--phpt", "--json", "--baseline"])
        .arg(&baseline)
        .arg(&corpus)
        .output()
        .expect("run checked-in phpt corpus");

    assert!(
        out.status.success(),
        "checked-in phpt corpus failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(json["total"], 14);
    assert_eq!(json["pass"], 14);
    assert_eq!(json["fail"], 0);
    assert_eq!(json["ratchet_ok"], true);
}

/// Known-bad control (P07-S02): a deliberate coercion or exception-trace regression
/// must trip the `.phpt` ratchet and exit non-zero with clear failure diagnostics.
#[test]
fn known_bad_control_deliberate_regression_trips_ratchet() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let corpus = repo_root.join("tests/phpt");
    let baseline = corpus.join("baseline.json");

    // Copy the checked-in corpus into a disposable temp dir and inject a deliberate
    // coercion regression in `language/coercion_and_types.phpt`.
    let temp = tempfile::tempdir().expect("tempdir");
    for entry in walkdir::WalkDir::new(&corpus) {
        let entry = entry.expect("walk");
        let rel = entry.path().strip_prefix(&corpus).unwrap();
        let dest = temp.path().join(rel);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
        } else if entry.file_type().is_file() {
            std::fs::copy(entry.path(), &dest).unwrap();
        }
    }

    let target = temp.path().join("language/coercion_and_types.phpt");
    let original = std::fs::read_to_string(&target).unwrap();
    let regressed = original.replace("int(42)", "int(999)");
    assert_ne!(original, regressed, "regression must modify fixture");
    std::fs::write(&target, regressed).unwrap();

    let out = Command::new(phc_bin())
        .args(["compat-test", "--phpt", "--json", "--baseline"])
        .arg(&baseline)
        .arg(temp.path())
        .output()
        .expect("run known-bad phpt control");

    assert!(
        !out.status.success(),
        "known-bad control MUST exit non-zero when coercion test regresses"
    );

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(json["ratchet_ok"], false);
    assert_eq!(json["fail"], 1);
    let errors = json["ratchet_errors"].as_array().expect("ratchet_errors");
    assert!(
        errors.iter().any(|e| e
            .as_str()
            .unwrap_or("")
            .contains("language/coercion_and_types.phpt")),
        "expected ratchet error naming language/coercion_and_types.phpt, got: {errors:?}"
    );
}

#[test]
fn setup_and_sibling_qualification() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let test = root.join("case.phpt");
    let sibling = root.join("helper.inc");
    let case = "--TEST--\nsibling\n--PHC_FIXTURES--\nhelper.inc\n--SKIPIF--\n<?php require __DIR__ . '/helper.inc';\n--FILE--\n<?php require 'helper.inc'; echo value();\n--EXPECT--\nok\n";
    let run = |success: bool, status: &str, reason: &str| {
        let out = Command::new(phc_bin())
            .args(["compat-test", "--phpt", "--json"])
            .arg(root)
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.success(), success, "{report}");
        assert_eq!(report["total"], 1);
        assert_eq!(report["tests"].as_array().unwrap().len(), 1);
        assert_eq!(report[status], 1, "{report}");
        assert_eq!(report["tests"][0]["status"], status);
        assert!(
            report["tests"][0]["message"]
                .as_str()
                .unwrap_or("")
                .contains(reason),
            "{report}"
        );
    };
    std::fs::write(&test, case).unwrap();
    run(
        false,
        "fail",
        "missing or invalid sibling fixture: helper.inc",
    );
    std::fs::write(&sibling, "<?php function value() { return 'ok'; }").unwrap();
    run(true, "pass", "");
    let setup = "require __DIR__ . '/helper.inc';";
    for (replacement, reason) in [
        (
            "echo 'skip fake'; throw new Exception('broken');",
            "SKIPIF failed",
        ),
        ("exit(7);", "SKIPIF failed with exit 7"),
        ("if (", "SKIPIF failed"),
        ("echo 'unexpected';", "unexpected SKIPIF output"),
    ] {
        std::fs::write(&test, case.replace(setup, replacement)).unwrap();
        run(false, "fail", reason);
    }
    std::fs::write(&test, format!("{case}--POST--\na=b\n")).unwrap();
    run(false, "fail", "unsupported section --POST--");
    std::fs::write(&test, case.replace("helper.inc", "../helper.inc")).unwrap();
    run(false, "fail", "invalid sibling fixture name");
    std::fs::write(&test, case.replace(setup, "die('skip intentional');")).unwrap();
    run(true, "skip", "intentional");
    let text = Command::new(phc_bin())
        .args(["compat-test", "--phpt"])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&text.stdout).contains("SKIP case.phpt (sibling): intentional")
    );
}
