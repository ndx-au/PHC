<?php
class State {
    private array $values = [];
    public function &values(): array { return $this->values; }
    public function replace(array $values): void {
        $current =& $this->values();
        $current = $values;
    }
}
function change(array &$value): void { $value['changed'] = true; }
function &slot(array &$values, string $key) { return $values[$key]; }
function &forward(array &$values, string $key) { return slot($values, $key); }
$state = new State;
$state->replace(['key' => 1]);
change($state->values());
$alias =& forward($state->values(), 'key');
$alias = 9;
echo json_encode($state->values()), "\n";
$copy = $state->values();
$copy['key'] = 17;
echo $state->values()['key'], "\n";
$closure = function &() use (&$alias) { return $alias; };
$next =& $closure();
$next = 12;
$arrow = fn &() => $state->values();
$array =& $arrow();
$array['arrow'] = 3;
echo json_encode($state->values()), "\n";
function &local() { $local = 5; return $local; }
$local =& local();
$local++;
echo $local, "\n";
echo (int) (new ReflectionMethod(State::class, 'values'))->returnsReference();
echo (int) (new ReflectionFunction('local'))->returnsReference(), "\n";
