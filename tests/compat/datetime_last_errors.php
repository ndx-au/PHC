<?php
var_dump(DateTime::getLastErrors());
$date = DateTimeImmutable::createFromFormat('!Y-m-d', '2023-02-29');
echo $date->format('Y-m-d'), "\n";
echo json_encode(DateTime::getLastErrors()), "\n";
echo json_encode(date_get_last_errors()), "\n";
var_dump(date_create_from_format('Y-m-d', '2024-05-01x'));
echo json_encode(DateTimeImmutable::getLastErrors()), "\n";
new DateTime('2024-02-31');
echo json_encode(date_get_last_errors()), "\n";
date_create('bad');
echo json_encode(DateTime::getLastErrors()), "\n";
new DateTimeImmutable('2024-02-29');
var_dump(date_get_last_errors());
