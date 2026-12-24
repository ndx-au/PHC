<?php
global $uninitialized;
var_dump($uninitialized);
$uninitialized = 'global';
function read_global() {
    global $uninitialized, $new_global;
    echo $uninitialized, "\n";
    var_dump($new_global);
    $new_global = 'created';
}
read_global();
echo $new_global, "\n";
