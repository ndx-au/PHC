<?php
$dir = __DIR__ . '/metadata-fixture-' . getmypid();
mkdir($dir, 0700);
$file = $dir . '/file';
file_put_contents($file, 'abc');
chmod($file, 0600);
var_dump(fileperms($dir) & 0777, fileperms($file) & 0777);
var_dump((fileperms($dir) & 0170000) === 0040000, (fileperms($file) & 0170000) === 0100000);
var_dump(is_int(fileowner($file)), is_int(filegroup($file)), fileinode($file) > 0);
var_dump(is_int(fileatime($file)), is_int(filectime($file)), is_int(filemtime($file)));
unlink($file);rmdir($dir);
class MetadataWrapper {
    public $context;
    public function url_stat($path, $flags) {
        return ['mode' => 0100640, 'uid' => 12, 'gid' => 13, 'ino' => 14, 'atime' => 15, 'mtime' => 16, 'ctime' => 17];
    }
}
stream_wrapper_register('metadata', MetadataWrapper::class);
var_dump(fileperms('metadata://file'), fileowner('metadata://file'), filegroup('metadata://file'), fileinode('metadata://file'));
var_dump(fileatime('metadata://file'), filemtime('metadata://file'), filectime('metadata://file'));
