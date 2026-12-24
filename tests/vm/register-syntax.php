<?php
declare(strict_types=1);
namespace RegisterCorpus {
    use RuntimeException as Fault;
    const VALUE = 1;
    interface Runnable { public function run(): int; }
    trait Runs { public function run(): int { return VALUE; } }
    enum Colour: int { case Red = 1; }
    class Box implements Runnable {
        use Runs;
        public array $data = [];
        public static int $count = 0;
        public function __construct(public int $n = 0) {}
        public function __invoke() { return $this->n; }
        public function __get($name) { return $this->data[$name] ?? null; }
        public function __set($name, $value) { $this->data[$name] = $value; }
        public function __isset($name) { return isset($this->data[$name]); }
        public function __unset($name) { unset($this->data[$name]); }
        public function __clone() { self::$count++; }
        public function __call($m, $args) { return count($args); }
        public static function __callStatic($m, $args) { return count($args); }
        public function __toString(): string { return (string)$this->n; }
        public function __destruct() {}
        public function bind() { return fn() => $this; }
    }
    function &slot(&$a, $key) { return $a[$key]; }
    function stream($items) {
        foreach ($items as $k => $v) { $sent = yield $k => $v; }
        yield from $items;
        return $sent ?? 0;
    }
    function exercise(int $n, string $key = "q", ...$args) {
        global $state;
        static $calls = 0;
        ++$calls;
        $a = [0, ...$args, 'box'=>new Box(n: $n)];
        $a['box']->data[$key] ??= 1;
        $alias =& slot($a, 0);
        $values = [&$alias, 3, 4];
        foreach ($values as &$v) { $v++; }
        unset($v);
        [$i, [$j, $k]] = [1,[2,3]];
        list('one'=>$x) = ['one'=>1];
        ['answer'=>$y] = ['answer'=>42];
        $i += 1; $i -= 1; $i *= 2; $i /= 2; $i %= 3; $i **= 2;
        $i |= 2; $i &= 3; $i ^= 1; $i <<= 2; $i >>= 1;
        $key .= "x"; $j--; --$k;
        $name = 'i'; $$name = $y;
        $f = static function ($v) use (&$x, $key) { return $x += $v; };
        $g = static fn($z) => $z + $y;
        $c = Box::class;
        $o = new $c(...[1]);
        $m = 'run';
        $call = $o->$m(...);
        $b = clone $o;
        $p = new class extends Box { public function run(): int { return 2; } };
        $b?->run();
        $b?->data;
        $c::$m(1);
        $o->$m();
        $o->field = $f(1);
        unset($o->field, $a[0]);
        if (isset($a['box']) && !empty($values)) { $j++; }
        elseif ($o instanceof Box || $x) { $k = 2; }
        else { $k = 3; }
        $flag = ($x and $y) xor ($x or $y);
        do { --$i; } while ($i > 2);
        while ($i > 0) {
            for ($z=0; $z<2; $z++) {
                if ($z) break 2;
                if (--$i) continue 2;
            }
        }
        switch ($j) { case 3: break; default: goto done; }
        done:
        try { return match($n) { 0,1 => $g($n), default => throw new Fault() }; }
        catch (Fault|\LogicException) { throw new Fault("again"); }
        finally { $state = $j ?: $k; }
    }
    function files($path) {
        @include $path;
        include_once $path;
        require $path;
        require_once $path;
        eval('echo 1;');
        exit(1);
    }
    $here = <<<TEXT
value {$here}
TEXT;
    $raw = <<<'RAW'
literal $here
RAW;
    print __NAMESPACE__;
    echo __LINE__, __FILE__, __DIR__, $raw;
    ?>inline<?php
}
