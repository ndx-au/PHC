#![no_main]
#![forbid(unsafe_code)]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 4096 {
        return;
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn_scoped(scope, || {
                let mut iso = phc_vm::RequestIsolate::new(
                    std::sync::Arc::new(phc_ext::default_registry()),
                    phc_vm::ScriptCache::new(),
                );
                iso.display_errors = false;
                iso.sandbox.allow_network = false;
                iso.sandbox.allow_file_databases = false;
                iso.sandbox.env_allowlist = Some(vec![]);
                iso.limits.max_memory_bytes = 8 * 1024 * 1024;
                iso.limits.max_ticks = 100000;
                iso.limits = iso
                    .limits
                    .clone()
                    .with_timeout(std::time::Duration::from_millis(200))
                    .with_stack(32 * 1024 * 1024);
                let hex: String = data[1..].iter().map(|b| format!("{b:02x}")).collect();
                let call = match data[0] % 5 {
                    0 => "simplexml_load_string($s)",
                    1 => "yaml_parse($s)",
                    2 => "unserialize($s, ['allowed_classes'=>false])",
                    3 => "gzdecode($s, 65536)",
                    _ => "imagecreatefromstring($s)",
                };
                // Only this fixed program executes: fuzz bytes are hex-encoded data, never PHP code.
                let source = format!(
                    "<?php $s=hex2bin('{hex}'); try {{ {call}; }} catch (Throwable $e) {{}}"
                );
                let _ = iso.execute_source(&source, None);
            })
            .unwrap()
            .join()
            .unwrap();
    });
});
