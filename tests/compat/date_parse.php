<?php
date_default_timezone_set('UTC');
$now = date_parse('now');
echo empty($now['errors']) ? "now-ok\n" : "now-fail\n";
$dt = date_parse('2026-11-02 15:00:00');
echo $dt['year'], '-', $dt['month'], '-', $dt['day'], ' ', $dt['hour'], ':', $dt['minute'], ':', $dt['second'], "\n";
echo empty($dt['errors']) ? "dt-ok\n" : "dt-fail\n";
$bad = date_parse('%%%not-a-date%%%');
echo empty($bad['errors']) ? "bad-empty\n" : "bad-errors\n";
