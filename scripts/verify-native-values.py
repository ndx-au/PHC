"""Compare native value controls with PHP 8.4. Pass the PHC executable as argv[1]."""
import subprocess
import sys


def compare(label, source):
    def run(binary):
        result = subprocess.run([binary, "-r", source], capture_output=True, check=True)
        assert not result.stderr, result.stderr
        return result.stdout

    expected = run("php8.4")
    actual = run(sys.argv[1])
    assert actual == expected, (label, expected, actual)
    print(label, "OK")


compare("concat", r'''
$s = "abcdefghijklm"; $t = $s; $s .= "no"; echo $s, "/", $t, "\n";
function twice($s) { $s .= $s; return $s; }
foreach (["abc", "abcdefgh", "abcdefghijklmnop"] as $s) {
    $t = $s; $s .= $s; echo $t, "/", $s, "/", twice($t), "\n";
}
function reassign($s) { $s .= ($s = "b"); return $s; }
echo reassign("a"), "/";
function rebind_s() { global $s; $s = "new"; return "!"; }
$s = "old"; $s .= rebind_s(); echo $s;
''')

compare("offsets", r'''
$s = "\x00a\xff"; $t = $s; $s[1] = "\xfe"; $s[-1] = "\x01";
echo bin2hex($t), "/", bin2hex($s), "/", (int)(hex2bin("ff")[0] === "\xff"),
    "/", (int)("é"[0] === "\xc3");
''')

compare("binary extensions", r'''
$b = "\0a\xff\200\377é";
echo strlen($b), "/", bin2hex(substr($b, 2, 3)), "/", strpos($b,"\xff"), "\n";
echo bin2hex(implode("\x80", explode("a", $b))), "/", bin2hex(str_replace("\xff", "\0", $b)), "\n";
echo bin2hex(pack("NnC", 65536, 511, 255)), "/", bin2hex(hash("sha256", $b, true)), "\n";
echo base64_encode($b), "/", bin2hex(base64_decode(base64_encode($b), true)), "\n";
echo (int)(json_encode($b) === false), "/", json_last_error(), "/";
echo (int)(json_decode("\"\xff\"") === null), "/", json_last_error(), "\n";
echo bin2hex(unserialize(serialize($b))), "/", bin2hex(sprintf("%c%s",255,$b)), "\n";
ob_start(); echo $b; echo "\xff"; $out=ob_get_clean(); echo bin2hex($out), "\n";
var_dump($b); echo bin2hex(print_r($b,true)), "\n";
echo preg_match('/\xff/', $b, $matches), "/", bin2hex($matches[0]), "\n";
''')

compare("literal bytes", r'''
$x="\377"; echo bin2hex("A\x80{$x}\0"), "/", bin2hex("\xC3\xA9"), "/", bin2hex("\u{10FFFF}"), "\n";
$h = <<<TEXT
\xff$x
TEXT;
$n = <<<'TEXT'
\xff$x
TEXT;
$plain = <<<END
\xff\000
END;
echo bin2hex($plain), "/", bin2hex($h), "/", bin2hex($n), "\n";
''')

compare("packed and mixed", r'''
function show_array($a) {
    echo json_encode($a), "/", json_encode(array_keys($a)), "/", (int)array_is_list($a), "\n";
}
$a = [10, 20]; $a[0] = 9; $a[2] = 30; array_push($a, 40);
show_array($a); echo array_pop($a), "\n"; unset($a[2]); $a[] = 50; show_array($a);
$a = [10, 20]; unset($a[1]); $a[] = 30; show_array($a);
$a = [10, 20, 30]; unset($a[1]); show_array($a); $a[1] = 2; show_array($a);
$a["s"] = 1; $a[-3] = 0; $a[40] = 2; $a[] = 9; show_array($a);
show_array(array_values($a));
$a = ["0"=>1, "42"=>2, "-1"=>3, "01"=>4]; $a[] = 5; show_array($a);
$a = [PHP_INT_MAX=>1];
try { $a[] = 2; } catch (Error $e) { echo $e->getMessage(), "\n"; }
show_array($a);
$a = [-5=>1]; $a[] = 2; show_array($a);
$a = [1,2]; unset($a[1]); array_pop($a); $a[] = 9; show_array($a);
$a = [1,2,3]; $b=$a; unset($b[0]); $b["tail"]=7;
foreach ($b as $k=>$v) { echo $k,"=",$v,";"; } show_array($a);
''')

compare("cursor", r'''
$a = ["a","b","c"];
echo current($a), "/", next($a), "/", key($a), "\n";
$a["extra"]="z"; echo key($a), "/", current($a), "/", next($a), "\n";
unset($a[0]); echo key($a), "/", current($a), "/", prev($a), "\n";
echo end($a), "/", key($a), "/", reset($a), "/", key($a), "\n";
end($a); next($a); $a[] = "new"; echo key($a), "/", current($a), "\n";
$a = [10,20,30]; next($a); unset($a[1]); echo key($a), "/", current($a), "\n";
echo array_pop($a), "/", key($a), "/", current($a);
''')

compare("references", r'''
$x = 42; $a=[1,&$x]; $a["more"]=7; $b=array_values($a);
$x=9; echo $a[1],"/",$b[1],"/"; $b[1]=10; echo $x,"/",$a[1];
''')
