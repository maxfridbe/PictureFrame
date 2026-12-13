#!/bin/sh
# Build the web (wasm32) bundle into dist/.
# Run INSIDE localhost/pf-build, from the repo root:
#   podman run --rm -v "$PWD":/src:Z -w /src localhost/pf-build bash scripts/build-web.sh
set -eu

# PF_VERSION wins (set by CI from scripts/version.sh); otherwise build.rs
# computes the local dev version (yy.mmdd.00-dev).
VERSION="${PF_VERSION:-$(bash scripts/version.sh)}"
export PF_VERSION="$VERSION"
cargo build --release --lib --target wasm32-unknown-unknown

wasm-bindgen --target web --out-dir dist --no-typescript \
  target/wasm32-unknown-unknown/release/frame_viewer.wasm

cp index.html dist/index.html
if [ -d assets/web_samples ]; then
  mkdir -p dist/samples
  cp assets/web_samples/*.jpg dist/samples/
fi
echo "{\"version\": \"$VERSION\"}" > dist/version.json

echo "web bundle written to dist/ (version $VERSION)"