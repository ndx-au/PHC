<?php
echo CASE_LOWER, ',', CASE_UPPER, "\n";
print_r(array_change_key_case(['A' => 1, 'b' => 2, 3 => 3], CASE_LOWER));
print_r(array_change_key_case(['A' => 1, 'b' => 2, 3 => 3], CASE_UPPER));
print_r(array_change_key_case(['Foo' => 1, 'FOO' => 2], CASE_LOWER));
print_r(array_change_key_case(['ONLY_FULL_GROUP_BY', 'ANSI'], CASE_UPPER));
