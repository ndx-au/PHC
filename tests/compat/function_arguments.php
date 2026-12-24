<?php
function probe($a = 1, $b = 2, ...$rest) {
    $a = 7;
    echo func_num_args(), ':', json_encode(func_get_args()), ':', func_get_arg(0), "\n";
    try { func_get_arg(99); } catch (ValueError $e) { echo "range\n"; }
}
probe(1, 2, 3);
probe(b: 3, extra: 8);
function ref(&$value) { $value = 9; echo func_get_arg(0), ':', json_encode(func_get_args()), "\n"; }
$value = 1; ref($value);
function extras($one) { echo func_get_arg(1) ? 'true' : 'false', "\n"; }
extras('one', false);
function types(int ...$values) { echo json_encode(func_get_args()), "\n"; }
types('1', '2');
try { func_get_args(); } catch (Error $e) { echo "global\n"; }
