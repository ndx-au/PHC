<?php
$pattern = '~(?(DEFINE)(?<word>[a-z]++))^((?&word)):(?&word)$~';
foreach (['alpha:beta', 'alpha:2', 'x:y'] as $subject) {
    echo preg_match($pattern, $subject, $m), ':', $m[2] ?? '-', "\n";
}
$nested = '~(?(DEFINE)(?<atom>[a-z]+)(?<path>(?&atom)(?:/(?&atom))*))^((?&path))$~';
echo preg_match($nested, 'a/b/c', $m), ':', $m[3], "\n";
echo preg_replace($pattern, '<$2>', 'alpha:beta'), "\n";
var_dump(preg_split('~(?(DEFINE)(?<sep>[,;]))(?&sep)~', 'a,b;c'));
echo preg_match('~^(?<pair>\((?:[^()]++|(?&pair))*\))$~', '(a(b)c)'), "\n";
