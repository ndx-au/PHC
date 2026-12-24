#!/usr/bin/env python3
"""Require verified register code for every fixture and generated differential input."""
import argparse
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from unittest.mock import patch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phc")
    parser.add_argument("checker")
    args = parser.parse_args()
    run = subprocess.run
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        sources = set()
        paths = sorted(Path("tests/compat").glob("*.php"))
        paths.extend(sorted(Path("tests/vm").glob("*.php")))
        for fixture in sorted(Path("tests/phpt").rglob("*.phpt")):
            source = fixture.read_text().split("--FILE--\n", 1)[1].split("\n--", 1)[0]
            dest = root / f"{fixture.stem}.php"
            dest.write_text(source)
            paths.append(dest)

        # Capture the actual generated programs including Python substitutions.
        # Do not change the subprocess or any comparison performed by the suite.
        def capture(cmd, *pos, **kwargs):
            if cmd[0] == args.phc and "-r" in cmd:
                source = cmd[cmd.index("-r") + 1]
                if source not in sources:
                    sources.add(source)
                    dest = root / f"{script.stem}-{len(sources)}.php"
                    dest.write_text("<?php\n" + source)
                    paths.append(dest)
            return run(cmd, *pos, **kwargs)

        for script in sorted(Path("scripts").glob("verify-*.py")):
            if script.stem == "verify-reference":
                # The reference harness consumes the tests/compat files above.
                continue
            flags = [args.phc]
            if script.stem == "verify-operators":
                flags = ["--php", "php8.4", "--phc", args.phc]
            with patch.object(sys, "argv", [str(script), *flags]), patch.object(subprocess, "run", capture):
                runpy.run_path(str(script), run_name="__main__")
        if not sources:
            raise RuntimeError("No generated differential programs were captured")
        print(f"Checking {len(paths)} programs including {len(sources)} generated sources", flush=True)
        raise SystemExit(run([args.checker, *paths]).returncode)


if __name__ == "__main__":
    main()
