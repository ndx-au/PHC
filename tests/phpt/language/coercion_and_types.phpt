--TEST--
PHP 8.4 scalar coercion, strict_types, and comparison semantics
--FILE--
<?php
declare(strict_types=1);

function add_ints(int $a, int $b): int {
    return $a + $b;
}

echo add_ints(3, 4), "\n";
var_dump("10" == 10);
var_dump("10" === 10);
var_dump((int)"42px");
var_dump((float)"3.5");
var_dump((bool)"0");
var_dump((bool)"false");

try {
    add_ints("5", 1);
    echo "no error\n";
} catch (TypeError $e) {
    echo "caught TypeError\n";
}
--EXPECT--
7
bool(true)
bool(false)
int(42)
float(3.5)
bool(false)
bool(true)
caught TypeError
