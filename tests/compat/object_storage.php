<?php
class Store {
    public static $static;
    public $property;
}
$a = new stdClass; $b = new stdClass; $c = new stdClass;
$s = new SplObjectStorage;
$s->attach($a, 'first'); $s[$b] = 'second';
echo count($s), ':', $s[$a], ':', $s[$b], "\n";
$store = new Store; $store->property = $s; Store::$static = $s;
$store->property[$a] = 'property'; Store::$static[$b] = 'static';
echo $s[$a], ':', $s[$b], ':', isset(Store::$static[$a]) ? 'yes' : 'no', "\n";
foreach ($s as $key => $object) { echo $key, ':', $s->getInfo(), ','; $s->setInfo('updated'); }
echo "\n", $s[$a], ':', $s[$b], "\n";
unset(Store::$static[$a]);
$s[$c] = 'third';
echo count($s), ':', (int)$s->contains($a), ':', $s[$c], "\n";
try { $s[$a]; } catch (UnexpectedValueException $e) { echo "missing\n"; }
