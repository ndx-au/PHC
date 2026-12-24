<?php
foreach ([new SplDoublyLinkedList, new SplStack, new SplQueue] as $list) {
    echo get_class($list), ':', $list->getIteratorMode(), ':';
    $list->push('a'); $list->push('b'); $list->unshift('z');
    echo count($list), ':', $list->bottom(), ':', $list->top(), ':', $list[0], ':';
    $list[0] = 'x';
    $list->add(1, 'added');
    foreach ($list as $key => $value) { echo $key, '=', $value, ','; }
    echo ':', count($list), "\n";
    $copy = clone $list;
    $copy->pop();
    echo count($list), ':', count($copy), ':';
    $roundtrip = unserialize(serialize($list));
    echo get_class($roundtrip), ':', $roundtrip->getIteratorMode(), ':';
    foreach ($roundtrip as $key => $value) { echo $key, '=', $value, ','; }
    echo "\n";
    $wire = $list->serialize();
    $decoded = new SplDoublyLinkedList;
    $decoded->unserialize($wire);
    echo $decoded->serialize() === $wire ? 'legacy' : 'broken', ':';
    $list->setIteratorMode($list->getIteratorMode() | SplDoublyLinkedList::IT_MODE_DELETE);
    foreach ($list as $key => $value) { echo $key, '=', $value, ','; }
    echo ':', count($list), "\n";
    try { $list->pop(); } catch (RuntimeException $e) { echo 'empty:'; }
    try { $list[9]; } catch (OutOfRangeException $e) { echo 'range'; }
    echo "\n";
}
$queue = new SplQueue;
$queue->enqueue(1); $queue->enqueue(2);
echo $queue->dequeue(), ':', $queue->dequeue(), "\n";
try { $queue->setIteratorMode(SplQueue::IT_MODE_LIFO); } catch (RuntimeException $e) { echo "frozen\n"; }
class CustomStack extends SplStack { public string $label = 'custom'; }
$custom = new CustomStack; $custom->push(42);
$restored = unserialize(serialize($custom));
echo $restored->label, ':', $restored->pop(), ':', $restored->getIteratorMode(), "\n";
