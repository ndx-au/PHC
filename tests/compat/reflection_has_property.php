<?php
class PluginBase {
    protected $pluginId = 'base';
    private $secret = 'no';
    public $publicId = 'pub';
    public static $counter = 1;
    public function getPluginId() { return $this->pluginId; }
}
class Icon extends PluginBase {
    public $own = 1;
}
$r = new ReflectionClass(Icon::class);
foreach (['pluginId', 'secret', 'publicId', 'own', 'counter', 'missing'] as $name) {
    echo $name, '=', (int) $r->hasProperty($name), "\n";
}
$p = $r->getProperty('pluginId');
echo 'public=', (int) $p->isPublic(), ' protected=', (int) $p->isProtected(), ' static=', (int) $p->isStatic(), "\n";
$obj = new Icon();
$class = new ReflectionClass($obj);
$item = 'pluginId';
if (!$class->hasProperty($item)) {
    echo 'fallback ', (int) property_exists($obj, $item), "\n";
} else {
    $prop = $class->getProperty($item);
    if (!$prop->isPublic() || $prop->isStatic()) {
        echo 'method ', $obj->getPluginId(), "\n";
    } else {
        echo 'prop ', $obj->$item, "\n";
    }
}
$base = new ReflectionClass(PluginBase::class);
echo 'base.secret=', (int) $base->hasProperty('secret'), "\n";
