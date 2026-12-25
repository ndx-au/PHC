#!/usr/bin/env python3
"""Cross-check PHC global function counts using a full PHP 8.4 reference."""
import argparse
from collections import Counter
import json
from pathlib import Path
import subprocess


def query(binary, source):
    return json.loads(subprocess.check_output([binary, "-r", source], timeout=30))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phc")
    parser.add_argument("--php", default="php8.4")
    args = parser.parse_args()
    if query(args.php, "echo PHP_MAJOR_VERSION*100+PHP_MINOR_VERSION;") != 804:
        parser.error("PHP 8.4 required")
    owners = query(args.php, """
        foreach (get_defined_functions()['internal'] as $name) {
            $map[$name] = (new ReflectionFunction($name))->getExtensionName();
        }
        echo json_encode($map);
    """)
    owners.update(log2="standard", headers_sent_info="standard")
    functions, modules = query(args.phc, """
        echo json_encode([get_defined_functions()['internal'], get_loaded_extensions()]);
    """)
    counts = Counter()
    for name in functions:
        if name.startswith("phc_markdown_"):
            counts["markdown-xml"] += 1
        elif name.startswith("phc_ndx_"):
            counts["ndx"] += 1
        elif name.startswith("yaml_"):
            counts["yaml"] += 1
        elif name in owners:
            counts[owners[name]] += 1
        else:
            parser.error(f"no reference owner for {name}, check installed PHP modules")
    doc = Path(__file__).resolve().parents[1] / "docs/compatibility/extension-matrix.md"
    expected = Counter()
    for line in doc.read_text().splitlines():
        fields = [part.strip() for part in line.split("|")]
        if len(fields) < 5 or fields[2] not in ("implemented", "partial"):
            continue
        name = fields[1]
        if name in modules or (name == "markdown-xml" and name in counts):
            expected[name] = int(fields[3])
    if "phc_ndx_peer" in functions:
        expected["ndx"] += 1
    if counts != expected:
        parser.error(f"extra {counts - expected}, missing {expected - counts}")
    print(f"{len(functions)} globals across {len(modules)} reported modules and build helpers OK")


if __name__ == "__main__":
    main()
