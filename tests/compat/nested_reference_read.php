<?php
class Options {
    public array $data = [];
    function unpack(&$target, $source) {
        foreach ($source as $key => $value) {
            if (is_array($value)) {
                $target[$key] = [];
                $this->unpack($target[$key], $value);
            } else {
                $target[$key] = $value;
            }
        }
    }
    function get($key) {
        return $this->data[$key];
    }
}
$options = new Options();
$options->unpack($options->data, ['links' => ['author' => ['id' => 'uid']]]);
echo json_encode($options->get('links')), "\n";
echo json_encode($options->data['links'] ?? []), "\n";
foreach ($options->get('links') as $link) {
    echo implode(',', $link), "\n";
}
