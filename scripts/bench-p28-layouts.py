"""Build disposable instrumented release examples, then compare paired medians.

Set an absolute CARGO_TARGET_DIR and TMPDIR. Run from the repository root:
  python3 scripts/bench-p28-layouts.py results --build before 70b6b3a
  python3 scripts/bench-p28-layouts.py results --build after HEAD
  python3 scripts/bench-p28-layouts.py results
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile

# Keep the same workloads on both revisions, including result checks.
CASES = {
    "a2_cow_array": ('''
$t=hrtime(true); $a=[];
for ($i=0;$i<5000;$i++) $a["key".$i]=$i;
$u=hrtime(true); $b=$a;
for ($i=0;$i<5000;$i+=2) $b["key".$i]=$i+1;
$v=hrtime(true); $x=array_sum($a); $y=array_sum($b); $w=hrtime(true);
echo $x,"/",$y," ",$u-$t," ",$v-$u," ",$w-$v;
''', "12497500/12500000"),
    "a3_cyclic_gc": ('''
class Node { public $peer; }
for ($i=0;$i<4000;$i++) {
    $a=new Node; $b=new Node;
    $a->peer=$b; $b->peer=$a;
    unset($a,$b);
}
echo gc_collect_cycles();
''', "8000"),
    "c1_json": ('''
$t=hrtime(true); $rows=[];
for ($i=0;$i<500;$i++)
    $rows[]=["id"=>$i,"name"=>"user".$i,"active"=>true,"tags"=>["a","b"]];
$u=hrtime(true); $json=json_encode($rows); $v=hrtime(true);
$n=count(json_decode($json,true)); $w=hrtime(true);
echo strlen($json),"/",$n," ",$u-$t," ",$v-$u," ",$w-$v;
''', "29281/500"),
}

DRIVER = r'''
#![forbid(unsafe_code)]
use std::{sync::Arc, time::Instant, mem::size_of};
use phc_vm::{RequestIsolate, ScriptCache, PhpObject, VarSlot};
use phc_value::{PhpArray, PhpString, PhpValue, ArrayKey};
fn main() {
    let src = std::env::args().nth(1).unwrap();
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    let start = Instant::now();
    iso.execute_source(&src,None);
    let end = Instant::now();
    let output = iso.take_output();
    let before = Instant::now();
    drop(std::mem::take(&mut iso.arena));
    let drop_ns = before.elapsed().as_nanos();
    println!("{}",serde_json::json!({
        "sizes":[size_of::<PhpString>(), size_of::<PhpValue>(), size_of::<ArrayKey>(),
                 size_of::<VarSlot>(), size_of::<PhpArray>(), size_of::<PhpObject>()],
        "result":String::from_utf8(output).unwrap(),
        "elapsed":(end-start).as_nanos(), "drop":drop_ns
    }));
}
'''


def build(revision, binary):
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        archive = root / "source.tar"
        subprocess.run(["git", "archive", "-o", archive, revision], check=True)
        subprocess.run(["tar", "-xf", archive, "-C", root], check=True)
        heap = root / "crates/phc-vm/src/heap.rs"
        source = heap.read_text()
        probes = {
            "self.roots(iso)?;": """
            let start = std::time::Instant::now();
            self.roots(iso)?;
            ROOT_NS.set(start.elapsed().as_nanos());""",
            "let initial = self.trace_reachable": """
            let gc_start = std::time::Instant::now();
            let initial = self.trace_reachable""",
            "let to_finalize:": """
            let traced = std::time::Instant::now();
            let roots = ROOT_NS.get();
            let to_finalize:""",
            "for id in &to_finalize {": """
            let queued = std::time::Instant::now();
            for id in &to_finalize {""",
            "let obj_before =": """
            let finalized = std::time::Instant::now();
            let obj_before =""",
            "Ok(reclaimed)": """
            let swept = std::time::Instant::now();
            eprintln!("{} {} {} {} {}", roots, (traced-gc_start).as_nanos()-roots,
                (queued-traced).as_nanos(), (finalized-queued).as_nanos(),
                (swept-finalized).as_nanos());
            Ok(reclaimed)""",
        }
        for anchor, probe in probes.items():
            assert source.count(anchor) == 1, anchor
            source = source.replace(anchor, probe)
        heap.write_text(source + """
thread_local! {static ROOT_NS:std::cell::Cell<u128> = const {std::cell::Cell::new(0)};}
""")
        example = root / "crates/phc-ext/examples/p28.rs"
        example.parent.mkdir(exist_ok=True)
        driver = DRIVER
        if "String(Arc<String>)" in (root / "crates/phc-value/src/lib.rs").read_text():
            driver = driver.replace("PhpString, ", "").replace("::<PhpString>", "::<Arc<String>>")
        example.write_text(driver)
        subprocess.run(["cargo", "build", "--release", "--locked", "-p", "phc-ext",
                        "--no-default-features", "--example", "p28"], cwd=root, check=True)
        shutil.copy2(Path(os.environ["CARGO_TARGET_DIR"]) / "release/examples/p28", binary)


def measure(binary, source, expected):
    run = subprocess.run([binary, "<?php " + source], capture_output=True, check=True)
    data = json.loads(run.stdout)
    result, *parts = data["result"].split()
    assert result == expected, run
    stages = list(map(int, run.stderr.split()))
    assert len(stages) == (5 if expected == "8000" else 0), run
    total = data["elapsed"] + data["drop"]
    if stages:
        times = [data["elapsed"] - sum(stages), *stages, data["drop"], total]
    else:
        assert len(parts) == 3
        times = [*map(int, parts), total]
    return data["sizes"], [ns / 1e6 for ns in times]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--build", nargs=2, metavar=("LABEL", "REVISION"))
    parser.add_argument("--runs", type=int, default=11)
    args = parser.parse_args()
    args.directory.mkdir(exist_ok=True)
    if args.build:
        label, revision = args.build
        build(revision, args.directory / label)
    else:
        for name, (source, expected) in CASES.items():
            samples = {"before": [], "after": []}
            for i in range(args.runs + 1):
                for label in (samples if i % 2 else reversed(samples)):
                    sizes, times = measure(args.directory / label, source, expected)
                    if not i:
                        print(label, "sizes", sizes)
                    else:
                        samples[label].append(times)
            for label, rows in samples.items():
                print(name, label, "median ms", [statistics.median(x) for x in zip(*rows)])
            (args.directory / (name + ".json")).write_text(json.dumps(samples))
