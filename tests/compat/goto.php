<?php
$i = 0;
again:
$i++;
if ($i < 3) { goto again; }
echo $i, "\n";
function jump() {
    try {
        throw new RuntimeException('jump');
    } catch (RuntimeException $e) {
        echo 'caught:';
        goto finished;
    } finally { echo 'finally:'; }
    echo 'unreachable';
    finished:
    return 'done';
}
echo jump(), "\n";
foreach ([1, 2] as $item) { if ($item === 2) { goto outside; } echo $item; }
outside:
echo ":outside\n";
