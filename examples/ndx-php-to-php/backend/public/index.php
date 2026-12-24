<?php
$peer = phc_ndx_peer();
if ($peer === null) {
    http_response_code(403);
    return;
}
$method = $_SERVER['REQUEST_METHOD'];
$path = $_SERVER['REQUEST_URI'];
$read = $peer['service'] === 'inventory' && $peer['action'] === 'read'
    && $peer['consequence'] === 1 && $method === 'GET' && $path === '/items/count';
$write = $peer['service'] === 'jobs' && $peer['action'] === 'invoke'
    && $peer['consequence'] === 2 && isset($peer['operation_id'])
    && $method === 'POST' && $path === '/jobs/item';
if (!$read && !$write) {
    http_response_code(403);
    return;
}

$db = new PDO('sqlite:' . dirname(__DIR__) . '/state.sqlite');
$db->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
if ($read) {
    echo $db->query('SELECT COUNT(*) FROM effects')->fetchColumn();
    return;
}

$body = file_get_contents('php://input');
json_decode($body);
if (json_last_error() !== JSON_ERROR_NONE) {
    http_response_code(400);
    return;
}
// Lengths delimit every component. Even changes to JSON whitespace matter.
$digest = hash('sha256', strlen($method) . ':' . $method . strlen($path) . ':' . $path
    . strlen($body) . ':' . $body);
$key = [$peer['network'], $peer['device_id'], $peer['service'], $peer['action'], $peer['operation_id']];

try {
    // PHC bounds SQLite's busy wait by five seconds and the host deadline.
    $db->exec('BEGIN IMMEDIATE');
    $lookup = $db->prepare('SELECT digest, response FROM ledger WHERE network = ?
        AND peer_device_id = ? AND service = ? AND action = ? AND operation_id = ?');
    $lookup->execute($key);
    $old = $lookup->fetch(PDO::FETCH_ASSOC);
    if ($old !== false) {
        $db->exec('ROLLBACK');
        if ($old['digest'] !== $digest) {
            http_response_code(409);
            echo 'conflict';
            return;
        }
        echo $old['response'];
        return;
    }
    $mutation = $db->prepare('INSERT INTO effects(payload) VALUES (?)');
    $mutation->execute([$body]);
    $response = (string)$db->lastInsertId();
    $save = $db->prepare('INSERT INTO ledger
        (network, peer_device_id, service, action, operation_id, digest, response, incarnation, capability, grant_id)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)');
    $save->execute(array_merge($key, [$digest, $response, $peer['incarnation'], $peer['capability'], $peer['grant']]));
    $db->exec('COMMIT');
    echo $response;
} catch (PDOException $error) {
    if ($db->inTransaction()) {
        $db->exec('ROLLBACK');
    }
    http_response_code(503);
    echo 'database unavailable';
}
