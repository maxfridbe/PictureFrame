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
# Only consider tags matching EXACTLY YY.MMDD.NN (two-digit sequence).
# Tags like "26.1212.01-linux" or "v26.1212.01" must not break the sequence.
LAST=$(git tag -l "${PREFIX}.*" 2>/dev/null | grep -E "^${PREFIX}\.[0-9]{2}$" | sort -V | tail -n 1)
if [ -z "$LAST" ]; then
  SEQ="01"
else
  NUM=$(echo "$LAST" | awk -F. '{print $3}')
  SEQ=$(printf "%02d" $((10#$NUM + 1)))
fi
VERSION="${PREFIX}.${SEQ}"

# LIMITATION (documented, not fixed): pages.yml, release.yml and
# linux-release.yml each call this script on the same push and get the same
# value only as long as no new tag was created in between (e.g. by the Android
# release job). If the Android job tags first, the Linux/Pages jobs would
# compute the next sequence number. A shared "version" artifact between jobs
# would fix it; out of scope here.

if [ "${1:-}" = "--cargo" ]; then
  MM=$(date -u +%m)
  DD=$(date -u +%d)
  PATCH=$((10#$DD * 10 + 10#$SEQ))
  echo "$((10#$YY)).$((10#$MM)).${PATCH}"
else
  echo "$VERSION"
fi