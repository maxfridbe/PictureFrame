#!/bin/bash
# android-check.sh [apk]  -- Android gate for PictureFrame; run from the repo root.
#   (default) cargo check --lib for aarch64 and armv7 in localhost/pf-android (NDK 27 clang for C deps)
#   apk       cargo apk build --release for both ABIs, exactly the release.yml steps (CI makes the keystore with keytool too)
set -u
mode=${1:-check}
inner=$(mktemp -p "${TMPDIR:-/tmp}" android-inner.XXXX.sh)
cat > "$inner" <<'EOS'
T=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
export CC_aarch64_linux_android=$T/aarch64-linux-android30-clang AR_aarch64_linux_android=$T/llvm-ar
export CC_armv7_linux_androideabi=$T/armv7a-linux-androideabi30-clang AR_armv7_linux_androideabi=$T/llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$T/aarch64-linux-android30-clang
export CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER=$T/armv7a-linux-androideabi30-clang
if [ "$1" = apk ]; then
  keytool -genkey -v -keystore /tmp/release.keystore -storepass android -alias androiddebugkey -keypass android \
    -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=PictureFrame,O=Android,C=US" >/dev/null 2>&1
  rc=0
  for t in armv7-linux-androideabi aarch64-linux-android; do
    echo "== cargo apk build --release --lib --target $t"
    # --lib: the crate is a cdylib; without --lib cargo-apk panics in its
    # post-sign artifact step ("Bin is not compatible with Cdylib").
    cargo apk build --release --lib --target $t 2>&1 | tail -6
    brc=${PIPESTATUS[0]}
    echo "EXIT=$brc"
    if [ "$brc" -ne 0 ]; then
      rc=$brc
      continue
    fi
    ls -la target/release/apk/frame_viewer.apk || rc=1
    $ANDROID_HOME/build-tools/34.0.0/apksigner verify --print-certs target/release/apk/frame_viewer.apk | head -2 || rc=1
  done
  exit "$rc"
else
  for t in aarch64-linux-android armv7-linux-androideabi; do
    echo "== cargo check --lib --target $t"
    cargo check --lib --target $t 2>&1 | grep -E "^error|Finished|could not" | tail -5
  done
fi
EOS
podman run --rm -v "$PWD":/src:Z -v "$inner":/inner.sh:ro,Z -v $HOME/.cache/pf-cargo:/opt/cargo/registry:z -w /src localhost/pf-android bash /inner.sh "$mode"
rm -f "$inner"
