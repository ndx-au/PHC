<?php
namespace Sources {
    class Shared {}
    function Shared(): int { return 7; }
    const Shared = 9;
}
namespace Imports {
    use Sources\{Shared as Alias, function Shared as Alias, const Shared as Alias};
    echo get_class(new Alias()), ':', Alias(), ':', Alias, "\n";
    $call=Alias(...);echo $call(), ':', (new \ReflectionFunction($call))->getName(), "\n";
    use function array_sum as SumValues;
    echo SUMVALUES([1,2,3]), "\n";
    try {echo ALIAS;}catch(\Error $e){echo "constant-case\n";}
}
