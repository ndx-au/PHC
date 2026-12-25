#!/usr/bin/env python3
"""Build and time two single-threaded register VM runners in disposable copies.

Usage: python3 scripts/bench-p32-ownership.py OUTPUT
Use a fresh output directory. Linux reports process peak RSS via /proc/self/status.
The candidate cannot share frozen strings or compiled constants across threads.
Never use the experimental sources to build a server.
"""
import argparse
import json
import os
from pathlib import Path
import runpy
import shutil
from statistics import median
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
RUNNER = r"""
#![forbid(unsafe_code)]
use std::{sync::Arc, time::Instant};
fn main() {
    let path = std::fs::canonicalize(std::env::args_os().nth(1).unwrap()).unwrap();
    let registry = Arc::new(phc_ext::default_registry());
    let cache = phc_vm::ScriptCache::with_limits(64<<20,60000);
    let warm = std::env::args().nth(2).as_deref() == Some("warm");
    let sandbox=phc_vm::SandboxPolicy::default();
    sandbox.pin_roots().unwrap();
    for index in 0..4 {
        let units=phc_vm::telemetry::Counter::Unit.get();
        let start=Instant::now();
        let output = {
            let mut iso = phc_vm::RequestIsolate::new(registry.clone(),cache.clone());
            if warm { iso.sandbox=sandbox.clone(); }
            iso.limits.max_ticks=200_000_000;
            let result = iso.execute_main(&path);
            assert!(result.fatal.is_none() && result.uncaught.is_none(),"{result:?}");
            iso.take_output()
        };
        let elapsed = start.elapsed().as_nanos();
        let compiled = phc_vm::telemetry::Counter::Unit.get() - units;
        assert_eq!(compiled == 0, warm && index > 0);
        println!("{} {:?}", elapsed, output);
    }
    let status=std::fs::read_to_string("/proc/self/status").unwrap();
    println!("{}",status.lines().find(|l|l.starts_with("VmHWM:")).unwrap().split_whitespace().nth(1).unwrap());
}
"""


def candidate(root):
    def replace(file, *pairs):
        path = root / "crates" / ("phc-" + file + ".rs")
        text = path.read_text()
        for old, new in pairs:
            if old not in text:
                raise ValueError((file, old))
            text = text.replace(old, new)
        path.write_text(text)

    for file in ("value/src/string", "value/src/lib", "value/src/array",
                 "vm/src/references", "ext/src/arrays", "ext/src/serialize"):
        replace(file, ("sync::Arc", "rc::Rc as Arc"))
    rc = "std::rc::Rc"
    # Only request arrays use Rc. Frozen arrays keep their original ownership.
    replace("value/src/frozen", ("Arc<PhpArray>", rc + "<PhpArray>"),
            ("Arc::new(array)", rc + "::new(array)"),
            ("Arc::as_ptr(a)", rc + "::as_ptr(a)"))
    frozen = root / "crates/phc-value/src/frozen.rs"
    before, after = frozen.read_text().split("fn materialize(")
    frozen.write_text(before + "fn materialize(" + after.replace(rc + "::as_ptr(a)", "Arc::as_ptr(a)"))
    replace("vm/src/eval", ("Arc::make_mut", rc + "::make_mut"))
    replace("vm/src/heap", ("Arc::as_ptr(array)", rc + "::as_ptr(array)"))
    replace("vm/src/ops", ("Arc::new(out)", rc + "::new(out)"))
    replace("ext/src/lib", ("Arc<PhpArray>", rc + "<PhpArray>"), ("Arc::clone(a)", rc + "::clone(a)"))
    replace("ext/src/markdown", ("std::sync::Arc<PhpArray>", rc + "<PhpArray>"))
    # The runner is single-threaded. These types never cross threads.
    replace("value/src/frozen", ("check::<FrozenValue>();", ""))
    replace("vm/src/compiled", ("share::<CompiledUnit>();", ""))
    replace("vm/src/native", ("ResultValue + Send", "ResultValue"))
    replace("vm/src/arena", ("PhpResource: Send + Any", "PhpResource: Any"))
    replace("vm/src/eval", ("Any + Send>", "Any>"), ("Any + Send + Default", "Any + Default"))
    replace("vm/src/vm_dispatch",
            ("static ENTRY: std::sync::LazyLock<VerifiedChunk> = std::sync::LazyLock::new(|| {",
             "thread_local! { static ENTRY: VerifiedChunk = {"),
            ('"valid fiber return slot")\n        });', '"valid fiber return slot")\n        }; }'),
            ("iso.dispatch_resumable(&ENTRY, &mut locals, &mut [], None, input, Some(self));",
             "ENTRY.with(|entry| iso.dispatch_resumable(entry, &mut locals, &mut [], None, input, Some(self)));"))


def build(dest):
    for variant in ("arc", "rc"):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for name in ("Cargo.lock", "Cargo.toml", "rust-toolchain.toml"):
                shutil.copy(ROOT / name, root)
            shutil.copytree(ROOT / "crates", root / "crates")
            example = root / "crates/phc-ext/examples/ownership.rs"
            example.parent.mkdir(exist_ok=True)
            example.write_text(RUNNER)
            (root / "crates/phc-value/src/lib.rs").touch()
            # rusqlite requires Send on both callbacks. Exclude them symmetrically
            # and fail immediately if a future workload tries to register one.
            sqlite = root / "crates/phc-ext/src/pdo_sqlite.rs"
            source = sqlite.read_text()
            for name in ("create_function", "create_collation"):
                start = source.index("{", source.index("pub(super) fn " + name))
                end = source.index("\n}", start)
                source = source[:start] + '{ panic!("SQLite callbacks outside benchmark scope")' + source[end:]
            sqlite.write_text(source)
            if variant == "rc":
                candidate(root)
            target = Path(os.environ.get("CARGO_TARGET_DIR", root / "target")).resolve()
            subprocess.run(["cargo", "build", "--release", "--locked", "-p", "phc-ext",
                            "--example", "ownership"], cwd=root, check=True,
                           env=dict(os.environ, CARGO_BUILD_JOBS="2", CARGO_TARGET_DIR=str(target)))
            shutil.copy(target / "release/examples/ownership", dest / variant)


def measure(dest, pairs, validation):
    p27 = runpy.run_path(str(ROOT / "scripts/bench-p27-sso.py"))
    p28 = runpy.run_path(str(ROOT / "scripts/bench-p28-layouts.py"))
    if not (dest / "Example").exists():
        p27["fixtures"](dest)
    (dest / "a3_cyclic_gc.php").write_text("<?php\n" + p28["CASES"]["a3_cyclic_gc"][0])
    (dest / "a1_typed_oop.php").write_text("""<?php
class Counter {
    private int $n=1;
    public function step(int $x):int { $this->n=($this->n+$x)&65535; return $this->n; }
    public function run(int $limit):int {
        $sum=0;
        for($i=0;$i<$limit;$i++) $sum+=$this->step($i);
        return $sum;
    }
}
$c=new Counter; echo $c->run(200000);
""")
    (dest / "clone.php").write_text("""<?php
$s=str_repeat('x',128); $sum=0;
for($i=0;$i<50000;$i++){ $a=$s; $b=$a; $c=$b; $sum+=strlen($c); }
echo $sum;
""")
    env = dict(os.environ)
    env.pop("PHC_DISABLE_SPECIALIZATION", None)
    for name in ("a2_cow_array", "c1_json", "a3_cyclic_gc", "a1_typed_oop", "b1_autoload", "clone"):
        rows = []
        expected = None
        for pair in range(pairs + 1):
            row = {}
            for binary in (("arc", "rc") if pair % 2 == 0 else ("rc", "arc")):
                result = subprocess.run([dest / binary, dest / (name + ".php"), validation], cwd=dest,
                                        env=env, capture_output=True, text=True, check=True)
                lines = result.stdout.splitlines()
                assert len(lines) == 5 and not result.stderr, result
                times = []
                for line in lines[:-1]:
                    ns, output = line.split(" ", 1)
                    expected = expected or output
                    assert output == expected and output != "[]"
                    times.append(int(ns) / 1e6)
                row[binary] = [median(times[1:]), int(lines[-1])]
            if pair:
                rows.append(row)
        (dest / (validation + "-" + name + ".json")).write_text(json.dumps(rows, indent=2))
        for key in ("arc", "rc"):
            print(name, key, *(median(row[key][i] for row in rows) for i in range(2)))
        ratios = [row["rc"][0] / row["arc"][0] for row in rows]
        print("paired change", f"{median(ratios)-1:+.2%}", "wins", sum(x < 1 for x in ratios), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--pairs", type=int, default=16)
    args = parser.parse_args()
    directory = args.output.resolve()
    directory.mkdir()
    build(directory)
    for validation in ("cold", "warm"):
        print(validation, flush=True)
        measure(directory, args.pairs, validation)
