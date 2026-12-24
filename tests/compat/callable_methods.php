<?php
class CallTarget {
 public function instance() {}
 public static function shared() {}
 private function hidden() {}
 protected static function guarded() {}
 public function check() {
  echo (int)is_callable([$this, 'hidden']), (int)is_callable([self::class, 'guarded']), "\n";
 }
}
class MagicTarget { public function __call($n,$a) {} public static function __callStatic($n,$a) {} }
$t=new CallTarget;
foreach (['CallTarget::instance', 'CallTarget::shared', [$t,'instance'], [CallTarget::class,'instance'],
 [$t,'hidden'], [CallTarget::class,'guarded'], 'MagicTarget::unknown', [new MagicTarget,'unknown'], [$t,4],
 function() {}] as $cb) { echo (int)is_callable($cb); }
echo "\n";
$t->check();
spl_autoload_register(function($name) {
 echo $name, ':auto:';
 eval('class LazyCallable { public static function run() {} }');
});
echo (int)is_callable('LazyCallable::run'), "\n";
try { Closure::fromCallable('CallTarget::instance'); } catch (TypeError $e) { echo "nonstatic-rejected\n"; }
