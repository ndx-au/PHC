<?php
$dom = new DOMDocument();
$ok = $dom->loadHTML('<!DOCTYPE html><html><head><meta http-equiv="Content-Type" content="text/html; charset=utf-8" /></head><body><a href="/" class="nav" data-x="&lt;front&gt;"></a></body></html>');
$node = $dom->getElementsByTagName('body')->item(0)->firstChild;
echo (int) $ok, ' ', $node->nodeName, ' ', $node->getAttribute('class'), ' ', $node->getAttribute('href'), ' ', $node->getAttribute('data-x'), ' ', (int) $node->hasAttribute('class'), ' ', (int) $node->hasAttribute('id'), "\n";
$node->setAttribute('class', 'nav is-active');
$node->setAttribute('aria-current', 'page');
echo $dom->saveXML($node, LIBXML_NOEMPTYTAG), "\n";
