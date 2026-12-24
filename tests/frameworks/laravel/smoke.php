<?php
declare(strict_types=1);

// Offline Laravel smoke fixture: Service Container auto-wiring, Router/Middleware pipeline, Validator.
class ConfigRepo {
    public function get(string $key): string {
        return $key === 'app.name' ? 'PhcApp' : '';
    }
}

class GreeterService {
    public function __construct(private ConfigRepo $config) {}
    public function greet(string $user): string {
        return $this->config->get('app.name') . ':' . $user;
    }
}

class ServiceContainer {
    public function make(string $class): object {
        $rc = new ReflectionClass($class);
        $ctor = $rc->getConstructor();
        if ($ctor === null) {
            return $rc->newInstance();
        }
        $deps = [];
        foreach ($ctor->getParameters() as $param) {
            $type = $param->getType();
            if ($type instanceof ReflectionNamedType && !$type->isBuiltin()) {
                $deps[] = $this->make($type->getName());
            }
        }
        return $rc->newInstanceArgs($deps);
    }
}

class Pipeline {
    private array $pipes = [];
    public function through(array $pipes): self {
        $this->pipes = $pipes;
        return $this;
    }
    public function then(mixed $passable, callable $destination): mixed {
        $pipeline = array_reduce(
            array_reverse($this->pipes),
            fn($next, $pipe) => fn($p) => $pipe($p, $next),
            $destination
        );
        return $pipeline($passable);
    }
}

class Validator {
    public static function validate(array $data, array $rules): array {
        $errors = [];
        foreach ($rules as $field => $ruleList) {
            $val = $data[$field] ?? null;
            foreach (explode('|', $ruleList) as $rule) {
                if ($rule === 'required' && ($val === null || $val === '')) {
                    $errors[$field][] = 'required';
                } elseif ($rule === 'email' && is_string($val) && !str_contains($val, '@')) {
                    $errors[$field][] = 'email';
                }
            }
        }
        return $errors;
    }
}

$container = new ServiceContainer();
/** @var GreeterService $greeter */
$greeter = $container->make(GreeterService::class);

$result = (new Pipeline())
    ->through([
        fn(string $req, callable $next) => '[mw1]' . $next($req),
        fn(string $req, callable $next) => '[mw2]' . $next($req),
    ])
    ->then('laravel', fn(string $u) => $greeter->greet($u));

$okErrors = Validator::validate(['email' => 'dev@example.com'], ['email' => 'required|email']);
$badErrors = Validator::validate(['email' => 'invalid'], ['email' => 'required|email']);

echo $result, "\n";
echo 'valid=', count($okErrors), ' invalid=', count($badErrors['email'] ?? []), "\n";
echo "LARAVEL_SMOKE_OK\n";
