<?php
namespace TraitSource {
    class DefaultValue { const VALUE = 17; }
    class TypedValue {}
    #[\Attribute(\Attribute::TARGET_PROPERTY)]
    class Mark { public function __construct(public int $value) {} }
    trait Initializer {
        public ?TypedValue $typed = null;
        public static ?TypedValue $static = null;
        #[Mark(DefaultValue::VALUE)] public $tagged;
        public $value = DefaultValue::VALUE;
        public $own = self::OWN;
    }
    trait Nested { use Initializer; }
}
namespace Consumer {
    use TraitSource\Nested;
    class DefaultValue { const VALUE = 999; }
    class TypedValue {}
    class Example { use Nested; const OWN = 23; }
    class Child extends Example {}
    class Override { use Nested; const OWN = 42; public $value = 17; public $extra = DefaultValue::VALUE; }
    var_dump((new Example)->value, (new Example)->own);
    var_dump((new Child)->value, (new Override)->value);
    $example = get_class_vars(Example::class);
    $override = get_class_vars(Override::class);
    var_dump($example['value'], $example['own'], $override['value'], $override['own'], $override['extra']);
}

namespace Consumer {
    $object = new Example;
    $object->typed = new \TraitSource\TypedValue;
    Example::$static = new \TraitSource\TypedValue;
    $alias =& $object->typed;
    try { $alias = new TypedValue; } catch (\TypeError $e) { echo "alias rejected\n"; }
    try { Example::$static = new TypedValue; } catch (\TypeError $e) { echo "static rejected\n"; }
    $property = new \ReflectionProperty(Child::class, 'typed');
    echo $property->getType()->getName(), "\n";
    $attribute = (new \ReflectionProperty(Child::class, 'tagged'))->getAttributes()[0];
    echo $attribute->getName(), ':', $attribute->newInstance()->value, "\n";
}
