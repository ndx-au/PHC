<?php
$db=PDO::connect('sqlite::memory:');
echo get_class($db), ':', (int)($db instanceof PDO), "\n";
$calls=0;
$db->createFunction('twice', function($n) use (&$calls) { ++$calls; return $n*2; }, 1, Pdo\Sqlite::DETERMINISTIC);
echo $db->query('SELECT twice(4)')->fetchColumn(), ':', $calls, "\n";
$db->sqliteCreateFunction('join_values', fn(...$args)=>implode('|',$args));
echo $db->query("SELECT join_values('a',2,'c')")->fetchColumn(),"\n";
$db->createFunction('typed_value',fn($value)=>$value,1);
echo json_encode($db->query("SELECT typed_value(NULL), typed_value(1.25), typed_value('hello')")->fetch(PDO::FETCH_NUM)), "\n";
$db->exec('CREATE TABLE sample (v TEXT)');
$db->exec("INSERT INTO sample VALUES ('a'),('c'),('b')");
$db->createCollation('reverse_order',fn($a,$b)=>strcmp($b,$a));
echo implode(',', $db->query('SELECT v FROM sample ORDER BY v COLLATE reverse_order')->fetchAll(PDO::FETCH_COLUMN)), "\n";
$other=new PDO('sqlite::memory:');
$db->createFunction('nested_query',function($value)use($other){return $other->query('SELECT 5')->fetchColumn()+$value;},1);
echo $db->query('SELECT nested_query(2)')->fetchColumn(), "\n";
$db->createFunction('fail_php',function(){throw new LogicException('callback failure');});
try { $db->query('SELECT fail_php()'); } catch(LogicException $e) {echo $e->getMessage(), "\n";}
echo $db->query('SELECT twice(3)')->fetchColumn(), ':', $calls, "\n";
$db->createCollation('fail_compare',function($a,$b){throw new LogicException('collation failure');});
try { $db->query('SELECT v FROM sample ORDER BY v COLLATE fail_compare')->fetchAll(); } catch(LogicException $e) {echo $e->getMessage(), "\n";}
echo $db->query('SELECT 9')->fetchColumn(), "\n";
class CustomSqlite extends Pdo\Sqlite { public function beginTransaction():bool {return $this->exec('BEGIN IMMEDIATE')!==false;} }
$custom=new CustomSqlite('sqlite::memory:'); echo (int)($custom instanceof Pdo\Sqlite), ':', (int)$custom->beginTransaction(), ':', (int)$custom->inTransaction(), "\n";
$custom->exec('ROLLBACK'); echo (int)$custom->inTransaction(), "\n";
