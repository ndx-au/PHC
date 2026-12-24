#!/usr/bin/env bash
# Disposable, loopback-only database and TLS integration. Never consumes a live DSN.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ -z "${PHC_TEST_MYSQL_HOST:-}" ]; then
    exec scripts/test-mysql.sh scripts/test-postgres.sh
fi
command -v docker >/dev/null
command -v openssl >/dev/null
command -v timeout >/dev/null
umask 077
phc_pg_tmp=$(mktemp -d)
phc_pg_name="phc-test-$(openssl rand -hex 6)"
cleanup() { docker rm -f "$phc_pg_name" >/dev/null 2>&1 || true; rm -rf "$phc_pg_tmp"; }
trap cleanup EXIT INT TERM
printf 'Preparing disposable PostgreSQL and TLS fixtures\n'
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=PHC disposable test CA' -keyout "$phc_pg_tmp/ca.key" -out "$phc_pg_tmp/ca.crt" >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes -subj '/CN=localhost' -keyout "$phc_pg_tmp/server.key" -out "$phc_pg_tmp/server.csr" >/dev/null 2>&1
printf 'subjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\n' > "$phc_pg_tmp/server.ext"
openssl x509 -req -in "$phc_pg_tmp/server.csr" -CA "$phc_pg_tmp/ca.crt" -CAkey "$phc_pg_tmp/ca.key" -CAcreateserial -days 1 -extfile "$phc_pg_tmp/server.ext" -out "$phc_pg_tmp/server.crt" >/dev/null 2>&1
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=PHC unrelated test CA' -keyout "$phc_pg_tmp/wrong.key" -out "$phc_pg_tmp/wrong.crt" >/dev/null 2>&1
phc_pg_pass=$(openssl rand -hex 24)
printf 'POSTGRES_PASSWORD=%s\nPOSTGRES_USER=phctest\nPOSTGRES_DB=phctest\n' "$phc_pg_pass" > "$phc_pg_tmp/database.env"
# The container copies its private key to private postgres-owned storage before startup.
timeout 180 docker run -d --name "$phc_pg_name" --env-file "$phc_pg_tmp/database.env" \
    --memory 512m --cpus 2 --pids-limit 128 --tmpfs /var/lib/postgresql/data \
    -p 127.0.0.1::5432 -v "$phc_pg_tmp:/certs:ro" --entrypoint bash postgres:17 \
    -c 'cp /certs/server.key /tmp/phc-server.key; cp /certs/server.crt /tmp/phc-server.crt; chmod 600 /tmp/phc-server.key; chown postgres:postgres /tmp/phc-server.key /tmp/phc-server.crt; exec docker-entrypoint.sh postgres -c ssl=on -c ssl_cert_file=/tmp/phc-server.crt -c ssl_key_file=/tmp/phc-server.key -c max_connections=40' >/dev/null
for phc_pg_attempt in $(seq 1 60); do
    if docker exec "$phc_pg_name" pg_isready -h 127.0.0.1 -U phctest -d phctest >/dev/null 2>&1; then break; fi
    if [ "$phc_pg_attempt" = 60 ]; then echo 'Disposable PostgreSQL did not become ready' >&2; docker logs --tail 30 "$phc_pg_name" >&2; exit 1; fi
    sleep 1
done
phc_pg_port=$(docker port "$phc_pg_name" 5432/tcp | sed 's/.*://')
export PHC_TEST_PG_DSN="pgsql:host=127.0.0.1;port=$phc_pg_port;dbname=phctest;sslmode=disable"
export PHC_TEST_PG_USER=phctest PHC_TEST_PG_PASS="$phc_pg_pass"
export PHC_TEST_PG_TLS_HOSTPORT="localhost;port=$phc_pg_port"
export PHC_TEST_PG_CA="$phc_pg_tmp/ca.crt" PHC_TEST_PG_WRONG_CA="$phc_pg_tmp/wrong.crt"
timeout 180 cargo test -p phc-ext --locked -- --ignored --test-threads=1
timeout 180 cargo build -p phc-cli --locked
timeout 180 "${CARGO_TARGET_DIR:-target}/debug/phc" compat-test tests/compat --require-prerequisites
timeout 180 python3 scripts/verify-reference.py --require-prerequisites
if [ "${PHC_BENCHMARK:-0}" = 1 ]; then
    timeout 180 python3 scripts/benchmark.py --postgres --output docs/benchmark-baseline.json
fi
