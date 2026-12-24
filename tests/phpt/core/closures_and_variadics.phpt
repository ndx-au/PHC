--TEST--
Core closures, arrow functions, and variadic unpacking
--FILE--
<?php
$factor = 3;
$mul = fn(int $x): int => $x * $factor;

function sum_all(int ...$nums): int {
    return array_sum($nums);
}

$items = [1, 2, 3, 4];
$mapped = array_map($mul, $items);
echo sum_all(...$mapped), "\n";
--EXPECT--
30
