<?php
class E {
  public $declared = 1;
  public function __isset($n) {
    return isset($this->$n);
  }
  public function __get($n) {
    return $this->$n ?? 'missing';
  }
}
$e = new E;
echo isset($e->declared) ? "yes\n" : "no\n";
echo isset($e->weight) ? "yes\n" : "no\n";
echo ($e->weight ?? 0), "\n";
echo $e->weight, "\n";
