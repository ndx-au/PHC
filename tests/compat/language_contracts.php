<?php
function alias_pair(&$x, &$y) { $x = 10; echo $y, ','; }
$a = 1; alias_pair($a, $a); echo $a, "\n";
function change_then_throw(&$x) { $x = 10; throw new Exception(); }
$a = 1; try { change_then_throw($a); } catch (Exception $e) {} echo $a, "\n";
$a = [1]; $r =& $a[0]; $r = 7; $b = $a; $r = 9; echo $a[0], $b[0], "\n";
$a = [1]; foreach ($a as &$v) { $a[0] = 9; } echo $a[0]; $v = 7; echo $a[0], "\n";
unset($v);
function set_ref(&$x) { $x = 8; }
$a = [1]; set_ref(x: $a[0]); echo $a[0]; set_ref(...$a); echo $a[0], "\n";
$x = 1; $a = [&$x]; $b = $a; $b[0] = 7; echo $x, $a[0], "\n";
$a = [1]; $before = $a; $r =& $a[0]; $r = 5; echo $a[0], $before[0], "\n";
function variadic_refs(&...$args) { foreach ($args as &$arg) { $arg += 2; } }
$a = 1; $b = 2; variadic_refs($a, $b); echo $a, $b, "\n";
function array_return(): array { return 123; }
function union_return(): int|string { return []; }
foreach (['array_return', 'union_return'] as $call) {
    try { $call(); } catch (TypeError $e) { echo "return-type\n"; }
}
class TypedContract { public int $x = 1; }
$c = new TypedContract();
try { $c->x = 'bad'; } catch (TypeError $e) { echo "property-type\n"; }
$r =& $c->x;
try { $r = 'bad'; } catch (TypeError $e) { echo "alias-type\n"; }
echo $c->x, "\n";
class ReadonlyContract { public function __construct(public readonly int $x = 2) {} }
$c = new ReadonlyContract();
try { $c->x = 3; } catch (Error $e) { echo "readonly\n"; }
try { unset($c->x); } catch (Error $e) { echo "readonly-unset\n"; }
echo $c->x, "\n";
echo 'sum=' . 1 + 2, "\n";
var_dump(['a' => 1, 'b' => 2] === ['b' => 2, 'a' => 1]);
$a = [0, 1]; unset($a[1]); var_dump($a === [0]);
var_dump('9007199254740992' == '9007199254740993');
var_dump('9007199254740992' <=> '9007199254740993');
