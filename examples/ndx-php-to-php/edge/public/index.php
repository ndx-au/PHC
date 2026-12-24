<?php
// Loopback demonstration. The edge operator grants one read and one write.
try {
    if ($_SERVER['REQUEST_METHOD'] === 'GET') {
        $result = phc_ndx_call('read', ['id' => 'count']);
    } elseif ($_SERVER['REQUEST_METHOD'] === 'POST' && isset($_SERVER['HTTP_OPERATION_ID'])) {
        $result = phc_ndx_invoke('write', $_SERVER['HTTP_OPERATION_ID'],
            file_get_contents('php://input'), ['id' => 'item']);
    } else {
        http_response_code(400);
        return;
    }
    http_response_code($result['status']);
    echo $result['body'];
} catch (PhcNdxException $error) {
    http_response_code(502);
    echo json_encode([$error->getCategory(), $error->getWireCode(), $error->isAmbiguous()]);
}
