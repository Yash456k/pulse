#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
DIST_INDEX="$ROOT/dist/index.html"
CARGO_TOML="$ROOT/src-tauri/Cargo.toml"
TAURI_CONF="$ROOT/src-tauri/tauri.conf.json"
EXE="$ROOT/src-tauri/target/x86_64-pc-windows-msvc/release/pulse.exe"

fail() {
  echo "FAIL: $1" >&2
  exit 1
}

[ -f "$DIST_INDEX" ] || fail "dist/index.html missing"
CSS_NAME="$(basename "$(ls "$ROOT"/dist/assets/index-*.css | head -n 1)")"
JS_NAME="$(basename "$(ls "$ROOT"/dist/assets/index-*.js | head -n 1)")"
grep -qF "$CSS_NAME" "$DIST_INDEX" || fail "dist/index.html does not reference $CSS_NAME"
grep -qF "$JS_NAME" "$DIST_INDEX" || fail "dist/index.html does not reference $JS_NAME"
echo "PASS: dist/index.html references $CSS_NAME and $JS_NAME"

grep -qE '^default\s*=\s*\[.*"custom-protocol".*\]' "$CARGO_TOML" || fail "Cargo.toml default features missing custom-protocol"
grep -qE '^custom-protocol\s*=\s*\[.*"tauri/custom-protocol".*\]' "$CARGO_TOML" || fail "Cargo.toml missing custom-protocol = [\"tauri/custom-protocol\"]"
echo "PASS: Cargo.toml enables custom-protocol by default"

if grep -qF '"devUrl"' "$TAURI_CONF"; then
  fail "tauri.conf.json still contains devUrl"
fi
echo "PASS: tauri.conf.json has no devUrl"

[ -f "$EXE" ] || fail "Release exe missing: $EXE"
FILE_INFO="$(file "$EXE")"
echo "$FILE_INFO" | grep -q "PE32+ executable" || fail "Not a PE32+ executable: $FILE_INFO"
echo "PASS: $FILE_INFO"

TMP_STRINGS="$(mktemp)"
trap 'rm -f "$TMP_STRINGS"' EXIT
strings "$EXE" > "$TMP_STRINGS"
if grep -qE "localhost:1420|127\.0\.0\.1:1420" "$TMP_STRINGS"; then
  fail "Binary contains dev server URL (localhost:1420)"
fi
echo "PASS: zero localhost:1420 dev URLs in binary"

grep -qF "/index.html" "$TMP_STRINGS" || fail "Binary missing embedded /index.html"
grep -qF "/assets/$CSS_NAME" "$TMP_STRINGS" || fail "Binary missing embedded /assets/$CSS_NAME"
grep -qF "/assets/$JS_NAME" "$TMP_STRINGS" || fail "Binary missing embedded /assets/$JS_NAME"
echo "PASS: binary embeds /index.html, /assets/$CSS_NAME, and /assets/$JS_NAME"

for asset in "$ROOT"/public/providers/*.svg "$ROOT"/public/providers/LICENSE.txt; do
  name="$(basename "$asset")"
  test -s "$ROOT/dist/providers/$name" || fail "Provider asset missing from dist: $name"
  grep -qF "/providers/$name" "$TMP_STRINGS" || fail "Provider asset missing from release: $name"
done
echo "PASS: provider icons and license are embedded"

node "$ROOT/tests/verify-assets.mjs" "$EXE" "$ROOT/dist"

echo "SHA256: $(sha256sum "$EXE" | awk '{print $1}')"
echo "SIZE: $(stat -c%s "$EXE")"
echo "ALL RELEASE CHECKS PASSED"
