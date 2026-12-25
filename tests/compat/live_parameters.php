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
class Driver {
    public static function open(&$options) { $options['key'] = 42; }
}
class Database {
    private static $info = ['a' => ['b' => []]];
    public static function connect($driver, $key, $target) {
        $driver::open(self::$info[$key][$target]);
        echo self::$info[$key][$target]['key'];
    }
}
Database::connect(Driver::class, 'a', 'b');
echo "\n";
class Settings {
    static function put(&$ref, $data) {
        if (is_array($data)) {
            foreach ($data as $k => $v) self::put($ref[$k], $v);
        } else {
            $ref = $data;
        }
    }
    static function save() {
        self::put($GLOBALS['db'], ['key' => ['driver' => 'sqlite']]);
    }
}
Settings::save();
echo $db['key']['driver'], "\n";
