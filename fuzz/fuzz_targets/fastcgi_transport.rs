#![no_main]
#![forbid(unsafe_code)]
//! FastCGI record framing and request sequencing without PHP dispatch.
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 65536 {
        return;
    }
    // 1 MiB stdin cap matches a small server default; sequence errors must not panic.
    let _ = phc_server::fastcgi::inspect_record_stream(data, 1024 * 1024);
});
