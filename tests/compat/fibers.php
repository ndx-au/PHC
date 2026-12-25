<?php
echo Fiber::getCurrent() === null ? "main\n" : "wrong\n";
$shared = ['count' => 0];
$fiber = new Fiber(function ($initial) use (&$shared) {
    echo Fiber::getCurrent()->isRunning() ? "running\n" : "wrong\n";
    $shared['count']++;
    $resume = Fiber::suspend($initial + 1);
    echo 'resumed:', $resume, ':', $shared['count'], "\n";
    try { Fiber::suspend('ready'); }
    catch (RuntimeException $e) { echo 'caught:', $e->getMessage(), "\n"; }
    return 42;
});
echo (int)$fiber->isStarted(), ':', $fiber->start(5), ':', (int)$fiber->isSuspended(), "\n";
$shared['count'] = 9;
echo $fiber->resume('value'), "\n";
var_dump($fiber->throw(new RuntimeException('injected')));
echo (int)$fiber->isTerminated(), ':', $fiber->getReturn(), ':', $shared['count'], "\n";
try { $fiber->resume(); } catch (FiberError $e) { echo "invalid-resume\n"; }
try { $fiber->start(); } catch (FiberError $e) { echo "invalid-start\n"; }
try { Fiber::suspend(); } catch (FiberError $e) { echo "outside\n"; }
$outer = new Fiber(function () {
    $self = Fiber::getCurrent();
    $child = new Fiber(function () { Fiber::suspend('child'); return 'done'; });
    echo $child->start(), ':', Fiber::getCurrent() === $self ? 'outer' : 'wrong', "\n";
    Fiber::suspend('parent');
    $child->resume();
    return $child->getReturn();
});
echo $outer->start(), "\n";
function finish($fiber) { $local = 'caller'; $fiber->resume(); echo $local, "\n"; }
finish($outer);
echo $outer->getReturn(), "\n";
$broken = new Fiber(function () { throw new LogicException('failed'); });
try { $broken->start(); } catch (LogicException $e) { echo $e->getMessage(), "\n"; }
try { $broken->getReturn(); } catch (FiberError $e) { echo "failed-return\n"; }
function factory() {
    $fiber = new Fiber(function () { $local = 'retained'; Fiber::suspend(); return $local; });
    $fiber->start(); return $fiber;
}
$moved = factory(); $moved->resume(); echo $moved->getReturn(), "\n";

$instance = new Fiber(function () {
    $current = Fiber::getCurrent();
    $value = $current->suspend('via-instance');
    return Fiber::getCurrent()->suspend($value);
});
echo $instance->start(), "\n";
echo $instance->resume('again'), "\n";
$instance->resume('finished');
echo $instance->getReturn(), "\n";
