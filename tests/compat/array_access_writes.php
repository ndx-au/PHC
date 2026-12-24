<?php
$key = new stdClass;
$map = new WeakMap; $map[$key] = [];
$map[$key][] = 'first'; $map[$key][] = 'second';
echo json_encode($map[$key]), "\n";
$map[$key] = 1; $map[$key] += 2;
echo $map[$key], "\n";
$ref =& $map[$key]; $ref = 7;
echo $map[$key], "\n";
$separate = new WeakMap; $separate[$key] = [];
$read = $separate[$key]; $copy = clone $separate;
$copy[$key][] = 'copy';
echo json_encode($separate[$key]), ':', json_encode($copy[$key]), "\n";
$array = new ArrayObject(['list' => []]);
$array['list'][] = 'array';
echo json_encode($array['list']), "\n";
$array['list'] = ['replaced'];
echo json_encode($array['list']), "\n";
class Box implements ArrayAccess {
    private array $data = [];
    public function &offsetGet($key): mixed { return $this->data[$key]; }
    public function offsetSet($key, $value): void { $this->data[$key] = $value; }
    public function offsetExists($key): bool { return isset($this->data[$key]); }
    public function offsetUnset($key): void { unset($this->data[$key]); }
}
$box = new Box; $box['list'] = []; $box['list'][] = 'user';
echo json_encode($box['list']), "\n";

class ValueBox implements ArrayAccess {
    private array $data = [];
    public function offsetGet($key): mixed { return $this->data[$key] ?? null; }
    public function offsetSet($key, $value): void { $this->data[$key] = $value; }
    public function offsetExists($key): bool { return isset($this->data[$key]); }
    public function offsetUnset($key): void { unset($this->data[$key]); }
}
$nested = ['holder' => new ValueBox];
$counter=0;
function holder_key() { global $counter; ++$counter; return 'holder'; }
$nested[holder_key()]['direct'] = 4;
echo $nested['holder']['direct'], ':calls=', $counter, "\n";
$a=[]; $n=0; $a[$n++]['value']=9; echo $n, ':', json_encode($a), "\n";

function write_global_directly() { $GLOBALS['direct_global'] = 'shared'; }
write_global_directly(); echo $direct_global, "\n";
