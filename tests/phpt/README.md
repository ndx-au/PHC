# PHPT qualification

The 14 baseline cases are PHC fixtures introduced in `37655d4e94897ded7b4bdd871504031ce54bd375`. They exercise a subset of the [PHP 8.4.28 runner](https://github.com/php/php-src/blob/6c4c8ecd1c66f2eaa7cadc893bb303a0cdf896c1/run-tests.php) format. Run both the ratchet and the CLI tests from the repository root.

```sh
cargo build --locked -p phc-cli
target/debug/phc compat-test --phpt --baseline tests/phpt/baseline.json tests/phpt
cargo test --locked -p phc-cli --test phpt
```

Use the following separate upstream control to check provenance and execution. The PHP source commit pins the input and SHA256 verifies the downloaded bytes before execution. This control does not affect baseline totals.

```sh
(
  set -eu
  dir=$(mktemp -d)
  trap 'rm "$dir/001.phpt" && rmdir "$dir"' EXIT
  curl -fsSL https://raw.githubusercontent.com/php/php-src/6c4c8ecd1c66f2eaa7cadc893bb303a0cdf896c1/tests/lang/001.phpt -o "$dir/001.phpt"
  echo "14a5aa607a33beab0a35ab1551958b3a32ee5440db4878367b3e9186ae239128  $dir/001.phpt" | sha256sum -c -
  target/debug/phc compat-test --phpt "$dir/001.phpt"
)
```

## Sibling files and setup

To make an include available to both SKIPIF and FILE, add the PHC-specific section below with one sibling filename per line. The runner copies regular files into each test's temporary directory. Keep any adaptation to imported fixtures separate from the original file and record its upstream commit.

```text
--PHC_FIXTURES--
helper.inc
```

Undeclared sections, duplicate sections, missing fixtures, failed setup and unexpected setup output count as failures. A successful SKIPIF that prints a skip directive records its reason in both text and JSON output. Every file gets exactly one status. A skip for any required baseline case fails the ratchet.
