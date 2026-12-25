<?php
declare(strict_types=1);

use Symfony\Component\HttpFoundation\JsonResponse;
use Symfony\Component\HttpFoundation\Request;
use Symfony\Component\Routing\Matcher\UrlMatcher;
use Symfony\Component\Routing\RequestContext;
use Symfony\Component\Routing\Route;
use Symfony\Component\Routing\RouteCollection;

require dirname(__DIR__) . '/vendor/autoload.php';

$request = Request::createFromGlobals();
$routes = new RouteCollection();
$routes->add('item', new Route('/items/{id}', [], ['id' => '[0-9]+'], [], '', [], ['POST']));
$context = (new RequestContext())->fromRequest($request);
$match = (new UrlMatcher($routes, $context))->match($request->getPathInfo());
$id = (int) $match['id'];
$db = new PDO('sqlite:' . dirname(__DIR__) . '/items.sqlite');
$db->exec('CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, value TEXT NOT NULL)');
$write = $db->prepare('INSERT OR REPLACE INTO items (id, value) VALUES (?, ?)');
$write->execute([$id, $request->request->get('value')]);
$read = $db->prepare('SELECT value FROM items WHERE id = ?');
$read->execute([$id]);
$response = new JsonResponse(['id' => $id, 'value' => $read->fetchColumn()], 201);
// Compare complete buffered responses on both servers. PHC has no SAPI flush.
$response->send(false);
