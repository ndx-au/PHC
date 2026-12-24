<?php
echo json_encode(['a' => 1, 'b' => [1, 2, 3], 'c' => null, 'd' => 1.0, 'e' => "é/\"x\"", 'f' => 0.1, 'g' => true, 'h' => []]), "\n";
echo json_encode("é/<>&'", JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_HEX_TAG | JSON_HEX_AMP | JSON_HEX_APOS), "\n";
echo json_encode(['x' => ['y' => [1, ['z' => 2]]], 'e' => [], 'o' => new stdClass()], JSON_PRETTY_PRINT), "\n";
echo json_encode([1 => 'a', 2 => 'b']), "|", json_encode([0 => 'a', 1 => 'b']), "|", json_encode([], JSON_FORCE_OBJECT), "\n";
echo json_encode(3.0, JSON_PRESERVE_ZERO_FRACTION), "|", json_encode("\u{1F600}"), "|", json_encode(12.50), "\n";
var_dump(json_decode('{"a":{"b":[1,2,{"c":null}]},"d":1.5,"e":"\u00e9","big":12345678901234567890}', true));
$o = json_decode('{"name":"x","list":[1,2],"n":{"k":"v"}}');
echo $o->name, "|", $o->list[1], "|", $o->n->k, "|", get_class($o), "\n";
var_dump(json_decode('invalid'), json_last_error(), json_last_error_msg());
var_dump(json_decode('[1,2', true), json_last_error_msg(), json_decode('""'), json_decode('5'));
try { json_decode('{', false, 512, JSON_THROW_ON_ERROR); } catch (JsonException $e) { echo get_class($e), ":", $e->getMessage(), ":", $e->getCode(), "\n"; }
class P implements JsonSerializable { public function __construct(private int $v) {} public function jsonSerialize(): mixed { return ['v' => $this->v]; } }
echo json_encode([new P(3)]), "\n";
var_dump(json_validate('{"a":1}'), json_validate('{a:1}'));

var_dump(preg_match('/(\d+)-(\d+)/', 'ab 12-34 cd', $m), $m);
var_dump(preg_match('/(?P<year>\d{4})-(?<mon>\d\d)/', '2024-05', $m2)); print_r($m2);
echo preg_replace('/\s+/', ' ', "a  b\n\tc"), "|", preg_replace('/(a)(b)?/', '[$1|$2]', 'ac ab'), "|", preg_replace('/x/', 'y', 'xxx', 2), "\n";
echo preg_replace(['/a/', '/b/'], ['b', 'c'], 'ab'), "|", preg_replace('/e/i', 'E', 'eEe'), "\n";
echo preg_replace_callback('/\d+/', fn($m) => $m[0] * 2, 'a1 b22 c3'), "\n";
print_r(preg_split('/[\s,]+/', "a, b  c,d", -1, PREG_SPLIT_NO_EMPTY));
print_r(preg_split('//', 'abc', -1, PREG_SPLIT_NO_EMPTY));
print_r(preg_split('/(-)/', 'a-b-c', -1, PREG_SPLIT_DELIM_CAPTURE));
echo preg_match_all('/\b(\w)(\w*)\b/', 'hello big world', $all), "\n"; print_r($all);
preg_match_all('/(\d)(\w)/', '1a 2b', $sets, PREG_SET_ORDER); print_r($sets);
echo preg_quote("Hello.World?(1+1)/x", '/'), "\n";
print_r(preg_grep('/^\d+$/', ['1', 'a', '22']));
var_dump(preg_match('/^abc$/m', "x\nabc\ny"), preg_match('/^abc$/', "abc\n"), preg_match('/^abc$/D', "abc\n"));
var_dump(preg_match('/colou?r/i', 'COLOR'), preg_match('#^/user/(\d+)$#', '/user/42', $um), $um[1]);
var_dump(preg_match('/^[\w.+-]+@\w+\.\w{2,}$/', 'john.doe+x@mail.com'));
var_dump(preg_match('/(foo)(bar)?/', 'foo', $om, PREG_OFFSET_CAPTURE), $om);
echo preg_replace('/(?<=\d)(?=(\d{3})+$)/', ',', '1234567'), "\n";
var_dump(preg_match('/\p{Lu}/u', 'aÉb'), preg_replace('/[^\x20-\x7E]/', '?', "a\x01b"));
var_dump(@preg_match('/(unclosed/', 'x'), preg_last_error());
echo preg_replace('~/+~', '/', 'a//b///c'), "|", preg_replace('/^/m', '> ', "l1\nl2"), "\n";
