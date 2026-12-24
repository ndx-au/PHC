--TEST--
Exceptions try/catch/finally and custom exception hierarchy
--FILE--
<?php
class DomainError extends RuntimeException {}

$log = [];
try {
    $log[] = 'try';
    throw new DomainError('bad input', 422);
} catch (DomainError $e) {
    $log[] = 'catch:' . $e->getMessage() . ':' . $e->getCode();
} finally {
    $log[] = 'finally';
}

echo implode('|', $log), "\n";
--EXPECT--
try|catch:bad input:422|finally
