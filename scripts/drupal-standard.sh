#!/usr/bin/env bash
# Recreate a gitignored Drupal 11 recommended-project for PHC compatibility work.
# Composer and a host PHP are used only to install packages; runtime is `phc`.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD/scratch/drupal-standard"
command -v composer >/dev/null
mkdir -p scratch
if [ -d "$root/web/core" ]; then
    printf 'Drupal dummy already present at %s\n' "$root"
else
    rm -rf "$root"
    composer create-project --no-interaction --prefer-dist \
        'drupal/recommended-project:^11' "$root"
fi
install -d "$root/web/sites/default/files"
if [ ! -f "$root/web/sites/default/settings.php" ]; then
    cp "$root/web/sites/default/default.settings.php" "$root/web/sites/default/settings.php"
fi
chmod u+w "$root/web/sites/default" "$root/web/sites/default/settings.php" "$root/web/sites/default/files" || true
if [ ! -f "$root/phc.toml" ]; then
    cp examples/drupal-standard/phc.toml "$root/phc.toml"
fi
printf 'Dummy ready: %s\n' "$root"
printf 'Serve with: target/release/phc serve %s/phc.toml\n' "$root"
