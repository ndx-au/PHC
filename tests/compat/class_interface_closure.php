<?php
interface RootContract {}
interface BranchContract extends RootContract {}
interface OtherContract {}
interface CompositeContract extends BranchContract, OtherContract {}
class ParentEntity implements BranchContract {}
class ChildEntity extends ParentEntity implements OtherContract {}
class MultiEntity implements CompositeContract, OtherContract {}
foreach ([ChildEntity::class, new ChildEntity, MultiEntity::class, CompositeContract::class] as $class) {
    $interfaces = class_implements($class); sort($interfaces);
    echo implode(',', $interfaces), "\n";
    $interfaces = (new ReflectionClass($class))->getInterfaceNames(); sort($interfaces);
    echo implode(',', $interfaces), "\n";
}
class_alias(ChildEntity::class, 'EntityAlias');
var_dump(class_implements('EntityAlias') === class_implements(ChildEntity::class));
echo implode(',', class_parents('EntityAlias')), "\n";
var_dump(class_parents(CompositeContract::class));
$loads = [];
spl_autoload_register(function ($class) use (&$loads) {
    $loads[] = $class;
    if ($class === 'CaseSensitiveEntity') eval('class CaseSensitiveEntity extends ChildEntity {}');
});
var_dump(@class_implements('MissingEntity', false));
$interfaces = class_implements('CaseSensitiveEntity'); sort($interfaces);
echo implode(',', $interfaces), "\n";
echo implode(',', $loads), "\n";
