#![forbid(unsafe_code)]

use phc_vm::{RequestIsolate, ScriptCache};
use std::sync::Arc;

fn run_php(code: &str) -> String {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    let src = format!("<?php {code}");
    let _ = iso.execute_source(&src, None);
    String::from_utf8_lossy(&iso.take_output()).into_owned()
}

#[test]
fn pack_unpack_integers_and_endianness() {
    let out = run_php(
        r#"
$bin = pack('cCnvNVJP', -5, 250, 0x1234, 0x1234, 0x12345678, 0x12345678, 0x0102030405060708, 0x0102030405060708);
echo bin2hex($bin) . "\n";
$u = unpack('cs/Cu/nbe16/vle16/Nbe32/Vle32/Jbe64/Ple64', $bin);
echo json_encode($u);
"#,
    );
    let expected_hex = "fbfa12343412123456787856341201020304050607080807060504030201";
    assert!(out.starts_with(expected_hex), "got: {out}");
    assert!(
        out.contains(r#""s":-5,"u":250,"be16":4660,"le16":4660,"be32":305419896,"le32":305419896"#),
        "got: {out}"
    );
}

#[test]
fn pack_unpack_strings_hex_floats_and_offset() {
    let out = run_php(
        r#"
$a = pack('a5A5Z5', 'hi', 'yo', 'ok');
echo bin2hex($a) . "\n";
$u = unpack('a5f1/A5f2/Z5f3', $a);
echo bin2hex($u['f1']) . '|' . $u['f2'] . '|' . $u['f3'] . "\n";

$h = pack('H*h*', 'deadbeef', '1234');
echo bin2hex($h) . "\n";
$uh = unpack('H8hi/h4lo', $h);
echo $uh['hi'] . '|' . $uh['lo'] . "\n";

$fl = pack('gGeE', 1.5, 2.5, 3.25, 4.75);
$ufl = unpack('gf1/Gf2/ed1/Ed2', $fl);
echo $ufl['f1'] . ',' . $ufl['f2'] . ',' . $ufl['d1'] . ',' . $ufl['d2'] . "\n";

$off = unpack('nval', "\x00\x00\x01\x02", 2);
echo $off['val'];
"#,
    );
    assert_eq!(
        out,
        "6869000000796f2020206f6b000000\n6869000000|yo|ok\ndeadbeef2143\ndeadbeef|1234\n1.5,2.5,3.25,4.75\n258"
    );
}

#[test]
fn pack_unpack_repeaters_and_positioning() {
    let out = run_php(
        r#"
$b = pack('C*', 10, 20, 30);
$u = unpack('C*item', $b);
echo json_encode($u) . "\n";
$pos = pack('C@4C', 0xAA, 0xBB);
echo bin2hex($pos);
"#,
    );
    assert_eq!(out, "{\"item1\":10,\"item2\":20,\"item3\":30}\naa000000bb");
}

#[test]
fn pack_unpack_known_bad_controls() {
    // Malformed format code throws ValueError
    let bad_pack = run_php(
        r#"
try {
    pack('z', 1);
    echo 'UNEXPECTED';
} catch (ValueError $e) {
    echo 'ERR:' . $e->getMessage();
}
"#,
    );
    assert!(
        bad_pack.contains("ERR:") && bad_pack.contains("Invalid format type"),
        "got: {bad_pack}"
    );

    // Truncated input returns false with warning
    let trunc = run_php(
        r#"
$r = @unpack('Nval', "\x01\x02");
echo $r === false ? 'FALSE' : 'NOT_FALSE';
"#,
    );
    assert_eq!(trunc, "FALSE");

    // Out-of-range offset throws ValueError
    let bad_off = run_php(
        r#"
try {
    unpack('C', 'a', 5);
    echo 'UNEXPECTED';
} catch (ValueError $e) {
    echo 'OFFSET_ERR';
}
"#,
    );
    assert_eq!(bad_off, "OFFSET_ERR");
}
