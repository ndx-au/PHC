<?php
namespace Namespaced;
spl_autoload_register(function ($name) {
    if ($name === 'Namespaced\Error') {
        echo "autoload-parent\n";
        class Error extends \Exception {
            function source() { return 'namespaced'; }
        }
    }
});
class Failure extends Error {}
echo (new Failure)->source(), ':', (new \ReflectionClass(Failure::class))->getParentClass()->getName(), "\n";
try { throw new \Error('global'); }
catch (Error $e) { echo "wrong\n"; }
catch (\Throwable $e) { echo "global-caught\n"; }
try { new stdClass; } catch (\Error $e) { echo "no-global-class-fallback\n"; }
