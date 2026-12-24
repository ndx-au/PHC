#![no_main]
#![forbid(unsafe_code)]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|data: &[u8]| {
    if data.len() > 16384 {
        return;
    }
    if let Ok(source) = std::str::from_utf8(data) {
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(16 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    let _ = phc_syntax::parse_php_source(source, None);
                })
                .unwrap()
                .join()
                .unwrap();
        });
    }
});
