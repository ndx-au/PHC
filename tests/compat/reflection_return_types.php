<?php
namespace ReturnTypes;
use DateTimeImmutable as Clock;
class A {}
class B {}
function plain() {}
function named(): ?Clock {}
function both(): A|B {}
class Owner {
    public function method(): ?Clock {}
    public function __invoke(): A {}
    public static function mixedResult(): mixed {}
}
$owner=new Owner();
$values=[new \ReflectionFunction(__NAMESPACE__.'\\plain'),new \ReflectionFunction(__NAMESPACE__.'\\named'),new \ReflectionFunction(__NAMESPACE__.'\\both'),new \ReflectionFunction(fn(): ?Clock => null),new \ReflectionFunction(named(...)),new \ReflectionFunction($owner->method(...)),new \ReflectionFunction(\Closure::fromCallable($owner)),new \ReflectionMethod(Owner::class,'method'),new \ReflectionMethod(Owner::class,'mixedResult')];
foreach ($values as $reflection) {
    $type=$reflection->getReturnType();
    echo (int)$reflection->hasReturnType(), ':';
    if($type===null) {echo "none\n";continue;}
    echo get_class($type), ':', (string)$type, ':', (int)$type->allowsNull();
    if($type instanceof \ReflectionNamedType) echo ':', $type->getName(), ':', (int)$type->isBuiltin();
    echo "\n";
}
