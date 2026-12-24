<?php
// Capability reporting must agree with each independently implemented XML API.
foreach (['xml', 'XML'] as $name) {
    var_dump(extension_loaded($name) === function_exists('xml_parser_create'));
    var_dump((phpversion($name) !== false) === extension_loaded($name));
}
var_dump(in_array('xml', get_loaded_extensions(), true) === extension_loaded('xml'));
var_dump(extension_loaded('dom') === class_exists('DOMDocument'));
var_dump(extension_loaded('SimpleXML') === function_exists('simplexml_load_string'));
// An optional SAX consumer must be able to choose its unavailable-extension path.
if (extension_loaded('xml')) {
    var_dump(is_object(xml_parser_create()));
} else {
    var_dump(!function_exists('xml_parser_create'));
}
