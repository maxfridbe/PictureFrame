#!/bin/bash
# xshot.sh native BIN OUT.png [SECS]   - run a Linux GUI binary under Xvfb+llvmpipe in a container, screenshot the root window
# xshot.sh web DIST OUT.png [SECS]     - serve DIST, open it in Firefox (non-headless, inside Xvfb, WebGL via llvmpipe), screenshot
# Needs localhost/pf-xvfb (pf-build + xvfb, mesa, imagemagick; firefox from the host is NOT used).
set -euo pipefail
if [ "$#" -lt 3 ]; then
  echo "usage: scripts/xshot.sh native|web TARGET OUT.png [SECS]" >&2
  exit 0
fi
mode=$1; target=$(readlink -f "$2"); out=$(readlink -f "$3" 2>/dev/null || echo "$3"); secs=${4:-8}
outdir=$(dirname "$out"); mkdir -p "$outdir"
inner=$(mktemp -p "$outdir" xshot-inner.XXXX.sh)
cat > "$inner" <<EOS
#!/bin/bash
Xvfb :99 -screen 0 ${XSHOT_SCREEN:-1280x800}x24 >/dev/null 2>&1 &
sleep 2; export DISPLAY=:99 LIBGL_ALWAYS_SOFTWARE=1 PF_PHOTO_DIR=/pics HOME=/tmp/pfhome ${PF_OPEN_SETTINGS:+PF_OPEN_SETTINGS=$PF_OPEN_SETTINGS} ${PF_OPEN_CALENDAR:+PF_OPEN_CALENDAR=$PF_OPEN_CALENDAR}
if [ "$mode" = native ]; then
  timeout $((secs+10)) /target >/dev/null 2>&1 &
else
  python3 -m http.server 18099 --bind 127.0.0.1 --directory /target >/dev/null 2>&1 &
  mkdir -p /tmp/ffp; echo 'user_pref("devtools.console.stdout.content", true);' > /tmp/ffp/user.js; MOZ_LOG= firefox-esr --no-remote --new-instance --profile /tmp/ffp "http://127.0.0.1:18099/${XSHOT_QUERY:-}" >/tmp/ff.out 2>&1 &
fi
sleep $secs; import -window root /out/$(basename "$out"); [ -f /tmp/ff.out ] && { echo "--- firefox console (last 40) ---"; grep -iE "console|error|panic|JavaScript|wasm" /tmp/ff.out | tail -40; echo "---"; }; echo captured
EOS
chmod +x "$inner"
if [ "$mode" = native ]; then
  mount_t="-v $target:/target:ro,Z"
else
  mount_t="-v $target:/target:ro,Z"
fi
[ -n "${XSHOT_PICS:-}" ] && mount_t="$mount_t -v $(readlink -f $XSHOT_PICS):/pics:ro,Z"
timeout 120 podman run --rm $mount_t -v "$outdir":/out:Z localhost/pf-xvfb bash /out/$(basename "$inner") | tail -45
rm -f "$inner"; echo "$out"
