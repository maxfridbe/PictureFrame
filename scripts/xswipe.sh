#!/bin/bash
# scripts/xswipe.sh OUTDIR  - criterion 10 proof:
#   1. runs the Linux binary under Xvfb in localhost/pf-xvfb-xdo,
#   2. performs a real xdotool mouse drag-swipe in Week view and screenshots
#      before/after (images must differ -> swipe navigated),
#   3. screenshots Day, Week, Month, Year views.
set -euo pipefail
out=${1:-/tmp/pf-xswipe}
mkdir -p "$out"
pics=$(readlink -f "${PF_XSWIPE_PICS:-/tmp/pf-pics}")
bin=$(readlink -f "${PF_XSWIPE_BIN:-target/debug/picture-frame}")

inner=$(mktemp -p "$out" xswipe-inner.XXXX.sh)
cat > "$inner" <<'EOS'
#!/bin/bash
set -u
Xvfb :99 -screen 0 1280x800x24 >/dev/null 2>&1 &
sleep 2
export DISPLAY=:99 LIBGL_ALWAYS_SOFTWARE=1 PF_PHOTO_DIR=/pics HOME=/tmp/pfhome

launch() { PF_OPEN_CALENDAR=$1 /target >/dev/null 2>&1 & echo $!; }
killapp() { kill "$1" 2>/dev/null || true; wait "$1" 2>/dev/null || true; sleep 1; }
win() { xdotool search --name PictureFrame 2>/dev/null | head -1; }
activate() { local w=$(win); [ -n "$w" ] && xdotool windowmove "$w" 0 0 2>/dev/null; }

# --- 1. Swipe proof in Week view ---
pid=$(launch week)
sleep 8
activate
import -window root /out/swipe-before.png
# Real mouse drag: press at x=1000,y=450, drag left to x=300 (dx=-700 -> Next), release.
xdotool mousemove 1000 450 mousedown 1
for x in 900 800 700 600 500 400 300; do
  xdotool mousemove $x 450
  sleep 0.12
done
xdotool mouseup 1
sleep 2
import -window root /out/swipe-after.png
killapp "$pid"

# --- 2. Screenshots of all four views ---
for v in day week month year; do
  pid=$(launch "$v")
  sleep 8
  activate
  import -window root "/out/view-$v.png"
  killapp "$pid"
done
echo captured
EOS
chmod +x "$inner"

timeout 180 podman run --rm \
  -v "$bin":/target:ro,Z \
  -v "$pics":/pics:ro,Z \
  -v "$out":/out:Z \
  localhost/pf-xvfb-xdo bash "/out/$(basename "$inner")"
rm -f "$inner"

echo "--- swipe proof ---"
before_md5=$(md5sum "$out/swipe-before.png" | cut -d' ' -f1)
after_md5=$(md5sum "$out/swipe-after.png" | cut -d' ' -f1)
if [ "$before_md5" != "$after_md5" ]; then
  echo "SWIPE_PROOF: PASS (before/after screenshots differ)"
else
  echo "SWIPE_PROOF: FAIL (screenshots identical)"; exit 1
fi
for v in day week month year; do
  [ -s "$out/view-$v.png" ] || { echo "missing view-$v.png"; exit 1; }
done
echo "VIEWS: all four captured in $out"