"""Compare object projections, references and collection against PHP 8.4."""
import subprocess
import sys


def compare(label, code):
    def run(binary):
        result = subprocess.run([binary, "-r", code], capture_output=True, check=True)
        assert not result.stderr, result.stderr
        return result.stdout

    expected, actual = run("php8.4"), run(sys.argv[1])
    assert expected == actual, (label, expected, actual)
    print(label, "OK")


compare("visibility and wire order", r'''
class Base {
    private $x=1; protected $mid=2; public $first=3;
    function base(){return $this->x;}
}
trait Named {public $tag="t";}
class Child extends Base {
    use Named;
    private $x=4; public int $empty; public $last=5;
    function own(){return $this->x;}
}
$o=new Child;
$o->empty=6;
echo $o->base(),$o->own(),serialize((array)$o),serialize($o);
foreach($o as $k=>$v) echo $k,"=",$v;
echo json_encode($o),json_encode(get_object_vars($o)),serialize(unserialize(serialize($o)));
''')

compare("reference constraints, clone and unset", r'''
class Box {public int $p=1;}
$o=new Box;
$r=&$o->p;
$r=42;
$d=new stdClass;
$d->x=&$r;
$c=clone $o;
unset($o->p);
try {$d->x="bad";} catch(TypeError $e){echo "type";}
echo json_encode($d),serialize($c),json_encode($o);
unset($c->p);
$r="ok";
echo $d->x;
''')

compare("dynamic insertion order", r'''
$o=new stdClass;
$o->a=1;$o->b=2;unset($o->a);$o->a=3;
$r=&$o->a;$r=9;
foreach($o as $k=>$v)echo $k,$v;
echo serialize((array)$o),json_encode(unserialize(serialize($o)));
''')

compare("readonly and magic guards", r'''
class M {
    public readonly int $id;
    function __construct() {$this->id=7;}
    function __isset($k){echo "isset";return isset($this->$k);}
    function __set($k,$v){echo "set",$v;}
    function __get($k){echo "get";return 9;}
    function __unset($k){echo "unset";}
}
$m=new M;
try {$m->id=8;} catch(Error $e){echo "readonly";}
echo $m->id;
$m->x=2;echo $m->x,(int)isset($m->x);unset($m->x);
''')

compare("cycle order, resurrection and weak keys", r'''
class Item {
    public $next;
    function __construct(public $n){}
    function __destruct(){echo "d",$this->n;if($this->n===1)$GLOBALS["saved"]=$this;}
}
$map=new WeakMap;
$a=new Item(1);$b=new Item(2);
$a->next=$b;$b->next=$a;$map[$a]=1;
unset($a,$b);gc_collect_cycles();
echo count($map),$saved->next->n;
unset($saved);gc_collect_cycles();echo count($map);
''')

compare("debug visibility", r'''
class Inspect {private $x=1;protected $p=2;public int $u;public $y=3;}
$o=new Inspect;$r=&$o->y;var_dump($o);print_r($o);
''')

compare("reference projections", r'''
class Counter {public int $v=1;}
$o=new Counter;$r=&$o->v;$a=(array)$o;$b=get_object_vars($o);
$a["v"]=5;echo $r,$b["v"];
foreach($o as &$x) $x++;unset($x);
$d=(object)$a;$d->v=10;echo $o->v,$r;
''')
