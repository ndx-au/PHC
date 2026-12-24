<?php
foreach (['~\<~A', '~\>~A', '~\<\=\>~A'] as $pattern) {
    foreach (['site_name', '<', '>', '<=>'] as $subject) {
        echo preg_match($pattern, $subject, $m), ':', json_encode($m), ',';
    }
    echo "\n";
}
$pattern = '/' . preg_quote('<=>', '/') . '|\+/A';
echo preg_match($pattern, 'word', $m), ':', preg_match($pattern, '<=>', $m), ':', json_encode($m), "\n";
