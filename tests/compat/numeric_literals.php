<?php
foreach ([0, 00, 07, 0775, 0o775, 0O775, 0_775, 0x1ff, 0b111111101,
 0xffffffffffffffff, 02000000000000000000000, 1., 1.e2, .25, 08.5, 09e1] as $value) {
 echo gettype($value), ':', sprintf('%.2f', $value), "\n";
}
echo 1..'x', "\n";
try { eval('return 08;'); } catch (ParseError $e) { echo "invalid-octal\n"; }

foreach([0.5, 1.5, 2.5, -2.5, 1.005, 2.675, 9007199254740992.0] as $value) {
 echo sprintf('%.0f|%.2f', $value, $value), "\n";
}
