<?php
$names = [
    'MYSQLI_ASSOC',
    'MYSQLI_NUM',
    'MYSQLI_BOTH',
    'MYSQLI_REPORT_OFF',
    'MYSQLI_REPORT_ERROR',
    'MYSQLI_REPORT_STRICT',
    'MYSQLI_OPT_CONNECT_TIMEOUT',
    'MYSQLI_INIT_COMMAND',
    'MYSQLI_SET_CHARSET_NAME',
    'MYSQLI_CLIENT_FOUND_ROWS',
    'MYSQLI_CLIENT_SSL',
    'MYSQLI_STORE_RESULT',
    'MYSQLI_USE_RESULT',
    'MYSQLI_TYPE_DECIMAL',
    'MYSQLI_TYPE_TINY',
    'MYSQLI_TYPE_SHORT',
    'MYSQLI_TYPE_LONG',
    'MYSQLI_TYPE_FLOAT',
    'MYSQLI_TYPE_DOUBLE',
    'MYSQLI_TYPE_NULL',
    'MYSQLI_TYPE_TIMESTAMP',
    'MYSQLI_TYPE_LONGLONG',
    'MYSQLI_TYPE_INT24',
    'MYSQLI_TYPE_DATE',
    'MYSQLI_TYPE_TIME',
    'MYSQLI_TYPE_DATETIME',
    'MYSQLI_TYPE_YEAR',
    'MYSQLI_TYPE_VAR_STRING',
    'MYSQLI_TYPE_STRING',
    'MYSQLI_TYPE_BLOB',
    'MYSQLI_TYPE_NEWDECIMAL',
];
foreach ($names as $name) {
    echo $name, '=', constant($name), "\n";
}
echo 'ext=', (int) extension_loaded('mysqli'), "\n";
echo 'class=', (int) class_exists('mysqli', false), "\n";
echo 'result=', (int) class_exists('mysqli_result', false), "\n";
echo 'exc=', (int) class_exists('mysqli_sql_exception', false), "\n";
foreach ([
    'mysqli_init',
    'mysqli_connect',
    'mysqli_real_connect',
    'mysqli_query',
    'mysqli_fetch_object',
    'mysqli_fetch_assoc',
    'mysqli_real_escape_string',
    'mysqli_report',
    'mysqli_connect_errno',
    'mysqli_set_charset',
    'mysqli_select_db',
    'mysqli_get_server_info',
] as $fn) {
    echo $fn, '=', (int) function_exists($fn), "\n";
}
echo 'client=', substr((string) mysqli_get_client_info(), 0, 7), "\n";
echo 'report=', (int) mysqli_report(MYSQLI_REPORT_OFF), "\n";
echo 'connect_errno=', mysqli_connect_errno(), "\n";
echo 'connect_error=', var_export(mysqli_connect_error(), true), "\n";
