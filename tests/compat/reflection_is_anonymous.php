<?php
function named_for_reflection() {}
$closure = function () {};
$arrow = fn () => 1;
$first = strlen(...);
    $cases = [
    'closure' => new ReflectionFunction($closure),
    'arrow' => new ReflectionFunction($arrow),
    'named' => new ReflectionFunction('named_for_reflection'),
    'internal' => new ReflectionFunction('strlen'),
    'first' => new ReflectionFunction($first),
];
foreach ($cases as $label => $reflector) {
    echo $label, '=', (int) $reflector->isAnonymous(), '/', (int) $reflector->isClosure(), "\n";
}
