<?php
function change_value(&$value) { $value .= '-changed'; }
$value = 'before';
$args = [&$value];
call_user_func_array('change_value', $args);
echo $value, '|', $args[0], "\n";
$named = ['value' => &$value];
call_user_func_array('change_value', $named);
echo $value, "\n";
$copy = [$value];
call_user_func_array(function ($item) { $item = 'local'; }, $copy);
echo $copy[0], "\n";
try {
    call_user_func_array(function (&$item) {
        $item = 'retained';
        throw new Exception('stop');
    }, [&$value]);
} catch (Exception $error) { echo $value, "\n"; }
$array = [3, 1, 2];
call_user_func_array('sort', [&$array]);
echo implode(',', $array), "\n";
$value = 'shared';
@call_user_func_array(function (&...$items) {
    echo 'variadic=', count($items), "\n";
    foreach ($items as &$item) { $item .= '!'; }
}, [&$value, 'temporary']);
echo $value, "\n";
