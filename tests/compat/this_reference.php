<?php
function initialize_owner($owner) {
    echo 'callback=', $owner instanceof HookOwner ? 'owner' : 'null', "\n";
    $owner->name = 'initialized';
}
function replace_capture(&$owner) { $owner = null; }
class HookOwner {
    public $name = 'before';
    public function __construct() {
        $args = [&$this];
        call_user_func_array('initialize_owner', $args);
        echo $this->name, "\n";
    }
    public function captures() {
        $one = &$this;
        $two = &$this;
        $one = null;
        echo 'separate=', (int) ($two === $this), "\n";
        $three = [&$this];
        call_user_func_array('replace_capture', $three);
        echo 'capture-null=', (int) ($three[0] === null), "\n";
        echo 'receiver=', $this->name, "\n";
        $four = &$this;
        echo 'fresh=', (int) ($four === $this), "\n";
    }
}
$owner = new HookOwner();
$owner->captures();
try { $invalid = &$this; }
catch (Error $error) { echo $error->getMessage(), "\n"; }
