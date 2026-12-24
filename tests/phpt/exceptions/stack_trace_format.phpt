--TEST--
Exception stack trace formatting verified with EXPECTF
--FILE--
<?php
function inner_fail(string $msg): void {
    throw new InvalidArgumentException($msg);
}

function outer_call(): void {
    inner_fail('trace-check');
}

try {
    outer_call();
} catch (Throwable $e) {
    echo get_class($e), ': ', $e->getMessage(), "\n";
    echo $e->getTraceAsString(), "\n";
}
--EXPECTF--
InvalidArgumentException: trace-check
#0 %s(%d): inner_fail(%A)
#1 %s(%d): outer_call()
%A
