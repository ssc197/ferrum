#!/usr/bin/env bash
# Checks the GPU and no-GPU builds of the renderer and the app: clippy (no warnings) and
# the ferrum-gfx unit tests, without and with default features.
# The grammars section proves the no-grammars build and that nothing enables them by unification.
# The last section runs every integration test of the app in the configuration that ships on Linux
# (--no-default-features --features gpu: the symbols font and the grammars are components), one test
# binary per cargo command. A test that needs the font inside the binary is gated on that feature; a
# test that needs real grammars either gates on `bundled-grammars` or loads the pack through
# `grammars_env` (tests/agent_env) with FERRUM_TEST_GRAMMAR_PACK; a test that needs them as components
# is gated on `bundled-grammars` being absent.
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
echo "== the grammars as run-time components (bundled-grammars off) =="
run cargo clippy -p ferrum-syntax --no-default-features --all-targets -- -D warnings
run cargo clippy -p ferrum-syntax --all-targets -- -D warnings
run cargo clippy -p ferrum-agent --no-default-features --features syntax --all-targets -- -D warnings
run cargo clippy -p ferrum --no-default-features --features gpu --all-targets -- -D warnings
run cargo test -p ferrum-syntax --no-default-features --test source
run cargo test -p ferrum-syntax --no-default-features --test no_grammar
run cargo test -p ferrum-syntax --test source
# every test that needs a real grammar is gated on bundled-grammars: the rest must pass without
run cargo test -p ferrum-syntax --no-default-features
run cargo test -p ferrum-agent --no-default-features --features syntax --lib
run cargo test -p ferrum --no-default-features --features gpu --lib
# no ferrum-syntax / ferrum-agent edge may switch bundled-grammars back on
tree="$(cargo tree -p ferrum --no-default-features --features gpu -e features -i ferrum-syntax)"
if grep -q bundled-grammars <<<"$tree"; then
    echo "bundled-grammars is enabled without being asked for:" >&2
    echo "$tree" >&2
    exit 1
fi
echo "== the grammar libraries (ferrum-grammar-pack): empty without a feature, one group per feature =="
run cargo build -p ferrum-grammar-pack
run cargo clippy -p ferrum-grammar-pack --all-targets -- -D warnings
for group in web systems scripting data; do
    run cargo clippy -p ferrum-grammar-pack --features "$group" --all-targets -- -D warnings
    run cargo test -p ferrum-grammar-pack --features "$group" --test load
done
echo "== one version of every tree-sitter grammar crate in Cargo.lock =="
dups="$(awk '/^name = "tree-sitter-/{print $3}' Cargo.lock | sort | uniq -d)"
if [ -n "$dups" ]; then
    echo "Cargo.lock holds two versions of: $dups (the pack and ferrum-syntax must use the same grammars)" >&2
    exit 1
fi
echo "== the grammar libraries loaded at run time, verified through the open handle =="
# compiled out of a default build: nothing else runs the tamper and swap tests
run scripts/build-grammars.sh --out "$CARGO_TARGET_DIR/grammar-pack"
run env FERRUM_TEST_GRAMMAR_PACK="$CARGO_TARGET_DIR/grammar-pack" cargo test -p ferrum --no-default-features --features gpu,bundled-symbols-font --test components_grammars
echo "== every integration test of the app as shipped on Linux (--no-default-features --features gpu) =="
for t in crates/ferrum/tests/*.rs; do
    run env FERRUM_TEST_GRAMMAR_PACK="$CARGO_TARGET_DIR/grammar-pack" cargo test -p ferrum --no-default-features --features gpu --test "$(basename "$t" .rs)"
done
echo "all feature builds OK"
