<?php
ob_start();
$before = [headers_sent($file, $line), $file, $line];
echo 'buffered';
$after = [headers_sent($file, $line), $file, $line];
ob_end_clean();
var_dump($before, $after);
