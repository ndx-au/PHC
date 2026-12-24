--TEST--
Local append, copy-on-write and reference writes
--FILE--
<?php
$a = "s"; $b = $a; $a .= "x"; $r = &$a; $a .= "y";
echo "$b $r\n";
unset($r, $a);
$a = ['k'=>0]; $b = $a; $a['k'] = 1; $a[] = 3;
echo $b['k'], $a['k'], $a[0], "\n";
$r = &$a; $a['k'] = 2; echo $r['k'], "\n";
$x = 4;
try { $x['k'] = 1; } catch (Error $e) { echo "scalar\n"; }
$x = new stdClass();
try { $x['k'] = 1; } catch (Error $e) { echo "object\n"; }
?>
--EXPECT--
s sxy
013
2
scalar
object
