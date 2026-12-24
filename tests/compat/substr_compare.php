<?php
foreach ([['abc', 'abc', 0], ['abc', 'a', 0, null], ['abc', 'b', 1, 1],
    ['abc', 'bc', -2], ['abc', 'abc', -100], ['abc', 'abc', PHP_INT_MIN],
    ['abc', 'x', 3], ['abc', 'x', 4, 0], ['', '', 0], ['aBc', 'BC', 1, 2, true],
    ["a\0b", "\0b", 1], ['abc', 'x', 4], ['abc', 'x', 4, -1]] as $args) {
    try { echo substr_compare(...$args) <=> 0, "\n"; }
    catch (ValueError $error) { echo $error->getMessage(), "\n"; }
}
