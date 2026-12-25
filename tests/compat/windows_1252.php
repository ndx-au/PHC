<?php
var_dump(mb_convert_encoding('admin@example.com', 'UTF-8', 'Windows-1252'));
$bytes = '';
for ($i = 0; $i < 256; ++$i) $bytes .= chr($i);
$text = mb_convert_encoding($bytes, 'UTF-8', 'CP1252');
var_dump(mb_check_encoding($bytes, 'Windows-1252'));
var_dump(mb_convert_encoding($text, 'Windows-1252', 'UTF-8') === $bytes);
echo bin2hex(mb_convert_encoding("\x80\x81\x93\x94\xff", 'UTF-8', 'Windows-1252')), "\n";
echo bin2hex(mb_convert_encoding('€…☃', 'CP1252', 'UTF-8')), "\n";
echo bin2hex(iconv('Windows-1252', 'UTF-8', "\x80\x9f")), "\n";
var_dump(@iconv('CP1252', 'UTF-8', "\x81"));
