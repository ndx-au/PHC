<?php
echo preg_match('~^[\0\t\x0B ]+$~', "\0\t "), "\n";
echo preg_match('~\077~', '?'), ':', preg_match('~\0001~', "\0" . '1'), "\n";
$pattern = '{
    (?:\-\#\}\s*\n?|~\#\}[ \t\0\x0B]*|\#\}(?:\r\n?|\n)?)
}sx';
echo preg_match($pattern, "{#\ncomment\n#}\ntext", $m, PREG_OFFSET_CAPTURE, 2), ':';
echo json_encode($m), "\n";
