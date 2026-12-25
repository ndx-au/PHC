<?php
// Nested calls must see both native writebacks and PHP dimension writes.
function dispatch($callback, ...$args) {
    if (empty($args[0])) {
        array_unshift($args, 'first', 'second');
    }
    ob_start();
    call_user_func_array($callback, $args);
    return ob_get_clean();
}

function patch_calls($calls) {
    foreach ($calls as $i => $call) {
        $calls[$i][1] = ['injected'];
        count($calls);
    }
    return $calls;
}

echo dispatch(function ($a, $b) { echo "$a $b\n"; });
echo patch_calls([['init', []]])[0][1][0], "\n";
