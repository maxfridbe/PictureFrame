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
LAST=$(git tag -l "${PREFIX}.*" 2>/dev/null | sort -V | tail -n 1)
if [ -z "$LAST" ]; then
  SEQ="01"
else
  NUM=$(echo "$LAST" | awk -F. '{print $3}')
  SEQ=$(printf "%02d" $((10#$NUM + 1)))
fi
VERSION="${PREFIX}.${SEQ}"

if [ "${1:-}" = "--cargo" ]; then
  MM=$(date -u +%m)
  DD=$(date -u +%d)
  PATCH=$((10#$DD * 10 + 10#$SEQ))
  echo "$((10#$YY)).$((10#$MM)).${PATCH}"
else
  echo "$VERSION"
fi