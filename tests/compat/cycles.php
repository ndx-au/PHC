<?php
// Self-referencing object graphs must print, encode and round-trip like PHP, never crash.
class Node {
    public $name;
    public $next = null;
    public $children = [];
    public function __construct($name) { $this->name = $name; }
}

$a = new stdClass;
$a->self = $a;
$a->list = [1, $a];
var_dump($a);
print_r($a);
echo "\n";
echo var_export($a, true), "\n";

$x = new Node('x');
$y = new Node('y');
$x->next = $y;
$y->next = $x;
$x->children[] = $y;
var_dump($x);
print_r($x);
echo "\n";

var_dump(json_encode($x));
echo json_last_error_msg(), "\n";

$s = serialize($x);
echo $s, "\n";
$u = unserialize($s);
var_dump($u->next->next === $u);
var_dump($u->children[0] === $u->next);
echo $u->next->name, "\n";

var_dump($a == $a, $x === $x->next->next);

$c = clone $x;
var_dump($c->next === $y, $c === $x);

$deep = [];
for ($i = 0; $i < 3; $i++) {
    $deep = ['level' => $i, 'inner' => $deep];
}
echo count($deep, COUNT_RECURSIVE), "\n";
echo json_encode($deep), "\n";
