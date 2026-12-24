#!/usr/bin/env python3
"""Differential PHP 8.4 unary update checks, including actual path coverage."""

import argparse
import difflib
import json
import os
import subprocess
import sys

INPUTS = [
    '"Az"', '"zz"', '"x9"', '"009"', '"2.5"', '"1e3"', '""', '"!"',
    '2.5', '0', 'PHP_INT_MAX', 'PHP_INT_MIN', 'null', 'true', 'false',
]
PRELUDE = r'''
set_error_handler(function ($level, $msg) {
    echo "diagnostic ", $level, " ", $msg, "\n";
});
// Compare the exact IEEE-754 value, including signed zero, across CLI renderers.
function observe($v): void {
    if (is_float($v)) {
        echo "float ", bin2hex(pack("E", $v)), "\n";
    } else {
        var_dump($v);
    }
}
'''


def matrix():
    for op in ("++", "--"):
        yield f"prefix {op}", f"observe({op}$v);", 1
        yield f"postfix {op}", f"observe($v{op});", 1
        yield f"statement {op}", f"$v{op};", 1
        yield f"loop {op}", f"for ($i=0; $i<2; $i+=1) {{ $v{op}; }}", 2


def source(body, fallback):
    # Keep the reference variant as an independent semantic control.
    param = "&$v" if fallback else "$v"
    src = PRELUDE + f"function probe({param}) {{ {body} return $v; }}\n"
    for value in INPUTS:
        src += f"echo 'input {value}', PHP_EOL; $arg = {value}; observe(probe($arg));\n"
    return src


def run(cmd, force_ast=False):
    env = dict(os.environ, PHC_FORCE_AST_CONTROL=str(int(force_ast)))
    return subprocess.run(cmd, capture_output=True, text=True, timeout=30, env=env)


def compare(args, label, src, path, count):
    reference = run([args.php, "-r", src])
    if reference.returncode or reference.stderr or reference.stdout.count("input ") != len(INPUTS):
        raise RuntimeError(f"{label} failed on PHP 8.4: {reference}")
    candidate = run([args.phc, "-r", src])
    if candidate.returncode != reference.returncode or candidate.stderr != reference.stderr:
        print(f"{label}: exit={candidate.returncode} stderr={candidate.stderr}", file=sys.stderr)
        return False
    if candidate.stdout != reference.stdout:
        diff = difflib.unified_diff(reference.stdout.splitlines(), candidate.stdout.splitlines(),
                                    fromfile="php", tofile="phc", lineterm="")
        print(f"{label}: value or diagnostic mismatch", *diff, sep="\n", file=sys.stderr)
        return False
    if args.values_only:
        return True
    traced = run([args.phc, "run", "--operator-report", "-r", src],
                 force_ast=args.force_fallback or path == "ast")
    expected = {"event": "operator_counts", "ast": 0, "bytecode": 0}
    expected[path] = count * len(INPUTS)
    if traced.returncode or traced.stdout != candidate.stdout or json.loads(traced.stderr) != expected:
        print(f"{label}: execution coverage failed, expected {expected}, got {traced.stderr}",
              file=sys.stderr)
        return False
    print(f"{label}: {expected[path]} {path} updates")
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--php", default="php")
    parser.add_argument("--phc", default="target/debug/phc")
    parser.add_argument("--force-fallback", action="store_true",
                        help="Negative control. Expect a coverage failure on otherwise correct output.")
    parser.add_argument("--values-only", action="store_true",
                        help="Reproduce historical defects on binaries predating --operator-report.")
    args = parser.parse_args()
    version = run([args.php, "-r", "echo PHP_MAJOR_VERSION,'.',PHP_MINOR_VERSION;"])
    if version.returncode or version.stdout != "8.4":
        parser.error("requires PHP 8.4")
    failures = 0
    for path in ("bytecode", "ast"):
        for label, body, count in matrix():
            src = source(body, args.force_fallback or path == "ast")
            if not compare(args, f"{path} {label}", src, path, count):
                failures += 1
    if failures:
        sys.exit(f"{failures} failed groups")
    print("Value checks only" if args.values_only else "Values, diagnostics and execution paths match")


if __name__ == "__main__":
    main()
