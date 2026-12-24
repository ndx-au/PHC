<?php
$impl = new DOMImplementation();
$doc = $impl->createDocument(null, '');
echo (int) ($doc->documentElement === null), ' ';
$html = $doc->createElement('html');
$body = $doc->createElement('body');
$p = $doc->createElement('p');
$p->setAttribute('id', 'x');
$p->setIdAttribute('id', true);
$t = $doc->createTextNode('hi');
$p->appendChild($t);
$body->appendChild($p);
$html->appendChild($body);
$doc->appendChild($html);
echo $html->parentNode->nodeName, ' ';
echo $p->parentNode->tagName, ' ';
echo $t->parentNode->tagName, ' ';
echo $doc->documentElement->tagName, ' ';
echo (int) $html->hasChildNodes(), ' ';
$n = 0;
foreach ($body->childNodes as $child) {
    $n++;
    echo $child->tagName, $child->parentNode === $body ? '=' : '!', ' ';
}
echo $n, ' ';
$imported = $doc->importNode($p, true);
echo $imported->tagName, ' ', $imported->firstChild->data, "\n";
