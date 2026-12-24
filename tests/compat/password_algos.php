<?php
namespace Drupal\Core\Password {
    $algos = password_algos();
    var_dump($algos);
    echo implode(',', $algos), "\n";
    foreach ([
        \PASSWORD_DEFAULT,
        \PASSWORD_BCRYPT,
        \PASSWORD_ARGON2I,
        \PASSWORD_ARGON2ID,
        'argon2d',
        '2a',
        '2b',
    ] as $name) {
        echo $name, '=', (int) in_array($name, $algos, true), "\n";
    }
    echo (int) function_exists('password_algos'), (int) function_exists('\\password_algos'), "\n";
    var_dump(\password_algos() === $algos);
}
