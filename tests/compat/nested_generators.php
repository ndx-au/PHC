<?php
class Chain {
    private iterable $items = [];
    function add($item) {
        $previous = $this->items;
        $this->items = (static function () use ($previous, $item): Generator {
            yield from $previous;
            yield $item;
        })();
    }
    function all() { return iterator_to_array($this->items, false); }
}
$chain = new Chain; $chain->add('a'); $chain->add('b'); $chain->add('c');
echo json_encode($chain->all()), "\n";
function inner(): Generator { yield 9 => 'inner'; return 7; }
function checked(): int { return 'wrong'; }
function outer(): Generator {
    $generator = inner();
    $result = yield from $generator;
    yield 'auto';
    yield 7 => $result;
    yield 'next';
    try { checked(); } catch (TypeError $e) { yield 'typed'; }
    return 'done';
}
$outer = outer();
foreach ($outer as $key => $value) { echo $key, '=', $value, ','; }
echo ':', $outer->getReturn(), "\n";
