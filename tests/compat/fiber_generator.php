<?php
function content() {
    yield "before";
    $answer = Fiber::suspend('waiting');
    yield 'answer' => $answer;
    return "complete";
}
function template() {
    yield from ['first'];
    $result = yield from content();
    yield $result;
}
$fiber = new Fiber(function () {
    foreach (template() as $key => $value) {
        echo "$key=$value\n";
    }
    return 'done';
});
echo $fiber->start(), "\n";
gc_collect_cycles();
$fiber->resume('ready');
echo $fiber->getReturn(), "\n";
function throwing() {
    yield 'item';
    Fiber::suspend('inject');
}
function catching() {
    try { yield from throwing(); }
    catch (RuntimeException $e) { yield $e->getMessage(); }
}
$fiber = new Fiber(function () {
    foreach (catching() as $value) {
        echo $value, "\n";
    }
});
echo $fiber->start(), "\n";
$fiber->throw(new RuntimeException('caught'));
var_dump($fiber->isTerminated());
