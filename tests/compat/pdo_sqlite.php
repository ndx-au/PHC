<?php
$db = new PDO('sqlite::memory:', null, null, [PDO::ATTR_ERRMODE => PDO::ERRMODE_EXCEPTION]);
echo $db->getAttribute(PDO::ATTR_DRIVER_NAME), "\n";
$db->exec("CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT UNIQUE NOT NULL, age INTEGER, score REAL, note TEXT)");
$ins = $db->prepare("INSERT INTO users (email, age, score, note) VALUES (:email, :age, :score, :note)");
foreach ([['a@x.io', 30, 1.5, null], ['b@x.io', 25, 2.25, "it's"], ['c@x.io', 30, 0.0, '?:not_a_param']] as [$e, $a, $s, $n]) {
    $ins->execute(['email' => $e, ':age' => $a, 'score' => $s, 'note' => $n]);
    echo $db->lastInsertId(), " ", $ins->rowCount(), "\n";
}
$q = $db->prepare("SELECT id, email, age, score, note FROM users WHERE age = ? ORDER BY id");
$q->execute([30]);
var_dump($q->fetch(PDO::FETCH_ASSOC));
var_dump($q->fetch(PDO::FETCH_NUM));
var_dump($q->fetch());
print_r($db->query("SELECT email, age FROM users ORDER BY id")->fetchAll(PDO::FETCH_KEY_PAIR));
print_r($db->query("SELECT age, email FROM users ORDER BY id")->fetchAll(PDO::FETCH_COLUMN | PDO::FETCH_GROUP));
print_r($db->query("SELECT email, age, id FROM users ORDER BY id")->fetchAll(PDO::FETCH_UNIQUE));
echo implode(",", $db->query("SELECT email FROM users ORDER BY id DESC")->fetchAll(PDO::FETCH_COLUMN)), "\n";
var_dump($db->query("SELECT COUNT(*) FROM users")->fetchColumn());
$o = $db->query("SELECT * FROM users WHERE id = 2")->fetch(PDO::FETCH_OBJ);
echo get_class($o), " ", $o->email, " ", $o->note, "\n";
class User { public $id; public $email; public $tag; public function __construct($tag = 'none') { $this->tag = $tag . ':' . ($this->email ?? 'unset'); } }
$u = $db->query("SELECT id, email FROM users WHERE id = 1")->fetchObject('User', ['ctor']);
echo get_class($u), " ", $u->email, " ", $u->tag, "\n";
$s = $db->prepare("SELECT email FROM users WHERE id = :id");
$s->bindValue(':id', 3, PDO::PARAM_INT);
$s->execute();
echo $s->fetchColumn(), "\n";
$s->setFetchMode(PDO::FETCH_ASSOC);
$s->execute(['id' => 1]);
foreach ($s as $row) { print_r($row); }
try {
    $ins->execute(['email' => 'a@x.io', 'age' => 1, 'score' => 1, 'note' => '']);
} catch (PDOException $e) {
    echo get_class($e), " | ", $e->getCode(), " | ", $e->getMessage(), " | ", $e->errorInfo[0], "\n";
}
try { $db->query("SELECT nope FROM users"); } catch (PDOException $e) { echo $e->getMessage(), "\n"; }
try { $db->prepare("SELECT ?")->execute([]); } catch (PDOException $e) { echo $e->getCode(), "\n"; }
$db->beginTransaction();
var_dump($db->inTransaction());
$db->exec("DELETE FROM users WHERE id = 3");
$db->rollBack();
echo $db->query("SELECT COUNT(*) FROM users")->fetchColumn(), "\n";
$db->beginTransaction();
echo $db->exec("UPDATE users SET age = age + 1"), "\n";
$db->commit();
var_dump($db->inTransaction());
try { $db->commit(); } catch (PDOException $e) { echo $e->getMessage(), "\n"; }
echo $db->quote("O'Reilly"), "\n";
$db->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_SILENT);
var_dump($db->query("SELEC broken"));
print_r($db->errorInfo());
$db->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
$db->setAttribute(PDO::ATTR_DEFAULT_FETCH_MODE, PDO::FETCH_ASSOC);
print_r($db->query("SELECT 1 AS one, 'x' AS two, NULL AS three, 2.5 AS four")->fetch());
$db->setAttribute(PDO::ATTR_STRINGIFY_FETCHES, true);
var_dump($db->query("SELECT 1 AS one, 2.5 AS f")->fetch());
print_r(PDO::getAvailableDrivers() === pdo_drivers() ? ['drivers-ok'] : ['drivers-bad']);
