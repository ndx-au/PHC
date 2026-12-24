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
fn domxpath_query_axes_predicates_and_namespaces() {
    let out = run_php(
        r#"
$xml = '<catalog xmlns:bk="http://example.com/books" xmlns:ed="http://example.com/ed">
  <bk:book id="b1" lang="en"><bk:title>Rust</bk:title><bk:price>30</bk:price></bk:book>
  <bk:book id="b2" lang="fr"><bk:title>PHP</bk:title><bk:price>20</bk:price></bk:book>
  <bk:book id="b3" lang="en" hidden="1"><bk:title>XML</bk:title><bk:price>10</bk:price></bk:book>
</catalog>';
$doc = new DOMDocument();
$doc->loadXML($xml);
$xp = new DOMXPath($doc);
$xp->registerNamespace('b', 'http://example.com/books');

// Namespace + predicate
$en = $xp->query('//b:book[@lang="en" and not(@hidden)]/b:title');
echo "en=" . $en->length . ":" . $en->item(0)->textContent . "\n";

// position() and last()
$second = $xp->query('//b:book[position()=2]/b:title');
echo "pos2=" . $second->item(0)->textContent . "\n";
$last = $xp->query('//b:book[last()]/b:title');
echo "last=" . $last->item(0)->textContent . "\n";

// Complex axes: following-sibling, preceding-sibling, parent, ancestor, descendant, self, @*
$fs = $xp->query('//b:book[@id="b1"]/following-sibling::b:book');
echo "fs=" . $fs->length . "\n";
$ps = $xp->query('//b:book[@id="b3"]/preceding-sibling::b:book');
echo "ps=" . $ps->length . "\n";
$par = $xp->query('//b:title[.="PHP"]/parent::b:book');
echo "par=" . $par->item(0)->getAttribute('id') . "\n";
$anc = $xp->query('//b:title[.="PHP"]/ancestor::catalog');
echo "anc=" . $anc->length . "\n";
$desc = $xp->query('/catalog/descendant::b:price');
echo "desc=" . $desc->length . "\n";
$self = $xp->query('//b:book[@id="b2"]/self::b:book');
echo "self=" . $self->length . "\n";
$attrs = $xp->query('//b:book[@id="b1"]/@*');
echo "attrs=" . $attrs->length . "\n";
"#,
    );
    assert_eq!(
        out,
        "en=1:Rust\npos2=PHP\nlast=XML\nfs=2\nps=2\npar=b2\nanc=1\ndesc=3\nself=1\nattrs=2\n"
    );
}

#[test]
fn domxpath_evaluate_scalar_and_functions() {
    let out = run_php(
        r#"
$xml = '<items>
  <item price="10">  Alpha  Beta </item>
  <item price="25">Gamma</item>
  <item price="15">Alpha Two</item>
</items>';
$doc = new DOMDocument();
$doc->loadXML($xml);
$xp = new DOMXPath($doc);

echo "count=" . $xp->evaluate('count(//item)') . "\n";
echo "sum=" . $xp->evaluate('sum(//item/@price)') . "\n";
echo "string=" . $xp->evaluate('string(//item[2])') . "\n";
echo "concat=" . $xp->evaluate('concat("A", "-", //item[2])') . "\n";
echo "contains=" . ($xp->evaluate('contains(//item[1], "Beta")') ? 'true' : 'false') . "\n";
echo "starts=" . ($xp->evaluate('starts-with(//item[3], "Alpha")') ? 'true' : 'false') . "\n";
echo "norm=" . $xp->evaluate('normalize-space(//item[1])') . "\n";
echo "bool_t=" . ($xp->evaluate('boolean(//item)') ? 'true' : 'false') . "\n";
echo "bool_f=" . ($xp->evaluate('not(//item)') ? 'true' : 'false') . "\n";
echo "num=" . $xp->evaluate('number(//item[2]/@price)') . "\n";
$nodes = $xp->evaluate('//item[starts-with(., "Alpha")]');
echo "nodes=" . $nodes->length . "\n";
"#,
    );
    assert_eq!(
        out,
        "count=3\nsum=50\nstring=Gamma\nconcat=A-Gamma\ncontains=true\nstarts=true\nnorm=Alpha Beta\nbool_t=true\nbool_f=false\nnum=25\nnodes=2\n"
    );
}

#[test]
fn simplexml_xpath_with_namespaces_and_predicates() {
    let out = run_php(
        r#"
$xml = '<feed xmlns:atom="http://www.w3.org/2005/Atom">
  <atom:entry id="1"><atom:title>First</atom:title></atom:entry>
  <atom:entry id="2"><atom:title>Second</atom:title></atom:entry>
</feed>';
$sxe = new SimpleXMLElement($xml);
$sxe->registerXPathNamespace('a', 'http://www.w3.org/2005/Atom');
$entries = $sxe->xpath('//a:entry[@id="2"]/a:title');
echo "count=" . count($entries) . "\n";
echo "title=" . (string)$entries[0] . "\n";

$bad = $sxe->xpath('///[[[invalid');
echo "bad=" . ($bad === false ? 'false' : 'not-false') . "\n";
"#,
    );
    assert_eq!(out, "count=1\ntitle=Second\nbad=false\n");
}

#[test]
fn xpath_known_bad_controls_fail_closed() {
    let out = run_php(
        r#"
libxml_use_internal_errors(true);
$doc = new DOMDocument();
$doc->loadXML('<root><item>ok</item></root>');
$xp = new DOMXPath($doc);

// 1. Malformed XPath expression
libxml_clear_errors();
$r1 = $xp->query('///[[[malformed');
$e1 = libxml_get_last_error();
echo "malformed=" . ($r1 === false ? 'false' : 'other') . ":" . ($e1 !== false ? 'err' : 'noerr') . "\n";

// 2. Unregistered namespace prefix
libxml_clear_errors();
$r2 = $xp->query('//unregistered:item');
$e2 = libxml_get_last_error();
echo "unreg=" . ($r2 === false ? 'false' : 'other') . ":" . ($e2 !== false ? 'err' : 'noerr') . "\n";

// 3. External entity / doc() network or file URI payload
libxml_clear_errors();
$r3 = $xp->evaluate('doc("file:///etc/passwd")');
echo "doc_uri=" . ($r3 === false ? 'false' : 'other') . "\n";

// 4. XXE in loadXML rejected
$xxe = new DOMDocument();
$ok = $xxe->loadXML('<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><root>&xxe;</root>');
echo "xxe=" . ($ok === false ? 'false' : 'other') . "\n";
"#,
    );
    assert_eq!(
        out,
        "malformed=false:err\nunreg=false:err\ndoc_uri=false\nxxe=false\n"
    );
}

#[test]
fn xpath_memory_budget_trips_deterministically() {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    // Set a tight memory limit (512 KiB) and run XPath over a ~200 KiB XML document
    // (4x reserve_native budget exceeds 512 KiB).
    iso.limits.max_memory_bytes = 1024 * 1024;
    let src = r#"<?php
$payload = str_repeat('0123456789abcdef', 18000);
$doc = new DOMDocument();
$doc->loadXML('<root><item>' . $payload . '</item></root>');
$xp = new DOMXPath($doc);
$xp->query('//item');
echo "UNREACHABLE";
"#;
    let outcome = iso.execute_source(src, None);
    assert!(
        outcome.fatal.is_some(),
        "expected memory_limit fatal on oversized XPath payload, got {outcome:?}"
    );
    let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
    assert!(!out.contains("UNREACHABLE"));
}

#[cfg(not(feature = "xsl3"))]
#[test]
fn xsl_extension_remains_opt_in_by_default() {
    let out = run_php(r#"echo extension_loaded('xsl') ? 'loaded' : 'absent';"#);
    assert_eq!(out, "absent");
}

#[test]
fn xpath_tracks_mutations_through_results_and_lazy_children() {
    let out = run_php(
        r#"
$d = new DOMDocument();
$d->loadXML('<root><item>one</item><item>two</item></root>');
$x = new DOMXPath($d);
echo $x->query('//item')->length, "\n";
$second = $x->query('//item')->item(1);
$second->setAttribute('flag', 'on');
echo $x->query('//item[@flag="on"]')->item(0)->textContent, "\n";
$root = $d->documentElement;
echo $root->firstChild->nextSibling->textContent, "\n";
$extra = $d->createElement('item', 'three');
$root->appendChild($extra);
echo $x->evaluate('count(//item)'), ':', $root->textContent, "\n";
$root->removeChild($extra);
echo $x->query('//item')->length, "\n";
$d->loadXML('<new><leaf/></new>');
echo $d->documentElement->nodeName, ':', $x->query('//item')->length, "\n";
"#,
    );
    assert_eq!(out, "2\ntwo\ntwo\n3:onetwothree\n2\nnew:0\n");
}

#[test]
fn loading_and_counting_do_not_wrap_descendants() {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    let outcome = iso.execute_source(
        r#"<?php
$d = new DOMDocument();
$d->loadXML('<root>' . str_repeat('<item>text</item>', 1000) . '</root>');
$x = new DOMXPath($d);
echo $x->evaluate('count(//item)'), ':', $x->evaluate('count(//item)');
"#,
        None,
    );
    assert_eq!(outcome.exit_code, 0, "{outcome:?}");
    assert_eq!(iso.take_output(), b"1000:1000");
    assert!(iso.arena.len() < 10);
}
