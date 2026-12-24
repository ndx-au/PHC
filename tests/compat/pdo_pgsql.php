<?php
// Requires PHC_TEST_PG_DSN (e.g. pgsql:host=127.0.0.1;port=55432;dbname=phctest) plus
// PHC_TEST_PG_USER / PHC_TEST_PG_PASS. Run against a disposable database only.
$dsn = getenv('PHC_TEST_PG_DSN');
$db = new PDO($dsn, getenv('PHC_TEST_PG_USER'), getenv('PHC_TEST_PG_PASS'), [
    PDO::ATTR_ERRMODE => PDO::ERRMODE_EXCEPTION,
    PDO::ATTR_DEFAULT_FETCH_MODE => PDO::FETCH_ASSOC,
]);
echo $db->getAttribute(PDO::ATTR_DRIVER_NAME), "\n";
$db->exec("SET TIME ZONE 'UTC'");
$db->exec("DROP TABLE IF EXISTS phc_items; DROP TYPE IF EXISTS phc_mood");
$db->exec("CREATE TYPE phc_mood AS ENUM ('happy', 'sad')");
$db->exec("CREATE TABLE phc_items (
    id SERIAL PRIMARY KEY, email TEXT UNIQUE NOT NULL, active BOOLEAN NOT NULL DEFAULT true,
    qty INT, big BIGINT, small SMALLINT, price NUMERIC(10,2), ratio DOUBLE PRECISION, r4 REAL,
    created TIMESTAMPTZ DEFAULT '2024-03-01 10:20:30.5+00', day DATE, at_time TIME, plain_ts TIMESTAMP,
    meta JSONB, raw JSON, uid UUID, tags TEXT[], nums INT[], mood phc_mood, span INTERVAL, ip INET, net CIDR, ch CHAR(3), vc VARCHAR(10)
)");
$ins = $db->prepare("INSERT INTO phc_items (email, active, qty, big, small, price, ratio, r4, day, at_time, plain_ts, meta, raw, uid, tags, nums, mood, span, ip, net, ch, vc)
    VALUES (:email, :active, :qty, :big, :small, :price, :ratio, :r4, :day, :at_time, :plain_ts, :meta, :raw, :uid, :tags, :nums, :mood, :span, :ip, :net, :ch, :vc) RETURNING id, created");
$ins->execute([
    'email' => 'a@x.io', 'active' => true, 'qty' => 3, 'big' => 9007199254740993, 'small' => -7, 'price' => '1234.5',
    'ratio' => 0.1, 'r4' => 1.5, 'day' => '2024-02-29', 'at_time' => '13:45:01.25', 'plain_ts' => '2024-01-02 03:04:05',
    'meta' => json_encode(['k' => [1, 2], 'b' => true]), 'raw' => '{"z": 1,  "a": 2}', 'uid' => 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11',
    'tags' => '{alpha,"with space","q\"uote",NULL}', 'nums' => '{1,2,3}', 'mood' => 'happy', 'span' => '1 year 2 mons 3 days 04:05:06',
    'ip' => '192.168.0.1', 'net' => '10.0.0.0/8', 'ch' => 'ab', 'vc' => 'hello',
]);
var_dump($ins->fetch());
$ins->execute(['email' => 'b@x.io', 'active' => 0, 'qty' => null, 'big' => 0, 'small' => 0, 'price' => '-0.05', 'ratio' => -2.5e-7, 'r4' => 0,
    'day' => null, 'at_time' => null, 'plain_ts' => null, 'meta' => null, 'raw' => null, 'uid' => null, 'tags' => '{}', 'nums' => null,
    'mood' => 'sad', 'span' => '-00:00:01', 'ip' => '::1', 'net' => null, 'ch' => null, 'vc' => '']);
echo $ins->fetchColumn(), "\n";
$rows = $db->query("SELECT * FROM phc_items ORDER BY id")->fetchAll();
var_dump($rows);
$q = $db->prepare("SELECT email FROM phc_items WHERE active = ? AND id > ?");
$q->execute([0, 0]);
var_dump($q->fetchAll(PDO::FETCH_COLUMN));
$q = $db->prepare("SELECT count(*) AS n, sum(qty) AS s, avg(price) AS a, max(created) AS m, now() IS NOT NULL AS has_now FROM phc_items");
$q->execute();
var_dump($q->fetch());
echo $db->exec("UPDATE phc_items SET qty = coalesce(qty, 0) + 1"), "\n";
$u = $db->prepare("UPDATE phc_items SET qty = qty * 2 WHERE email = :e");
$u->execute(['e' => 'a@x.io']);
echo $u->rowCount(), "\n";
echo $db->lastInsertId(), "|", $db->lastInsertId('phc_items_id_seq'), "\n";
var_dump($db->query("SELECT meta->>'b' AS b, meta ?? 'k' AS has_k, '?' AS lit, 'x'::text || :notparam AS s FROM phc_items WHERE id = 1" === '' ? '' : "SELECT meta->>'b' AS b, meta ?? 'k' AS has_k, '?' AS lit FROM phc_items WHERE id = 1")->fetch());
try {
    $ins->execute(['email' => 'a@x.io', 'active' => true, 'qty' => 1, 'big' => 1, 'small' => 1, 'price' => 1, 'ratio' => 1, 'r4' => 1,
        'day' => null, 'at_time' => null, 'plain_ts' => null, 'meta' => null, 'raw' => null, 'uid' => null, 'tags' => null, 'nums' => null,
        'mood' => 'happy', 'span' => null, 'ip' => null, 'net' => null, 'ch' => null, 'vc' => null]);
} catch (PDOException $e) {
    echo $e->getCode(), " | ", strtok($e->getMessage(), "\n"), " | ", $e->errorInfo[0], "\n";
}
try { $db->query("SELECT * FROM missing_table"); } catch (PDOException $e) { echo $e->getCode(), " ", strtok($e->getMessage(), "\n"), "\n"; }
try { $db->prepare("SELECT 1 WHERE 1 = ?")->execute(['abc']); } catch (PDOException $e) { echo $e->getCode(), "\n"; }
$db->beginTransaction();
$db->exec("DELETE FROM phc_items");
$db->rollBack();
echo $db->query("SELECT count(*) FROM phc_items")->fetchColumn(), "\n";
try {
    $db->beginTransaction();
    $db->exec("INSERT INTO phc_items (email) VALUES ('c@x.io')");
    $db->exec("INSERT INTO phc_items (email) VALUES ('c@x.io')");
    $db->commit();
} catch (PDOException $e) {
    $db->rollBack();
    echo "rolled back ", $e->getCode(), "\n";
}
echo $db->query("SELECT count(*) FROM phc_items")->fetchColumn(), "\n";
var_dump($db->query("SELECT 'a' AS x, 1 AS y")->fetch(PDO::FETCH_NUM));
var_dump($db->query("SELECT 1::int AS a, '2'::int8 AS b, true AS c, NULL::text AS d, 3.0::float8 AS e, 12345678901234567890::numeric AS f")->fetch());
echo $db->quote("it's"), "\n";
$db->exec("DROP TABLE phc_items; DROP TYPE phc_mood");
