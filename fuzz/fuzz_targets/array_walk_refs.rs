#![no_main]
#![forbid(unsafe_code)]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 16 {
        return;
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new().stack_size(16 * 1024 * 1024).spawn_scoped(scope, || {
            let mut iso = phc_vm::RequestIsolate::new(std::sync::Arc::new(phc_ext::default_registry()), phc_vm::ScriptCache::new());
            iso.display_errors = false;
            iso.sandbox.allow_network = false;
            iso.sandbox.allow_file_databases = false;
            iso.sandbox.env_allowlist = Some(vec![]);
            iso.limits.max_memory_bytes = 8 * 1024 * 1024;
            iso.limits.max_ticks = 100000;
            iso.limits = iso.limits.clone().with_timeout(std::time::Duration::from_secs(2)).with_stack(16 * 1024 * 1024);
            // Only bounded decimal integers enter this fixed structured adapter.
            // Fuzz bytes never supply PHP identifiers, expressions or statements.
            let rows = data.iter().map(|n| format!("['value'=>{n}]" )).collect::<Vec<_>>().join(",");
            let source = format!("<?php $rows=[{rows}]; $alias =& $rows[0]; $copy=$rows; array_walk($rows,function(&$row){{$row['value']++;}}); array_walk_recursive($rows,function(&$leaf){{$leaf+=10;}}); echo json_encode([$rows,$copy,$alias]);");
            let changed = data.iter().map(|n| format!("{{\"value\":{}}}", u16::from(*n)+11)).collect::<Vec<_>>();
            let copied = data.iter().enumerate().map(|(i,n)| format!("{{\"value\":{}}}", u16::from(*n)+if i==0 {11} else {0})).collect::<Vec<_>>();
            let expected = format!("[[{}],[{}],{{\"value\":{}}}]",changed.join(","),copied.join(","),u16::from(data[0])+11);
            let outcome=iso.execute_source(&source,None);
            assert!(outcome.fatal.is_none() && outcome.uncaught.is_none(),"{outcome:?}");
            assert_eq!(iso.take_output(),expected.as_bytes());
        }).unwrap().join().unwrap();
    });
});
