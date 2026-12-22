# Pulse

**An unofficial desktop companion for [T3 Code](https://github.com/pingdotgg/t3code).** Pulse is an independent project. T3 Tools, Inc. does not maintain, endorse or sponsor it, and has no affiliation with it.

[Download Pulse](https://github.com/Yash456k/pulse/releases/latest) · [Setup](#connect-your-server) · [Agent skill](#configure-with-an-agent) · [Dictation](#dictate) · [Build from source](#build-from-source) · [MIT license](LICENSE)

![Pulse showing a question, a finished accessibility check and a running build in a sample project](docs/pulse.png)

Leave T3 Code running and switch to something else. Pulse sits at the center of a screen edge. When an agent finishes, needs review, asks a question or fails, a small notification appears. Click it to jump back into that conversation in T3 Code Desktop.

- **Choose what interrupts you.** Set a different duration for each alert, keep it until dismissed, or turn it off. Opening a thread in T3 Code clears its alert here too.
- **See what’s still running.** Click the pill for your threads, groups, timers and pull requests. Working starts expanded. Settled stays tucked away.
- **Reply without switching windows.** Type a prompt, dictate a draft or queue a follow-up on a busy thread.
- **Move it while you talk.** Drag the pill or recording meter to another edge. Click outside the open card to collapse it. Quit from Settings or the tray.

## Install

| Platform | Availability |
| --- | --- |
| Windows x64 | Download the Windows installer or standalone executable. Requires WebView2. |
| Linux x86-64 | Beta for composited X11 desktops. Install the Debian package with `sudo apt install ./Pulse-linux-amd64.deb` from your download directory. Requires glibc 2.39 or newer. |
| macOS | Experimental source port. A [manual build check](.github/workflows/macos.yml) is available. Desktop behavior and microphone permissions still need native testing. |

The initial builds are unsigned. Compare the SHA-256 digest of your download with `SHA256SUMS` in the same release. On Linux, Pulse prefers X11 when available. XWayland is unverified. Native Wayland may restrict global shortcuts, pointer tracking and window positioning.

## Configure with an agent

Install the [`pulse` skill](skills/pulse/SKILL.md) so a coding agent can install, upgrade, pair, configure local speech models, set up auto-start, or troubleshoot Pulse for you:

```sh
npx skills add Yash456k/pulse
```

Or copy [`skills/pulse/SKILL.md`](skills/pulse/SKILL.md) into `~/.agents/skills/pulse/SKILL.md` or `~/.claude/skills/pulse/SKILL.md`, then ask your agent to set up or configure Pulse.

## Connect your server

1. Open T3 Code Desktop and find **Settings → Sharing & access** for the environment you want to use.
2. Generate a pairing link and paste it into Pulse. With a short code, also enter the URL of the server that issued it. Use HTTPS for a remote server or HTTP on loopback.
3. Click **Link**. Open the pill to see the threads on that server.

Pulse has no default server. Use a server you trust and keep pairing links private. If your server uses a private network, connect to it first. To change environments, right-click Pulse, choose **Unlink T3**, then link the other server. To open conversations from an alert, install T3 Code Desktop on this computer and launch it once to register desktop links.

## Dictate

Open **Settings → Voice** and choose a speech model or a local endpoint. The models are optional. Notifications work without them.

| Action | Windows | Linux and macOS |
| --- | --- | --- |
| Start or finish dictation | Ctrl + left Alt | F8 |
| Dictate from the pill | Double-click | Double-click |
| Change the shortcut | Settings → Voice | Settings → Voice |
| Auto delivery | Clipboard and paste into a focused editor, otherwise the thread picker when paired | Clipboard and thread picker when paired |
| Mute other apps during recording | Optional | Unavailable |

Tap once to start and again to finish, or choose hold-to-talk. **Settings → Voice → Pill click** swaps the pill’s single and double click. Each take lasts up to 90 seconds. The mic inside the open card appends to a draft. **Thread** is an explicit opt-in that immediately starts a full-access run in the pinned or most recent project. Choose **Draft** to review text first.

### Speech options

Pulse can reuse matching models downloaded by T3 Code or Handy. Model downloads are user-initiated and checked against pinned file sizes and SHA-256 hashes. **Test models** runs one recording through the selected models without sending a prompt. Model weights and the speech runtime are separate from Pulse. Check each model's terms before use.

- [Parakeet Unified EN](https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf)
- [Cohere Transcribe 2.0](https://huggingface.co/handy-computer/cohere-transcribe-2.0-gguf) and [Nano](https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf)
- [Qwen3 ASR](https://huggingface.co/handy-computer/Qwen3-ASR-1.7B-gguf)

Built-in models and compatible **Local GGUF** files use T3 Code Desktop's installed transcribe.cpp engine. Nano can process overlapping sections as you speak and stays warm for up to 30 idle minutes. For an extracted Linux AppImage, set `PULSE_T3_EXECUTABLE` to the absolute path of the trusted `t3code` executable inside the extracted folder.

**Local endpoint** works independently of the desktop speech engine. Provide a loopback transcription URL such as `http://127.0.0.1:8080/v1/audio/transcriptions`. Pulse sends the clip as a WAV to that service. How the service handles or forwards audio depends on its configuration.

## Privacy

- Pairing stores a bearer token in the current user's local configuration file. Treat that file as a secret. Unlink removes the saved token from Pulse. Revoke access on your server if a credential has been shared.
- Pulse uses the server you pair with to read activity and send prompts. Notification titles may be visible during screen sharing.
- Pulse keeps microphone audio in memory. Transcripts may remain on your system clipboard or in clipboard history. No speech models, pairing credentials or personal server configuration are included in this repository.

## Build from source

Use current stable Rust, Node.js 24 or newer, npm and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform. On Debian 13 install `build-essential pkg-config libwebkit2gtk-4.1-dev libayatana-appindicator3-dev libasound2-dev`.

```sh
npm ci
npm run build
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib
cargo build --locked --manifest-path src-tauri/Cargo.toml --release
npm exec --yes --package=@tauri-apps/cli@2.13.1 -- tauri bundle --ci
```

The desktop binary is in `src-tauri/target/release`. Installers go in its `bundle` directory. Run `npm run test:unit` for text and pairing tests and `npm test` for the offline UI suite. See the [interaction test guide](tests/README.md) for native checks and browser configuration.

## License and credits

Pulse is [MIT licensed](LICENSE). See [third-party notices](public/THIRD-PARTY-NOTICES.txt) and the [provider icon attribution](public/providers/LICENSE.txt). T3 Code is a separate project. Its name is used here to describe compatibility. See [T3 Tools' branding policy](https://github.com/pingdotgg/t3code/blob/main/TRADEMARK.md).
