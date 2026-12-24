--TEST--
SPL ArrayObject, SplQueue, and SplStack
--FILE--
<?php
$obj = new ArrayObject(['a' => 1, 'b' => 2]);
$obj['c'] = 3;
echo count($obj), ':', $obj['c'], "\n";

$q = new SplQueue();
$q->enqueue('first');
$q->enqueue('second');
echo $q->dequeue(), ',', $q->dequeue(), "\n";

$st = new SplStack();
$st->push('bottom');
$st->push('top');
echo $st->pop(), ',', $st->pop(), "\n";
--EXPECT--
3:3
first,second
top,bottom
