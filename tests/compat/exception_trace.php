<?php
ini_set('zend.exception_ignore_args', '1');
function trace_inner() { return new RuntimeException('trace'); }
class TraceCaller { public function run() { return trace_inner(); } }
$e = (new TraceCaller)->run();
$trace = $e->getTrace();
foreach ($trace as $row) {
    echo $row['function'], ':', isset($row['file']) && $row['line'] > 0 ? 'site' : 'missing', ':', isset($row['args']) ? 'args' : 'noargs', "\n";
}
var_dump($trace[1]['class'], $trace[1]['type']);
function trace_error() { strlen([]); }
try { trace_error(); } catch (Throwable $error) {
    $rows = $error->getTrace();
    // Native PHP includes its internal strlen frame; PHC captures PHP frames.
    $names = array_column($rows, 'function');
    var_dump(in_array('trace_error', $names));
}
var_dump(strpos($e->getTraceAsString(), 'trace_inner()') !== false);
var_dump(strpos((string) $e, 'TraceCaller->run()') !== false);
