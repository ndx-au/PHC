<?php
namespace Evaluation;
function run($argument) {
    $local = 2;
    $result = eval('$local += 3; function created_by_eval() { return 17; } return $local;');
    echo $local, ':', $result, ':', \created_by_eval(), "\n";
    echo eval('return __NAMESPACE__ . __FUNCTION__;') === '' ? "global-context\n" : "wrong\n";
    try { eval('return func_num_args();'); } catch (\Error $e) { echo "eval-args\n"; }
    eval('?>html:<?= $local ?><?php echo ":php";');
    echo "\n";
}
run(1);
class Owner {
    private $value = 9;
    public function access() {
        echo eval('return $this->value;'), ':', eval('return self::class;'), ':', eval('return __CLASS__;'), "\n";
    }
}
(new Owner)->access();
try { eval('if ('); } catch (\ParseError $e) { echo "parse-error\n"; }
var_dump(eval('$new_value = 8;'));
echo $new_value, ':', (int)\function_exists('eval'), "\n";
