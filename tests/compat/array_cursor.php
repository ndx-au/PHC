<?php
$a = ['first' => 10, 'second' => 20, 'third' => 30];
var_dump(current($a), key($a), next($a), key($a));
$b = $a;
var_dump(end($b), current($a), $a === $b, prev($b));
var_dump(next($b), next($b), key($b), prev($b), reset($b));
unset($a['first']);
var_dump(current($a));
unset($a['second']);
var_dump(current($a));
$callbacks = ['one'];
$alias =& $callbacks;
reset($alias);
$count = 0;
while ($callback = current($alias)) {
    echo $callback, "\n";
    if ($callback === 'one') $callbacks[] = 'two';
    next($alias);
    if (++$count > 4) { echo "cursor failed\n"; break; }
}
var_dump(current($callbacks), key($callbacks));
$empty = [];
var_dump(reset($empty), next($empty), end($empty), key($empty));
$values = [false, null, 0];
var_dump(current($values), key($values), next($values), key($values));

// A native cursor update must write back through a property dimension.
class Priorities {
    private array $iterations = [];

    public function run() {
        $level = 0;
        $this->iterations[$level] = [0, 1, 10];
        // Bound the loop so a lost cursor update fails instead of hanging.
        for ($i = 0; $i < 4; ++$i) {
            var_dump(current($this->iterations[$level]));
            if (next($this->iterations[$level]) === false) break;
        }
        var_dump(key($this->iterations[$level]));
    }
}
(new Priorities)->run();
