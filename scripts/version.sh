#!/bin/bash
# version.sh — shared PictureFrame versioning (yy.mmdd.##).
#
#   version.sh          prints the release version, e.g. 26.1212.01
#   version.sh --cargo  prints a Cargo-compatible semver for Cargo.toml
#
# Release sequence: one higher than the newest existing git tag YY.MMDD.*
# for today (UTC). Local/dev builds (no tag call) get YY.MMDD.00-dev via
# build.rs when PF_VERSION is unset.
set -euo pipefail
cd "$(dirname "$0")/.."

YY=$(date -u +%y)
MMDD=$(date -u +%m%d)
PREFIX="${YY}.${MMDD}"
# Only tags matching EXACTLY YY.MMDD.NN (two-digit sequence) count.
# If HEAD already carries such a tag, that tag IS the version (so the three
# workflows agree even if one of them created the tag first). Otherwise the
# next sequence is one higher than the newest such tag for today.
HEAD_TAG=$( { git tag --points-at HEAD 2>/dev/null || true; } | grep -E "^${PREFIX}\.[0-9]{2}$" | sort -V | tail -n 1 || true)
if [ -n "$HEAD_TAG" ]; then
  VERSION="$HEAD_TAG"
else
  LAST=$( { git tag -l "${PREFIX}.*" 2>/dev/null || true; } | grep -E "^${PREFIX}\.[0-9]{2}$" | sort -V | tail -n 1 || true)
  if [ -z "$LAST" ]; then
    SEQ="01"
  else
    NUM=$(echo "$LAST" | awk -F. '{print $3}')
    SEQ=$(printf "%02d" $((10#$NUM + 1)))
  fi
  VERSION="${PREFIX}.${SEQ}"
fi

if [ "${1:-}" = "--cargo" ]; then
  # cargo-apk packs versionCode as (abi << 24) | (major << 16) | (minor << 8) | patch
  # where each component must fit in 0..255 and increase monotonically across
  # days, months, years, and up to 99+ releases/day.
  MM=$(date -u +%m)
  DD=$(date -u +%d)
  SEQ="${VERSION##*.}"
  MAJOR=$(( (10#$YY - 20) * 12 + 10#$MM ))
  MINOR=$((10#$DD))
  PATCH=$((10#$SEQ))
  echo "${MAJOR}.${MINOR}.${PATCH}"
else
  echo "$VERSION"
fi