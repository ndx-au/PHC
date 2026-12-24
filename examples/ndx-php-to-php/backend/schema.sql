CREATE TABLE effects (id INTEGER PRIMARY KEY, payload TEXT NOT NULL);
CREATE TABLE ledger (
    network TEXT NOT NULL,
    peer_device_id TEXT NOT NULL,
    service TEXT NOT NULL,
    action TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    response TEXT NOT NULL,
    incarnation TEXT NOT NULL,
    capability TEXT NOT NULL,
    grant_id TEXT NOT NULL,
    PRIMARY KEY (network, peer_device_id, service, action, operation_id)
);
