<?php
function dump($label, $it) {
  echo "== $label ==\n";
  foreach ($it as $k=>$v) {
    echo "k="; var_export($k); echo " v="; var_export($v); echo "\n";
  }
}
$it = new ArrayIterator(["foo.json", "bar.txt", "baz.json", "qux.JSON"]);
dump('MATCH', new RegexIterator($it, '/\.json$/i', RegexIterator::MATCH));
dump('GET_MATCH', new RegexIterator($it, '/(.+)\.json$/i', RegexIterator::GET_MATCH));
dump('ALL_MATCHES', new RegexIterator(new ArrayIterator(["aaaba"]), '/a+/', RegexIterator::ALL_MATCHES));
dump('SPLIT', new RegexIterator(new ArrayIterator(["a.b.c", "nodelim"]), '/\./', RegexIterator::SPLIT));
$r = new RegexIterator($it, '/\.json$/i', RegexIterator::REPLACE);
$r->replacement = 'XML';
dump('REPLACE', $r);
dump('USE_KEY', new RegexIterator(new ArrayIterator(["a.json"=>"x","b.txt"=>"y"]), '/\.json$/', RegexIterator::MATCH, RegexIterator::USE_KEY));
dump('INVERT', new RegexIterator($it, '/\.json$/i', RegexIterator::MATCH, RegexIterator::INVERT_MATCH));
dump('INVERT_GET', new RegexIterator($it, '/\.json$/i', RegexIterator::GET_MATCH, RegexIterator::INVERT_MATCH));

$a = new RecursiveArrayIterator(['folder'=>['x.json'=>'1','no'=>'2'],'y.txt'=>'3','z.json'=>'4']);
dump('RRI USE_KEY RII', new RecursiveIteratorIterator(new RecursiveRegexIterator($a, '/\.json$/', RegexIterator::MATCH, RegexIterator::USE_KEY)));
dump('RRI arrays', new RecursiveRegexIterator($a, '/\.json$/'));

echo "getRegex="; var_export((new RegexIterator($it,'/\.json$/'))->getRegex()); echo "\n";
echo "getMode="; var_export((new RegexIterator($it,'/\.json$/', RegexIterator::GET_MATCH))->getMode()); echo "\n";
echo "instanceof Filter="; var_export((new RegexIterator($it,'/a/')) instanceof FilterIterator); echo "\n";
echo "RRI instanceof RecursiveIterator="; var_export((new RecursiveRegexIterator(new RecursiveArrayIterator([]),'/a/')) instanceof RecursiveIterator); echo "\n";
echo "constants="; echo RegexIterator::MATCH, ',', RegexIterator::GET_MATCH, ',', RegexIterator::ALL_MATCHES, ',', RegexIterator::SPLIT, ',', RegexIterator::REPLACE, ',', RegexIterator::USE_KEY, ',', RegexIterator::INVERT_MATCH, "\n";

try { new RegexIterator($it, '/[/'); echo "bad regex ok\n"; }
catch (InvalidArgumentException $e) { echo "bad regex: InvalidArgumentException\n"; }
try { (new RegexIterator($it,'/a/'))->setMode(99); }
catch (ValueError $e) { echo "bad mode: ValueError\n"; }
try { new RegexIterator($it, '/a/', 99); }
catch (ValueError $e) { echo "bad ctor mode: ValueError\n"; }
