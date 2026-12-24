<?php
$base = sys_get_temp_dir() . '/phc-mask-' . bin2hex(random_bytes(8));
mkdir($base, 0700);
$inherited = umask();
$shared = $inherited | 0027;
$private = $inherited | 0077;
$previous = umask($shared);
try {
    var_dump(umask(null) === $shared);
    var_dump(umask($private) === $shared);
    file_put_contents($base . '/private', 'private');
    echo 'private:'; var_dump((fileperms($base . '/private') & 0777) === (0666 & ~$private));
    umask($shared);
    file_put_contents($base . '/shared', 'shared');
    $stream = fopen($base . '/stream', 'wb');
    fwrite($stream, 'stream');
    fclose($stream);
    touch($base . '/touch');
    mkdir($base . '/nested/child', 0777, true);
    foreach (['shared', 'stream', 'touch', 'nested', 'nested/child'] as $path) {
        $mode = str_starts_with($path, 'nested') ? 0777 : 0666;
        echo $path, ':'; var_dump((fileperms($base . '/' . $path) & 0777) === ($mode & ~$shared));
    }
    umask($private);
    file_put_contents($base . '/shared', 'append', FILE_APPEND);
    echo 'existing:'; var_dump((fileperms($base . '/shared') & 0777) === (0666 & ~$shared));
} finally {
    umask($previous);
    foreach (['private', 'shared', 'stream', 'touch'] as $file) {
        unlink($base . '/' . $file);
    }
    rmdir($base . '/nested/child');
    rmdir($base . '/nested');
    rmdir($base);
}
