<?php
class Group {
    public static function add(&$element, &$members) {
        $members[] = &$element;
        return $element;
    }
}
foreach ([[Group::class, 'add'], 'Group::add'] as $callback) {
    $form = ['child' => ['label' => 'Title']];
    $group = [];
    $form['child'] = $callback($form['child'], $group);
    $form['child']['id'] = 'title';
    echo json_encode($group), "\n";
}
