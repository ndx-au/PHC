<?php
foreach ([0, 1, 2] as $n) {
    switch ($n) {
        case 0: ?>zero<?php break;
        case 1: ?>one<?php break;
        default: ?>before<?php foreach ([3] as $a): ?>item<?php echo $a; ?>end<?php endforeach; ?>after<?php
    }
    echo "\n";
}
switch (2):
    case 1: ?>wrong<?php break;
    default: ?>alternative<?php
endswitch;
echo "\n";
