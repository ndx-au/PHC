<?php
$data = ['a'=>1, 'nested'=>['b'=>2, 'deep'=>['c'=>3]], 'empty'=>[], 'object'=>(object)['d'=>4]];
foreach([RecursiveIteratorIterator::LEAVES_ONLY, RecursiveIteratorIterator::SELF_FIRST, RecursiveIteratorIterator::CHILD_FIRST] as $mode) {
 $it=new RecursiveIteratorIterator(new RecursiveArrayIterator($data),$mode);
 foreach($it as $key=>$value) { echo $it->getDepth(), ':', $key, ':', gettype($value), ';'; }
 echo "\n";
}
$it=new RecursiveIteratorIterator(new RecursiveArrayIterator($data,RecursiveArrayIterator::CHILD_ARRAYS_ONLY));
foreach($it as $k=>$v)echo $k, ':' ,gettype($v), ';';
echo "\n";
$it->rewind(); echo $it->key(), ':', $it->current(), ':', (int)($it->getInnerIterator() instanceof RecursiveArrayIterator), "\n";
