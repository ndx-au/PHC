<?php
$impl = new DOMImplementation();
$doc = $impl->createDocument(null, 'html');
$anchor = $doc->createElement('a');
$anchor->setAttribute('href', '/');
$anchor->appendChild($doc->createTextNode('hi'));
echo $anchor->tagName, ' ', $anchor->nodeType, ' ', XML_ELEMENT_NODE, ' ', $anchor->getAttribute('href'), ' ', $anchor->firstChild->nodeName, ' ', $anchor->firstChild->nodeType, "\n";
