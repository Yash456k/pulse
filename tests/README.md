# Pulse interaction tests

Run `npm ci`, `npm run build` and `npm test` from the repository root.
Set `CHROME_BIN` if Chrome is installed somewhere other than
`/usr/bin/google-chrome`. The suite loads the built files through Playwright
and supplies synthetic Tauri events. It uses no T3 credentials or live data.

The suite checks centered placement on all four edges, rapid reversals,
click and drag targets, text-free hover, keyboard actions, timing, list
updates, T3 badges, pairing and the collapse arrow. It verifies that the
header has no Quit button and that the resting pill dims after two seconds
without shrinking its click target. The latest T3 status event appears for
three seconds. Clicking the notification opens its thread. A failed launch
leaves the error visible in the card. The suite measures intermediate
outlines and sums layout shift entries across synthetic scenarios for
regression detection.

Use `npm test -- --filter T06` to run the timer and list checks alone.
Save measurements with `npm test -- --json baseline.json`. After rebuilding,
run `npm test -- --baseline baseline.json` to compare them.

## Linux desktop

Use a private display with `xvfb xauth xdotool openbox xcompmgr dbus-daemon`.
The first check drives the embedded WebKit page and offline IPC. The second drags
the real executable to each edge and checks that Alt+F4 exits.

```sh
GDK_BACKEND=x11 xvfb-run -a dbus-run-session -- cargo test --locked --manifest-path src-tauri/Cargo.toml --lib webview_smoke::embedded_hud -- --ignored --nocapture
bash tests/linux-desktop.sh src-tauri/target/release/pulse
```

## Windows WebView2

In a signed-in Windows desktop session with WebView2 installed, build the
frontend and run the following in `src-tauri`.

```powershell
cargo test --release --lib
cargo test --release --lib webview_smoke::embedded_hud -- --ignored --exact --nocapture
```

The second command opens a hidden test window with an isolated profile.
It checks native click-through flags, the embedded page, Tauri events, the
three-second notification, working timer, provider icons, composer position
and collapse. It checks the shared menu still contains Quit and measures
the window’s center on all four edges. A hidden WebView2 may throttle its
animation clock. The test skips pairing storage, network clients, global
shortcuts and the tray. Physical drag input and the final on-screen
presentation require an interactive Windows desktop.

To exercise Windows protocol routing, set both `PULSE_TEST_ENVIRONMENT` and
`PULSE_TEST_THREAD` to the IDs of a known thread before the WebView2 test.
This opts into a second synthetic notification and clicks it to bring T3 Code
to the foreground. It sends no prompt. Leave the variables unset to run the
test without opening another app.

## Windows release contents

Run `./verify_release.sh` after the Windows release build, in the same
checkout. Keep the Cargo dependency file next to the executable. The check
reads the compressed assets listed there, finds their bytes in the actual
release executable, and compares their decompressed content with `dist/`.
It fails if the app contains a resource name without the corresponding data.
The WebView2 test uses a separate executable and cannot detect that failure.

Generate the Tauri context in `build.rs` once. Both the application and its
tests include that generated context. This keeps parallel compilers from
reading an unfinished asset when the frontend changes.
