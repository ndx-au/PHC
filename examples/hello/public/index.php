<?php
session_start();
if (!isset($_SESSION['csrf'])) {
    $_SESSION['csrf'] = bin2hex(random_bytes(16));
}
if ($_SERVER['REQUEST_METHOD'] === 'POST') {
    if (!hash_equals($_SESSION['csrf'], $_POST['csrf'] ?? '')) {
        http_response_code(403);
        echo 'Invalid CSRF token';
        exit;
    }
    $_SESSION['visits'] = ($_SESSION['visits'] ?? 0) + 1;
}
$db = new PDO('sqlite::memory:');
$answer = $db->query('SELECT 42')->fetchColumn();
echo '<!doctype html><title>PHC example</title><h1>Hello from PHC</h1>';
echo '<p>SQLite answer: ', $answer, '</p><p>Counter: ', $_SESSION['visits'] ?? 0, '</p>';
echo '<form method="post"><input type="hidden" name="csrf" value="';
echo htmlspecialchars($_SESSION['csrf'], ENT_QUOTES, 'UTF-8');
echo '"><button>Increment session counter</button></form>';
