#![no_main]
#![forbid(unsafe_code)]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|data: &[u8]| {
    if data.len() > 65536 {
        return;
    }
    if let Ok(pairs) = phc_server::fastcgi::parse_params(data) {
        let refs: Vec<_> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            phc_server::fastcgi::parse_params(&phc_server::fastcgi::encode_params(&refs)).unwrap(),
            pairs
        );
    }
});
