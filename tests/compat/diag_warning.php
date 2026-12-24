<?php
// Positive path plus a user warning; stdout stays clean of diagnostics.
echo "ok\n";
trigger_error('phc-diag-warning', E_USER_WARNING);
echo "after\n";
