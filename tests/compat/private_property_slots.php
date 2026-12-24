<?php
declare(strict_types=1);
class BaseSlot {
    private int $value=1;
    protected string $hidden='protected';
    public string $visible='public';
    function parentValue() { return $this->value; }
    function setParent(int $value) { $this->value=$value; }
    function &parentReference(): int { return $this->value; }
    function parentVars() { return get_object_vars($this); }
}
class ChildSlot extends BaseSlot {
    private string $value='child';
    function childValue() { return $this->value; }
    function setChild(string $value) { $this->value=$value; }
    function childVars() { return get_object_vars($this); }
}
$b=new ChildSlot();$b->setParent(7);$b->setChild('own');
echo json_encode([$b->parentValue(),$b->childValue()]),"\n";
echo json_encode($b->parentVars()),"\n",json_encode($b->childVars()),"\n";
echo json_encode($b),'|',http_build_query($b),'|',json_encode(get_object_vars($b)),"\n";
echo base64_encode(serialize($b)),"\n";
$round=unserialize(serialize($b));echo $round->parentValue(),':',$round->childValue(),"\n";
$reference =& $b->parentReference();$copy=clone $b;$reference=9;$copy->setChild('copy');
echo $b->parentValue(),':',$b->childValue(),':',$copy->parentValue(),':',$copy->childValue(),"\n";
try{$reference='wrong';}catch(TypeError $e){echo "typed-alias\n";}
foreach(['BaseSlot','ChildSlot'] as $owner){$p=new ReflectionProperty($owner,'value');echo (int)$p->isPrivate(),':',(int)$p->isPublic(),':',$p->getValue($b),"\n";}
try{echo $b->value;}catch(Error $e){echo "private-denied\n";}
try{echo $b->{"\0BaseSlot\0value"};}catch(Error $e){echo "encoded-denied\n";}
