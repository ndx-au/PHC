"""Check both register dispatch modes against PHP 8.4 using a traced update as a path witness."""
import itertools
import json
import os
import subprocess
import sys


def compare(expr, body, count):
    for disabled, ref in itertools.product(("0", "1"), ("", "&")):
        source = f"function probe({ref}$a, $k) {{ $i=0; $i++; return {expr}; }}\n" + body
        oracle = subprocess.run(["php8.4", "-r", source], capture_output=True, check=True)
        result = subprocess.run([sys.argv[1], "run", "--operator-report", "-r", source],
                                env=dict(os.environ, PHC_DISABLE_SPECIALIZATION=disabled),
                                capture_output=True, check=True)
        assert not oracle.stderr and oracle.stdout == result.stdout, (oracle, result)
        assert json.loads(result.stderr) == {"event": "operator_counts", "ast": 0,
                                              "bytecode": count}, result.stderr
        print("generic" if disabled == "1" else "specialized", result.stdout.decode())


compare("$a[$k]", r'''
$a = [];
set_error_handler(function($n,$m){echo $n, " ", $m, "\n"; return true;});
var_dump(probe($a,"missing"), probe($a,-2), isset($a[1]), $a[2] ?? "quiet");
set_error_handler(function($n,$m){throw new Exception($m);});
try { probe($a,"throws"); echo "unreachable"; }
catch (Exception $e) { echo "caught ", $e->getMessage(); }
''', 3)

compare("$a[$k]", r'''
set_error_handler(function($n,$m){echo $m, "\n"; return true;});
foreach ([hex2bin("ff"), hex2bin("00ff"), "é"] as $s) {
    foreach ([0,1,-1,-2,2,-3] as $k) {
        echo bin2hex(probe($s,$k)), "/", bin2hex($s[$k] ?? "!"), "\n";
    }
}
$s = "é";
$s[-1] = hex2bin("ff");
$s[4] = hex2bin("00");
echo bin2hex($s);
''', 18)

arrow = r'''
class Lifetime {
    public function __destruct() { echo "destroyed "; }

}
$obj = new Lifetime();
$plus = fn($x) => $x + 1;
unset($obj);
echo "after ", $plus(2), "\n";
$x = 4;
$r =& $x;
$f = fn($y) => fn($x) => function() use ($x,$y,$r) { return $x+$y+$r; };
$x = 20;
echo $f(2)(3)(), "\n";
$_GET["k"] = 1;
$g = fn() => $_GET["k"];
$_GET["k"] = 2;
echo $g();
class Binding {
    public function bind() { return fn() => $this; }
}
$b = new Binding();
$bound = $b->bind();
var_dump($bound() === $b);
'''
oracle = subprocess.run(["php8.4", "-r", arrow], capture_output=True, check=True)
result = subprocess.run([sys.argv[1], "-r", arrow], capture_output=True, check=True)
assert oracle.stdout.startswith(b"destroyed after 3")
assert not result.stderr and not oracle.stderr and oracle.stdout == result.stdout, (oracle, result)
print("arrow", result.stdout.decode())
