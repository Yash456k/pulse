#!/usr/bin/env bash
# Real X11 gestures on an isolated display, with a synthetic, offline pairing.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ ${1:-} != --private ]]; then
  exec xvfb-run -a -s '-screen 0 1280x800x24 -nolisten tcp' dbus-run-session -- bash tests/linux-desktop.sh --private "${1:-src-tauri/target/debug/pulse}"
fi
export HOME
HOME=$(mktemp -d)
export XDG_CONFIG_HOME=$HOME/config XDG_DATA_HOME=$HOME/data XDG_CACHE_HOME=$HOME/cache XDG_RUNTIME_DIR=$HOME/runtime
export NO_AT_BRIDGE=1
unset WAYLAND_DISPLAY GDK_BACKEND
mkdir -p "$XDG_CONFIG_HOME/pulse-companion" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
cat > "$XDG_CONFIG_HOME/pulse-companion/config.json" <<'JSON'
{"t3BaseUrl":"http://127.0.0.1:1","t3BearerToken":"fixture","edge":"bottom"}
JSON
openbox >"$HOME/wm.log" 2>&1 &
wm=$!
xcompmgr -n >"$HOME/compositor.log" 2>&1 &
compositor=$!
cleanup() {
  if [[ -n ${pid:-} ]]; then kill "$pid" 2>/dev/null || true; fi
  kill "$wm" "$compositor" 2>/dev/null || true
  wait || true
  rm -rf -- "$HOME"
}
trap cleanup EXIT
xdotool mousemove 70 40
sleep .5
"$2" &
pid=$!
win=$(timeout 12 xdotool search --sync --onlyvisible --pid "$pid" --name 'Pulse' | head -1)
sleep 2
expect_position() {
  local X Y WIDTH HEIGHT
  for _ in {1..30}; do
    eval "$(xdotool getwindowgeometry --shell "$win")"
    if (( X == $1 && Y == $2 && WIDTH == 316 && HEIGHT == 380 )); then return; fi
    sleep .06
  done
  echo "Expected ($1,$2), found ($X,$Y) at ${WIDTH}x${HEIGHT}" >&2
  exit 1
}
drag() {
  local x=$1 y=$2 dx=$(($3-$1)) dy=$(($4-$2))
  xdotool mousemove "$x" "$y"
  sleep .3
  xdotool mousedown 1
  for i in {1..32}; do
    xdotool mousemove "$((x + dx*i/32))" "$((y + dy*i/32))"
    sleep .016
  done
  expect_position "$5" "$6"
  xdotool mouseup 1
  sleep .5
  expect_position "$5" "$6"
  echo "Dock verified at ($5,$6)"
}
expect_position 482 420
drag 640 780 1277 390 964 210
drag 1260 400 620 3 482 0
drag 640 20 3 411 0 210
drag 20 400 658 797 482 420
xdotool windowactivate --sync "$win"
xdotool key alt+F4
for _ in {1..40}; do
  if ! kill -0 "$pid" 2>/dev/null; then
    wait "$pid"
    pid=
    echo "Alt+F4 exited Pulse"
    exit 0
  fi
  sleep .1
done
echo "Pulse didn't exit" >&2
exit 1
