--TEST--
String search, formatting, and regex operations
--FILE--
<?php
$s = "Hello, PHP 8.4 World!";
var_dump(str_contains($s, "PHP 8.4"));
var_dump(str_starts_with($s, "Hello"));
var_dump(str_ends_with($s, "World!"));
echo sprintf("%s=%04d", "id", 42), "\n";
echo preg_replace('/\d+\.\d+/', 'X.Y', $s), "\n";
--EXPECT--
bool(true)
bool(true)
bool(true)
id=0042
Hello, PHP X.Y World!
