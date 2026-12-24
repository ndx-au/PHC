<?php
$version = curl_version();
echo CURL_VERSION_SSL, "\n";
var_dump(is_int($version['version_number']));
var_dump((bool) ($version['features'] & CURL_VERSION_SSL));
var_dump(in_array('http', $version['protocols'], true));
var_dump(in_array('https', $version['protocols'], true));
foreach (['CURLOPT_HTTP_VERSION', 'CURL_HTTP_VERSION_1_0', 'CURL_HTTP_VERSION_1_1',
    'CURLOPT_HEADERFUNCTION', 'CURLOPT_WRITEFUNCTION', 'CURLOPT_BUFFERSIZE',
    'CURLOPT_TIMEOUT_MS', 'CURLOPT_CONNECTTIMEOUT_MS', 'CURLOPT_PROTOCOLS',
    'CURLOPT_REDIR_PROTOCOLS', 'CURLPROTO_HTTP', 'CURLPROTO_HTTPS', 'CURLOPT_CAINFO',
    'CURLE_WRITE_ERROR', 'CURLE_BAD_CONTENT_ENCODING', 'CURLM_CALL_MULTI_PERFORM'] as $name) {
    echo $name, '=', constant($name), "\n";
}
