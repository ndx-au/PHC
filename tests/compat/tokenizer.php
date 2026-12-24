<?php
$src = <<<'CODE'
<p>head</p><?php
namespace Scan\Example;
use \DateTime as Clock;
/** A preserved docblock. */
#[\Attribute]
final class Sample extends \stdClass {
    var $value = 'a\nb'; // a comment
    public function method(?Clock $clock = null): void { echo $this->match, 0xFF, 1.50; }
}
?>tail
CODE;
$tokens=token_get_all($src);
$joined='';
foreach($tokens as $token) {
    if (is_array($token)) {
        $joined .= $token[1];
        echo token_name($token[0]), ':', json_encode($token[1]), ':', $token[2], "\n";
    } else { $joined.=$token; echo json_encode($token), "\n"; }
}
echo 'lossless:', (int) ($joined === $src), "\n";
echo token_name(T_VAR), ':', token_name(T_PAAMAYIM_NEKUDOTAYIM), ':', token_name(-1), ':', TOKEN_PARSE, "\n";
