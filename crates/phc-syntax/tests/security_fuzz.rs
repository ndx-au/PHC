//! Reproducible bounded mutation fuzzing; this does not measure coverage.
#[test]
fn parser_mutations_return_without_panicking() {
    // Parse only; never execute mutated source. CI supplies an outer job timeout; local runners should use a process timeout.
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024)
        .spawn(|| {
            let seeds = [
                "<?php $x = ['a' => 1]; echo $x['a'];",
                "<?php function f($a) { return match($a) { 1 => 'x', default => null }; }",
                "<?php /* unterminated",
                "<?php $x = <<<TXT\nhello $world\nTXT;",
                "<?php class X { public function f(): void {} }",
            ];
            for seed in seeds {
                for i in 0..512usize {
                    let mut bytes = seed.as_bytes().to_vec();
                    let pos = i % bytes.len();
                    bytes[pos] = (i / bytes.len()) as u8;
                    if i % 3 == 0 {
                        bytes.truncate(pos);
                    }
                    let source = String::from_utf8_lossy(&bytes);
                    let _ = phc_syntax::parse_php_source(&source, None);
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn reject_adversarial_nesting_on_worker_stacks() {
    for mib in [8, 4] {
        std::thread::Builder::new()
            .stack_size(mib * 1024 * 1024)
            .spawn(|| {
                for depth in [500, 2000] {
                    for (prefix, left, center, right, suffix) in [
                        ("echo ", "(", "1", ")", ";"),
                        ("echo ", "[", "1", "]", ";"),
                        ("", "if(true){", "echo 1;", "}", ""),
                        ("function f(", "(", "int", ")", " $x){}"),
                    ] {
                        let source = format!(
                            "<?php {prefix}{}{center}{}{suffix}",
                            left.repeat(depth),
                            right.repeat(depth)
                        );
                        let error = phc_syntax::parse_php_source(&source, None).unwrap_err();
                        assert!(error.to_string().contains("nesting"), "{error}");
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
