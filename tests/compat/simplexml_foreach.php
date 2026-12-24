<?php
$svg = simplexml_load_string('<svg viewBox="0 0 8 8"><path d="M0 0h8v8z"/><g><circle cx="1" cy="1" r="1"/></g></svg>');
$n = 0;
foreach ($svg as $name => $child) {
    $n++;
    echo $name, ' ', (int) method_exists($child, 'asXML'), ' ';
}
echo $n, "\n";
echo $svg->asXML() !== false ? 'xml' : 'no';
echo "\n";
