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
fn create_element_ns_and_get_elements_by_tag_name_ns() {
    let out = run_php(
        r#"
$doc = new DOMDocument();
$root = $doc->createElementNS('http://example.com/ns1', 'ns1:root');
$doc->appendChild($root);
$child = $doc->createElementNS('http://example.com/ns2', 'ns2:item', 'hello');
$root->appendChild($child);
$def = $doc->createElementNS('http://example.com/default', 'entry', 'world');
$root->appendChild($def);

echo "root=" . $root->namespaceURI . "|" . $root->prefix . "|" . $root->localName . "\n";
echo "def=" . $def->namespaceURI . "|" . $def->prefix . "|" . $def->localName . "\n";

$m1 = $doc->getElementsByTagNameNS('http://example.com/ns2', 'item');
echo "m1=" . $m1->length . ":" . $m1->item(0)->textContent . "\n";

$m2 = $doc->getElementsByTagNameNS('*', 'item');
echo "m2=" . $m2->length . "\n";

$m3 = $doc->getElementsByTagNameNS('http://example.com/ns1', '*');
echo "m3=" . $m3->length . "\n";

$m4 = $doc->getElementsByTagNameNS('*', '*');
echo "m4=" . $m4->length . "\n";

$m5 = $root->getElementsByTagNameNS('http://example.com/default', 'entry');
echo "m5=" . $m5->length . ":" . $m5->item(0)->textContent . "\n";
"#,
    );
    assert_eq!(
        out,
        "root=http://example.com/ns1|ns1|root\ndef=http://example.com/default||entry\nm1=1:hello\nm2=1\nm3=1\nm4=3\nm5=1:world\n"
    );
}

#[test]
fn import_node_deep_and_shallow_preserves_namespaces() {
    let out = run_php(
        r#"
$src = new DOMDocument();
$src->loadXML('<a:root xmlns:a="http://example.com/a"><a:child>val</a:child></a:root>');
$srcRoot = $src->getElementsByTagNameNS('http://example.com/a', 'root')->item(0);

$dst = new DOMDocument();
$deep = $dst->importNode($srcRoot, true);
$dst->appendChild($deep);
$kids = $dst->getElementsByTagNameNS('http://example.com/a', 'child');
echo "deep=" . $kids->length . ":" . $kids->item(0)->textContent . "\n";

$dst2 = new DOMDocument();
$shallow = $dst2->importNode($srcRoot, false);
$dst2->appendChild($shallow);
$kids2 = $dst2->getElementsByTagNameNS('http://example.com/a', 'child');
echo "shallow=" . $kids2->length . ":" . $shallow->namespaceURI . "\n";
"#,
    );
    assert_eq!(out, "deep=1:val\nshallow=0:http://example.com/a\n");
}

#[test]
fn c14n_canonicalizes_attributes_namespaces_empty_elements_and_comments() {
    let out = run_php(
        r#"
$doc = new DOMDocument();
$doc->loadXML('<?xml version="1.0"?><root z="1" a="2" xmlns:b="http://b.example" xmlns:a="http://a.example"><empty/><!-- secret --></root>');
echo "nocomment=" . $doc->C14N() . "\n";
echo "withcomment=" . $doc->C14N(false, true) . "\n";
"#,
    );
    assert_eq!(
        out,
        "nocomment=<root xmlns:a=\"http://a.example\" xmlns:b=\"http://b.example\" a=\"2\" z=\"1\"><empty></empty></root>\nwithcomment=<root xmlns:a=\"http://a.example\" xmlns:b=\"http://b.example\" a=\"2\" z=\"1\"><empty></empty><!-- secret --></root>\n"
    );
}

#[test]
fn load_html_and_xml_parser_sax_preserved() {
    let out = run_php(
        r#"
// Tolerant HTML parsing via DOMDocument::loadHTML()
$html = new DOMDocument();
$html->loadHTML('<div><p>Hello<br>World</p></div>');
$ps = $html->getElementsByTagName('p');
echo "html=" . $ps->length . "\n";

// Streaming SAX via xml_parser_* (quick-xml)
$events = [];
$p = xml_parser_create();
xml_set_element_handler(
    $p,
    function($parser, $name, $attrs) use (&$events) { $events[] = "S:$name"; },
    function($parser, $name) use (&$events) { $events[] = "E:$name"; }
);
xml_parse($p, '<doc><item/></doc>', true);
xml_parser_free($p);
echo "sax=" . implode(',', $events) . "\n";
"#,
    );
    assert_eq!(out, "html=1\nsax=S:DOC,S:ITEM,E:ITEM,E:DOC\n");
}

#[test]
fn dom_ns_known_bad_controls_fail_closed() {
    let out = run_php(
        r#"
libxml_use_internal_errors(true);
$doc = new DOMDocument();

// Invalid QName / namespace combinations in createElementNS
$bad1 = $doc->createElementNS('http://example.com', '');
$bad2 = $doc->createElementNS('http://example.com', 'a:b:c');
$bad3 = $doc->createElementNS('http://example.com', '123invalid');
$bad4 = $doc->createElementNS('', 'p:local');
$bad5 = $doc->createElementNS('http://example.com', 'xmlns:foo');
echo "bad=" . ($bad1 === false && $bad2 === false && $bad3 === false && $bad4 === false && $bad5 === false ? 'all_false' : 'unexpected') . "\n";
echo "has_err=" . (libxml_get_last_error() !== false ? 'yes' : 'no') . "\n";

// External entity / network DTD payload rejected
$xxe = new DOMDocument();
$ok1 = $xxe->loadXML('<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><root>&xxe;</root>');
$ok2 = $xxe->loadXML('<!DOCTYPE foo SYSTEM "http://127.0.0.1/evil.dtd"><root/>');
echo "xxe=" . ($ok1 === false && $ok2 === false ? 'blocked' : 'leaked') . "\n";
"#,
    );
    assert_eq!(out, "bad=all_false\nhas_err=yes\nxxe=blocked\n");
}

#[test]
fn c14n_memory_budget_trips_deterministically() {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    iso.limits.max_memory_bytes = 1024 * 1024;
    let src = r#"<?php
$payload = str_repeat('0123456789abcdef', 18000);
$doc = new DOMDocument();
$doc->loadXML('<root><item>' . $payload . '</item></root>');
$doc->C14N();
echo "UNREACHABLE";
"#;
    let outcome = iso.execute_source(src, None);
    assert!(
        outcome.fatal.is_some(),
        "expected memory_limit fatal on oversized C14N payload, got {outcome:?}"
    );
    let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
    assert!(!out.contains("UNREACHABLE"));
}
