<?php
namespace Callables;
use function array_sum as sumValues;
function named($a): int {return $a+1;}
$local=named(...);$global=strlen(...);$alias=sumValues(...);
echo $local(2), ':', $global('abc'), ':', $alias([1,2,3]), "\n";
echo (new \ReflectionFunction($local))->getName(), "\n";
