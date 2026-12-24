--TEST--
Array higher-order functions, spread, and destructuring
--FILE--
<?php
$base = [1, 2, 3];
$extended = [...$base, 4, 5];
$evens = array_values(array_filter($extended, fn($n) => $n % 2 === 0));
$total = array_reduce($evens, fn($acc, $n) => $acc + $n, 0);
[$first, $second] = $evens;
echo "$first,$second:$total\n";
--EXPECT--
2,4:6
