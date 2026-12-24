<?php
$a = new stdClass; $b = new stdClass;
$map = new WeakMap;
$map[$a] = 'first'; $map[$b] = null;
echo count($map), ':', $map[$a], ':', (int)isset($map[$a]), ':', (int)isset($map[$b]), "\n";
foreach ($map as $object => $value) { echo $object === $a ? 'a' : 'b', '=', $value ?? 'null', ','; }
echo "\n";
$copy = clone $map; $copy[$a] = 'copy'; unset($copy[$b]);
echo $map[$a], ':', $copy[$a], ':', count($map), ':', count($copy), "\n";
$ref = WeakReference::create($a);
echo (int)($ref->get() === $a), ':', (int)($ref === WeakReference::create($a)), "\n";
try { $map[1] = 'bad'; } catch (TypeError $e) { echo "object-only\n"; }
unset($map[$a]);
try { $map[$a]; } catch (Error $e) { echo "missing\n"; }
