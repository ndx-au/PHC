<?php
class PromotionParent {
 public int $inherited=3;
 protected string $protectedValue='parent';
 public static int $counter=4;
}
class PromotionChild extends PromotionParent {
 public function __construct(public string $message='initial', public $loose='argument', private readonly int $secret=5) {}
 public function __set($name,$value):void { echo 'set:',$name,';'; $this->$name=$value; }
 public function __get($name):mixed { echo 'get:',$name,';'; return $this->$name='lazy'; }
 public function inside():void { echo (int)property_exists(self::class,'secret'), ':', $this->secret, "\n"; }
}
$c=new PromotionChild;
echo (int)property_exists(PromotionChild::class,'message'), ':', $c->message, ':', $c->loose, "\n";
$c->inside();
$vars=get_class_vars(PromotionChild::class); ksort($vars); echo json_encode($vars),"\n";
PromotionParent::$counter=9;echo get_class_vars(PromotionParent::class)['counter'],"\n";
unset($c->message);echo $c->message,"\n";
unset($c->message);$c->message='reset';echo $c->message,"\n";
class PromotedGuard { public function __construct(public readonly int $value=1){} }
$p=new PromotedGuard; try{$p->value=2;}catch(Error $e){echo "readonly-rejected\n";}
try{$c->message=3;}catch(TypeError $e){echo "type-rejected\n";}
class TypedLazy {
 public string $value;
 public function __set($name,$value):void{echo 'magic-set;';$this->$name=$value;}
 public function __get($name):mixed{echo 'magic-get;';return $this->$name='resolved';}
}
$l=new TypedLazy; $l->value='first';echo $l->value,"\n";
unset($l->value);echo $l->value,"\n";

set_error_handler(function($severity,$message){echo 'warning:',$severity,';';return true;});
class RecursiveMagic { public function __get($name):mixed { echo 'once;'; return $this->$name; } }
echo (new RecursiveMagic)->missing === null ? "null\n" : "wrong\n";
restore_error_handler();
