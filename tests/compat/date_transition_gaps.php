<?php
$cases = [
    ['America/New_York', '2024-03-10 02:10:11'],
    ['Australia/Lord_Howe', '2024-10-06 02:10:11'],
    ['Pacific/Apia', '2011-12-30 13:10:11'],
];
foreach ($cases as [$zone, $wallTime]) {
    $time = new DateTimeImmutable($wallTime, new DateTimeZone($zone));
    echo $time->format('Y-m-d H:i:s P'), "\n";
}
