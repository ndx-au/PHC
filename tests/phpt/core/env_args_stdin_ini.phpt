--TEST--
Core INI, ARGS, ENV, and STDIN section handling
--INI--
date.timezone=UTC
--ARGS--
first "second arg"
--ENV--
PHC_TEST_MODE=conformance
--STDIN--
line-from-stdin
--FILE--
<?php
echo ini_get('date.timezone'), "\n";
echo $argv[1], '|', $argv[2], "\n";
echo getenv('PHC_TEST_MODE'), "\n";
echo trim(file_get_contents('php://stdin')), "\n";
--EXPECT--
UTC
first|second arg
conformance
line-from-stdin
