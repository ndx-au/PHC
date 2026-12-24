<?php
function meta_line($stream): void {
    $meta = stream_get_meta_data($stream);
    foreach (['timed_out', 'blocked', 'eof', 'wrapper_type', 'stream_type', 'mode', 'unread_bytes', 'seekable', 'uri'] as $key) {
        if (!array_key_exists($key, $meta)) {
            echo $key, '=absent ';
            continue;
        }
        $value = $meta[$key];
        if (is_bool($value)) {
            $value = (int) $value;
        }
        echo $key, '=', $value, ' ';
    }
    echo "\n";
}
meta_line(fopen('php://temp', 'r+'));
meta_line(fopen('php://memory', 'w+b'));
meta_line(fopen('php://output', 'w'));
meta_line(fopen('php://input', 'r'));
