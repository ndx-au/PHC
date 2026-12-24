<?php
foreach (['ATOM', 'COOKIE', 'ISO8601', 'ISO8601_EXPANDED', 'RFC822', 'RFC850',
          'RFC1036', 'RFC1123', 'RFC7231', 'RFC2822', 'RFC3339', 'RFC3339_EXTENDED', 'RSS', 'W3C'] as $name) {
    $format = constant('DATE_' . $name);
    echo $name, ':', (int) ($format === constant('DateTimeInterface::' . $name)),
        (int) ($format === constant('DateTime::' . $name)),
        (int) ($format === constant('DateTimeImmutable::' . $name)), ':', gmdate($format, 0), "\n";
}
