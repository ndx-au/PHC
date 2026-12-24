#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;

fn phc_bin() -> &'static str {
    env!("CARGO_BIN_EXE_phc")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run_offline_fixture(rel_path: &str, expected_marker: &str) {
    let script = repo_root().join(rel_path);
    let out = Command::new(phc_bin())
        .arg("run")
        .arg(&script)
        .output()
        .expect("run phc");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{rel_path} failed (exit {:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
    assert!(
        stdout.contains(expected_marker),
        "{rel_path} missing expected marker '{expected_marker}':\nstdout:\n{stdout}"
    );
}

#[test]
fn simulated_composer_smoke() {
    run_offline_fixture("tests/frameworks/composer/smoke.php", "COMPOSER_SMOKE_OK");
}

#[test]
fn simulated_phpunit_smoke() {
    run_offline_fixture("tests/frameworks/phpunit/smoke.php", "PHPUNIT_SMOKE_OK");
}

#[test]
fn simulated_symfony_smoke() {
    run_offline_fixture("tests/frameworks/symfony/smoke.php", "SYMFONY_SMOKE_OK");
}

#[test]
fn simulated_laravel_smoke() {
    run_offline_fixture("tests/frameworks/laravel/smoke.php", "LARAVEL_SMOKE_OK");
}

/// Explicit live lane. A run with no checkouts is never successful.
#[test]
#[ignore = "requires one or more PHC_LIVE_*_DIR checkouts"]
fn live_framework_checkouts() {
    let hooks = [
        ("PHC_LIVE_COMPOSER_DIR", "bin/composer", "--version"),
        ("PHC_LIVE_PHPUNIT_DIR", "phpunit", "--version"),
        ("PHC_LIVE_SYMFONY_DIR", "bin/console", "--version"),
        ("PHC_LIVE_LARAVEL_DIR", "artisan", "--version"),
    ];
    let mut checked = 0;
    for (env_var, entry, arg) in hooks {
        let Ok(dir) = std::env::var(env_var) else {
            eprintln!("SKIP {env_var} unset");
            continue;
        };
        let script = PathBuf::from(&dir).join(entry);
        assert!(
            script.is_file(),
            "{env_var} set to '{dir}', but '{}' does not exist",
            script.display()
        );
        let out = Command::new(phc_bin())
            .arg("run")
            .arg(&script)
            .arg(arg)
            .output()
            .expect("run live framework hook");
        assert!(
            out.status.success(),
            "live hook {env_var} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        checked += 1;
    }
    assert!(checked > 0, "no live framework checkouts configured");
    println!("{checked} live checkout(s) verified");
}
