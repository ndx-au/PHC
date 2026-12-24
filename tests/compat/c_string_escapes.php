<?php
$value = chr(0) . "\n\r\t" . chr(11) . chr(8) . chr(12) . chr(7) . chr(127) . chr(128) . "'$\\";
$escaped = addcslashes($value, "\0..\377");
echo $escaped, "\n", bin2hex(stripcslashes($escaped)), "\n";
echo addcslashes('hello world', 'a..z'), "\n";
echo addcslashes("\0\t\"$\\", "\0\t\"$\\"), "\n";
echo bin2hex(stripcslashes('A\x41\101\777\q\xZ')), "\n";
echo bin2hex(stripcslashes('trailing\\')), "\n";
echo @addcslashes('a.z', 'z..a'), "\n";
