<?php
class DynamicTarget {
    const VALUE = 7;
    public static function staticMethod(string $value): string { return static::class . ':' . $value; }
    protected function instanceMethod(string $value): string { return 'instance:' . $value; }
    public function invoke(array $info): string { return $this::{$info['method']}('inside'); }
}
class DynamicChild extends DynamicTarget {}
$method = 'staticMethod';
echo DynamicTarget::{$method}('one'), "\n";
$callable = DynamicTarget::{$method}(...);
echo $callable('two'), "\n";
echo (new DynamicChild)->invoke(['method' => 'instanceMethod']), "\n";
$name = 'VALUE'; var_dump(DynamicTarget::{$name});
$class = DynamicChild::class; var_dump($class::{$name});
try { $name = 1; DynamicTarget::{$name}; } catch (TypeError $error) { echo "constant name rejected\n"; }
$loads = [];
spl_autoload_register(function ($class) use (&$loads) { $loads[] = 'load:' . $class; eval('class ' . $class . ' {const VALUE=9;public static function go(){return 11;}}'); });
function member_name(string $name): string { $GLOBALS['loads'][] = 'name:' . $name; return $name; }
var_dump(LateConstant::{member_name('VALUE')});
var_dump(LateMethod::{member_name('go')}());
echo implode(',', $loads), "\n";
$receiverCalls = 0;
function receiver(): object { ++$GLOBALS['receiverCalls']; return new DynamicTarget; }
echo receiver()::{member_name('staticMethod')}('single'), ':', $receiverCalls, "\n";

$name = 'class'; echo $class::{$name}, "\n";
try { $class::{'class'}; } catch (Error $error) { echo "literal dynamic class rejected\n"; }
try { $invalidMethod = 1; DynamicTarget::{$invalidMethod}(); } catch (Error $error) { echo "method name rejected\n"; }
