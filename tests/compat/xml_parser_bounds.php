<?php
// Oversized SAX input must fail closed. Depth/entity denials are PHC security
// contracts covered by Rust unit tests; PHP 8.4 may accept those inputs.
$p = xml_parser_create();
xml_parser_set_option($p, XML_OPTION_PARSE_HUGE, 1);
$values = null;
$r = xml_parse_into_struct($p, str_repeat('a', 16 * 1024 * 1024 + 1), $values);
var_dump($r === 0);
