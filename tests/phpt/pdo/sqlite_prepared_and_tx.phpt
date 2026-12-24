--TEST--
PDO SQLite in-memory prepared statements and transactions
--FILE--
<?php
$pdo = new PDO('sqlite::memory:');
$pdo->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
$pdo->exec('CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)');

$pdo->beginTransaction();
$stmt = $pdo->prepare('INSERT INTO items (name) VALUES (:name)');
$stmt->execute([':name' => 'alpha']);
$stmt->execute([':name' => 'beta']);
$pdo->commit();

$rows = $pdo->query('SELECT name FROM items ORDER BY id')->fetchAll(PDO::FETCH_COLUMN);
echo implode(',', $rows), "\n";
--EXPECT--
alpha,beta
