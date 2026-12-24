#![forbid(unsafe_code)]

//! PHC execution engine: a tree-walking interpreter over `phc-syntax` ASTs.
//!
//! Every request runs in a [`RequestIsolate`] whose objects, closures, reference cells and
//! native resources live in generational arenas. Dropping the isolate frees everything the
//! request allocated, so cyclic object graphs cannot leak and handles cannot dangle.

pub mod arena;
pub mod builtins;
pub mod bytecode;
pub mod call;
pub mod compiled;
pub mod contracts;
#[cfg(test)]
mod encoding_experiment;
pub mod eval;
pub mod exec;
pub mod expr;
pub mod fast_hash;
pub mod fiber;
pub mod filesystem;
pub mod heap;
mod integer_leaf;
pub mod language;
pub mod layout;
pub mod native;
pub mod ops;
pub mod properties;
pub mod references;
pub mod reflection;
mod register_path;
pub mod registry;
pub mod sapi;
mod specialization;
pub mod symbols;
pub mod telemetry;
pub mod vm_dispatch;
pub mod weak;

pub use arena::{PhpClosure, PhpObject, PhpResource, ResourceArena, VarSlot};
pub use call::MethodRef;
pub use eval::{
    E_ALL, E_DEPRECATED, E_ERROR, E_NOTICE, E_USER_DEPRECATED, E_USER_ERROR, E_USER_NOTICE,
    E_USER_WARNING, E_WARNING, ExecutionOutcome, ExtState, RequestIsolate, VmError, VmSignal,
    WarmState,
};
pub use native::{CallbackRequest, NativeOutcome};
pub use registry::{
    CallContext, ClassDef, ExtensionRegistry, FileCtx, NativeFn, NativeMethodFn, PhcExtension,
    ScriptCache,
};
pub use sapi::{
    CookieSpec, OutputBufferStack, ResourceLimits, ResponseMeta, SandboxPolicy, SessionStatus,
};

use std::sync::Arc;

/// Registry containing only the VM's core built-ins (exceptions, SPL interfaces, introspection).
pub fn core_registry() -> ExtensionRegistry {
    let mut reg = ExtensionRegistry::new();
    builtins::register(&mut reg);
    reg
}

/// Convenience for tests: runs PHP source with core built-ins and returns stdout.
pub fn run_source_for_test(source: &str) -> (String, ExecutionOutcome) {
    let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
    let outcome = iso.execute_source(source, None);
    let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
    (out, outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsed_declarations_share_parameters_and_bodies_with_the_runtime() {
        use phc_syntax::Stmt;
        let source = "<?php function f($x = 1) { return $x; }
            class Demo { public function m($x = 2) { return $x; } }";
        let program = Arc::new(phc_syntax::parse_php_source(source, None).unwrap());
        let mut isolate = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
        isolate.exec_program(Arc::clone(&program)).unwrap();
        let Stmt::FunctionDecl { params, body, .. } = &program.statements[0] else {
            panic!("expected function declaration");
        };
        let function = &isolate.functions["f"];
        assert!(Arc::ptr_eq(params, &function.params));
        assert!(Arc::ptr_eq(body, &function.body));
        let Stmt::ClassDecl { methods, .. } = &program.statements[1] else {
            panic!("expected class declaration");
        };
        let method = &isolate.classes["demo"].methods["m"];
        assert!(Arc::ptr_eq(&methods[0].params, &method.params));
        assert!(Arc::ptr_eq(
            methods[0].body.as_ref().unwrap(),
            method.body.as_ref().unwrap()
        ));
    }

    #[test]
    fn native_reservations_bound_growth_and_observe_controls() {
        let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
        iso.limits.max_memory_bytes = iso.estimate_memory() + 128 * 1024;
        iso.check_budget(0).unwrap();
        assert!(iso.reserve_native(256 * 1024).is_err());
        iso.set_var(
            "native_growth",
            phc_value::PhpValue::from_string("x".repeat(256 * 1024)),
        );
        let mut detected = false;
        for _ in 0..64 {
            if iso.reserve_native(1024).is_err() {
                detected = true;
                break;
            }
        }
        assert!(
            detected,
            "small reservations must force a bounded heap scan"
        );
        iso.limits.max_memory_bytes = 0;
        iso.limits
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(iso.reserve_native(1).is_err());
        iso.limits
            .cancelled
            .store(false, std::sync::atomic::Ordering::Relaxed);
        iso.limits.deadline = Some(std::time::Instant::now());
        assert!(iso.reserve_native(1).is_err());
    }

    fn run(src: &str) -> String {
        let (out, outcome) = run_source_for_test(src);
        assert!(
            outcome.fatal.is_none() && outcome.uncaught.is_none(),
            "{outcome:?}"
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        out
    }

    #[test]
    fn echo_arithmetic_and_concat() {
        assert_eq!(
            run("<?php echo 1 + 2 * 3, ' ', 7 / 2, ' ', 'a' . 'b';"),
            "7 3.5 ab"
        );
    }

    #[test]
    fn inline_html_template() {
        assert_eq!(
            run(
                "<p><?= 'x' ?></p>\n<?php $a = [1,2]; foreach ($a as $v): ?><i><?= $v ?></i><?php endforeach; ?>"
            ),
            "<p>x</p>\n<i>1</i><i>2</i>"
        );
    }

    #[test]
    fn functions_defaults_named_args_and_refs() {
        let src = r#"<?php
        function add(int $a, int $b = 10) { return $a + $b; }
        function bump(&$x) { $x++; }
        $n = 1; bump($n);
        echo add(1), ',', add(b: 5, a: 1), ',', $n;
        "#;
        assert_eq!(run(src), "11,6,2");
    }

    #[test]
    fn classes_static_props_and_late_static_binding() {
        let src = r#"<?php
        class A {
            private static ?A $instance = null;
            public function __construct(protected string $name = 'a') {}
            public static function get(): static { return self::$instance ??= new static(); }
            public function name(): string { return static::class . ':' . $this->name; }
        }
        class B extends A {}
        echo A::get()->name(), ' ', (new B('bee'))->name();
        "#;
        assert_eq!(run(src), "A:a B:bee");
    }

    #[test]
    fn exceptions_finally_and_uncaught() {
        let src = r#"<?php
        try { throw new InvalidArgumentException('bad', 3); }
        catch (LogicException $e) { echo get_class($e), ':', $e->getMessage(), ':', $e->getCode(); }
        finally { echo '!'; }
        "#;
        assert_eq!(run(src), "InvalidArgumentException:bad:3!");
        let (out, outcome) = run_source_for_test("<?php throw new RuntimeException('boom');");
        assert!(out.contains("Uncaught RuntimeException: boom"));
        assert_eq!(outcome.exit_code, 255);
    }

    #[test]
    fn closures_capture_by_value_and_reference() {
        let src = r#"<?php
        $count = 0; $tag = 'v';
        $inc = function () use (&$count, $tag) { $count++; return $tag . $count; };
        $inc(); $last = $inc();
        $double = fn($x) => $x * 2 + $count;
        echo $last, ' ', $double(5);
        "#;
        assert_eq!(run(src), "v2 12");
    }

    #[test]
    fn match_null_coalesce_and_isset() {
        let src = r#"<?php
        $cfg = ['db' => ['host' => 'pg']];
        $host = $cfg['db']['host'] ?? 'localhost';
        $port = $cfg['db']['port'] ?? 5432;
        echo match (true) { isset($cfg['db']) && !empty($host) => "$host:$port", default => 'none' };
        "#;
        assert_eq!(run(src), "pg:5432");
    }

    #[test]
    fn exit_unwinds_without_crashing_host() {
        let (out, outcome) =
            run_source_for_test("<?php echo 'a'; function f() { exit(3); } f(); echo 'b';");
        assert_eq!(out, "a");
        assert_eq!(outcome.exit_code, 3);
    }

    #[test]
    fn cyclic_object_graph_is_freed_with_isolate() {
        let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
        iso.execute_source(
            "<?php class N { public $other; } for ($i = 0; $i < 100; $i++) { $a = new N; $b = new N; $a->other = $b; $b->other = $a; }",
            None,
        );
        assert_eq!(iso.arena.len(), 200);
        drop(iso);
    }

    #[test]
    fn instruction_budget_stops_infinite_loops() {
        let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
        iso.limits.max_ticks = 10_000;
        let outcome = iso.execute_source("<?php while (true) {}", None);
        assert!(outcome.fatal.is_some());
        assert_eq!(iso.response.status_code, 500);
    }

    #[test]
    fn error_handler_converts_warnings_to_exceptions() {
        let src = r#"<?php
        set_error_handler(function (int $sev, string $msg) { throw new ErrorException($msg, 0, $sev); });
        try { $x = []; echo $x['missing']; } catch (ErrorException $e) { echo 'caught: ', $e->getMessage(); }
        "#;
        assert_eq!(run(src), "caught: Undefined array key \"missing\"");
    }

    #[test]
    fn strict_types_rejects_string_for_int() {
        let src = "<?php declare(strict_types=1); function f(int $x) { return $x; } try { f('5'); } catch (TypeError $e) { echo 'TypeError'; }";
        assert_eq!(run(src), "TypeError");
        assert_eq!(
            run("<?php function f(int $x) { return $x + 1; } echo f('5');"),
            "6"
        );
    }

    #[test]
    fn enums_attributes_generators_aliases_and_reflection() {
        let src = r#"<?php
        #[\Attribute]
        class Label { public function __construct(public string $text) {} }
        #[Label('on')]
        enum Status: string {
            case Draft = 'draft';
            case Live = 'live';
        }
        function nums() { yield 1; yield 2 => 3; return 9; }
        class_alias(Status::class, 'AliasStatus');
        $g = nums();
        $joined = '';
        foreach ($g as $k => $v) { $joined .= ($joined === '' ? '' : ',') . "$k:$v"; }
        $r = new ReflectionClass(Status::class);
        $attr = $r->getAttributes()[0]->getName();
        echo Status::Draft->name, ' ', Status::Draft->value, ' ',
             Status::from('live')->name, ' ',
             enum_exists('Status') ? 'yes' : 'no', ' ',
             class_exists('AliasStatus') ? 'alias' : 'no', ' ',
             $joined, ' ', $g->getReturn(), ' ', $attr, ' ',
             $r->isEnum() ? 'enum' : 'class';
        "#;
        assert_eq!(run(src), "Draft draft Live yes alias 0:1,2:3 9 Label enum");
    }

    #[test]
    fn reflection_object_wraps_instance_class() {
        assert_eq!(
            run(r#"<?php
                class T {}
                $o = new ReflectionObject(new T);
                echo $o->getName();
                echo $o instanceof ReflectionClass ? 'C' : 'c';
                "#),
            "TC"
        );
    }

    #[test]
    fn reflection_function_from_closure_family() {
        let src = r#"<?php
        function named_fn($a) { return $a; }
        $anon = function ($x) { return $x; };
        $r = new ReflectionFunction($anon);
        echo (int) $r->isClosure();
        echo $r->name === '{closure}' ? 'C' : 'x';
        echo $r->getName() === $r->name ? 'N' : 'n';
        echo $r->getClosureThis() === null ? 't' : 'T';
        echo $r->getClosure() === $anon ? 'G' : 'g';
        echo $r->invoke(4);
        $rf = new ReflectionFunction(Closure::fromCallable('named_fn'));
        echo $rf->name === 'named_fn' ? 'F' : 'f';
        echo (int) $rf->isClosure();
        class Owner {
            public function m($z) { return $z; }
            public function make() { return function () { return 1; }; }
        }
        $o = new Owner;
        $rm = new ReflectionFunction(Closure::fromCallable([$o, 'm']));
        echo $rm->name === 'm' ? 'M' : 'm';
        echo $rm->getClosureThis() === $o ? 'O' : 'o';
        echo $rm->getClosureCalledClass()->getName() === 'Owner' ? 'K' : 'k';
        $inner = $o->make();
        $ri = new ReflectionFunction($inner);
        echo $ri->name === '{closure}' ? 'I' : 'i';
        echo $ri->getClosureThis() === $o ? 'H' : 'h';
        "#;
        assert_eq!(run(src), "1CNtG4F1MOKIH");
    }

    #[test]
    fn reflection_attribute_instantiation_autoloads_original_name() {
        assert_eq!(
            run(r#"<?php
            spl_autoload_register(function($class) {
                echo $class, ':';
                if ($class === 'LazyAttribute') {
                    eval('#[Attribute] class LazyAttribute { public function __construct(public string $value) {} }');
                }
            });
            #[LazyAttribute('loaded')]
            class Attributed {}
            $a = (new ReflectionClass(Attributed::class))->getAttributes(LazyAttribute::class)[0];
            echo $a->getName(), ':', $a->newInstance()->value;
        "#),
            "LazyAttribute:LazyAttribute:loaded"
        );
    }

    #[test]
    fn reflection_required_parameter_counts() {
        assert_eq!(
            run(r#"<?php
        function required_count($a = 1, $b, ...$rest) {}
        class CountOwner { function method($a, $b = 2, ...$rest) {} }
        foreach ([new ReflectionFunction('required_count'),
                  new ReflectionFunction(function($a, $b = 2, ...$rest) {}),
                  new ReflectionMethod(CountOwner::class, 'method'),
                  new ReflectionFunction(Closure::fromCallable([new CountOwner, 'method'])),
                  new ReflectionFunction(function(...$rest) {})] as $r) {
            echo $r->getNumberOfParameters(), ':', $r->getNumberOfRequiredParameters(), ';';
        }
        "#),
            "3:2;3:1;3:1;3:1;1:0;"
        );
    }

    #[test]
    fn typed_generator_method_yields_inside_foreach() {
        let src = r#"<?php
        class C {
            function gen(array $xs): \Generator {
                foreach ($xs as $n) {
                    if ($n === 0) { continue; }
                    yield $n;
                }
            }
        }
        $out = '';
        foreach ((new C)->gen([0, 1, 2]) as $n) { $out .= $n; }
        echo $out;
        "#;
        assert_eq!(run(src), "12");
    }

    #[test]
    fn anonymous_class_and_intersection_hint_parse_run() {
        let src = r#"<?php
        interface A { public function n(): int; }
        $o = new class (4) implements A {
            public function __construct(private int $x) {}
            public function n(): int { return $this->x; }
        };
        echo $o->n(), ' ', $o instanceof A ? 'ok' : 'no';
        "#;
        assert_eq!(run(src), "4 ok");
    }

    #[test]
    fn typed_static_null_coalesce_assign_and_first_class_callable() {
        let src = r#"<?php
        class Container {
            private static \Closure $make;
            public $factories = [];
            public function get($id) {
                return ($this->factories[$id] ?? self::$make ??= self::make(...))($this, $id, 1);
            }
            private static function make($c, $id, $b) {
                return "made:$id";
            }
        }
        $c = new Container();
        echo $c->get("x"), $c->get("x");
        "#;
        assert_eq!(run(src), "made:xmade:x");
    }

    #[test]
    fn globals_nested_write_from_function_updates_symbol_table() {
        let src = r#"<?php
        function set_conf() {
            $GLOBALS['conf']['providers']['x'] = 'Y';
        }
        set_conf();
        echo $GLOBALS['conf']['providers']['x'];
        echo $conf['providers']['x'];
        "#;
        assert_eq!(run(src), "YY");
    }

    #[test]
    fn not_instanceof_short_circuits_method_call_on_array() {
        let src = r#"<?php
        class Definition {
            public function hasTag($n) { echo 'HIT'; return true; }
        }
        function process($value) {
            if (!$value instanceof Definition || !$value->hasTag('t')) {
                echo 'skip';
                return;
            }
            echo 'use';
        }
        process(['t' => 1]);
        process(new Definition());
        "#;
        assert_eq!(run(src), "skipHITuse");
    }

    #[test]
    fn catch_exception_without_variable() {
        let src = r#"<?php
        class ConnEx extends RuntimeException {}
        try { throw new ConnEx('no db'); }
        catch (\Exception) { echo 'caught'; }
        "#;
        assert_eq!(run(src), "caught");
    }

    #[test]
    fn reflection_doccomment_and_trait_names() {
        let src = r#"<?php
        class T { public function foo() {} }
        $r = new ReflectionClass(T::class);
        echo ($r->getDocComment() === false) ? 'no' : 'yes';
        echo count($r->getTraitNames());
        echo $r->getStartLine() > 0 ? 'L' : 'x';
        $m = new ReflectionMethod(T::class, 'foo');
        echo ($m->getDocComment() === false) ? 'm' : 'M';
        "#;
        assert_eq!(run(src), "no0Lm");
    }

    #[test]
    fn reflection_method_is_function_abstract_and_union_types() {
        let src = r#"<?php
        namespace Symfony\Component\DependencyInjection\Compiler;
        interface Kernel {}
        class MW {
            public function __construct(Kernel|\Closure $inner) {}
        }
        class Pass {
            function wrap(): ?\ReflectionFunctionAbstract {
                return (new \ReflectionClass(MW::class))->getConstructor();
            }
        }
        $r = (new Pass())->wrap();
        echo $r instanceof \ReflectionFunctionAbstract ? 'A' : 'a';
        echo $r instanceof \ReflectionMethod ? 'M' : 'm';
        $t = $r->getParameters()[0]->getType();
        echo $t instanceof \ReflectionUnionType ? 'U' : 'N';
        $names = [];
        foreach ($t->getTypes() as $p) {
            $names[] = (string) $p;
        }
        echo $names[0], ',', $names[1];
        echo ($names[0] === 'Symfony\\Component\\DependencyInjection\\Compiler\\Kernel' && $names[1] === 'Closure') ? 'C' : 'c';
        "#;
        assert_eq!(
            run(src),
            "AMUSymfony\\Component\\DependencyInjection\\Compiler\\Kernel,ClosureC"
        );
    }

    #[test]
    fn reflection_named_type_resolves_namespace_and_is_a_interface() {
        let src = r#"<?php
        namespace Drupal\Core\Cache;
        interface CacheBackendInterface {}
        class MemoryBackend implements CacheBackendInterface {}
        class CacheTagsInvalidator {
            public function addBin(CacheBackendInterface $bin): void {}
        }
        $m = new \ReflectionMethod(CacheTagsInvalidator::class, 'addBin');
        $iface = $m->getParameters()[0]->getType()->getName();
        echo $iface, '|';
        echo is_a(CacheBackendInterface::class, $iface, true) ? 'self' : 'no';
        echo is_a(MemoryBackend::class, $iface, true) ? 'impl' : 'no';
        "#;
        assert_eq!(
            run(src),
            "Drupal\\Core\\Cache\\CacheBackendInterface|selfimpl"
        );
    }

    #[test]
    fn reflection_method_is_variadic_and_generator_flags() {
        let src = r#"<?php
        class C {
            public function plain($a) {}
            public function rest($a, ...$b) {}
            public function gen() { yield 1; }
        }
        $p = new ReflectionMethod(C::class, 'plain');
        $r = new ReflectionMethod(C::class, 'rest');
        $g = new ReflectionMethod(C::class, 'gen');
        echo (int) $p->isVariadic(), (int) $r->isVariadic();
        echo (int) $g->isGenerator(), (int) $p->isGenerator();
        echo (int) $p->returnsReference();
        "#;
        assert_eq!(run(src), "01100");
    }

    #[test]
    fn reflection_method_prototype_walks_parent() {
        let src = r#"<?php
        class P { public function foo() {} }
        class C extends P { public function foo() {} }
        class Leaf extends P {}
        $m = new ReflectionMethod(C::class, 'foo');
        echo (int) $m->hasPrototype();
        echo $m->getPrototype()->getDeclaringClass()->getName();
        $l = new ReflectionMethod(Leaf::class, 'foo');
        echo (int) $l->hasPrototype();
        $p = new ReflectionMethod(P::class, 'foo');
        echo (int) $p->hasPrototype();
        $r = new ReflectionMethod(C::class, 'foo');
        $n = 0;
        while ($r->hasPrototype()) {
            $r = $r->getPrototype();
            $n++;
            if ($n > 8) { echo 'LOOP'; return; }
        }
        echo $n;
        "#;
        assert_eq!(run(src), "1P001");
    }

    #[test]
    fn reflection_parameter_default_value_family() {
        let src = r#"<?php
        const FLAG = 7;
        class C {
            public const K = 3;
            public function __construct(public int $promoted = 1) {}
            public function f($a, $b = 2, $c = FLAG, $d = self::K, $e = null) {}
            public function __destruct() {}
        }
        $p = (new ReflectionMethod(C::class, 'f'))->getParameters();
        echo (int) $p[0]->isDefaultValueAvailable();
        echo (int) $p[1]->isDefaultValueAvailable(), $p[1]->getDefaultValue();
        echo (int) $p[2]->isDefaultValueConstant(), $p[2]->getDefaultValue();
        echo (int) $p[3]->isDefaultValueConstant(), $p[3]->getDefaultValue();
        echo (int) $p[4]->isDefaultValueAvailable(), (int) ($p[4]->getDefaultValue() === null);
        $pr = (new ReflectionMethod(C::class, '__construct'))->getParameters()[0];
        echo (int) $pr->isPromoted();
        $m = new ReflectionMethod(C::class, '__destruct');
        echo (int) $m->isDestructor(), (int) $m->isConstructor();
        echo (string) $p[4] === 'Parameter #4 [ <optional> $e = NULL ]' ? 'N' : 'x';
        echo (string) $p[0] === 'Parameter #0 [ <required> $a ]' ? 'A' : 'a';
        "#;
        assert_eq!(run(src), "012171311110NA");
    }

    #[test]
    fn contextual_keyword_identifiers_preserve_source_case_for_autoload() {
        assert_eq!(
            run(r#"<?php
            namespace Catalog;
            spl_autoload_register(function ($name) {
                echo $name, ':';
                if ($name === 'Catalog\\Enum') {
                    class Enum { public const Match = 'loaded'; }
                }
            });
            class Choice extends Enum {}
            echo Choice::Match, ':', (new \ReflectionClass(Enum::class))->getShortName();
        "#),
            "Catalog\\Enum:loaded:Enum"
        );
    }

    #[test]
    fn imported_error_does_not_match_builtin_error() {
        assert_eq!(
            run(r#"<?php
                namespace Twig\Error {
                    class Error extends \Exception {
                        public function getSourceContext() { return 'twig-ctx'; }
                    }
                }
                namespace Twig {
                    use Twig\Error\Error;
                    function handle($error) {
                        if ($error instanceof Error) {
                            return $error->getSourceContext();
                        }
                        return 'wrapped';
                    }
                    echo handle(new \Error('boom')), ':';
                    echo handle(new Error());
                }
                "#),
            "wrapped:twig-ctx"
        );
    }

    #[test]
    fn reflection_method_modifier_flags_and_filters() {
        assert_eq!(
            run(r#"<?php
            abstract class ParentType {
                public function visible() {}
                final protected static function hidden() {}
                private function secret() {}
                abstract public function required();
            }
            $r = new ReflectionClass(ParentType::class);
            foreach ($r->getMethods(ReflectionMethod::IS_PUBLIC) as $m) { echo $m->getName(), ','; }
            echo ':';
            foreach ($r->getMethods(ReflectionMethod::IS_PROTECTED | ReflectionMethod::IS_PRIVATE) as $m) {
                echo $m->getName(), '=', $m->getModifiers(), ',';
            }
            $m = $r->getMethod('hidden');
            echo ':', (int)$m->isProtected(), (int)$m->isPublic(), (int)$m->isFinal(), ':', $r->getModifiers();
            echo ':', count($r->getMethods(0));
        "#),
            "visible,required,:hidden=50,secret=4,:101:64:0"
        );
    }

    #[test]
    fn typed_property_references_accept_overlapping_contracts_atomically() {
        assert_eq!(
            run(r#"<?php
            class Bag {
                public array $data = [];
                public ?int $usage = 0;
            }
            class Proxy {
                public ?array $data;
                public int $usage;
                function __construct(array &$data, ?int &$usage) {
                    $this->data =& $data;
                    $this->usage =& $usage;
                }
            }
            $bag = new Bag;
            $proxy = new Proxy($bag->data, $bag->usage);
            $proxy->data['x'] = 7;
            $proxy->usage++;
            echo $bag->data['x'], ':', $bag->usage;
            try { $bag->usage = null; } catch (TypeError $e) { echo ':null'; }
            echo ':', $bag->usage, ':', $proxy->usage;
            class Incompatible { public float $value = 2.5; }
            $other = new Incompatible;
            try { $other->value =& $bag->usage; } catch (TypeError $e) { echo ':conflict'; }
            echo ':', $other->value, ':', $bag->usage;
        "#),
            "7:1:null:1:1:conflict:2.5:1"
        );
    }

    #[test]
    fn stringable_objects_coerce_in_weak_type_contracts() {
        let src = r#"<?php
        class Label {
            function __toString(): string { return 'label'; }
        }
        class Holder { public string $value; }
        function text(string $x): string { return $x; }
        function unionText(int|string $x) { return $x; }
        function exact(Label|string $x) { return $x; }
        function result(): string { return new Label; }
        $l = new Label;
        $h = new Holder; $h->value = $l;
        echo text($l), ':', unionText($l), ':', (int)(exact($l) === $l), ':', result(), ':', $h->value;
        class Broken { function __toString(): string { throw new \Exception('conversion'); } }
        try { text(new Broken); } catch (\Exception $e) { echo ':', $e->getMessage(); }
        "#;
        assert_eq!(run(src), "label:label:1:label:label:conversion");
        assert_eq!(
            run(r#"<?php declare(strict_types=1);
            class Label { function __toString(): string { return 'label'; } }
            function text(string $s) {}
            try { text(new Label); } catch (TypeError $e) { echo 'strict'; }
        "#),
            "strict"
        );
    }

    #[test]
    fn reflection_attributes_use_declaration_namespace_imports_and_named_arguments() {
        let src = r#"<?php
        namespace Meta {
            #[\Attribute] class Mark {
                public function __construct(public string $service = 'default') {}
            }
        }
        namespace Model {
            use Meta\Mark as Inject;
            #[Inject(service: 'class')]
            class ParentModel {
                const KEY = 'parameter';
                #[Inject(service: 'property')] public $field;
                #[Inject(service: 'method')]
                function build(#[Inject(service: self::KEY)] $arg) {}
            }
            class ChildModel extends ParentModel {}
        }
        namespace Consumer {
            $r = new \ReflectionClass(\Model\ParentModel::class);
            echo $r->getAttributes(\Meta\Mark::class)[0]->newInstance()->service, ':';
            echo $r->getProperty('field')->getAttributes()[0]->newInstance()->service, ':';
            $m = new \ReflectionMethod(\Model\ChildModel::class, 'build');
            echo $m->getAttributes()[0]->newInstance()->service, ':';
            $a = $m->getParameters()[0]->getAttributes(\Meta\Mark::class, \ReflectionAttribute::IS_INSTANCEOF)[0];
            echo $a->getName(), ':', $a->getArguments()['service'], ':', $a->newInstance()->service;
        }
        "#;
        assert_eq!(
            run(src),
            "class:property:method:Meta\\Mark:parameter:parameter"
        );
    }

    #[test]
    fn reflection_class_get_interfaces_includes_parents() {
        let src = r#"<?php
        namespace N;
        interface A {}
        interface B extends A {}
        class P implements B {}
        class C extends P implements A {}
        $r = new \ReflectionClass(C::class);
        $if = $r->getInterfaces();
        echo isset($if['N\\B']) ? 'B' : 'b';
        echo isset($if['N\\A']) ? 'A' : 'a';
        echo $if['N\\B']->name;
        $names = $r->getInterfaceNames();
        echo (int) ($names[0] === 'N\\B' && $names[1] === 'N\\A');
        "#;
        assert_eq!(run(src), "BAN\\B1");
    }

    #[test]
    fn reflection_inherited_method_keeps_parent_type_hints() {
        let src = r#"<?php
        namespace Drupal\Core\PageCache;
        interface RequestPolicyInterface {}
        class ChainRequestPolicy {
            public function addPolicy(RequestPolicyInterface $policy) { return $this; }
        }
        class DefaultRequestPolicy extends ChainRequestPolicy {}
        $m = new \ReflectionMethod(DefaultRequestPolicy::class, 'addPolicy');
        $t = $m->getParameters()[0]->getType();
        echo $t instanceof \ReflectionNamedType ? $t->getName() : 'none';
        "#;
        assert_eq!(run(src), "Drupal\\Core\\PageCache\\RequestPolicyInterface");
    }

    #[test]
    fn namespaced_anonymous_class_construct_and_clone() {
        let src = r#"<?php
        namespace Symfony\Component\DependencyInjection\Compiler;
        class AutowirePass {
            private object $defaultArgument;
            public function __construct() {
                $this->defaultArgument = new class {
                    public $value;
                    public function withValue($n): self {
                        $clone = clone $this;
                        $clone->value = $n;
                        return $clone;
                    }
                };
            }
            public function bump() {
                return $this->defaultArgument->withValue(7)->value;
            }
        }
        $p = new AutowirePass();
        echo $p->bump();
        "#;
        assert_eq!(run(src), "7");
    }

    #[test]
    fn bound_closure_writes_private_properties() {
        let src = r#"<?php
        namespace Composer\Autoload;
        class ClassLoader {
            private $prefixDirsPsr4 = array();
            private $classMap = array();
            public function countDirs() { return count($this->prefixDirsPsr4); }
            public function find($class) {
                return isset($this->classMap[$class]) ? $this->classMap[$class] : false;
            }
        }
        class StaticInit {
            public static $prefixDirsPsr4 = array('GuzzleHttp\\' => array('/tmp'));
            public static $classMap = array('GuzzleHttp\\Cookie\\CookieJar' => '/tmp/CookieJar.php');
            public static function getInitializer(ClassLoader $loader) {
                return \Closure::bind(function () use ($loader) {
                    $loader->prefixDirsPsr4 = StaticInit::$prefixDirsPsr4;
                    $loader->classMap = StaticInit::$classMap;
                }, null, ClassLoader::class);
            }
        }
        $loader = new ClassLoader();
        $init = StaticInit::getInitializer($loader);
        $init();
        echo $loader->countDirs(), '|', $loader->find('GuzzleHttp\\Cookie\\CookieJar');
        "#;
        assert_eq!(run(src), "1|/tmp/CookieJar.php");
    }

    #[test]
    fn first_class_callable_from_function_and_method() {
        let src = r#"<?php
        function twice($n) { return $n * 2; }
        class C {
            public static function inc($n) { return $n + 1; }
            public function add($n) { return $n + 1; }
        }
        $f = twice(...);
        $c = new C();
        $m = $c->add(...);
        $s = C::inc(...);
        echo $f(4), $m(4), $s(4);
        "#;
        assert_eq!(run(src), "855");
    }

    #[test]
    fn new_from_string_and_array_lookup() {
        let src = r#"<?php
        class Foo { public $n = 3; }
        $name = 'Foo';
        $map = ['c' => 'Foo'];
        $a = new $name();
        $b = new $map['c']();
        echo $a->n, $b->n;
        "#;
        assert_eq!(run(src), "33");
    }

    #[test]
    fn assignment_in_not_condition() {
        let src = r#"<?php
        if (!$x = 4) { echo 'no'; } else { echo $x; }
        "#;
        assert_eq!(run(src), "4");
    }

    #[test]
    fn assert_is_a_global_construct_from_namespace() {
        let src = r#"<?php
        namespace Drupal\Core\Extension;
        assert(true);
        try { assert(false, 'nope'); echo 'bad'; }
        catch (\AssertionError $e) { echo $e->getMessage(); }
        "#;
        assert_eq!(run(src), "nope");
    }

    #[test]
    fn keyword_member_names_roundtrip() {
        let src = r#"<?php
        class D {
            public $instanceof = [];
            public function set($instanceof) {
                $this->instanceof = $instanceof;
                return $this->instanceof;
            }
        }
        $d = new D();
        echo $d->set(['a'])[0];
        "#;
        assert_eq!(run(src), "a");
    }

    #[test]
    fn trait_method_alias_is_callable() {
        let src = r#"<?php
        trait Locator {
            public function get($id) { return 't:'.$id; }
        }
        class C {
            use Locator { get as private doGet; }
            public function get($id) { return 'c:'.$this->doGet($id); }
        }
        echo (new C())->get('x');
        "#;
        assert_eq!(run(src), "c:t:x");
    }

    #[test]
    fn output_buffer_status_and_close_flags() {
        let src = r#"<?php
        $before = ob_get_level();
        ob_start();
        echo 'x';
        $s = ob_get_status(true);
        $len = ob_get_length();
        $h = ob_list_handlers();
        ob_end_clean();
        echo $before, count($s), $s[0]['name'] === 'default output handler' ? 'n' : 'x';
        echo ($s[0]['flags'] & 112) === 112 ? 'f' : 'z';
        echo $len, $h[0] === 'default output handler' ? 'h' : 'e', ob_get_level();
        "#;
        assert_eq!(run(src), "01nf1h0");
    }

    #[test]
    fn assignment_on_rhs_of_comparison_inside_and() {
        let src = r#"<?php
        function find_semi($s) { return 9; }
        $mime = 'text/html; charset=utf-8';
        if ($mime && false !== $pos = find_semi($mime)) { echo $pos; } else { echo 'no'; }
        "#;
        assert_eq!(run(src), "9");
    }

    #[test]
    fn native_boundaries_observe_cancellation_deadlines_and_reservations() {
        for mode in ["cancel", "deadline", "reserve"] {
            let mut reg = core_registry();
            reg.register_function("stop_request", |iso, ctx| {
                match ctx.arg_or_null(0).to_php_string().as_str() {
                    "cancel" => iso
                        .limits
                        .cancelled
                        .store(true, std::sync::atomic::Ordering::Relaxed),
                    "deadline" => iso.limits.deadline = Some(std::time::Instant::now()),
                    _ => iso.check_budget(iso.limits.max_memory_bytes)?,
                }
                Ok(phc_value::PhpValue::Null)
            });
            let mut iso = RequestIsolate::new(Arc::new(reg), ScriptCache::new());
            iso.display_errors = false;
            let outcome = iso.execute_source(
                &format!("<?php stop_request('{mode}'); echo 'unreachable';"),
                None,
            );
            assert!(outcome.fatal.is_some(), "{mode}: {outcome:?}");
            assert!(iso.take_output().is_empty(), "{mode}");
        }
    }

    #[test]
    fn native_heap_growth_is_metered_during_execution() {
        let mut reg = core_registry();
        reg.register_function("grow", |iso, _| {
            let mut object = crate::arena::PhpObject::new("stdClass");
            object.initialize_property(
                "data".into(),
                phc_value::PhpValue::from_string("x".repeat(4096)),
            );
            iso.arena.insert(object);
            Ok(phc_value::PhpValue::Null)
        });
        let mut iso = RequestIsolate::new(Arc::new(reg), ScriptCache::new());
        iso.display_errors = false;
        iso.gc_disable();
        iso.limits.max_memory_bytes = 1024 * 1024;
        let outcome = iso.execute_source(
            "<?php for ($i=0; $i<10000; $i++) { grow(); } echo 'unreachable';",
            None,
        );
        assert!(
            outcome
                .fatal
                .as_deref()
                .is_some_and(|s| s.contains("Allowed memory")),
            "{outcome:?}"
        );
        assert!(iso.take_output().is_empty());
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::*;

    #[test]
    fn shared_definitions_have_request_local_static_values() {
        let mut registry = core_registry();
        let mut class = ClassDef::new("Shared");
        class
            .static_properties
            .insert("n".into(), phc_value::PhpValue::Int(7));
        registry.register_class(class);
        let registry = Arc::new(registry);
        for _ in 0..2 {
            let mut iso = RequestIsolate::new(registry.clone(), ScriptCache::new());
            assert!(iso.classes.is_empty());
            assert!(iso.class_def("local").is_none());
            iso.execute_source("<?php class Local extends Shared {public static $m=1;} echo Local::$n++, Local::$m++, Shared::$n, Local::$m;",None);
            assert_eq!(String::from_utf8_lossy(&iso.take_output()), "7182");
            assert_eq!(iso.classes.len(), 1);
        }
    }
}
