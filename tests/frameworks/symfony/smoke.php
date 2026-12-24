<?php
declare(strict_types=1);

// Offline Symfony smoke fixture: HTTP Request/Response, Router, Container/DI, EventDispatcher.
class Request {
    public function __construct(public string $method, public string $path, public array $query = []) {}
}

class Response {
    public function __construct(public string $content, public int $status = 200) {}
}

class EventDispatcher {
    private array $listeners = [];
    public function addListener(string $event, callable $listener): void {
        $this->listeners[$event][] = $listener;
    }
    public function dispatch(string $event, object $payload): object {
        foreach ($this->listeners[$event] ?? [] as $listener) {
            $listener($payload);
        }
        return $payload;
    }
}

class Container {
    private array $factories = [];
    private array $instances = [];
    public function set(string $id, callable $factory): void {
        $this->factories[$id] = $factory;
    }
    public function get(string $id): mixed {
        if (!array_key_exists($id, $this->instances)) {
            $this->instances[$id] = ($this->factories[$id])($this);
        }
        return $this->instances[$id];
    }
}

class Router {
    private array $routes = [];
    public function add(string $method, string $path, callable $handler): void {
        $this->routes["$method $path"] = $handler;
    }
    public function dispatch(Request $req): Response {
        $key = "{$req->method} {$req->path}";
        if (!isset($this->routes[$key])) {
            return new Response('Not Found', 404);
        }
        return ($this->routes[$key])($req);
    }
}

$container = new Container();
$container->set('dispatcher', fn() => new EventDispatcher());
$container->set('router', function (Container $c) {
    $r = new Router();
    $r->add('GET', '/hello', function (Request $req) use ($c): Response {
        $name = $req->query['name'] ?? 'world';
        $res = new Response("hello $name", 200);
        $c->get('dispatcher')->dispatch('kernel.response', $res);
        return $res;
    });
    return $r;
});

$container->get('dispatcher')->addListener('kernel.response', function (Response $res): void {
    $res->content .= ' [dispatched]';
});

$res = $container->get('router')->dispatch(new Request('GET', '/hello', ['name' => 'symfony']));
echo $res->status, ':', $res->content, "\n";
echo "SYMFONY_SMOKE_OK\n";
