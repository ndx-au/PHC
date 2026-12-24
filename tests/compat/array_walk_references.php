<?php
function show($value) { echo json_encode($value), "\n"; }
$data = ['base' => ['field' => ['id' => 'x']]];
$alias =& $data['base'];
array_walk($data, function (&$table) {
    $table['entity type'] = 'node';
    array_walk($table, function (&$definition) {
        if (is_array($definition)) $definition['entity_type'] = 'node';
    });
});
show($data); show($alias);
$data = ['a' => 1, 'b' => 2, 'c' => 3];
$copy = $data;
$seen = [];
array_walk($data, function (&$value, $key) use (&$data, &$seen) {
    $seen[] = "$key:$value";
    if ($key === 'a') { $data['b'] = 20; unset($data['c']); $data['d'] = 4; }
    $value *= 10;
});
show($seen); show($data); show($copy);
$data = ['a' => 1, 'b' => 2]; $alias =& $data['a'];
try { array_walk($data, function (&$value) { $value++; throw new Exception('stop'); }); }
catch (Exception $e) { show($data); show($alias); }
$data = ['nested' => ['x' => 2, 'y' => 3]];
$alias =& $data['nested']['x'];
array_walk_recursive($data, function (&$value, $key, $extra) { $value += $extra; }, 10);
show($data); show($alias);
// By-value callbacks leave their inputs unchanged; nested native calls do not
// inherit callback argument paths.
$data = [1, 2];
array_walk($data, function ($value) { $value++; array_reverse([9,8]); });
show($data);
