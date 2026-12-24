<?php
// Requires PHC_TEST_MYSQL_HOST/PORT/USER/PASS/DB against a disposable MariaDB or MySQL.
mysqli_report(MYSQLI_REPORT_OFF);
$host = getenv('PHC_TEST_MYSQL_HOST');
$port = (int) getenv('PHC_TEST_MYSQL_PORT');
$user = getenv('PHC_TEST_MYSQL_USER');
$pass = getenv('PHC_TEST_MYSQL_PASS');
$name = getenv('PHC_TEST_MYSQL_DB');
$m = mysqli_init();
echo 'connect=', (int) mysqli_real_connect($m, $host, $user, $pass, $name, $port), "\n";
echo 'errno=', $m->connect_errno, "\n";
echo 'charset_set=', (int) mysqli_set_charset($m, 'utf8mb4'), "\n";
echo 'charset=', mysqli_character_set_name($m), "\n";
mysqli_query($m, 'DROP TABLE IF EXISTS phc_mysqli_items');
mysqli_query($m, 'CREATE TABLE phc_mysqli_items (
    id INT AUTO_INCREMENT PRIMARY KEY,
    name VARCHAR(64) NOT NULL,
    note TEXT NULL
) DEFAULT CHARSET=utf8mb4');
mysqli_query($m, "INSERT INTO phc_mysqli_items (name, note) VALUES ('alpha', NULL)");
echo 'insert=', mysqli_insert_id($m), ' affected=', mysqli_affected_rows($m), "\n";
$esc = mysqli_real_escape_string($m, "O'Reilly\nline");
mysqli_query($m, "INSERT INTO phc_mysqli_items (name, note) VALUES ('beta', '$esc')");
$r = mysqli_query($m, 'SELECT id, name, note FROM phc_mysqli_items ORDER BY id');
echo 'num=', mysqli_num_rows($r), ' fields=', mysqli_num_fields($r), "\n";
$field = mysqli_fetch_field($r);
echo 'field=', $field->name, "\n";
while ($row = mysqli_fetch_object($r)) {
    echo $row->id, '|', $row->name, '|', var_export($row->note, true), "\n";
}
mysqli_data_seek($r, 0);
$assoc = mysqli_fetch_assoc($r);
echo 'assoc=', $assoc['name'], "\n";
mysqli_free_result($r);
$bad = mysqli_query($m, 'SELECT nope FROM missing');
echo 'bad=', var_export($bad, true), ' failed=', (int) (mysqli_errno($m) !== 0), "\n";
echo 'ping=', (int) (mysqli_query($m, 'DO 1') !== false), "\n";
echo 'select_db=', (int) mysqli_select_db($m, $name), "\n";
mysqli_close($m);
echo "closed\n";
