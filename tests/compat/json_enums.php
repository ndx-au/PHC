<?php
enum StringCase: string { case Module = 'module'; case Numeric = '0123'; }
enum IntegerCase: int { case Value = 7; }
enum UnitCase { case Value; }
enum CustomCase: string implements JsonSerializable {
    case Value = 'original';
    public function jsonSerialize(): mixed { return ['override' => $this->name]; }
}
var_dump(json_encode(StringCase::Module), json_encode(IntegerCase::Value));
echo json_encode(['extension_type' => StringCase::Module, 'count' => IntegerCase::Value]), "\n";
var_dump(json_encode(StringCase::Numeric, JSON_NUMERIC_CHECK));
echo json_encode(CustomCase::Value), "\n";
var_dump(json_encode(UnitCase::Value), json_last_error() === JSON_ERROR_NON_BACKED_ENUM, json_last_error_msg());
var_dump(json_encode([UnitCase::Value], JSON_PARTIAL_OUTPUT_ON_ERROR), json_last_error() === JSON_ERROR_NON_BACKED_ENUM);
try { json_encode(UnitCase::Value, JSON_THROW_ON_ERROR); }
catch (JsonException $error) { echo $error->getCode(), ':', $error->getMessage(), "\n"; }
var_dump(json_encode(UnitCase::Value, JSON_PARTIAL_OUTPUT_ON_ERROR | JSON_THROW_ON_ERROR), json_last_error() === JSON_ERROR_NON_BACKED_ENUM);
var_dump(json_encode([NAN], JSON_PARTIAL_OUTPUT_ON_ERROR), json_last_error() === JSON_ERROR_INF_OR_NAN);
