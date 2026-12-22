---
name: pulse
description: Install, upgrade, pair, configure, and troubleshoot Pulse, the unofficial desktop companion widget for T3 Code (Windows, Linux X11, macOS source port). Use when asked to set up Pulse, connect it to a T3 Code server, install on Linux or Windows, configure local speech dictation models or loopback endpoints, customize shortcuts or alerts, set up auto-start, or debug Pulse issues.
---

# Pulse Setup & Configuration

Pulse (`https://github.com/Yash456k/pulse`) is an unofficial, MIT-licensed desktop companion widget for T3 Code. It docks to a screen edge, surfaces live thread alerts, lets you reply or dictate from anywhere, and clears alerts automatically when you open a thread in T3 Code.

## Safety & privacy rules

- `config.json` stores `t3BearerToken` (a secret). Never print, echo, log, paste, or commit `t3BearerToken` or pairing links.
- Never hand-edit WebView2/WebKit `localStorage` LevelDB files. Change UI preferences (`pulse.settings`) inside **Settings → Voice** and **Settings → Alerts**.
- Verify downloaded release binaries against `SHA256SUMS` from the same GitHub release before running or installing them.
- Quit any running Pulse instance before upgrading on Windows or editing `config.json`.
- Only recommend `Shortcut result → Thread` when the user explicitly opts in, because it immediately launches a full-access T3 run without review.

## 1. Install or upgrade

Releases live at `https://github.com/Yash456k/pulse/releases/latest`. Fetch assets with `gh release download --repo Yash456k/pulse` or download from the browser.

### Linux x86-64 (beta, composited X11)

1. Check glibc first:
   ```sh
   ldd --version | head -n 1
   ```
   The prebuilt `Pulse-linux-amd64.deb` requires **glibc 2.39 or newer** (Debian 13+, Ubuntu 24.04+, Fedora 40+).
2. **glibc 2.39+ with `sudo`:**
   ```sh
   sha256sum -c --ignore-missing SHA256SUMS
   sudo apt install ./Pulse-linux-amd64.deb
   ```
3. **glibc 2.39+ without `sudo`** (requires system runtime libraries `libwebkit2gtk-4.1-0`, `libayatana-appindicator3-1`, and `libasound2`):
   ```sh
   sha256sum -c --ignore-missing SHA256SUMS
   mkdir -p ~/.local/share/pulse-app
   dpkg-deb -x Pulse-linux-amd64.deb ~/.local/share/pulse-app
   ~/.local/share/pulse-app/usr/bin/pulse
   ```
4. **glibc older than 2.39** (for example Ubuntu 22.04 with glibc 2.35): build from source on that machine.
   Install prerequisites (`build-essential pkg-config libwebkit2gtk-4.1-dev libayatana-appindicator3-dev libasound2-dev`, Node.js 24+, and stable Rust), then run:
   ```sh
   git clone https://github.com/Yash456k/pulse.git
   cd pulse
   npm ci
   npm run build
   cargo build --locked --manifest-path src-tauri/Cargo.toml --release
   ```
   The binary is `src-tauri/target/release/pulse`.
5. **Display server note:** When `DISPLAY` is set and `GDK_BACKEND` is unset, Pulse automatically sets `GDK_BACKEND=x11` so global coordinates and shortcuts work under X11/XWayland. Composited X11 works best. XWayland is unverified, and native Wayland may restrict global shortcuts, pointer tracking, and window positioning.

### Windows x64

- Download `Pulse-windows-x64-setup.exe` (installer) or `Pulse-windows-x64.exe` (standalone) plus `SHA256SUMS`.
- Check the digest with `Get-FileHash <file> -Algorithm SHA256`.
- Requires Microsoft Edge WebView2 Runtime.
- Quit the running Pulse first when upgrading. Pairing config and settings carry over (including automatic migration from legacy `t3-pulse-hud` config when the new config file does not exist).

### macOS (experimental source port)

There is no notarized prebuilt installer yet. Build from source using the Tauri macOS prerequisites, `npm ci && npm run build && cargo build --locked --manifest-path src-tauri/Cargo.toml --release`. Desktop behavior and microphone permissions still require native testing.

## 2. Pair with a T3 Code server

1. If the T3 server sits on a private network (for example Tailscale), verify the host is reachable first.
2. In T3 Code Desktop, open **Settings → Sharing & access** for the environment you want to monitor.
3. Paste either:
   - A full pairing link (carries the server URL automatically), or
   - A 12-character short code plus the server URL. Use `https://` for remote servers; `http://` is allowed only for loopback (`localhost`, `127.0.0.1`, `[::1]`).
4. Click **Link**.
5. Notifications, thread browsing, and draft/prompt replies work right away even without T3 Code Desktop installed locally. To jump into a thread by clicking an alert (`t3code://` deep links), install T3 Code Desktop on the same computer and launch it once.
6. To switch servers later, right-click Pulse or the tray icon, choose **Unlink T3**, and pair again.

## 3. Configure voice & speech models (`Settings → Voice`)

Voice is optional; alerts and thread management work without any speech model.

For the lowest latency, recommend **Cohere Transcribe 2.0 Nano Q8** (`nano`, ~528 MB). It supports **Transcribe while speaking** (rolling overlap decode), stays warm for up to 30 idle minutes, and is auto-selected on first run if already installed.

### Pinned built-in model catalogue

Download URL pattern: `https://huggingface.co/<repo>/resolve/<revision>/<filename>`

| ID | Filename | Bytes | Hugging Face repo | Revision | SHA-256 |
| --- | --- | --- | --- | --- | --- |
| `nano` | `cohere-transcribe-2.0-nano-Q8_0.gguf` | `527797280` | `handy-computer/cohere-transcribe-2.0-nano-gguf` | `e964315c3683c5c767418452ccce0819f455ac11` | `2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89` |
| `parakeet` | `parakeet-unified-en-0.6b-Q8_0.gguf` | `731357568` | `handy-computer/parakeet-unified-en-0.6b-gguf` | `7e948f21b7bdbac698d3318db9d350f1096f3b6c` | `4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795` |
| `cohere` | `cohere-transcribe-2.0-Q8_0.gguf` | `2352361856` | `handy-computer/cohere-transcribe-2.0-gguf` | `c5ee570b152bafdede71a08da15a10526d889209` | `5541edf296d1c2eac72aa299d653ad750dc1161c8986e1a3df560c3f1507d9ca` |
| `qwen` | `Qwen3-ASR-1.7B-Q8_0.gguf` | `2185030624` | `handy-computer/Qwen3-ASR-1.7B-gguf` | `92282af1610a2db19d66f2bef1e260f5deca782d` | `9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7` |

### Model directories

Pulse writes only to its own `Pulse/models` folder, and also reuses verified copies from legacy `T3 Pulse/models`, `~/.t3/userdata/speech/models`, and Handy's `com.pais.handy/models`.

- **Linux:** `~/.local/share/Pulse/models`
- **Windows:** `%LOCALAPPDATA%\Pulse\models`
- **macOS:** `~/Library/Application Support/Pulse/models`

You can either click the download icon inside **Settings → Voice**, or pre-download a model into `Pulse/models` as `<filename>.part`, verify the exact byte size and SHA-256 digest, and rename it to `<filename>`.

Example for `nano` on Linux:

```sh
mkdir -p ~/.local/share/Pulse/models
cd ~/.local/share/Pulse/models
curl -L -o cohere-transcribe-2.0-nano-Q8_0.gguf.part \
  "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf"
echo "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89  cohere-transcribe-2.0-nano-Q8_0.gguf.part" | sha256sum -c -
test "$(stat -c%s cohere-transcribe-2.0-nano-Q8_0.gguf.part)" -eq 527797280
mv cohere-transcribe-2.0-nano-Q8_0.gguf.part cohere-transcribe-2.0-nano-Q8_0.gguf
```

### Speech runtime discovery

Built-in models and **Local GGUF** files run through T3 Code Desktop's bundled `transcribe.cpp` runtime.

- **Linux:** checks `/usr/bin/t3code`, `/usr/bin/t3code-nightly`, `/opt/T3 Code/t3code`, `/opt/t3code/t3code`, `/opt/T3 Code (Nightly)/t3code-nightly`, and `/usr/lib/t3code/t3code`. If you use a T3 Code AppImage or custom directory, extract the AppImage (`./T3-Code.AppImage --appimage-extract`) to a permanent folder and launch Pulse with:
  ```sh
  PULSE_T3_EXECUTABLE=/abs/path/to/t3code pulse
  ```
- **Windows:** checks `%LOCALAPPDATA%\Programs` and `%ProgramFiles%` for T3 Code Desktop.
- **macOS:** checks `/Applications` and `~/Applications`, or `PULSE_T3_EXECUTABLE`.

### Alternatives without T3 Code Desktop

- **Local endpoint** (works without T3 Code Desktop's speech runtime, ideal for Linux work machines that only run Pulse): choose **Local endpoint** in **Settings → Voice** and enter a loopback-only OpenAI-compatible transcription URL such as `http://127.0.0.1:8080/v1/audio/transcriptions` (plus optional model name). Only `localhost`, `127.0.0.1`, and `[::1]` are accepted; credentials, redirects, and remote hosts are rejected.
- **Local GGUF:** provide the absolute path to any compatible `.gguf` model file (still uses T3 Code Desktop's speech runtime).

### Other voice controls

- **Run on (`device`):** `Auto` (prefers discrete GPU, skips integrated GPU, falls back transparently to CPU), `CPU`, or `GPU` (allows discrete or integrated GPU).
- **Vocabulary:** comma- or newline-separated names and coding terms (for example `T3 Code, Pulse, useEffect`).
- **Remove fillers:** strips "uh", "um", and "erm" locally.
- **Mute other apps while recording:** Windows only (restores audio when recording stops).
- **Test models:** runs one recorded clip through selected models side by side without sending a prompt.

## 4. Shortcuts, pill behavior, delivery & alerts

- **Fixed shortcuts:** `Alt+Space` toggles the panel, `Alt+Shift+Space` opens and focuses the composer, `Esc` cancels dictation or collapses the panel.
- **Dictation shortcut:** defaults to `Ctrl+Alt` (Windows) or `F8` (Linux/macOS); set to `Off` to disable.
  - Windows allows modifier-only chords: `Ctrl+Alt`, `Ctrl+Shift`, `Alt+Shift`, `ControlRight`, `AltRight`, `ShiftRight`.
  - All platforms accept `Ctrl+` or `Alt+` plus a key, or `F1`–`F24` except `F12`, avoiding `Alt+Space` and `Alt+Shift+Space`.
- **Shortcut mode:** `Tap to toggle` (default) or `Hold to talk`.
- **Pill click (`Settings → Voice → Pill click`):** `Open panel` (default: single-click opens, double-click dictates) or `Start dictation` (reversed).
- **Shortcut result (`destination`):**
  - `Auto` (default): on Windows, pastes into a focused editor or opens the thread picker; on Linux/macOS, copies to the clipboard via a persistent selection thread and opens the thread picker when paired.
  - `Copy`: clipboard only.
  - `Paste`: Windows only; never presses Enter.
  - `Draft`: appends to the Pulse draft without sending.
  - `Thread`: explicit opt-in that immediately starts a full-access run in the pinned or most recent project. Ask before enabling.
- **Alerts (`Settings → Alerts`):** independently set `Completed`, `Needs review`, `Waiting for input`, and `Run failed` to `Off`, `3s`, `6s`, `12s`, or `Stay`. Opening a thread in T3 Code automatically clears its alert in Pulse, including `Stay` alerts.
- **Edge snapping & menu:** drag the pill or recording meter to any edge. Right-click Pulse or the tray icon for **Snap Top/Bottom/Left/Right**, **Toggle**, **Show / Hide**, **Unlink T3**, and **Quit**.

## 5. Config file reference (non-secret fields only)

- **Linux:** `~/.config/pulse-companion/config.json` (respects `$XDG_CONFIG_HOME`)
- **Windows:** `%APPDATA%\yash456k\pulse-companion\config\config.json`
- **macOS:** `~/Library/Application Support/com.yash456k.pulse-companion/config.json`

Editable non-secret keys:

- `edge`: `"top" | "bottom" | "left" | "right"`
- `voiceShortcut`: shortcut string (see section 4) or `"Off"`
- `t3BaseUrl`: server origin URL
- `pinnedThreadId`: thread ID string or `null`
- `windowPos`: `{ "x": <int>, "y": <int> }` or `null`

Always quit Pulse before editing `config.json`, preserve `t3BearerToken` untouched, and never print the file contents.

## 6. Optional auto-start

### Linux (`~/.config/autostart/pulse.desktop`)

```ini
[Desktop Entry]
Type=Application
Name=Pulse
Exec=/usr/bin/pulse
X-GNOME-Autostart-enabled=true
```

If using an extracted T3 Code AppImage, change `Exec=` to `env PULSE_T3_EXECUTABLE=/abs/path/to/t3code /usr/bin/pulse`. If you installed without `sudo`, replace `/usr/bin/pulse` with `~/.local/share/pulse-app/usr/bin/pulse`.

### Windows

Create a shortcut to `Pulse.exe` in `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup`.

## 7. Troubleshooting

| Symptom | Fix |
| --- | --- |
| `GLIBC_2.39 not found` on Linux | Check `ldd --version`. On older distros (such as Ubuntu 22.04), build from source on that machine (section 1). |
| Global shortcut or positioning broken on Linux | Prefer a composited X11 session. Pulse sets `GDK_BACKEND=x11` automatically when `DISPLAY` is set; unset any custom `GDK_BACKEND=wayland`. |
| Local model fails with missing speech engine | Install T3 Code Desktop, launch Pulse with `PULSE_T3_EXECUTABLE=/abs/path/to/t3code` for an extracted AppImage, or switch to **Local endpoint**. |
| Clicking an alert does not open T3 Code | Install T3 Code Desktop on the same computer and launch it once to register `t3code://` links. |
| Linux microphone not listed or silent | Run `arecord -l` and verify PipeWire/PulseAudio ALSA capture works, then pick the device in **Settings → Voice → Microphone**. |
| `Shortcut unavailable` | Another app owns that chord or key. Choose a different key or function key (not `F12`, `Alt+Space`, or `Alt+Shift+Space`). |
| Dictation opens the thread picker instead of pasting | Expected on Linux/macOS (auto-paste is Windows-only) and on Windows when no editable text field had focus. |
| Slow dictation on CPU | Switch to `nano`, keep **Transcribe while speaking** enabled, and leave **Run on** set to `Auto` so a discrete GPU is used when available. |
| Config changes revert | Quit Pulse completely before modifying `config.json`, then relaunch. |
