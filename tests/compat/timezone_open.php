<?php
date_default_timezone_set('UTC');
$tz = timezone_open('UTC');
echo $tz instanceof DateTimeZone ? 'utc-ok ' : 'utc-fail ';
echo $tz->getName(), "\n";
$bad = timezone_open('Not/AZone');
echo $bad === false ? "bad-false\n" : "bad-obj\n";
