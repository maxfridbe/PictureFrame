#!/bin/sh
# Build the web (wasm32) bundle into dist/.
# Run INSIDE localhost/pf-build, from the repo root:
#   podman run --rm -v "$PWD":/src:Z -w /src localhost/pf-build bash scripts/build-web.sh
set -eu

cargo build --release --lib --target wasm32-unknown-unknown

wasm-bindgen --target web --out-dir dist --no-typescript \
  target/wasm32-unknown-unknown/release/frame_viewer.wasm

cp index.html dist/index.html

echo "web bundle written to dist/"