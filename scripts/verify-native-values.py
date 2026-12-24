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
