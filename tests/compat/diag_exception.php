<?php
echo "before\n";
try {
    throw new Exception('phc-diag-exception');
} catch (Exception $e) {
    echo $e->getMessage(), "\n";
}
echo "after\n";
