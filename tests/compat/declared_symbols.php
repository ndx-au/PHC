<?php
namespace Symbols;
function MixedCase() {}
interface Contract {}
trait Behavior {}
class Concrete implements Contract { use Behavior; }
enum Choice { case One; }
class_alias(Concrete::class, 'Symbols\AliasType');
$functions = get_defined_functions();
echo (int)in_array('symbols\mixedcase', $functions['user'], true), ':';
echo (int)in_array('strlen', $functions['internal'], true), ':';
echo (int)in_array('Symbols\Concrete', get_declared_classes(), true), ':';
echo (int)in_array('Symbols\Choice', get_declared_classes(), true), ':';
echo (int)in_array('symbols\aliastype', get_declared_classes(), true), ':';
echo (int)in_array('Symbols\Contract', get_declared_interfaces(), true), ':';
echo (int)in_array('Symbols\Behavior', get_declared_traits(), true), ':';
echo (int)in_array('Symbols\Contract', get_declared_classes(), true), "\n";
