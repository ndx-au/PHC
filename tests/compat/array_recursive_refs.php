<?php
$a = ['k' => 1];
$b = [];
$b['x'] = &$a;
$a['y'] = &$b;
echo $a['y']['x']['k'], "\n";
$groups = [];
$element = ['#parents' => ['foo'], '#group' => 'bar'];
$groups['foo']['#group_exists'] = true;
$element['#groups'] = &$groups;
$groups['bar'][] = &$element;
echo $element['#groups']['foo']['#group_exists'] ? "grouped\n" : "missing\n";
echo serialize($a) !== '' ? "serialized\n" : "empty\n";
