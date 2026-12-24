<?php
$html = '/(<(?(?=!--)!(?:-(?!->)[^\-]*+)*+(?:-->)?|[^>]*>?))/';
print_r(preg_split($html, 'before<!-- comment -->inside<b>bold</b>after', -1,
    PREG_SPLIT_DELIM_CAPTURE | PREG_SPLIT_NO_EMPTY));
foreach (['/^(?(?=a)a|b)$/', '/^(?(?!a)b|a)$/',
    '/^x(?(?<=x)a|b)$/', '/^x(?(?<!z)a|b)$/',
    '/^(?(?=[(])\(|b)$/', '/^(?(?=(?(?=a)a|b))a|c)$/',
    '/^(a)?(?(1)b|c)$/'] as $pattern) {
    foreach (['a', 'b', 'c', 'xa', '(', 'ab'] as $subject) {
        echo preg_match($pattern, $subject);
    }
    echo "\n";
}
