#!/usr/bin/env bash
# Checks the GPU and no-GPU builds of the renderer and the app: clippy (no warnings) and
# the ferrum-gfx unit tests, without and with default features.
# Later tasks append their feature combinations here.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"

run() { echo "+ $*"; "$@"; }

for flags in "--no-default-features" ""; do
    echo "== ${flags:-default features} =="
    # shellcheck disable=SC2086
    run cargo clippy -p ferrum-gfx $flags --all-targets -- -D warnings
    # shellcheck disable=SC2086
    run cargo clippy -p ferrum $flags --all-targets -- -D warnings
    # shellcheck disable=SC2086
    run cargo test -p ferrum-gfx $flags --lib
done
echo "== ferrum-gfx without the bundled symbols font =="
run cargo clippy -p ferrum-gfx --no-default-features --features gpu --all-targets -- -D warnings
run cargo test -p ferrum-gfx --no-default-features --features gpu --lib
echo "== the symbols font as a component =="
run cargo test -p ferrum --no-default-features --features gpu --test components_font
echo "all feature builds OK"
