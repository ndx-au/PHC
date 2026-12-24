--TEST--
OOP inheritance, interfaces, traits, and late static binding
--FILE--
<?php
interface Describable {
    public function describe(): string;
}

trait Tagged {
    public function tag(): string {
        return '[' . static::kind() . ']';
    }
}

abstract class BaseItem implements Describable {
    use Tagged;
    public function __construct(protected string $name) {}
    protected static function kind(): string { return 'base'; }
}

class Widget extends BaseItem {
    protected static function kind(): string { return 'widget'; }
    public function describe(): string {
        return $this->tag() . ' ' . $this->name;
    }
}

$w = new Widget('sprocket');
echo $w->describe(), "\n";
--EXPECT--
[widget] sprocket
