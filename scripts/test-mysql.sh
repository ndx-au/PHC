#!/usr/bin/env bash
# Dedicated disposable database; never reads application fixture credentials.
set -euo pipefail
cd "$(dirname "$0")/.."
command -v docker >/dev/null
command -v openssl >/dev/null
command -v timeout >/dev/null
umask 077
phc_mysql_tmp=$(mktemp -d)
phc_mysql_name="phc-mysqli-test-$(openssl rand -hex 6)"
cleanup() { docker rm -f "$phc_mysql_name" >/dev/null 2>&1 || true; rm -rf "$phc_mysql_tmp"; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
phc_mysql_pass=$(openssl rand -hex 24)
printf 'MYSQL_ROOT_PASSWORD=%s\nMYSQL_USER=phctest\nMYSQL_PASSWORD=%s\nMYSQL_DATABASE=phctest\n' \
    "$(openssl rand -hex 24)" "$phc_mysql_pass" > "$phc_mysql_tmp/database.env"
timeout 180 docker run -d --name "$phc_mysql_name" --env-file "$phc_mysql_tmp/database.env" \
    --memory 1g --cpus 2 --pids-limit 256 --tmpfs /var/lib/mysql \
    -p 127.0.0.1::3306 "${PHC_TEST_MYSQL_IMAGE:-mariadb:11.4}" >/dev/null
export PHC_TEST_MYSQL_HOST=127.0.0.1 PHC_TEST_MYSQL_USER=phctest
export PHC_TEST_MYSQL_PASS="$phc_mysql_pass" PHC_TEST_MYSQL_DB=phctest
PHC_TEST_MYSQL_PORT=$(docker port "$phc_mysql_name" 3306/tcp | sed 's/.*://')
export PHC_TEST_MYSQL_PORT
for phc_mysql_attempt in $(seq 1 90); do
    if php -r 'mysqli_report(MYSQLI_REPORT_OFF); exit(@mysqli_connect(getenv("PHC_TEST_MYSQL_HOST"), getenv("PHC_TEST_MYSQL_USER"), getenv("PHC_TEST_MYSQL_PASS"), getenv("PHC_TEST_MYSQL_DB"), (int)getenv("PHC_TEST_MYSQL_PORT")) ? 0 : 1);' >/dev/null 2>&1; then break; fi
    if [ "$phc_mysql_attempt" = 90 ]; then echo 'Disposable MySQL database did not become ready' >&2; exit 1; fi
    sleep 1
done
if [ "$#" -gt 0 ]; then
    "$@"
else
    timeout 300 cargo test -p phc-ext --lib --locked tests::compat_mysqli_query -- --ignored --exact
    timeout 30 python3 - <<'PY'
from pathlib import Path
import subprocess
script = Path('tests/compat/mysqli_query.php')
result = subprocess.run(['php', '-d', 'display_errors=0', str(script)], capture_output=True, timeout=20, check=True)
assert not result.stderr, 'PHP reference emitted diagnostics'
assert result.stdout == script.with_suffix('.expected').read_bytes(), 'PHP reference disagrees with oracle'
print('MySQL PHP reference passed')
PY
fi
