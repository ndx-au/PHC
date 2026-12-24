<?php
function expand(&$value, string $base): void {
    if (is_object($value) && isset($value->ref)) $value->ref = $base . '/' . $value->ref;
    if (is_object($value) || is_array($value)) foreach ($value as &$child) { if (is_object($child) || is_array($child)) expand($child, $base); }
}
$object = (object) ['child' => (object) ['ref' => 'relative.json'], 'list' => [(object) ['ref' => 'nested.json']]];
expand($object, '/schemas');
echo $object->child->ref, ':', $object->list[0]->ref, "\n";
class ScopedValues {
    public int $public = 1;
    protected int $protected = 2;
    private int $private = 3;
    public int $uninitialized;
    public function update(): void { foreach ($this as &$value) $value += 10; }
    public function state(): array { return [$this->public, $this->protected, $this->private]; }
}
$values = new ScopedValues;
foreach ($values as $name => &$value) { echo $name, ';'; $value += 1; }
unset($value); echo "\n";
$values->update(); echo implode(',', $values->state()), "\n";
try { foreach ($values as &$value) $value = []; } catch (TypeError $error) { echo "typed reference rejected\n"; }
unset($value);
$plain = (object) ['a' => 1, 'b' => 2];
foreach ($plain as $key => &$value) $value *= 2;
$value = 9; unset($value);
echo json_encode($plain), "\n";
foreach ((object) ['a' => 4] as &$temporary) $temporary++;
echo $temporary, "\n"; unset($temporary);
foreach ([1, 2] as &$temporary) $temporary++;
echo $temporary, "\n"; unset($temporary);
$array = [5, 6]; function &source() { return $GLOBALS['array']; }
foreach (source() as &$value) $value++;
unset($value); echo implode(',', $array), "\n";
class PlainIterator implements Iterator {
    private int $position = 0;
    public function rewind(): void { $this->position = 0; }
    public function valid(): bool { return $this->position < 1; }
    public function current(): mixed { return 1; }
    public function key(): mixed { return 0; }
    public function next(): void { ++$this->position; }
}
try { foreach (new PlainIterator as &$value) {} } catch (Error $error) { echo "iterator rejected\n"; }
$plain = (object) ['a' => 1, 'b' => 2];
foreach ($plain as $key => $value) { echo $key, ':', $value, ';'; $plain->b = 8; }
echo "\n";

$_SESSION = ['number' => 1];
function &session_source() { return $GLOBALS['_SESSION']; }
foreach (session_source() as &$value) $value++;
unset($value); echo $_SESSION['number'], "\n";
