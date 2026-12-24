<?php
class KeyFilter extends RecursiveFilterIterator {
    public function __construct(RecursiveIterator $inner, protected string $pattern = '') { parent::__construct($inner); }
    public function accept(): bool { return $this->hasChildren() || str_contains((string) $this->key(), $this->pattern); }
    public function getChildren(): ?RecursiveFilterIterator {
        $child = parent::getChildren();
        if ($child instanceof self && $child->pattern === '') $child->pattern = $this->pattern;
        return $child;
    }
}
$data = ['keep' => 1, 'drop' => 2, 'nest' => ['keep2' => 3, 'no' => 4], 'empty' => []];
$walk = new RecursiveIteratorIterator(new KeyFilter(new RecursiveArrayIterator($data), 'keep'));
foreach ($walk as $key => $value) echo $walk->getDepth(), ':', $key, ':', $value, ':', get_class($walk->getSubIterator()), "\n";
class EvenFilter extends FilterIterator { public function accept(): bool { return $this->current() % 2 === 0; } }
foreach (new EvenFilter(new ArrayIterator([1, 2, 3, 4])) as $key => $value) echo $key, ':', $value, ';';
echo "\n";
class ChildCallback extends RecursiveCallbackFilterIterator {}
$callback = new ChildCallback(new RecursiveArrayIterator($data), fn($value, $key, $inner) => is_array($value) || $value % 2 === 0);
$walk = new RecursiveIteratorIterator($callback);
foreach ($walk as $key => $value) echo $key, ':', gettype($value), ':', get_class($walk->getSubIterator()), ';';
echo "\n";
var_dump($callback instanceof OuterIterator, $walk instanceof OuterIterator);
class ValuesAggregate implements IteratorAggregate { public function getIterator(): Traversable { return new ArrayIterator([7, 8]); } }
echo implode(',', iterator_to_array(new IteratorIterator(new ValuesAggregate))), "\n";
class ExplodingChildren extends RecursiveArrayIterator { public function hasChildren(): bool { throw new RuntimeException('child failure'); } }
try { foreach (new RecursiveIteratorIterator(new KeyFilter(new ExplodingChildren([[1]]))) as $value) {} }
catch (RuntimeException $error) { echo $error->getMessage(), "\n"; }
