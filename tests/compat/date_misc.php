<?php
date_default_timezone_set('UTC');
$t = 1700000000;
echo date('Y-m-d H:i:s', $t), "|", date('D, d M Y', $t), "|", date('N jS F y, g:i a', $t), "|", date('c', $t), "|", date('r', $t), "|", date('U', $t), "\n";
echo date('L t W z', $t), "|", date('l \t\h\e jS', $t), "|", gmdate('H:i', 0), "\n";
echo mktime(12, 0, 0, 1, 1, 2024), "|", mktime(0, 0, 0, 13, 1, 2023), "|", mktime(0, 0, 0, 3, 0, 2024), "\n";
$base = 1709251200; // 2024-03-01 00:00:00 UTC
foreach (['+1 day', '-1 month', '+1 week 2 days', 'next monday', 'last day of this month', 'first day of next month', 'tomorrow', 'yesterday noon', '2024-02-29 13:45', '@86400', 'midnight', '+2 hours', 'last friday', 'first monday of january 2025', '-3 months'] as $s) {
    echo $s, " => ", date('Y-m-d H:i', strtotime($s, $base)), "\n";
}
var_dump(strtotime('garbage'), checkdate(2, 29, 2023), checkdate(2, 29, 2024));
$d = new DateTime('2024-01-31 10:00:00');
$d->modify('+1 month'); echo $d->format('Y-m-d'), "\n";
$i = new DateTimeImmutable('2024-03-15 08:30:00');
$j = $i->add(new DateInterval('P1M2DT3H')); echo $i->format('Y-m-d H:i'), " | ", $j->format('Y-m-d H:i'), "\n";
echo $i->sub(new DateInterval('P1Y'))->format('Y-m-d'), "|", $i->setDate(2020, 2, 29)->setTime(23, 59)->format(DATE_ATOM), "\n";
$diff = (new DateTime('2024-01-01'))->diff(new DateTime('2025-03-15 12:00'));
echo $diff->y, " ", $diff->m, " ", $diff->d, " ", $diff->h, " ", $diff->days, " ", $diff->invert, " ", $diff->format('%a days, %y-%m-%d %H:%I %R'), "\n";
$neg = (new DateTime('2024-03-01'))->diff(new DateTime('2024-02-01')); echo $neg->days, $neg->invert, $neg->format('%R%a'), "\n";
$f = DateTime::createFromFormat('d/m/Y H:i', '15/08/2023 14:30'); echo $f->format('Y-m-d H:i:s'), "\n";
$g = DateTimeImmutable::createFromFormat('!Y-m-d', '2023-08-15'); echo $g->format('Y-m-d H:i:s'), "|", get_class($g), "\n";
$fp = date_create_from_format('d/m/Y H:i', '15/08/2023 14:30'); echo $fp->format('Y-m-d H:i:s'), "|", get_class($fp), "\n";
$gp = date_create_immutable_from_format('!Y-m-d', '2023-08-15', new DateTimeZone('UTC')); echo $gp->format('Y-m-d H:i:s'), "|", get_class($gp), "\n";
var_dump(DateTime::createFromFormat('Y-m-d', 'nope'), date_create_immutable_from_format('Y-m-d', 'nope'));
$tz = new DateTime('2024-07-01 12:00:00', new DateTimeZone('Australia/Sydney'));
echo $tz->format('Y-m-d H:i T P e'), "|", $tz->getTimestamp(), "|", $tz->setTimezone(new DateTimeZone('UTC'))->format('H:i e'), "\n";
$w = new DateTime('2024-01-15 09:00', new DateTimeZone('Australia/Sydney')); echo $w->format('I T O'), "\n";
$p = new DatePeriod(new DateTime('2024-01-01'), new DateInterval('P1W'), 3);
foreach ($p as $dt) { echo $dt->format('m/d '), ""; } echo "\n";
$iv = new DateInterval('P1Y2M3DT4H5M6S'); echo $iv->format('%y %m %d %h %i %s %%'), "\n";
echo (new DateTime('@1700000000'))->format('Y-m-d e'), "|", date('Y', strtotime('2024-06-01')), "\n";
var_dump($i < $j, $i == new DateTimeImmutable('2024-03-15 08:30:00'));

// serialize
$data = ['a' => 1, 'b' => [true, null, 1.5, 'str'], 'o' => (object) ['x' => 1]];
echo $ser = serialize($data), "\n";
var_dump(unserialize($ser) == $data);
class S { public $a = 1; public $b = 2; public function __sleep() { return ['a']; } public function __wakeup() { $this->b = 'woke'; } }
$x = unserialize(serialize(new S())); echo serialize(new S()), "|", $x->b, "\n";
class T { public $v; public function __serialize(): array { return ['vv' => $this->v]; } public function __unserialize(array $d): void { $this->v = $d['vv'] . '!'; } }
$t2 = new T(); $t2->v = 'q'; echo serialize($t2), "|", unserialize(serialize($t2))->v, "\n";
var_dump(@unserialize('a:1:{i:0;s:5:"ab";}'), unserialize('b:0;'), unserialize(serialize(1.0)), unserialize('s:3:"a"b";'));
$inc = unserialize('O:7:"Missing":1:{s:1:"p";i:1;}'); echo get_class($inc), "\n";
$blocked = unserialize(serialize(new S()), ['allowed_classes' => false]); echo get_class($blocked), "\n";
var_dump(serialize("é"), serialize(-0.0), serialize(PHP_INT_MIN), serialize(0.1));

// misc
var_dump(password_verify('secret', password_hash('secret', PASSWORD_DEFAULT)), password_verify('wrong', password_hash('secret', PASSWORD_BCRYPT, ['cost' => 4])));
var_dump(password_verify('rasmuslerdorf', '$2y$10$.vGA1O9wmRjrwAVXD98HNOgsNpDczlqm3Jq7KnEd1rVAGv3Fykk1a'));
echo hash('sha256', 'abc'), "|", hash_hmac('sha256', 'data', 'key'), "|", hash('crc32b', 'abc'), "\n";
var_dump(hash_equals('abc', 'abc'), hash_equals('abc', 'abd'), strlen(random_bytes(16)), strlen(bin2hex(random_bytes(4))));
echo base64_encode(hash_hmac('sha1', 'm', 'k', true)), "|", md5(''), "\n";
print_r(parse_url('https://user:pw@example.com:8080/p/a?q=1&r[]=2#frag'));
parse_str('a=1&b[]=2&b[]=3&c[k]=v&d', $qs); print_r($qs);
var_dump(filter_var('a@b.co', FILTER_VALIDATE_EMAIL), filter_var('nope', FILTER_VALIDATE_EMAIL), filter_var('42', FILTER_VALIDATE_INT), filter_var('4.2', FILTER_VALIDATE_FLOAT), filter_var('yes', FILTER_VALIDATE_BOOLEAN), filter_var('http://x.y/z', FILTER_VALIDATE_URL), filter_var('5', FILTER_VALIDATE_INT, ['options' => ['min_range' => 10]]), filter_var('10.0.0.1', FILTER_VALIDATE_IP));
var_dump(version_compare('8.1.0', '8.0.30'), version_compare('1.0.0-beta', '1.0.0', '<'), version_compare('5.2', '5.2.0', 'eq'));
echo intdiv(7, 2), "|", 7 % 3, "|", -7 % 3, "|", fmod(7.5, 2), "|", round(2.5), "|", round(-2.5), "|", round(1.955, 2), "|", round(1234.5678, -2), "|", floor(-1.5), "|", ceil(1.2), "\n";
echo abs(-5), "|", max(1, 3, 2), "|", min([4, 2, 8]), "|", max('apple', 'banana'), "|", pow(2, 10), "|", 2 ** -1, "|", sqrt(16), "|", pi(), "\n";
echo base_convert('ff', 16, 2), "|", bindec('1010'), "|", decbin(10), "|", hexdec('1A'), "|", dechex(255), "|", octdec('17'), "\n";
var_dump(PHP_INT_MAX + 1, 0.1 + 0.7, (int) (0.1 + 0.7) * 10, 10 / 4, 10 / 5, "5" + "5.5", 7 <=> 3);
echo ip2long('192.168.1.1'), "|", long2ip(3232235777), "\n";
echo str_pad(decbin(bindec('110') | bindec('011')), 4, '0', STR_PAD_LEFT), "|", 6 & 3, "|", 6 ^ 3, "|", ~5, "|", 1 << 3, "\n";
echo gettype(1), gettype(1.0), gettype('s'), gettype([]), gettype(null), gettype(new stdClass()), gettype(true), "\n";
var_dump((string) 1.0, (string) 1e25, 0.00001, 1e15, 123456789012345678);
var_dump(array_sum([0.1, 0.2]) == 0.3, abs((0.1 + 0.2) - 0.3) < PHP_FLOAT_EPSILON);
