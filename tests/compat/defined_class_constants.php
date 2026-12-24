<?php
interface ConstContract { const SHARED = 5; }
class ConstParent { const PUBLIC_VALUE = 7; protected const PROTECTED_VALUE = 8; private const PRIVATE_VALUE = 9;
 public static function check() { echo (int)defined('self::PRIVATE_VALUE'),':',constant('self::PRIVATE_VALUE'),"\n"; }
}
class ConstChild extends ConstParent implements ConstContract { const COMPUTED=self::PUBLIC_VALUE + 1; }
foreach (['PDO::ATTR_DEFAULT_FETCH_MODE','ConstChild::SHARED','ConstChild::PUBLIC_VALUE','ConstChild::COMPUTED',
 'ConstChild::PROTECTED_VALUE','ConstParent::PRIVATE_VALUE','ConstChild::missing','constchild::PUBLIC_VALUE'] as $name) {
 echo (int)defined($name), ':'; if(defined($name))echo constant($name); echo "\n";
}
ConstParent::check();
spl_autoload_register(function($class) { echo $class, ':autoload:'; if($class==='LazyConstants')eval('class LazyConstants { const VALUE=11; }'); });
echo (int)defined('LazyConstants::VALUE'), ':', constant('LazyConstants::VALUE'), "\n";
echo (int)defined('UnknownConstants::VALUE'), "\n";

class CyclicConstant { const A=self::B; const B=self::A; }
for($i=0;$i<2;$i++) { try { defined('CyclicConstant::A'); } catch (Error $e) { echo "cycle-rejected\n"; } }
class InvalidConstant { const VALUE=NEVER_DEFINED_SYMBOL; }
try { defined('InvalidConstant::VALUE'); } catch (Error $e) { echo "invalid-value-rejected\n"; }
