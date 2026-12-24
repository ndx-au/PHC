--TEST--
Array usort and array_column
--FILE--
<?php
$rows = [
    ['name' => 'charlie', 'score' => 20],
    ['name' => 'alice', 'score' => 30],
    ['name' => 'bob', 'score' => 10],
];
usort($rows, fn($a, $b) => $b['score'] <=> $a['score']);
echo implode(',', array_column($rows, 'name')), "\n";
--EXPECT--
alice,charlie,bob
