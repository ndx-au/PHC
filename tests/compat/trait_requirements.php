<?php
trait RequiredMethod { abstract public function run(); }
trait Implementation { public function run() { return 'trait'; } }
trait Nested { use RequiredMethod; }
class BaseImplementation { public function run() { return 'parent'; } }
class InheritedImplementation extends BaseImplementation { use RequiredMethod; }
class TraitFirst { use Implementation, RequiredMethod; }
class RequirementFirst { use RequiredMethod, Implementation; }
class OwnImplementation extends BaseImplementation { use Nested; public function run() { return 'own'; } }
foreach ([InheritedImplementation::class, TraitFirst::class, RequirementFirst::class, OwnImplementation::class] as $class) {
 echo (new $class)->run(), ':', (new ReflectionMethod($class, 'run'))->getDeclaringClass()->getName(), ':';
 $r=new ReflectionClass($class);
 echo implode(',', $r->getTraitNames()), ':';
 foreach($r->getTraits() as $key=>$value)echo $key,'=',$value->getName(),';';
 echo "\n";
}
echo implode(',',(new ReflectionClass(Nested::class))->getTraitNames()),"\n";
