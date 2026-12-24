<?php
$db = new PDO('sqlite::memory:', null, null, [PDO::ATTR_ERRMODE => PDO::ERRMODE_EXCEPTION]);
$db->exec('CREATE TABLE kv (name TEXT, value BLOB)');
$payload = serialize(['hook_list' => ['help' => ['system_help' => 'system']], 'includes' => []]);
$fh = fopen('php://memory', 'a');
fwrite($fh, $payload);
rewind($fh);
$st = $db->prepare('INSERT INTO kv (name, value) VALUES (:n, :v)');
$st->bindValue(':n', 'hook_data');
$st->bindParam(':v', $fh, PDO::PARAM_LOB);
$st->execute();
$row = $db->query('SELECT value FROM kv')->fetch(PDO::FETCH_ASSOC);
$decoded = unserialize($row['value']);
echo ($row['value'] === $payload) ? "match\n" : "mismatch\n";
echo is_array($decoded['hook_list']) ? "array\n" : gettype($decoded['hook_list']) . "\n";
echo $decoded['hook_list']['help']['system_help'], "\n";
