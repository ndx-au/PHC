<?php
declare(strict_types=1);

// Offline Composer smoke fixture: PSR-4 + classmap dump-autoload generation and resolution.
$work = sys_get_temp_dir() . '/phc_composer_smoke_' . getmypid() . '_' . mt_rand(1000, 9999);
@mkdir($work . '/src/Http', 0755, true);
@mkdir($work . '/legacy', 0755, true);
@mkdir($work . '/vendor', 0755, true);

file_put_contents($work . '/src/Http/Kernel.php', <<<'PHP'
<?php
namespace Acme\Http;
class Kernel {
    public function handle(string $path): string {
        return "handled:$path";
    }
}
PHP);

file_put_contents($work . '/legacy/Helper.php', <<<'PHP'
<?php
class LegacyHelper {
    public static function greet(string $name): string {
        return "hi:$name";
    }
}
PHP);

// Simulate `composer dump-autoload` writing psr4 + classmap + autoload.php
$psr4 = ['Acme\\' => $work . '/src/'];
$classmap = ['LegacyHelper' => $work . '/legacy/Helper.php'];

file_put_contents(
    $work . '/vendor/autoload.php',
    "<?php\n"
    . '$psr4 = ' . var_export($psr4, true) . ";\n"
    . '$classmap = ' . var_export($classmap, true) . ";\n"
    . <<<'PHP'
spl_autoload_register(static function (string $class) use ($psr4, $classmap): void {
    if (isset($classmap[$class]) && is_file($classmap[$class])) {
        require_once $classmap[$class];
        return;
    }
    foreach ($psr4 as $prefix => $baseDir) {
        if (str_starts_with($class, $prefix)) {
            $rel = substr($class, strlen($prefix));
            $file = $baseDir . str_replace('\\', '/', $rel) . '.php';
            if (is_file($file)) {
                require_once $file;
                return;
            }
        }
    }
});
PHP
);

require $work . '/vendor/autoload.php';

$kernel = new \Acme\Http\Kernel();
echo $kernel->handle('/health'), "\n";
echo \LegacyHelper::greet('composer'), "\n";

// Cleanup
@unlink($work . '/src/Http/Kernel.php');
@unlink($work . '/legacy/Helper.php');
@unlink($work . '/vendor/autoload.php');
@rmdir($work . '/src/Http');
@rmdir($work . '/src');
@rmdir($work . '/legacy');
@rmdir($work . '/vendor');
@rmdir($work);
echo "COMPOSER_SMOKE_OK\n";
