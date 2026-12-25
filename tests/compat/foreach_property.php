<?php
class Validator {
    public array $properties = ['title'=>['key'=>[]]];
    function build() {
        foreach ($this->properties as &$items) {
            foreach ($items as $id => $value) {
                $items[$id] = new stdClass();
            }
        }
    }
}
$v = new Validator;
$v->build();
echo json_encode($v->properties), "\n";
$i = 0;
$nested = [[$v->properties]];
foreach ($nested[$i++][0] as &$row) {
    $row['checked'] = true;
}
$row['after'] = 1;
echo $i, ':', json_encode($nested), "\n";
