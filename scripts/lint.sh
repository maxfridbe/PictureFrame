#!/bin/bash
# lint.sh  -- clippy gate for PictureFrame; run from the repo root (not while another podman job uses ~/.cache/pf-cargo with :Z).
# Prints the warning count per target (native+linux feature, wasm32, aarch64, armv7). Compare with the previous count: no NEW warnings.
# env: LINT_FULL=1 prints the warnings of lib code (file:line list) after the counts.
set -u
C="-v $PWD:/src:Z -v $HOME/.cache/pf-cargo:/opt/cargo/registry:z -w /src"
log=$(mktemp -d)
podman run --rm $C localhost/pf-build sh -c '
  echo "== native --features linux"; cargo clippy --features linux --lib --bins 2>&1 | tee /src/.lint-native.log | grep -E "^error|generated [0-9]+ warning|Finished" | tail -3
  echo "== wasm32"; cargo clippy --lib --target wasm32-unknown-unknown 2>&1 | tee /src/.lint-wasm.log | grep -E "^error|generated [0-9]+ warning|Finished" | tail -3'
cat > $log/in.sh <<'EOS'
T=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
export CC_aarch64_linux_android=$T/aarch64-linux-android30-clang AR_aarch64_linux_android=$T/llvm-ar
export CC_armv7_linux_androideabi=$T/armv7a-linux-androideabi30-clang AR_armv7_linux_androideabi=$T/llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$T/aarch64-linux-android30-clang
export CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER=$T/armv7a-linux-androideabi30-clang
for t in aarch64-linux-android armv7-linux-androideabi; do
  echo "== $t"; cargo clippy --lib --target $t 2>&1 | tee /src/.lint-$t.log | grep -E "^error|generated [0-9]+ warning|Finished" | tail -3
done
EOS
podman run --rm $C -v $log/in.sh:/in.sh:ro,Z localhost/pf-android bash /in.sh
rm -rf $log
if [ "${LINT_FULL:-}" = 1 ]; then grep -hA1 "^warning" .lint-*.log | grep -- "-->" | sort | uniq -c | sort -rn | head -80; fi
