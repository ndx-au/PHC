<?php
namespace Owners;
class ParentType {
    const DEFAULT_VALUE = 7;
    function method($value = self::DEFAULT_VALUE) {}
    static function late() { return static::class; }
}
class ChildType extends ParentType {}
function named($value = ParentType::DEFAULT_VALUE) {}
$method = new \ReflectionMethod(ChildType::class, 'method');
$param = $method->getParameters()[0];
echo $method->class, ':', $method->getDeclaringClass()->getName(), "\n";
echo $param->getDeclaringClass()->getName(), ':', $param->getDeclaringFunction()->getName(), ':', $param->getDefaultValue(), "\n";
$param = (new \ReflectionFunction(__NAMESPACE__ . '\named'))->getParameters()[0];
echo $param->getDeclaringClass() === null ? 'global' : 'wrong', ':', $param->getDeclaringFunction()->getName(), ':', $param->getDefaultValue(), "\n";
echo (new \ReflectionMethod(ChildType::class, 'late'))->invoke(null), "\n";
