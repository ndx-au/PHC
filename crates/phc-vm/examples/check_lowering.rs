#![forbid(unsafe_code)]

//! Compile each fixture without executing it. A fallback or a compilation
//! error fails the gate after the complete corpus has been inspected.
use phc_vm::{SandboxPolicy, ScriptCache};
use std::{path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    let cache = ScriptCache::new();
    let policy = SandboxPolicy::default();
    let mut failed = 0;
    let mut total = 0;
    for path in std::env::args_os().skip(1).map(PathBuf::from) {
        total += 1;
        let result = path
            .canonicalize()
            .map_err(|e| e.to_string())
            .and_then(|p| cache.load_script(&p, &policy).map_err(|e| e.to_string()));
        match result {
            Ok(unit) if unit.fallback_count() == 0 => continue,
            Ok(unit) => eprintln!(
                "{} has {} fallback bodies",
                path.display(),
                unit.fallback_count()
            ),
            Err(error) => eprintln!("{} failed to compile ({error})", path.display()),
        }
        failed += 1;
    }
    println!(
        "{} of {total} programs compiled without fallback",
        total - failed
    );
    if total > 0 && failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
