--TEST--
JSON encode, decode, JSON_THROW_ON_ERROR, and JsonSerializable
--FILE--
<?php
class Payload implements JsonSerializable {
    public function __construct(private string $k, private int $v) {}
    public function jsonSerialize(): mixed {
        return ['key' => $this->k, 'val' => $this->v];
    }
}

$encoded = json_encode(new Payload('ok', 7), JSON_THROW_ON_ERROR);
echo $encoded, "\n";
$decoded = json_decode($encoded, true, 512, JSON_THROW_ON_ERROR);
echo $decoded['key'], '=', $decoded['val'], "\n";

try {
    json_decode('{invalid', true, 512, JSON_THROW_ON_ERROR);
} catch (JsonException $e) {
    echo "caught JsonException\n";
}
--EXPECT--
{"key":"ok","val":7}
ok=7
caught JsonException
