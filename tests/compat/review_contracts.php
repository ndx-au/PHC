<?php
var_dump([7][0]);
$s = 'abc'; var_dump($s[1]);
$c = null; var_dump($c?->x);
class MagicRead { function __get($n) { return 7; } }
function show_value($v) { var_dump($v); }
show_value((new MagicRead())->x);
class HiddenRead { private string $x = 'hidden'; private static int $y = 1; }
$c = new HiddenRead();
try { echo strlen($c->x); } catch (Error $e) { echo "blocked\n"; }
var_dump(isset($c->x), empty($c->x), $c->x ?? 'fallback', HiddenRead::$y ?? 'fallback');
function no_change(&$a, $b) { echo $a, ',', is_array($b) ? $b[0] : $b, "\n"; }
$a = 1; no_change($a, $a = 2); echo $a, "\n";
$a = [1]; no_change($a[0], $a = [2]); echo $a[0], "\n";
class AliasContract { public int $x = 1; }
$c = new AliasContract(); $x =& $c->x;
try { extract(['x' => 'bad']); } catch (TypeError $e) { echo "extract-type\n"; }
try { try { throw new Exception(); } catch (Exception $x) {} } catch (TypeError $e) { echo "catch-type\n"; }
unset($c->x); $x = 'ok'; echo $x, "\n";
$c = new AliasContract(); $x =& $c->x; $v = 2; $c->x =& $v; $x = 'detached'; echo $x, ',', $c->x, "\n";
class StaticInit { public static int $x; public static ?int $y; public static ?int $z = null; }
try { echo StaticInit::$x; } catch (Error $e) { echo "static-int\n"; }
try { echo StaticInit::$y; } catch (Error $e) { echo "static-nullable\n"; }
var_dump(StaticInit::$z);
function iterable_result(): iterable { return new ArrayIterator([]); }
function bad_callable(): callable { return 'nonexistent_function_987'; }
class InvokableContract { function __invoke() {} }
function callable_result(): callable { return new InvokableContract(); }
iterable_result(); callable_result(); echo "runtime-types\n";
try { bad_callable(); } catch (TypeError $e) { echo "callable-type\n"; }
class HydratedContract { public int $x; }
try { unserialize('O:16:"HydratedContract":1:{s:1:"x";s:3:"bad";}'); } catch (TypeError $e) { echo "unserialize-type\n"; }
$p = new PDO('sqlite::memory:');
try { $p->query("SELECT 'bad' AS x")->fetchObject('HydratedContract'); } catch (TypeError $e) { echo "pdo-type\n"; }
class HydratedReadonly { function __construct(public readonly int $x = 1) {} }
$c = new HydratedReadonly(); $st = $p->query('SELECT 2 AS x'); $st->setFetchMode(PDO::FETCH_INTO, $c);
try { $st->fetch(); } catch (Error $e) { echo 'pdo-readonly:', $c->x, "\n"; }

set_error_handler(function($n, $s) { throw new Exception($s); });
try { preg_match('/x/', 'x', $matches_new); echo $matches_new[0], "\n"; } catch (Exception $e) { echo "native-warning\n"; }
try { parse_str('a=7', $parsed_new); echo $parsed_new['a'], "\n"; } catch (Exception $e) { echo "parse-warning\n"; }
restore_error_handler();
function iterable_param(iterable $v) { echo "iterable-param\n"; }
function callable_param(callable $v) { echo "callable-param\n"; }
iterable_param(new ArrayIterator([])); callable_param(new InvokableContract());
try { callable_param('nonexistent_function_987'); } catch (TypeError $e) { echo "bad-param\n"; }
function exact_union(): int|string { return '42'; }
function exact_union_reverse(): string|int { return '42'; }
var_dump(exact_union(), exact_union_reverse());
class UnionProperty { public int|string $x; }
$c = new UnionProperty(); $c->x = '42'; var_dump($c->x);
