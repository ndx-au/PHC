<?php
$s = fopen('php://temp', 'w+b');
fwrite($s, 'abcdef');
echo stream_get_contents($s, -1, 0), ' ';
echo stream_get_contents($s, 2, 1), "\n";
