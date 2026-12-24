<?php
$s = '<html>hello</html>';
echo strcspn($s, "<&\0"), "\n";
echo strcspn($s, "<&\0", 6), "\n";
echo strcspn($s, "<&\0", 6, 2), "\n";
echo strcspn($s, "<&\0", 6, 20), "\n";
echo strspn("   abc", " \n\t\f"), "\n";
echo strspn("   abc", " \n\t\f", 1), "\n";
echo strcspn('abc', 'x', 10), "\n";
echo strcspn('hello', 'l', -3), "\n";
echo strspn('aaab', 'a', -2), "\n";
echo strcspn('ab', 'x', -5), "\n";
echo strcspn('ab', 'x', 2), "\n";
echo strcspn('hello', '', 1), "\n";
echo strcspn('<p>hi</p>', "<&\0", 3), "\n";
$data = '<p>hello</p>';
$char = 3;
echo strcspn($data, "<&\0", $char), "\n";
echo strspn($data, "\n\t\f ", $char), "\n";
