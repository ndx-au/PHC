<?php
$x=['n'=>1];
function &source_ref() {global $x;return $x;}
if ($r =& source_ref() && !isset($r['done'])) { $r['done']=true; }
echo json_encode($x), ':', json_encode($r), "\n";
$v=2; $check=($alias =& $v) + 3; $alias=7;echo $v,':',$check,"\n";
$a=1; $res = ($b =& $a && false);echo (int)$res, ':', $b, ':', $a,"\n";
