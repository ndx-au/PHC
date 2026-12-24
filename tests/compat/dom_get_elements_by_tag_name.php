<?php
$impl = new DOMImplementation();
$doc = $impl->createDocument(null, '');
$html = $doc->createElement('html');
$body = $doc->createElement('body');
$p = $doc->createElement('p');
$script = $doc->createElement('script');
$body->appendChild($p);
$body->appendChild($script);
$html->appendChild($body);
$doc->appendChild($html);
echo $doc->getElementsByTagName('body')->length, ' ';
echo $body->getElementsByTagName('script')->length, ' ';
echo $body->getElementsByTagName('p')->length, ' ';
echo $body->getElementsByTagName('body')->length, ' ';
echo $body->getElementsByTagName('*')->length, "\n";
