#!/usr/bin/env python3
"""Compare stdout, stderr and exit status on PHP and both register dispatch modes."""
import argparse
import os
import subprocess


CASES = {
    "sparse positional destructuring": r'''
[, $type] = explode('/', 'text/plain', 2);
foreach ([[1 => [1 => 'nested']]] as [, [, $value]]) echo $type, $value;
$pair = [1 => 'old']; [, &$alias] = $pair; $alias = 'new'; echo $pair[1];
''',
    "reference destructuring": r'''
$a=[1];[&$x]=$a;$x=2;echo $a[0];
''',
    "append dimensions": r'''
$a=[];$a[][]=1;$a[]["nested"][]=2;echo $a[0][0],$a[1]["nested"][0];
''',
    "foreach lvalues": r'''
$o=new stdClass;foreach([5] as $o->k=>$o->v){echo $o->k,$o->v;}
''',
    "reference cursor mutation": r'''
$a=[1,2,3];foreach($a as $k=>&$v){unset($a[$k]);echo $v;if($k===0)$a[]=4;}
''',
    "reference arguments in nested frames": r'''
function bump(&$value){++$value;}
function runNamed(){ $x=2; bump(value:$x); return $x; }
class Worker {
    function change(&$x){++$x;}
    function run(){ $x=9;$this->change($x);return $x; }
}
$x=4;$array=[&$x];bump(...$array);
echo $x,runNamed(),(new Worker)->run();
''',
    "method and constructor argument order": r'''
class Member {
    public int $a;
    function __construct(int $a=2) { $this->a=$a; }
    function sum(int $x,int $y=9){return $this->a+$x+$y;}
    static function times(int $x,int $y=9){return $x*$y;}
}
$c=Member::class;$o=new $c(a:3);$m='sum';$s='times';
echo $o->$m(y:2,x:1),$o->sum(...["x"=>3]),$c::$s(y:3,x:4);
''',
    "path keys evaluated once": r'''
function keyOnce(&$n){++$n;return "data";}
$n=0;$a=[new stdClass];$a[0]->map=[];
$a[0]->map[keyOnce($n)]??=4;
$a[0]->map[keyOnce($n)]??=5;
$a[0]->map["data"]+=3;
echo $n,$a[0]->map["data"];
''',
    "handler override and rethrow": r'''
function selectResult($n) {
    try { try { if($n===0)throw new Exception("first"); return 3; }
          finally { echo "inner"; if ($n===1) throw new Exception("second"); } }
    catch (Exception $e) {echo $e->getMessage(); return 5;}
    finally { echo "outer"; if ($n===2) return 7; }
}
foreach ([0,1,2] as $n) echo selectResult($n);
''',
    "dynamic recursive calls": r'''
function byName($n){$f="byName";return $n?1+$f($n-1):0;}
class Nest {
    function down($n){$method="down";return $n?1+$this->$method($n-1):0;}
    static function countDown($n){return $n?1+self::countDown($n-1):0;}
}
$fn=function($n)use(&$fn){return $n?1+$fn($n-1):0;};
echo byName(24), (new Nest)->down(23), Nest::countDown(22), $fn(21);
''',
    "exit through compiled function": r'''
function stopNow(){echo "before";exit(23);}
stopNow();echo "after";
''',
    "overflow and mixed operands": r'''
function sum2($a,$b){return $a+$b;}
function product($a,$b){return $a*$b;}
function diff($a,$b){return $a-$b;}
echo (int)is_float(sum2(PHP_INT_MAX,1)),(int)is_float(diff(PHP_INT_MIN,1)),
     (int)is_float(product(PHP_INT_MAX,2)),sum2("42",0.5);
''',
    "negative shift and zero divisor": r'''
function shift($x,$n){return $x << $n;}
function quotient($x,$n){return $x / $n;}
try {shift(1,-1);} catch (ArithmeticError $e) {echo $e->getMessage();}
try {quotient(1,0);} catch (DivisionByZeroError $e) {echo $e->getMessage();}
''',
    "property guard and conversion run once": r'''
class Effects {
    public $n=0;
    function __get($key){$this->n++;return -1;}
    function __toString(){$this->n++;return "ok";}
}
function shiftOnce($o){return 1 << $o->missing;}
function textOnce($o){return "value=".$o;}
$o=new Effects;
try {shiftOnce($o);} catch (ArithmeticError) {echo $o->n;}
echo textOnce($o),$o->n;
''',
    "exception in getter": r'''
class Reject {
    public $n=0;
    function __get($key){$this->n++;throw new Exception("stop");}
}
function readOnce($o){return $o->x+1;}
$o=new Reject;
try {readOnce($o);} catch (Exception $e){echo $e->getMessage(),$o->n;}
''',
    "polymorphic property and method": r'''
class A { public $x=3; function f(){return 5;} }
class B { public $pad=100; public $x=7; function f(){return 9;} }
class C { function __get($name){return 11;} function f(){return 13;} }
function probe($obj){return $obj->x+$obj->f();}
$a=new A;$b=new B;$c=new C;
foreach([$a,$a,$b,$b,$c,$a] as $obj) echo probe($obj),"/";
''',
    "recursive finally": r'''
function recurse(int $n):int{
    try {
        if($n===0)throw new Exception("end");
        return recurse($n-1)+1;
    } catch (LogicException|RuntimeException) {return 20;}
    finally {echo $n;if($n===2)return 7;}
}
echo recurse(5);
''',
    "generator delegation and injection": r'''
function subgen(){
    try {$x=yield 4=>"first";yield $x;}
    catch(Exception $e){yield $e->getMessage();}
    return 8;
}
function delegator(){ $r=yield from subgen();return $r+1; }
$g=delegator();
echo $g->key(),$g->current(),$g->send(6),$g->throw(new Exception("caught"));
$g->next();echo (int)$g->valid(),$g->getReturn();
''',
    "closure captures and named unpack": r'''
$x=4;$f=static fn($a)=>$a+$x;
$g=function()use(&$x){return ++$x;};
function total(int $a,int $b=7,...$more){return $a+$b+array_sum($more);}
echo $g(),$f(1),total(...["b"=>2,"a"=>3,"other"=>10]),total(a:2);
''',
    "aliases and foreach": r'''
function &alias(&$x){return $x;}
$a=[1,2,3];$b=$a;
foreach($a as &$x){$x+=2;}unset($x);
$r=&alias($a[0]);$r=7;
echo implode(",",$a),"/",implode(",",$b);
''',
    "finally loop transfers": r'''
function loopTest(){
    for($i=0;$i<4;$i++){
        try{if($i===1)continue;if($i===2)break;echo "a";}
        finally{echo $i;}
    }
}
loopTest();
''',
}


def execute(binary, source, disabled):
    env = dict(os.environ)
    env.pop("PHC_DISABLE_SPECIALIZATION", None)
    if disabled:
        env["PHC_DISABLE_SPECIALIZATION"] = "1"
    result = subprocess.run([binary, "-r", source], env=env, capture_output=True, timeout=30)
    return result.returncode, result.stdout, result.stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phc")
    parser.add_argument("--php", default="php8.4")
    args = parser.parse_args()
    version = execute(args.php, "echo PHP_VERSION;", False)
    if version != (0, b"8.4.29", b""):
        parser.error(f"expected PHP 8.4.29, got {version!r}")
    failures = 0
    for label, source in CASES.items():
        oracle = execute(args.php, source, False)
        enabled = execute(args.phc, source, False)
        disabled = execute(args.phc, source, True)
        if oracle[0] != (23 if label == "exit through compiled function" else 0) or oracle != enabled or oracle != disabled:
            print(label, "FAIL", oracle, enabled, disabled)
            failures += 1
        else:
            print(label, "OK")
    if failures:
        raise SystemExit(f"{failures} groups failed")


if __name__ == "__main__":
    main()
