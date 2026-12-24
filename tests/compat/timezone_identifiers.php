<?php
$all=DateTimeZone::listIdentifiers();
echo count($all), ':', (int)($all===timezone_identifiers_list()), ':', (int)in_array('Europe/Paris',$all,true), ':', (int)in_array('US/Eastern',$all,true), "\n";
echo json_encode(DateTimeZone::listIdentifiers(DateTimeZone::UTC)), "\n";
echo json_encode(timezone_identifiers_list(DateTimeZone::AUSTRALIA | DateTimeZone::UTC)), "\n";
echo json_encode(DateTimeZone::listIdentifiers(DateTimeZone::PER_COUNTRY, 'AU')), "\n";
echo json_encode(timezone_identifiers_list(DateTimeZone::PER_COUNTRY, 'au')), "\n";
echo (int)in_array('Etc/GMT+1',DateTimeZone::listIdentifiers(DateTimeZone::ALL_WITH_BC),true), "\n";
try {timezone_identifiers_list(DateTimeZone::PER_COUNTRY,'USA');}catch(ValueError $e){echo "country-error\n";}
