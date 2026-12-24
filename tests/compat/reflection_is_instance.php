<?php
class ReflectParent {}
class ReflectChild extends ReflectParent {}
interface ReflectContract {}
class ReflectService implements ReflectContract {}
$parent = new ReflectParent();
$child = new ReflectChild();
$service = new ReflectService();
$reflectParent = new ReflectionClass(ReflectParent::class);
$reflectChild = new ReflectionClass(ReflectChild::class);
$reflectContract = new ReflectionClass(ReflectContract::class);
echo (int) $reflectParent->isInstance($parent),
    (int) $reflectParent->isInstance($child),
    (int) $reflectChild->isInstance($parent),
    (int) $reflectChild->isInstance($child),
    (int) $reflectContract->isInstance($service),
    (int) $reflectContract->isInstance($parent),
    (int) $reflectParent->isInstance($service),
    "\n";
try {
    $reflectParent->isInstance('ReflectParent');
    echo "no type error\n";
} catch (TypeError $error) {
    echo "type error\n";
}
