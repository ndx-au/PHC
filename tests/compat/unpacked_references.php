<?php
function increment(&$value) { ++$value; echo $value, "\n"; }
increment(...[1]);
$x = 10;
increment(...array_merge([], [&$x]));
var_dump($x);
$callback = function ($name, &$context) {
    $context['finished'] = 1;
    $context['results'][] = $name;
};
$finished = 0;
$results = [];
$context = ['finished' => &$finished, 'results' => &$results];
$callback(...array_merge(['work'], [&$context]));
var_dump($finished, $results);
$args = [3];
increment(...$args);
var_dump($args);
$merged = array_merge(['x' => &$x], ['x' => 80]);
$merged['x']++;
var_dump($x, $merged['x']);
$merged = array_merge([7 => &$x], [9 => &$x]);
$merged[1]++;
var_dump($x, $merged[0]);
$ordered = array_merge(['a' => 1, 'b' => 2], ['a' => 3]);
echo implode(',', array_keys($ordered)), "\n";
$spread = [...[&$x]];
increment(...$spread);
var_dump($x);
$literal = ['a' => &$x, 'a' => 100];
$literal['a']++;
var_dump($x, $literal['a']);
