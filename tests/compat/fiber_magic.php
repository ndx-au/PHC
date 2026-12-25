<?php
class Loader {
    public function __get($name) {
        $parent = Fiber::getCurrent();
        $child = new Fiber(function () use ($name) {
            $value = Fiber::suspend($name);
            return $value;
        });
        $child->resume(strtoupper($child->start()));
        return $parent === Fiber::getCurrent() ? $child->getReturn() : 'wrong';
    }
}
$loader = new Fiber(fn() => (new Loader())->entity);
$loader->start();
echo $loader->getReturn(), "\n";
