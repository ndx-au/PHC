<?php
$left = ['a' => '1', 'b' => '2', 'c' => 3, 4 => 'keep', 5 => 'drop'];
$middle = ['a' => 1, 'c' => '3', 'd' => '2', 4 => 'keep', 5 => 'other'];
$right = ['a' => '1', 'c' => 3, 4 => 'keep'];
print_r(array_intersect_assoc($left, $middle, $right));
echo (int) interface_exists('Serializable'), "\n";
