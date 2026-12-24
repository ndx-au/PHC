<?php
namespace ConstantOrigin {
    #[\Attribute(\Attribute::TARGET_CLASS_CONSTANT)]
    class Mark { public function __construct(public int $value) {} }
    class Value { const NUMBER = 9; }
    trait HasValue { #[Mark(Value::NUMBER)] public const FROM_TRAIT = Value::NUMBER; }
}
namespace ConstantConsumer {
    class Value { const NUMBER = 999; }
    interface Contract { const CONTRACT = 4; }
    class ParentConstants { private const SECRET = 7; protected const INHERITED = 8; public const DUP = 1; }
    class Constants extends ParentConstants implements Contract {
        use \ConstantOrigin\HasValue;
        public const DUP = 2;
        final public const int TYPED = 3;
        protected const ONLY_HERE = 5;
        private const LOCAL = 6;
    }
    $class = new \ReflectionClass(Constants::class);
    $rows = [];
    foreach ($class->getReflectionConstants() as $constant) {
        $rows[$constant->getName()] = $constant->getDeclaringClass()->getName() . ':' . $constant->getModifiers() . ':' . $constant->getValue();
    }
    ksort($rows); foreach ($rows as $name => $row) echo $name, ':', $row, "\n";
    $values = $class->getConstants(\ReflectionClassConstant::IS_PUBLIC);
    ksort($values); echo json_encode($values), "\n";
    var_dump($class->hasConstant('INHERITED'), $class->hasConstant('SECRET'), $class->getConstant('INHERITED'), $class->getReflectionConstant('missing'));
    $secret = new \ReflectionClassConstant(ParentConstants::class, 'SECRET');
    var_dump($secret->isPrivate(), $secret->getValue());
    $typed = $class->getReflectionConstant('TYPED');
    var_dump($typed->isPublic(), $typed->isProtected(), $typed->isFinal(), $typed->hasType(), $typed->isEnumCase(), $typed->isDeprecated());
    echo $typed->getType()->getName(), "\n", $typed;
    $attribute = $class->getReflectionConstant('FROM_TRAIT')->getAttributes()[0];
    echo $attribute->getName(), ':', $attribute->newInstance()->value, "\n";
    class_alias(Constants::class, 'ConstantAlias');
    echo (new \ReflectionClassConstant('ConstantAlias', 'TYPED'))->class, "\n";
    try { new \ReflectionClassConstant(Constants::class, 'SECRET'); } catch (\ReflectionException $error) { echo "private parent excluded\n"; }
    enum Cases: int { #[\ConstantOrigin\Mark(8)] case ONE = 1; const ALIAS = self::ONE; }
    $enum = new \ReflectionClass(Cases::class);
    var_dump($enum->getReflectionConstant('ONE')->isEnumCase(), $enum->getReflectionConstant('ALIAS')->isEnumCase());
    echo $enum->getReflectionConstant('ONE')->getAttributes()[0]->newInstance()->value, ':', $enum->getReflectionConstant('ALIAS')->getValue()->value, "\n";
}
