<?php
class LocalFailure extends RuntimeException {
    public static $count = 1;
}
class DerivedFailure extends LocalFailure {}
foreach (['RuntimeException', 'LocalFailure'] as $name) {
    echo (int)class_exists($name), (int)in_array($name, get_declared_classes(), true), "\n";
}
echo (new ReflectionClass(LocalFailure::class))->getParentClass()->getName(), "\n";
DerivedFailure::$count++;
echo (new ReflectionProperty(LocalFailure::class, 'count'))->getValue(), "\n";
