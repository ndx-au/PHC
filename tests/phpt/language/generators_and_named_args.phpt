--TEST--
Generators and named arguments
--FILE--
<?php
function range_gen(int $start, int $end, int $step = 1): Generator {
    for ($i = $start; $i <= $end; $i += $step) {
        yield $i;
    }
}

$vals = iterator_to_array(range_gen(end: 9, start: 1, step: 2));
echo implode(',', $vals), "\n";
--EXPECT--
1,3,5,7,9
