#!/bin/sh
# Build the GitHub Pages site into build/site (or $1): site/ and cobdata compiled to WebAssembly.
set -eu
cd "$(dirname "$0")/.."
OUT=${1:-build/site}
rustup target list --installed 2>/dev/null | grep -q wasm32-unknown-unknown || rustup target add wasm32-unknown-unknown
cargo build --release --locked --target wasm32-unknown-unknown --manifest-path wasm/Cargo.toml
rm -rf "$OUT"
mkdir -p "$OUT"
cp -R site/. "$OUT/"
cp wasm/target/wasm32-unknown-unknown/release/cobdata_web.wasm "$OUT/cobdata.wasm"
echo "site: $OUT ($(wc -c <"$OUT/cobdata.wasm") bytes of WebAssembly)"
