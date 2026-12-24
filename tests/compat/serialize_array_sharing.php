<?php
// CoW-shared arrays must serialize as copies; object identity keeps r:n; & uses R:n.
$a = [1];
$cow = serialize([$a, $a]);
echo $cow, "\n";
echo str_contains($cow, 'r:') ? "cow-bad\n" : "cow-ok\n";

$o = new stdClass;
$o->a = 1;
$obj = serialize([$o, $o]);
echo $obj, "\n";
echo str_contains($obj, 'r:2') ? "obj-ok\n" : "obj-bad\n";

$b = [1];
$ref = serialize([&$b, &$b]);
echo $ref, "\n";
echo str_contains($ref, 'R:2') ? "ref-ok\n" : "ref-bad\n";
