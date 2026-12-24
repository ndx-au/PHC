"""Run the P27 representation experiment. Supply a new output directory.

Build three release executables sequentially in one disposable source copy.
Only the diagnostic build counts constructors. Timed builds contain no probes.
"""
import argparse
import json
import os
from pathlib import Path
import random
import shutil
from statistics import median
import subprocess
import tempfile
import time


AUTOLOAD = r'''
spl_autoload_register(function($name) {
    require __DIR__ . "/" . str_replace("\\", "/", $name) . ".php";
});
$sum = 0;
for ($i = 0; $i < 200; $i++) {
    $class = "Example\\Item" . $i;
    $obj = new $class();
    $sum += $obj->value();
}
echo $sum, "\n";
'''

WORKLOADS = {
    "a2_cow_array": '''
$a = [];
for ($i=0; $i<5000; $i++) { $a["key".$i] = $i; }
$b = $a;
for ($i=0; $i<5000; $i+=2) { $b["key".$i] = $i+1; }
echo array_sum($a), "/", array_sum($b);
''',
    "c1_json": '''
$rows = [];
for ($i=0; $i<500; $i++) {
    $rows[] = ["id"=>$i, "name"=>"user".$i, "active"=>true, "tags"=>["a","b"]];
}
$json = json_encode($rows);
echo strlen($json), "/", count(json_decode($json, true));
''',
    "b1_autoload": AUTOLOAD,
    "short": '''
$sum = 0;
for ($i=0; $i<10000; $i++) {
    $s = "id".($i%100);
    $s .= "-ok";
    $sum += strlen($s);
}
echo $sum;
''',
    "composite": AUTOLOAD + '''
$rows = [];
for ($i=0; $i<1000; $i++) {
    $id = "item".$i;
    $title = "product-";
    $title .= $id;
    $title .= "-available";
    $rows[$id] = ["id"=>$id, "title"=>$title, "price"=>$i*2];
}
$copy = $rows;
$copy["item0"]["price"] = 99;
echo hash("sha256", json_encode(array_values($copy))), "/", $rows["item0"]["price"];
''',
}


def fixtures(path):
    (path / "Example").mkdir(parents=True)
    for i in range(200):
        (path / f"Example/Item{i}.php").write_text(
            f"<?php namespace Example; class Item{i} {{ function value() {{ return {i}; }} }}")
    for name, body in WORKLOADS.items():
        (path / f"{name}.php").write_text("<?php\n" + body)


HEAP = """
#[derive(Clone)]
pub struct PhpString(Arc<Vec<u8>>);
impl PhpString {
    pub fn empty() -> Self { Self::from_vec(Vec::new()) }
    pub fn from_vec(v:Vec<u8>) -> Self { Self(Arc::new(v)) }
    pub fn from_bytes(b:&[u8]) -> Self { Self::from_vec(b.to_vec()) }
    pub fn from_str(s:&str) -> Self { Self::from_bytes(s.as_bytes()) }
    pub fn as_bytes(&self) -> &[u8] { &self.0 }
    pub fn len(&self) -> usize { self.0.len() }
    pub fn is_empty(&self) -> bool { self.0.is_empty() }
    pub fn as_str(&self) -> Option<&str> { std::str::from_utf8(self.as_bytes()).ok() }
    pub fn to_utf8_lossy(&self) -> Cow<'_,str> { String::from_utf8_lossy(self.as_bytes()) }
    pub fn into_bytes(self) -> Vec<u8> { Arc::unwrap_or_clone(self.0) }
    pub fn is_shared(&self) -> bool { Arc::strong_count(&self.0)>1 }
    pub fn shares_buffer(&self, other:&Self) -> bool { Arc::ptr_eq(&self.0,&other.0) }
    pub fn push_bytes(&mut self,rhs:&[u8]) { Arc::make_mut(&mut self.0).extend_from_slice(rhs); }
}
"""

PROBES = """
use std::sync::atomic::{AtomicU64,Ordering::Relaxed};
static COUNTS:[AtomicU64;6]=[const{AtomicU64::new(0)};6];
fn record(len:usize) {
    let bucket=match len {0=>0,1..=7=>1,8..=14=>2,15..=31=>3,_=>4};
    COUNTS[bucket].fetch_add(1,Relaxed);
}
pub fn histogram()->[u64;6]{std::array::from_fn(|i|COUNTS[i].load(Relaxed))}
"""

REPORT = """
    use phc_value::{PhpString,PhpValue,ArrayKey,PhpArray};
    use std::mem::size_of;
    eprintln!("{:?}",[size_of::<PhpString>(),size_of::<PhpValue>(),size_of::<ArrayKey>(),
                      size_of::<phc_vm::VarSlot>(),size_of::<PhpArray>()]);
    eprintln!("{:?}",phc_value::histogram());
"""


def builds(root, work, dest):
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copy(root / name, work)
    shutil.copytree(root / "crates", work / "crates")
    target = Path(os.environ.get("CARGO_TARGET_DIR", work / "target")).resolve()

    def build(name):
        subprocess.run(["cargo", "build", "--release", "--locked", "-p", "phc-cli"],
                       env=dict(os.environ, CARGO_BUILD_JOBS="2", CARGO_TARGET_DIR=str(target)),
                       cwd=work, check=True)
        shutil.copy(target / "release/phc", dest / name)

    value = work / "crates/phc-value/src"
    string = value / "string.rs"
    lib = value / "lib.rs"
    main = work / "crates/phc-cli/src/main.rs"
    src, exports = string.read_text(), lib.read_text()
    original_main = main.read_text()
    string.write_text(src[:src.index("/// PHP strings")] + HEAP + src[src.index("impl From<&str>"):])
    lib.write_text(exports.replace("size_of::<PhpString>() == 16", "size_of::<PhpString>() == 8"))
    build("heap")
    # Inline from_vec calls from_bytes. Count that construction only once.
    assert src.count("if bytes.len() <= 14 {") == 2
    assert src.count("let mut v = Vec::with_capacity") == 1
    src = src.replace("if bytes.len() <= 14 {", "record(bytes.len()); if bytes.len() <= 14 {", 1)
    src = src.replace("Self(Repr::Heap(Arc::new(bytes)))",
                      "record(bytes.len()); Self(Repr::Heap(Arc::new(bytes)))")
    src = src.replace("let mut v = Vec::with_capacity",
                      "COUNTS[5].fetch_add(1, Relaxed); let mut v = Vec::with_capacity")
    string.write_text(src + PROBES)
    lib.write_text(exports + "\npub use string::histogram;\n")
    main.write_text(main.read_text().replace("let out = iso.take_output();",
                                             REPORT + "let out = iso.take_output();", 1))
    build("diagnostic")
    # Leave the uninstrumented candidate as the final release executable.
    shutil.copyfile(root / "crates/phc-value/src/string.rs", string)
    lib.write_text(exports)
    main.write_text(original_main)
    build("sso")


def measure(dest, rounds, seed):
    data = dest / "inputs"
    rng = random.Random(seed)
    results = {}
    for name in WORKLOADS:
        script = data / f"{name}.php"
        expected = subprocess.check_output(["php8.4", script])

        def run(binary):
            start = time.perf_counter_ns()
            result = subprocess.run([dest / binary, "run", script], capture_output=True, check=True)
            elapsed = (time.perf_counter_ns() - start) / 1e6
            if result.stdout != expected or (binary != "diagnostic" and result.stderr):
                raise RuntimeError((name, binary, expected, result.stdout, result.stderr))
            return elapsed, result.stderr

        layout, counts = map(json.loads, run("diagnostic")[1].splitlines())
        times = {"sso": [], "heap": []}
        for _ in range(3):
            for mode in times:
                run(mode)
        order = [("sso", "heap"), ("heap", "sso")] * (rounds // 2)
        rng.shuffle(order)
        for pair in order:
            for mode in pair:
                times[mode].append(run(mode)[0])
        summary = dict(layout=layout, counts=counts, inline=sum(counts[:3])/sum(counts[:5]),
                       sso=median(times["sso"]), heap=median(times["heap"]),
                       wins=sum(s < h for s, h in zip(times["sso"], times["heap"])))
        print(name, summary, flush=True)
        results[name] = dict(**summary, samples_ms=times)
        (dest / f"results-{seed}.json").write_text(json.dumps(results, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--rounds", type=int, default=40)
    parser.add_argument("--seed", type=int, default=27)
    parser.add_argument("--measure-only", action="store_true",
                        help="reuse binaries and inputs in the existing output directory")
    args = parser.parse_args()
    if args.rounds < 2 or args.rounds % 2:
        parser.error("rounds must be positive and even")
    out = args.output.resolve()
    if not args.measure_only:
        out.mkdir()
        fixtures(out / "inputs")
        with tempfile.TemporaryDirectory() as tmp:
            builds(Path(__file__).resolve().parents[1], Path(tmp), out)
    measure(out, args.rounds, args.seed)
