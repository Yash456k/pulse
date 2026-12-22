//! Native voice capture and delivery for Pulse.
//!
//! - Microphone: Win32 `waveIn` on Windows and `cpal 0.15` (converted via `voice_pcm`) on
//!   Linux and macOS, always outputting 16 kHz mono signed PCM16 on a dedicated capture
//!   thread. One recording at a time, hard capped at [`MAX_SECONDS`], with a stall
//!   watchdog, so a forgotten or crashed frontend can never leave the mic open.
//! - Audio lives only in memory: the latest finished clip, replaced by the next recording
//!   and cleared on cancel. Nothing is written to disk.
//! - Delivery: copy to the clipboard, or on Windows paste with Ctrl+V back into the
//!   external window that was in the foreground when dictation started, and only if it is
//!   still the foreground window and is not Pulse. Linux and macOS never auto-inject
//!   keystrokes into unknown targets and fall back to clipboard + picker. Never presses
//!   Enter.
//! - No keyboard hooks and no keystroke logging. On Windows, the only key access is a
//!   momentary "are modifiers still held" check right before a paste.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::voice::{Background, BackgroundOptions, VoiceEngine};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[path = "voice_focus.rs"]
mod voice_focus;

#[cfg(not(windows))]
#[path = "voice_pcm.rs"]
mod voice_pcm;

pub const SAMPLE_RATE: u32 = 16_000;
pub const MAX_SECONDS: u32 = 90;
pub const MAX_SAMPLES: usize = (SAMPLE_RATE * MAX_SECONDS) as usize;

/// `{ level: number }` in 0..1, about 20 times a second while recording, 0 when it stops.
pub const EVT_VOICE_LEVEL: &str = "voice:level";
/// `{ reason: "max" | "error", message: string | null }` when capture stops on its own
/// (cap reached, device lost or stalled). Not sent for `voice_end` / `voice_cancel`.
pub const EVT_VOICE_STOPPED: &str = "voice:stopped";

const OPEN_TIMEOUT: Duration = Duration::from_secs(4);
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
const CANCEL_TIMEOUT: Duration = Duration::from_millis(1500);
const STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Wall clock backstop on top of the sample cap.
const WALL_LIMIT: Duration = Duration::from_secs(MAX_SECONDS as u64 + 3);
const READ_WAIT: Duration = Duration::from_millis(40);
/// A target remembered by the hotkey handler this recently is kept by `voice_begin`.
const TARGET_FRESH: Duration = Duration::from_secs(2);
/// Peak at or below this (about -54 dBFS) counts as a silent clip.
const SILENT_PEAK: u16 = 64;

const RUN: u8 = 0;
const FINISH: u8 = 1;
const ABORT: u8 = 2;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------------------
// IPC payloads
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize)]
pub struct LevelPayload {
    pub level: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StoppedPayload {
    pub reason: &'static str,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceEnd {
    pub duration_ms: u64,
    /// True when the clip is near digital silence (muted mic or blocked by Windows privacy).
    pub silent: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VoiceMic {
    /// Pass back as `mic` to `voice_begin`. `"default"` is the system default device.
    pub id: String,
    pub name: String,
}

// ---------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------

/// Loudness of a chunk mapped to 0..1 for the UI meter (-60 dBFS..-12 dBFS, linear in dB).
pub fn level_of(chunk: &[i16]) -> f32 {
    if chunk.is_empty() {
        return 0.0;
    }
    let sum: f64 = chunk.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let rms = (sum / chunk.len() as f64).sqrt() / 32768.0;
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    (((db + 60.0) / 48.0).clamp(0.0, 1.0)) as f32
}

pub fn duration_ms(samples: usize) -> u64 {
    samples as u64 * 1000 / u64::from(SAMPLE_RATE)
}

pub fn is_silent(pcm: &[i16]) -> bool {
    pcm.iter().all(|s| s.unsigned_abs() <= SILENT_PEAK)
}

fn summary(pcm: &[i16]) -> VoiceEnd {
    VoiceEnd { duration_ms: duration_ms(pcm.len()), silent: is_silent(pcm) }
}

/// Cleans a transcript for the clipboard: drops control characters (keeps tab and line
/// breaks), trims surrounding whitespace so a trailing newline can never act as Enter,
/// and uses CRLF line breaks as Windows text controls expect.
pub fn prepare_text(text: &str) -> Result<String, String> {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned: String = unified.chars().filter(|&c| c == '\n' || c == '\t' || !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Err("Nothing to deliver".into());
    }
    Ok(trimmed.replace('\n', "\r\n"))
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Labels for capture devices; repeated names get " (2)", " (3)" so each label is unique.
fn dedupe_labels(names: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        let base = if name.trim().is_empty() { "Microphone".to_string() } else { name.trim().to_string() };
        let mut label = base.clone();
        let mut n = 1;
        while out.contains(&label) {
            n += 1;
            label = format!("{base} ({n})");
        }
        out.push(label);
    }
    out
}

/// Index of the requested device label, or `None` for the system default.
fn resolve_label(labels: &[String], mic: Option<&str>) -> Option<usize> {
    let wanted = mic.map(str::trim).filter(|m| !m.is_empty() && *m != "default")?;
    labels.iter().position(|l| l == wanted)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinInfo {
    pub hwnd: isize,
    pub pid: u32,
}

/// The one rule for pasting: the remembered external window must still exist, still be
/// the foreground window (same handle and process) and must not belong to Pulse.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn paste_allowed(target: Option<WinInfo>, foreground: Option<WinInfo>, own_pid: u32, target_alive: bool) -> bool {
    match (target, foreground) {
        (Some(t), Some(f)) => t.hwnd != 0 && target_alive && t == f && f.pid != 0 && f.pid != own_pid,
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------
// Capture engine (platform independent, driven by a `Source`)
// ---------------------------------------------------------------------------------------

/// A capture device. Created and used only on the capture thread.
trait Source: Send {
    fn open(&mut self, mic: Option<&str>) -> Result<(), String>;
    /// Waits up to `wait` and appends whatever audio has arrived (possibly nothing).
    fn read(&mut self, out: &mut Vec<i16>, wait: Duration) -> Result<(), String>;
    /// Stops and releases the device. Flushes buffered audio into `out` when given.
    /// Must be idempotent; implementations also call it from `Drop`.
    fn close(&mut self, out: Option<&mut Vec<i16>>);
}

type LevelHook = Box<dyn Fn(f32) + Send>;
type StoppedHook = Box<dyn Fn(StoppedPayload) + Send>;

struct Hooks {
    mute_playback: bool,
    background: Option<Background>,
    level: LevelHook,
    stopped: StoppedHook,
}

#[derive(Clone, Copy, Debug)]
struct Limits {
    max_samples: usize,
    stall: Duration,
    wall: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_samples: MAX_SAMPLES, stall: STALL_TIMEOUT, wall: WALL_LIMIT }
    }
}

struct Recorder {
    pcm: Vec<i16>,
    max: usize,
}

impl Recorder {
    fn new(max: usize) -> Self {
        Self { pcm: Vec::with_capacity(max.min(SAMPLE_RATE as usize * 20)), max }
    }

    /// Appends up to the cap. Returns false once the cap is reached.
    fn push(&mut self, chunk: &[i16]) -> bool {
        let room = self.max.saturating_sub(self.pcm.len());
        let take = room.min(chunk.len());
        self.pcm.extend_from_slice(&chunk[..take]);
        self.pcm.len() < self.max
    }
}

#[derive(Default)]
struct Outcome {
    background: Option<Background>,
    pcm: Vec<i16>,
    error: Option<String>,
}

/// Clears `live` and signals `done` however the capture thread exits, panics included.
struct ExitGuard {
    live: Arc<AtomicBool>,
    done: mpsc::Sender<()>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
        let _ = self.done.send(());
    }
}

fn run_capture(
    mut src: Box<dyn Source>,
    mic: Option<String>,
    mut hooks: Hooks,
    limits: Limits,
    flag: Arc<AtomicU8>,
    ready: mpsc::Sender<Result<(), String>>,
) -> Outcome {
    if let Err(e) = src.open(mic.as_deref()) {
        src.close(None);
        let _ = ready.send(Err(e));
        return Outcome::default();
    }
    // Bound to the physical capture lifetime, including abort, driver errors
    // and the recording limit. Never hold playback muted during transcription.
    #[cfg(windows)]
    let playback = hooks.mute_playback.then(crate::playback::Guard::start).flatten();
    #[cfg(not(windows))]
    let _ = hooks.mute_playback;
    let _ = ready.send(Ok(()));

    let mut rec = Recorder::new(limits.max_samples);
    let mut chunk: Vec<i16> = Vec::with_capacity(4096);
    let started = Instant::now();
    let mut last_data = started;
    let mut error: Option<String> = None;
    let mut reason: Option<&'static str> = None;
    let mut discard = false;

    loop {
        match flag.load(Ordering::Acquire) {
            ABORT => {
                src.close(None);
                discard = true;
                break;
            }
            FINISH => {
                src.close(Some(&mut chunk));
                rec.push(&chunk);
                break;
            }
            _ => {}
        }
        if let Err(e) = src.read(&mut chunk, READ_WAIT) {
            src.close(Some(&mut chunk));
            rec.push(&chunk);
            error = Some(e);
            reason = Some("error");
            break;
        }
        if !chunk.is_empty() {
            last_data = Instant::now();
            let more = rec.push(&chunk);
            (hooks.level)(level_of(&chunk));
            if let Some(job) = &mut hooks.background {
                job.push(&rec.pcm);
            }
            chunk.clear();
            if !more {
                src.close(None);
                reason = Some("max");
                break;
            }
        } else if last_data.elapsed() >= limits.stall {
            src.close(None);
            error = Some("The microphone stopped sending audio".into());
            reason = Some("error");
            break;
        }
        if started.elapsed() >= limits.wall {
            src.close(Some(&mut chunk));
            rec.push(&chunk);
            reason = Some("max");
            break;
        }
    }
    #[cfg(windows)]
    drop(playback);
    drop(src);
    (hooks.level)(0.0);
    if discard {
        return Outcome::default();
    }
    if let Some(reason) = reason {
        (hooks.stopped)(StoppedPayload { reason, message: error.clone() });
    }
    Outcome { pcm: rec.pcm, error, background: hooks.background }
}

struct Session {
    id: u64,
    flag: Arc<AtomicU8>,
    live: Arc<AtomicBool>,
    done: mpsc::Receiver<()>,
    handle: JoinHandle<Outcome>,
}

impl Session {
    /// Waits for the thread to exit; detaches it if it does not exit in time (it still
    /// releases the device on its own once the driver returns).
    fn wait(self, timeout: Duration) -> Option<Outcome> {
        if self.done.recv_timeout(timeout).is_ok() {
            self.handle.join().ok()
        } else {
            self.flag.store(ABORT, Ordering::Release);
            None
        }
    }

    fn abort(self, timeout: Duration) {
        self.flag.store(ABORT, Ordering::Release);
        let _ = self.wait(timeout);
    }

    fn finish(self, timeout: Duration) -> Result<Outcome, String> {
        let _ = self.flag.compare_exchange(RUN, FINISH, Ordering::AcqRel, Ordering::Acquire);
        self.wait(timeout).ok_or_else(|| "The microphone did not stop in time".to_string())
    }
}

#[derive(Clone, Copy)]
struct Remembered {
    target: Option<WinInfo>,
    at: Instant,
}

#[derive(Default)]
struct Core {
    session: Mutex<Option<Session>>,
    clip: Mutex<Option<Outcome>>,
    target: Mutex<Option<Remembered>>,
    next_id: AtomicU64,
}

impl Core {
    fn is_recording(&self) -> bool {
        lock(&self.session).as_ref().is_some_and(|s| s.live.load(Ordering::Acquire))
    }

    fn remember_target(&self) {
        *lock(&self.target) = Some(Remembered { target: platform::foreground_external(), at: Instant::now() });
    }

    fn remember_if_stale(&self) {
        let mut guard = lock(&self.target);
        if !guard.as_ref().is_some_and(|r| r.at.elapsed() <= TARGET_FRESH) {
            *guard = Some(Remembered { target: platform::foreground_external(), at: Instant::now() });
        }
    }

    /// Starts a recording. Idempotent while one is live (key auto-repeat, double clicks).
    fn begin_with(
        &self,
        src: Box<dyn Source>,
        mic: Option<String>,
        hooks: Hooks,
        limits: Limits,
        remember: bool,
    ) -> Result<(), String> {
        let (id, flag, ready_rx) = {
            let mut guard = lock(&self.session);
            if guard.as_ref().is_some_and(|s| s.live.load(Ordering::Acquire)) {
                return Ok(());
            }
            // A previous recording that stopped on its own and was never claimed.
            if let Some(old) = guard.take() {
                old.abort(CANCEL_TIMEOUT);
            }
            *lock(&self.clip) = None;
            if remember {
                self.remember_if_stale();
            }

            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let flag = Arc::new(AtomicU8::new(RUN));
            let live = Arc::new(AtomicBool::new(true));
            let (done_tx, done_rx) = mpsc::channel();
            let (ready_tx, ready_rx) = mpsc::channel();
            let exit = ExitGuard { live: live.clone(), done: done_tx };
            let thread_flag = flag.clone();
            let handle = std::thread::Builder::new()
                .name("pulse-voice-capture".into())
                .spawn(move || {
                    let _exit = exit;
                    run_capture(src, mic, hooks, limits, thread_flag, ready_tx)
                })
                .map_err(|e| format!("Could not start the microphone thread: {e}"))?;
            *guard = Some(Session { id, flag: flag.clone(), live, done: done_rx, handle });
            (id, flag, ready_rx)
        };

        match ready_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                self.discard_session(id);
                Err(e)
            }
            Err(_) => {
                flag.store(ABORT, Ordering::Release);
                self.discard_session(id);
                Err("The microphone did not respond".into())
            }
        }
    }

    fn discard_session(&self, id: u64) {
        let mut guard = lock(&self.session);
        if guard.as_ref().is_some_and(|s| s.id == id) {
            if let Some(s) = guard.take() {
                s.abort(CANCEL_TIMEOUT);
            }
        }
    }

    /// Stops the recording and keeps the clip in memory.
    fn end(&self) -> Result<VoiceEnd, String> {
        let mut guard = lock(&self.session);
        let Some(session) = guard.take() else {
            return match lock(&self.clip).as_ref() {
                Some(clip) => Ok(summary(&clip.pcm)),
                None => Err("Not recording".into()),
            };
        };
        let out = session.finish(STOP_TIMEOUT)?;
        if out.pcm.is_empty() {
            return Err(out.error.unwrap_or_else(|| "No audio was captured".into()));
        }
        let result = summary(&out.pcm);
        *lock(&self.clip) = Some(out);
        Ok(result)
    }

    /// Aborts any recording, discards the clip and forgets the paste target.
    fn cancel(&self) {
        if let Some(session) = lock(&self.session).take() {
            session.abort(CANCEL_TIMEOUT);
        }
        *lock(&self.clip) = None;
        *lock(&self.target) = None;
    }

    #[cfg(test)]
    fn samples(&self) -> Result<Vec<i16>, String> {
        self.take_for_transcription().map(|(pcm, _)| pcm)
    }

    fn take_for_transcription(&self) -> Result<(Vec<i16>, Option<Background>), String> {
        let mut guard = lock(&self.session);
        if let Some(session) = guard.as_ref() {
            if session.live.load(Ordering::Acquire) {
                return Err("Still recording".into());
            }
            // Stopped on its own (cap reached): claim the clip now.
            if let Some(session) = guard.take() {
                if let Some(out) = session.wait(STOP_TIMEOUT) {
                    if !out.pcm.is_empty() {
                        *lock(&self.clip) = Some(out);
                    }
                }
            }
        }
        // Claim partial results only once, atomically with the matching PCM.
        // Leave the full recording intact for Retry and model comparisons.
        let mut slot = lock(&self.clip);
        let clip = slot.as_mut().ok_or("No recording yet")?;
        Ok((clip.pcm.clone(), clip.background.take()))
    }

    fn deliver(&self, owner: isize, text: &str, destination: &str) -> Result<&'static str, String> {
        self.deliver_with(
            owner,
            text,
            destination,
            platform::set_clipboard,
            platform::paste_into,
            platform::auto_paste_into,
        )
    }

    fn deliver_with<FClip, FPaste, FAuto>(
        &self,
        owner: isize,
        text: &str,
        destination: &str,
        set_clipboard: FClip,
        paste_into: FPaste,
        auto_paste_into: FAuto,
    ) -> Result<&'static str, String>
    where
        FClip: FnOnce(isize, &str) -> Result<Option<u32>, String>,
        FPaste: FnOnce(Option<WinInfo>, Option<u32>) -> bool,
        FAuto: FnOnce(Option<WinInfo>, Option<u32>) -> bool,
    {
        let mode = DeliverMode::parse(destination)?;
        let text = prepare_text(text)?;
        let clip_seq = set_clipboard(owner, &text)?;
        match mode {
            DeliverMode::Copy => Ok("copied"),
            DeliverMode::Paste => {
                let target = lock(&self.target).and_then(|r| r.target);
                Ok(if paste_into(target, clip_seq) { "pasted" } else { "copied" })
            }
            DeliverMode::Auto => {
                let target = lock(&self.target).and_then(|r| r.target);
                Ok(if auto_paste_into(target, clip_seq) { "pasted" } else { "copied" })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliverMode {
    Copy,
    Paste,
    Auto,
}

impl DeliverMode {
    fn parse(destination: &str) -> Result<Self, String> {
        match destination {
            "copy" => Ok(Self::Copy),
            "paste" => Ok(Self::Paste),
            "auto" => Ok(Self::Auto),
            other => Err(format!("Unknown destination: {other}")),
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let session = self.session.get_mut().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(session) = session {
            session.abort(CANCEL_TIMEOUT);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Public state
// ---------------------------------------------------------------------------------------

/// Managed Tauri state for voice. Holds at most one live capture and the latest clip.
#[derive(Default)]
pub struct VoiceAudio {
    core: Arc<Core>,
}

impl VoiceAudio {
    pub(crate) fn take_for_transcription(&self) -> Result<(Vec<i16>, Option<Background>), String> {
        self.core.take_for_transcription()
    }

    #[cfg(test)]
    pub fn samples(&self) -> Result<Vec<i16>, String> {
        self.core.samples()
    }

    #[cfg(test)]
    pub fn cancel(&self) {
        self.core.cancel();
    }

    #[cfg(windows)]
    pub(crate) fn signal_abort(&self) {
        if let Some(session) = lock(&self.core.session).as_ref() {
            session.flag.store(ABORT, Ordering::Release);
        }
    }

    /// True while the microphone is open.
    pub fn is_recording(&self) -> bool {
        self.core.is_recording()
    }

    #[cfg(windows)]
    pub fn note_external_foreground(&self) {
        if !self.is_recording() {
            if let Some(target) = platform::foreground_external() {
                *lock(&self.core.target) = Some(Remembered { target: Some(target), at: Instant::now() });
            }
        }
    }

    /// Call at shortcut press: remembers the foreground window as the paste target if it
    /// belongs to another process, otherwise clears the target (paste then copies).
    pub fn remember_target(&self) {
        self.core.remember_target();
    }

    #[cfg(test)]
    pub fn set_test_samples(&self, pcm: Vec<i16>) {
        *lock(&self.core.clip) = Some(Outcome { pcm, ..Default::default() });
    }
}

// ---------------------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------------------

async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| format!("Voice task failed: {e}"))?
}

/// Starts the native mic. `mic` is a `voice_mics` id; missing or unknown uses the default.
#[tauri::command]
pub async fn voice_begin(
    app: AppHandle,
    state: State<'_, VoiceAudio>,
    engine: State<'_, VoiceEngine>,
    mic: Option<String>,
    mute_playback: Option<bool>,
    background: Option<BackgroundOptions>,
) -> Result<(), String> {
    let core = state.core.clone();
    let level_app = app.clone();
    let hooks = Hooks {
        mute_playback: mute_playback.unwrap_or(true),
        background: background.and_then(|options| Background::new(engine.inner(), options)).map(Background::start),
        level: Box::new(move |level| {
            let _ = level_app.emit(EVT_VOICE_LEVEL, LevelPayload { level });
        }),
        stopped: Box::new(move |payload| {
            let _ = app.emit(EVT_VOICE_STOPPED, payload);
        }),
    };
    blocking(move || {
        let src = platform::new_source()?;
        core.begin_with(src, mic, hooks, Limits::default(), true)
    })
    .await
}

#[tauri::command]
pub async fn voice_end(state: State<'_, VoiceAudio>) -> Result<VoiceEnd, String> {
    let core = state.core.clone();
    blocking(move || core.end()).await
}

pub async fn release_capture(state: State<'_, VoiceAudio>) -> Result<(), String> {
    let core = state.core.clone();
    blocking(move || {
        core.cancel();
        Ok(())
    })
    .await
}

/// `destination` is `"copy"`, `"paste"`, or `"auto"`; resolves to `"copied"` or `"pasted"`.
#[tauri::command]
pub async fn voice_deliver(window: tauri::WebviewWindow, state: State<'_, VoiceAudio>, text: String, destination: String) -> Result<String, String> {
    let core = state.core.clone();
    #[cfg(windows)]
    let owner = window.hwnd().map_err(|_| "Pulse window unavailable")?.0 as isize;
    #[cfg(not(windows))]
    let owner = { let _ = window; 0 };
    blocking(move || core.deliver(owner, &text, &destination).map(str::to_owned)).await
}

/// Capture devices, `"default"` first. Names only; does not open any device.
#[tauri::command]
pub async fn voice_mics() -> Result<Vec<VoiceMic>, String> {
    blocking(|| Ok(platform::list_mics())).await
}

// ---------------------------------------------------------------------------------------
// Platform layer
// ---------------------------------------------------------------------------------------

#[cfg(not(windows))]
#[path = "voice_audio_unix.rs"]
mod platform;

#[cfg(windows)]
mod platform {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::ptr::{self, addr_of, addr_of_mut};
    use std::sync::atomic::{fence, Ordering};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_SPACE, VK_V,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsWindow};

    use super::{dedupe_labels, paste_allowed, resolve_label, to_wide_nul, Source, VoiceMic, WinInfo, SAMPLE_RATE};

    type Handle = *mut c_void;
    type HWaveIn = *mut c_void;

    const MMSYSERR_NOERROR: u32 = 0;
    const MMSYSERR_BADDEVICEID: u32 = 2;
    const MMSYSERR_ALLOCATED: u32 = 4;
    const MMSYSERR_NODRIVER: u32 = 6;
    const MMSYSERR_NOMEM: u32 = 7;
    const WAVERR_BADFORMAT: u32 = 32;
    const WAVERR_STILLPLAYING: u32 = 33;
    const WAVE_MAPPER: u32 = u32::MAX;
    const WAVE_MAPPED: u32 = 0x0004;
    const CALLBACK_EVENT: u32 = 0x0005_0000;
    const WAVE_FORMAT_PCM: u16 = 1;
    const WHDR_DONE: u32 = 0x01;
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    /// 8 x 50 ms buffers: low latency for the meter, 400 ms of slack for the driver.
    const BUFFERS: usize = 8;
    const BUF_SAMPLES: usize = SAMPLE_RATE as usize / 20;
    const MODIFIER_WAIT: Duration = Duration::from_millis(1500);

    /// mmeapi.h WAVEFORMATEX (byte packed).
    #[repr(C, packed(1))]
    #[allow(dead_code)]
    struct WaveFormatEx {
        w_format_tag: u16,
        n_channels: u16,
        n_samples_per_sec: u32,
        n_avg_bytes_per_sec: u32,
        n_block_align: u16,
        w_bits_per_sample: u16,
        cb_size: u16,
    }

    /// mmeapi.h WAVEHDR. Byte packed in the header, but every field is naturally aligned on
    /// both x86 and x64, so plain `repr(C)` has the identical layout (asserted in tests).
    #[repr(C)]
    #[allow(dead_code)]
    struct WaveHdr {
        lp_data: *mut u8,
        dw_buffer_length: u32,
        dw_bytes_recorded: u32,
        dw_user: usize,
        dw_flags: u32,
        dw_loops: u32,
        lp_next: *mut WaveHdr,
        reserved: usize,
    }

    /// mmeapi.h WAVEINCAPSW (naturally aligned, same note as above).
    #[repr(C)]
    #[allow(dead_code)]
    struct WaveInCapsW {
        w_mid: u16,
        w_pid: u16,
        v_driver_version: u32,
        sz_pname: [u16; 32],
        dw_formats: u32,
        w_channels: u16,
        w_reserved1: u16,
    }

    #[link(name = "winmm")]
    extern "system" {
        fn waveInGetNumDevs() -> u32;
        fn waveInGetDevCapsW(device: usize, caps: *mut WaveInCapsW, size: u32) -> u32;
        fn waveInOpen(phwi: *mut HWaveIn, device: u32, format: *const WaveFormatEx, callback: usize, instance: usize, flags: u32) -> u32;
        fn waveInPrepareHeader(hwi: HWaveIn, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveInUnprepareHeader(hwi: HWaveIn, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveInAddBuffer(hwi: HWaveIn, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveInStart(hwi: HWaveIn) -> u32;
        fn waveInStop(hwi: HWaveIn) -> u32;
        fn waveInReset(hwi: HWaveIn) -> u32;
        fn waveInClose(hwi: HWaveIn) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateEventW(attributes: *const c_void, manual_reset: i32, initial_state: i32, name: *const u16) -> Handle;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
        fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
        fn GlobalLock(mem: Handle) -> *mut c_void;
        fn GlobalUnlock(mem: Handle) -> i32;
        fn GlobalFree(mem: Handle) -> Handle;
        fn GetCurrentProcessId() -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: Handle) -> Handle;
        fn CloseClipboard() -> i32;
        fn GetClipboardOwner() -> *mut c_void;
        fn GetClipboardSequenceNumber() -> u32;
    }

    const HDR_SIZE: u32 = std::mem::size_of::<WaveHdr>() as u32;

    fn mm_error(context: &str, code: u32) -> String {
        let detail = match code {
            MMSYSERR_BADDEVICEID => "the microphone was not found",
            MMSYSERR_ALLOCATED => "the microphone is in use or blocked in Windows privacy settings",
            MMSYSERR_NODRIVER => "no microphone driver is installed",
            MMSYSERR_NOMEM => "out of memory",
            WAVERR_BADFORMAT => "16 kHz mono recording is not supported by this device",
            _ => "unexpected audio error",
        };
        format!("{context}: {detail} (code {code})")
    }

    fn device_labels() -> Vec<String> {
        // SAFETY: plain winmm queries into a zeroed, correctly sized struct.
        let count = unsafe { waveInGetNumDevs() };
        let names = (0..count)
            .map(|i| {
                let mut caps: WaveInCapsW = unsafe { std::mem::zeroed() };
                let size = std::mem::size_of::<WaveInCapsW>() as u32;
                if unsafe { waveInGetDevCapsW(i as usize, &mut caps, size) } == MMSYSERR_NOERROR {
                    let name = caps.sz_pname;
                    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                    String::from_utf16_lossy(&name[..len])
                } else {
                    format!("Microphone {}", i + 1)
                }
            })
            .collect();
        dedupe_labels(names)
    }

    pub fn list_mics() -> Vec<VoiceMic> {
        let mut mics = vec![VoiceMic { id: "default".into(), name: "Default microphone".into() }];
        mics.extend(device_labels().into_iter().map(|l| VoiceMic { id: l.clone(), name: l }));
        crate::mic_names::enrich(&mut mics);
        let labels = dedupe_labels(mics.iter().map(|m| m.name.clone()).collect());
        for (mic, label) in mics.iter_mut().zip(labels) { mic.name = label; }
        mics
    }

    pub fn new_source() -> Result<Box<dyn Source>, String> {
        Ok(Box::new(WaveIn::new()))
    }

    /// One open waveIn device and its buffers. Buffers and headers are raw heap
    /// allocations because the driver writes into them from its own thread; they are only
    /// freed after the device is reset, unprepared and closed.
    struct WaveIn {
        hwi: HWaveIn,
        event: Handle,
        hdrs: Vec<*mut WaveHdr>,
        /// Submission order; buffers complete in this order.
        queue: VecDeque<*mut WaveHdr>,
        started: bool,
    }

    // SAFETY: the raw pointers are owned exclusively by this value, and waveIn/event
    // handles may be used from any thread. It is moved once onto the capture thread.
    unsafe impl Send for WaveIn {}

    impl WaveIn {
        fn new() -> Self {
            Self { hwi: ptr::null_mut(), event: ptr::null_mut(), hdrs: Vec::new(), queue: VecDeque::new(), started: false }
        }

        fn add_buffer(&mut self) -> Result<(), String> {
            let data = Box::into_raw(vec![0i16; BUF_SAMPLES].into_boxed_slice()) as *mut i16;
            let hdr = Box::into_raw(Box::new(WaveHdr {
                lp_data: data.cast(),
                dw_buffer_length: (BUF_SAMPLES * 2) as u32,
                dw_bytes_recorded: 0,
                dw_user: 0,
                dw_flags: 0,
                dw_loops: 0,
                lp_next: ptr::null_mut(),
                reserved: 0,
            }));
            self.hdrs.push(hdr);
            // SAFETY: `hdr` and its data stay allocated until `close` has closed the device.
            let r = unsafe { waveInPrepareHeader(self.hwi, hdr, HDR_SIZE) };
            if r != MMSYSERR_NOERROR {
                return Err(mm_error("Could not prepare the microphone", r));
            }
            let r = unsafe { waveInAddBuffer(self.hwi, hdr, HDR_SIZE) };
            if r != MMSYSERR_NOERROR {
                return Err(mm_error("Could not queue microphone audio", r));
            }
            self.queue.push_back(hdr);
            Ok(())
        }

        /// Takes completed buffers in order, copies their audio and optionally requeues them.
        fn harvest(&mut self, mut out: Option<&mut Vec<i16>>, requeue: bool) -> Result<(), String> {
            while let Some(&hdr) = self.queue.front() {
                // SAFETY: `hdr` is a live header we own; the driver updates the flags from
                // another thread, so read them volatile and fence before reading the data.
                let flags = unsafe { ptr::read_volatile(addr_of!((*hdr).dw_flags)) };
                if flags & WHDR_DONE == 0 {
                    break;
                }
                fence(Ordering::Acquire);
                self.queue.pop_front();
                unsafe {
                    let bytes = ptr::read_volatile(addr_of!((*hdr).dw_bytes_recorded)) as usize;
                    let n = (bytes / 2).min(BUF_SAMPLES);
                    if let Some(out) = out.as_deref_mut() {
                        out.extend_from_slice(std::slice::from_raw_parts((*hdr).lp_data as *const i16, n));
                    }
                    if requeue {
                        ptr::write_volatile(addr_of_mut!((*hdr).dw_bytes_recorded), 0);
                        ptr::write_volatile(addr_of_mut!((*hdr).dw_flags), flags & !WHDR_DONE);
                        let r = waveInAddBuffer(self.hwi, hdr, HDR_SIZE);
                        if r != MMSYSERR_NOERROR {
                            return Err(mm_error("Microphone audio stopped", r));
                        }
                        self.queue.push_back(hdr);
                    }
                }
            }
            Ok(())
        }

        /// True once the driver has handed back every buffer still in our queue.
        fn all_returned(&self) -> bool {
            // SAFETY: live headers we own; volatile because the driver writes the flags.
            self.queue.iter().all(|&h| unsafe { ptr::read_volatile(addr_of!((*h).dw_flags)) } & WHDR_DONE != 0)
        }
    }

    impl Source for WaveIn {
        fn open(&mut self, mic: Option<&str>) -> Result<(), String> {
            let labels = device_labels();
            if labels.is_empty() {
                return Err("No microphone found".into());
            }
            let (device, mapped) = match resolve_label(&labels, mic) {
                Some(i) => (i as u32, WAVE_MAPPED),
                None => (WAVE_MAPPER, 0),
            };
            // SAFETY: auto-reset, unnamed event; closed in `close`.
            self.event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
            if self.event.is_null() {
                return Err("Could not create the microphone event".into());
            }
            let format = WaveFormatEx {
                w_format_tag: WAVE_FORMAT_PCM,
                n_channels: 1,
                n_samples_per_sec: SAMPLE_RATE,
                n_avg_bytes_per_sec: SAMPLE_RATE * 2,
                n_block_align: 2,
                w_bits_per_sample: 16,
                cb_size: 0,
            };
            let mut hwi: HWaveIn = ptr::null_mut();
            // SAFETY: valid out pointer, format and event handle.
            let r = unsafe { waveInOpen(&mut hwi, device, &format, self.event as usize, 0, CALLBACK_EVENT | mapped) };
            if r != MMSYSERR_NOERROR {
                return Err(mm_error("Could not open the microphone", r));
            }
            self.hwi = hwi;
            for _ in 0..BUFFERS {
                self.add_buffer()?;
            }
            let r = unsafe { waveInStart(self.hwi) };
            if r != MMSYSERR_NOERROR {
                return Err(mm_error("Could not start the microphone", r));
            }
            self.started = true;
            Ok(())
        }

        fn read(&mut self, out: &mut Vec<i16>, wait: Duration) -> Result<(), String> {
            if self.hwi.is_null() {
                return Err("The microphone is closed".into());
            }
            let millis = wait.as_millis().min(u128::from(u32::MAX - 1)) as u32;
            // SAFETY: valid event handle. Timeouts are fine; we scan the queue either way.
            unsafe { WaitForSingleObject(self.event, millis) };
            self.harvest(Some(out), true)
        }

        fn close(&mut self, mut out: Option<&mut Vec<i16>>) {
            let mut freeable = true;
            if !self.hwi.is_null() {
                unsafe {
                    if self.started {
                        // Stop marks the partly filled buffer done; keep its audio.
                        waveInStop(self.hwi);
                        WaitForSingleObject(self.event, 30);
                        let _ = self.harvest(out.as_deref_mut(), false);
                    }
                    waveInReset(self.hwi);
                    let deadline = Instant::now() + Duration::from_millis(500);
                    while !self.all_returned() && Instant::now() < deadline {
                        WaitForSingleObject(self.event, 10);
                    }
                    let _ = self.harvest(out, false);
                    for &hdr in &self.hdrs {
                        let mut tries = 0;
                        loop {
                            let r = waveInUnprepareHeader(self.hwi, hdr, HDR_SIZE);
                            if r == WAVERR_STILLPLAYING && tries < 50 {
                                tries += 1;
                                std::thread::sleep(Duration::from_millis(10));
                                continue;
                            }
                            if r != MMSYSERR_NOERROR {
                                freeable = false;
                            }
                            break;
                        }
                    }
                    let mut tries = 0;
                    loop {
                        let r = waveInClose(self.hwi);
                        if r == WAVERR_STILLPLAYING && tries < 50 {
                            tries += 1;
                            waveInReset(self.hwi);
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                        if r != MMSYSERR_NOERROR {
                            freeable = false;
                        }
                        break;
                    }
                }
                self.hwi = ptr::null_mut();
                self.started = false;
            }
            self.queue.clear();
            for hdr in self.hdrs.drain(..) {
                if freeable {
                    // SAFETY: the device is closed and the header unprepared, so the
                    // driver no longer touches these allocations.
                    unsafe {
                        let data = (*hdr).lp_data as *mut i16;
                        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(data, BUF_SAMPLES)));
                        drop(Box::from_raw(hdr));
                    }
                }
                // Otherwise leak rather than free memory a misbehaving driver may still write.
            }
            if !self.event.is_null() {
                unsafe { CloseHandle(self.event) };
                self.event = ptr::null_mut();
            }
        }
    }

    impl Drop for WaveIn {
        fn drop(&mut self) {
            self.close(None);
        }
    }

    // -- foreground window and paste ---------------------------------------------------

    fn own_pid() -> u32 {
        unsafe { GetCurrentProcessId() }
    }

    fn foreground() -> Option<WinInfo> {
        // SAFETY: plain user32 queries.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        Some(WinInfo { hwnd: hwnd as isize, pid })
    }

    pub fn foreground_external() -> Option<WinInfo> {
        let own = own_pid();
        foreground().filter(|w| w.pid != 0 && w.pid != own)
    }

    fn is_window(hwnd: isize) -> bool {
        unsafe { IsWindow(hwnd as *mut c_void) != 0 }
    }

    /// Momentary state check (not a hook): would an injected Ctrl+V combine with keys the
    /// user is still holding, such as the dictation shortcut?
    fn keys_held() -> bool {
        [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN, VK_SPACE]
            .iter()
            .any(|&vk| (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16) & 0x8000 != 0)
    }

    fn key(vk: u16, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn send_ctrl_v() -> bool {
        let inputs = [key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)];
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        sent as usize == inputs.len()
    }

    pub(super) fn clipboard_sequence_number() -> Option<u32> {
        let seq = unsafe { GetClipboardSequenceNumber() };
        (seq != 0).then_some(seq)
    }

    /// Ctrl+V into `target` if it is still the unchanged external foreground window.
    /// The clipboard must already hold the text. Never sends Enter.
    pub fn paste_into(target: Option<WinInfo>, clip_seq: Option<u32>) -> bool {
        let Some(t) = target else { return false };
        let deadline = Instant::now() + MODIFIER_WAIT;
        while keys_held() {
            if Instant::now() >= deadline {
                return false;
            }
            if !paste_allowed(Some(t), foreground(), own_pid(), is_window(t.hwnd))
                || !super::voice_focus::clipboard_seq_matches(clip_seq, clipboard_sequence_number())
            {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !paste_allowed(Some(t), foreground(), own_pid(), is_window(t.hwnd))
            || !super::voice_focus::clipboard_seq_matches(clip_seq, clipboard_sequence_number())
        {
            return false;
        }
        send_ctrl_v()
    }

    struct WinAutoPasteEnv;

    impl super::voice_focus::AutoPasteEnv for WinAutoPasteEnv {
        fn own_pid(&self) -> u32 {
            own_pid()
        }
        fn foreground(&self) -> Option<WinInfo> {
            foreground()
        }
        fn is_window(&self, hwnd: isize) -> bool {
            is_window(hwnd)
        }
        fn keys_held(&self) -> bool {
            keys_held()
        }
        fn clipboard_seq(&self) -> Option<u32> {
            clipboard_sequence_number()
        }
        fn win32_focus(&self, fg_hwnd: isize) -> super::voice_focus::Win32FocusMeta {
            super::voice_focus::win_uia::query_win32_focus(fg_hwnd)
        }
        fn probe_uia(
            &self,
            _target: WinInfo,
            win32: &super::voice_focus::Win32FocusMeta,
        ) -> Option<super::voice_focus::FocusSnapshot> {
            super::voice_focus::win_uia::probe_uia_bounded(*win32)
        }
        fn send_ctrl_v(&self) -> bool {
            send_ctrl_v()
        }
        fn sleep(&self, d: Duration) {
            std::thread::sleep(d);
        }
    }

    /// Ctrl+V into `target` ONLY if the remembered external foreground window is still
    /// active, an editable non-password text input is focused, and neither focus nor
    /// clipboard changed during detection. Never sends Enter.
    pub fn auto_paste_into(target: Option<WinInfo>, clip_seq: Option<u32>) -> bool {
        super::voice_focus::execute_auto_paste(&WinAutoPasteEnv, target, clip_seq, MODIFIER_WAIT).is_editable()
    }

    // -- clipboard -----------------------------------------------------------------------

    pub fn set_clipboard(owner: isize, text: &str) -> Result<Option<u32>, String> {
        let wide = to_wide_nul(text);
        let mut opened = false;
        for _ in 0..20 {
            // SAFETY: Pulse owns the clipboard while replacing its contents.
            if unsafe { OpenClipboard(owner as *mut c_void) } != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        if !opened {
            return Err("The clipboard is busy; try again".into());
        }
        let result = unsafe {
            if EmptyClipboard() == 0 {
                Err("Could not clear the clipboard".to_string())
            } else {
                let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
                if mem.is_null() {
                    Err("Out of memory for the clipboard".to_string())
                } else {
                    let dst = GlobalLock(mem) as *mut u16;
                    if dst.is_null() {
                        GlobalFree(mem);
                        Err("Could not lock clipboard memory".to_string())
                    } else {
                        ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                        GlobalUnlock(mem);
                        // On success the system owns `mem`.
                        if SetClipboardData(CF_UNICODETEXT, mem).is_null() {
                            GlobalFree(mem);
                            Err("Could not set the clipboard".to_string())
                        } else {
                            Ok(())
                        }
                    }
                }
            }
        };
        let closed = unsafe { CloseClipboard() } != 0;
        result?;
        if !closed {
            return Err("Windows could not finish copying the transcript".into());
        }
        // CloseClipboard can synthesize additional formats and advance the
        // sequence again. Only use the finalized sequence while Pulse still
        // owns the data. A later write is caught by the checks before Ctrl+V.
        let seq = clipboard_sequence_number();
        if owner == 0 || unsafe { GetClipboardOwner() } as isize != owner {
            return Ok(None);
        }
        Ok(seq)
    }

    #[cfg(test)]
    pub(super) fn struct_sizes() -> (usize, usize, usize) {
        (std::mem::size_of::<WaveFormatEx>(), std::mem::size_of::<WaveHdr>(), std::mem::size_of::<WaveInCapsW>())
    }
}

// ---------------------------------------------------------------------------------------
// Synthetic sources only. The clipboard test runs on a private window station.
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone, Default)]
    struct Probe {
        opens: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        levels: Arc<Mutex<Vec<f32>>>,
        stopped: Arc<Mutex<Vec<StoppedPayload>>>,
    }

    impl Probe {
        fn hooks(&self) -> Hooks {
            let levels = self.levels.clone();
            let stopped = self.stopped.clone();
            Hooks {
                mute_playback: false,
                background: None,
                level: Box::new(move |l| lock(&levels).push(l)),
                stopped: Box::new(move |p| lock(&stopped).push(p)),
            }
        }
        fn closed(&self) -> bool {
            self.closes.load(Ordering::SeqCst) > 0
        }
    }

    #[derive(Default)]
    struct Synth {
        chunk: usize,
        fail_open: Option<&'static str>,
        fail_on_read: Option<usize>,
        quiet_after: Option<usize>,
        amplitude: f32,
        reads: usize,
        t: usize,
        open: bool,
        probe: Probe,
    }

    impl Synth {
        fn new(chunk: usize, probe: &Probe) -> Self {
            Self { chunk, amplitude: 8000.0, probe: probe.clone(), ..Default::default() }
        }
        fn tone(&mut self, n: usize, out: &mut Vec<i16>) {
            for _ in 0..n {
                let x = (self.t as f32 * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin();
                out.push((x * self.amplitude) as i16);
                self.t += 1;
            }
        }
    }

    impl Source for Synth {
        fn open(&mut self, _mic: Option<&str>) -> Result<(), String> {
            self.probe.opens.fetch_add(1, Ordering::SeqCst);
            if let Some(e) = self.fail_open {
                return Err(e.into());
            }
            self.open = true;
            Ok(())
        }
        fn read(&mut self, out: &mut Vec<i16>, wait: Duration) -> Result<(), String> {
            std::thread::sleep(wait.min(Duration::from_millis(2)));
            self.reads += 1;
            if self.fail_on_read == Some(self.reads) {
                return Err("Synthetic device lost".into());
            }
            if self.quiet_after.is_some_and(|n| self.reads > n) {
                return Ok(());
            }
            let n = self.chunk;
            self.tone(n, out);
            Ok(())
        }
        fn close(&mut self, out: Option<&mut Vec<i16>>) {
            if !self.open {
                return;
            }
            self.open = false;
            if let Some(out) = out {
                self.tone(160, out);
            }
            self.probe.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Drop for Synth {
        fn drop(&mut self) {
            self.close(None);
        }
    }

    fn begin(core: &Core, src: Synth, probe: &Probe, limits: Limits) -> Result<(), String> {
        core.begin_with(Box::new(src), None, probe.hooks(), limits, false)
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    #[test]
    fn level_maps_silence_and_full_scale() {
        assert_eq!(level_of(&[]), 0.0);
        assert_eq!(level_of(&[0; 800]), 0.0);
        assert_eq!(level_of(&[i16::MAX; 800]), 1.0);
        let quiet = level_of(&[33; 800]); // about -60 dBFS
        assert!(quiet < 0.02, "{quiet}");
        let speech: Vec<i16> = (0..800).map(|i| if i % 2 == 0 { 2000 } else { -2000 }).collect();
        let mid = level_of(&speech); // about -24 dBFS
        assert!(mid > 0.6 && mid < 0.85, "{mid}");
        assert_eq!(level_of(&[i16::MIN; 4]), 1.0);
    }

    #[test]
    fn durations_and_silence() {
        assert_eq!(duration_ms(0), 0);
        assert_eq!(duration_ms(16_000), 1000);
        assert_eq!(duration_ms(MAX_SAMPLES), 90_000);
        assert_eq!(duration_ms(8), 0);
        assert!(is_silent(&[0, 10, -64]));
        assert!(!is_silent(&[0, -65]));
        assert!(!is_silent(&[i16::MIN]));
        assert_eq!(summary(&[0; 32_000]), VoiceEnd { duration_ms: 2000, silent: true });
    }

    #[test]
    fn recorder_caps_exactly() {
        let mut rec = Recorder::new(10);
        assert!(rec.push(&[1; 4]));
        assert!(!rec.push(&[2; 8]));
        assert_eq!(rec.pcm.len(), 10);
        assert!(!rec.push(&[3; 8]));
        assert_eq!(rec.pcm, vec![1, 1, 1, 1, 2, 2, 2, 2, 2, 2]);
        let mut exact = Recorder::new(4);
        assert!(!exact.push(&[1; 4]));
    }

    #[test]
    fn text_is_cleaned_for_delivery() {
        assert_eq!(prepare_text("  hello world \n").unwrap(), "hello world");
        assert_eq!(prepare_text("a\nb\r\nc\rd").unwrap(), "a\r\nb\r\nc\r\nd");
        assert_eq!(prepare_text("tab\there\u{7}\u{1b}[0m\u{0}x").unwrap(), "tab\there[0mx");
        assert_eq!(prepare_text("ok\u{85}\u{9f}!").unwrap(), "ok!");
        assert_eq!(prepare_text("naïve 日本語 🎤").unwrap(), "naïve 日本語 🎤");
        assert!(prepare_text("").is_err());
        assert!(prepare_text(" \r\n\t \u{7}").is_err());
        let wide = to_wide_nul("a🎤");
        assert_eq!(wide.len(), 4);
        assert_eq!(*wide.last().unwrap(), 0);
        assert_eq!(String::from_utf16(&wide[..3]).unwrap(), "a🎤");
    }

    #[test]
    fn mic_labels_dedupe_and_resolve() {
        let labels = dedupe_labels(vec!["USB Mic".into(), "Headset".into(), "USB Mic".into(), " ".into(), "USB Mic".into()]);
        assert_eq!(labels, vec!["USB Mic", "Headset", "USB Mic (2)", "Microphone", "USB Mic (3)"]);
        assert_eq!(resolve_label(&labels, None), None);
        assert_eq!(resolve_label(&labels, Some("default")), None);
        assert_eq!(resolve_label(&labels, Some("")), None);
        assert_eq!(resolve_label(&labels, Some("Gone")), None);
        assert_eq!(resolve_label(&labels, Some("USB Mic (2)")), Some(2));
        assert_eq!(resolve_label(&labels, Some(" Headset ")), Some(1));
    }

    #[test]
    fn paste_only_into_unchanged_external_target() {
        let own = 100;
        let app = WinInfo { hwnd: 0x1234, pid: 200 };
        assert!(paste_allowed(Some(app), Some(app), own, true));
        // No target remembered (shortcut pressed while Pulse was focused).
        assert!(!paste_allowed(None, Some(app), own, true));
        // Focus moved to another window.
        assert!(!paste_allowed(Some(app), Some(WinInfo { hwnd: 0x9999, pid: 200 }), own, true));
        assert!(!paste_allowed(Some(app), Some(WinInfo { hwnd: 0x1234, pid: 201 }), own, true));
        // Pulse itself is in front.
        assert!(!paste_allowed(Some(app), Some(WinInfo { hwnd: 0x5555, pid: own }), own, true));
        let ours = WinInfo { hwnd: 0x5555, pid: own };
        assert!(!paste_allowed(Some(ours), Some(ours), own, true));
        // Target closed, nothing in front, or bogus handles.
        assert!(!paste_allowed(Some(app), Some(app), own, false));
        assert!(!paste_allowed(Some(app), None, own, true));
        let zero = WinInfo { hwnd: 0, pid: 200 };
        assert!(!paste_allowed(Some(zero), Some(zero), own, true));
        let nopid = WinInfo { hwnd: 0x1234, pid: 0 };
        assert!(!paste_allowed(Some(nopid), Some(nopid), own, true));
    }

    #[test]
    fn deliver_validates_before_touching_the_clipboard() {
        let core = Core::default();
        assert!(core.deliver(0, "hi", "thread").unwrap_err().contains("Unknown destination"));
        assert!(core.deliver(0, "hi", "").is_err());
        assert_eq!(core.deliver(0, " \n ", "copy").unwrap_err(), "Nothing to deliver");
        assert_eq!(core.deliver(0, "", "paste").unwrap_err(), "Nothing to deliver");
        assert_eq!(core.deliver(0, " \r\n ", "auto").unwrap_err(), "Nothing to deliver");
    }

    #[test]
    fn deliver_routes_copy_paste_and_auto_conservatively() {
        let core = Core::default();
        let remembered = WinInfo { hwnd: 0x1234, pid: 200 };
        *lock(&core.target) = Some(Remembered { target: Some(remembered), at: Instant::now() });

        // "copy" sets clipboard and never calls paste or auto.
        let mut copied = String::new();
        let res = core
            .deliver_with(
                9,
                " hello\nworld ",
                "copy",
                |owner, txt| {
                    assert_eq!(owner, 9);
                    copied = txt.to_string();
                    Ok(Some(77))
                },
                |_, _| panic!("copy must not call paste_into"),
                |_, _| panic!("copy must not call auto_paste_into"),
            )
            .unwrap();
        assert_eq!(res, "copied");
        assert_eq!(copied, "hello\r\nworld");

        // "paste" uses paste_into with remembered target and clipboard seq.
        let res = core
            .deliver_with(
                9,
                "hi",
                "paste",
                |_, _| Ok(Some(88)),
                |t, seq| {
                    assert_eq!(t, Some(remembered));
                    assert_eq!(seq, Some(88));
                    true
                },
                |_, _| panic!("paste must not call auto_paste_into"),
            )
            .unwrap();
        assert_eq!(res, "pasted");

        // "auto" copies first, calls auto_paste_into, and returns "pasted" when allowed.
        let mut auto_copied = String::new();
        let res = core
            .deliver_with(
                9,
                " dictated line \n",
                "auto",
                |_, txt| {
                    auto_copied = txt.to_string();
                    Ok(Some(99))
                },
                |_, _| panic!("auto must not call paste_into"),
                |t, seq| {
                    assert_eq!(t, Some(remembered));
                    assert_eq!(seq, Some(99));
                    true
                },
            )
            .unwrap();
        assert_eq!(res, "pasted");
        assert_eq!(auto_copied, "dictated line");

        // "auto" conservative fallback returns "copied" while keeping clipboard populated.
        let mut fallback_copied = String::new();
        let res = core
            .deliver_with(
                9,
                "fallback text",
                "auto",
                |_, txt| {
                    fallback_copied = txt.to_string();
                    Ok(Some(100))
                },
                |_, _| panic!("auto must not call paste_into"),
                |_, _| false,
            )
            .unwrap();
        assert_eq!(res, "copied");
        assert_eq!(fallback_copied, "fallback text");
    }

    #[tokio::test]
    async fn pause_work_belongs_to_one_clip_and_retry_gets_the_full_tail() {
        let core = Core::default();
        let probe = Probe::default();
        let engine = VoiceEngine::default();
        let mut hooks = probe.hooks();
        let options = serde_json::from_value(serde_json::json!({"device":"auto","words":""})).unwrap();
        hooks.background = Background::new(&engine, options);
        let mut source = Synth::new(800, &probe);
        source.quiet_after = Some(3);
        core.begin_with(Box::new(source), None, hooks, Limits::default(), false).unwrap();
        assert!(wait_until(|| lock(&probe.levels).len() >= 3));
        core.end().unwrap();
        let (original, job) = core.take_for_transcription().unwrap();
        assert!(job.is_some());
        assert_eq!(original.len(), 3 * 800 + 160); // Includes the driver's final partial buffer.
        let (retry, other) = core.take_for_transcription().unwrap();
        assert_eq!(retry, original);
        assert!(other.is_none());
        core.cancel();
        assert!(core.take_for_transcription().is_err());
    }

    #[test]
    fn record_end_keeps_clip_in_memory() {
        let probe = Probe::default();
        let core = Core::default();
        begin(&core, Synth::new(320, &probe), &probe, Limits::default()).unwrap();
        assert!(core.is_recording());
        assert!(wait_until(|| lock(&probe.levels).len() >= 3));
        assert_eq!(core.samples().unwrap_err(), "Still recording");
        let end = core.end().unwrap();
        assert!(!core.is_recording());
        assert!(probe.closed());
        let pcm = core.samples().unwrap();
        assert!(pcm.len() >= 3 * 320 + 160);
        assert_eq!(end, VoiceEnd { duration_ms: duration_ms(pcm.len()), silent: false });
        assert_eq!(*lock(&probe.levels).last().unwrap(), 0.0);
        assert!(lock(&probe.levels).iter().all(|l| (0.0..=1.0).contains(l)));
        assert!(lock(&probe.stopped).is_empty());
        // The clip is reusable and a second end reports the same clip.
        assert_eq!(core.samples().unwrap(), pcm);
        assert_eq!(core.end().unwrap(), end);
    }

    #[test]
    fn begin_is_idempotent_while_live() {
        let probe = Probe::default();
        let core = Core::default();
        begin(&core, Synth::new(320, &probe), &probe, Limits::default()).unwrap();
        begin(&core, Synth::new(320, &probe), &probe, Limits::default()).unwrap();
        assert_eq!(probe.opens.load(Ordering::SeqCst), 1);
        core.end().unwrap();
        assert_eq!(probe.closes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancel_discards_everything() {
        let probe = Probe::default();
        let core = Core::default();
        begin(&core, Synth::new(320, &probe), &probe, Limits::default()).unwrap();
        assert!(wait_until(|| !lock(&probe.levels).is_empty()));
        core.cancel();
        assert!(!core.is_recording());
        assert!(probe.closed());
        assert!(core.samples().is_err());
        assert_eq!(core.end().unwrap_err(), "Not recording");
        assert!(lock(&probe.stopped).is_empty());
        // Cancel with nothing running is a no-op.
        core.cancel();
    }

    #[test]
    fn next_recording_replaces_previous_clip() {
        let probe = Probe::default();
        let audio = VoiceAudio::default();
        audio.set_test_samples(vec![7; 1600]);
        assert_eq!(audio.samples().unwrap(), vec![7; 1600]);
        begin(&audio.core, Synth::new(320, &probe), &probe, Limits::default()).unwrap();
        assert!(audio.is_recording());
        assert!(audio.samples().is_err());
        audio.cancel();
        assert_eq!(audio.samples().unwrap_err(), "No recording yet");
    }

    #[test]
    fn open_failure_reports_and_leaves_nothing_running() {
        let probe = Probe::default();
        let core = Core::default();
        let mut src = Synth::new(320, &probe);
        src.fail_open = Some("Could not open the microphone: blocked");
        let err = begin(&core, src, &probe, Limits::default()).unwrap_err();
        assert!(err.contains("blocked"));
        assert!(!core.is_recording());
        assert!(core.samples().is_err());
        assert!(lock(&core.session).is_none());
        // A later begin works normally.
        begin(&core, Synth::new(320, &probe), &probe, Limits::default()).unwrap();
        core.cancel();
    }

    #[test]
    fn stops_itself_at_ninety_seconds() {
        let probe = Probe::default();
        let core = Core::default();
        begin(&core, Synth::new(160_000, &probe), &probe, Limits::default()).unwrap();
        assert!(wait_until(|| !core.is_recording()));
        assert!(probe.closed());
        assert_eq!(*lock(&probe.stopped), vec![StoppedPayload { reason: "max", message: None }]);
        assert_eq!(core.samples().unwrap().len(), MAX_SAMPLES);
        assert_eq!(core.end().unwrap().duration_ms, 90_000);
    }

    #[test]
    fn end_after_auto_stop_returns_capped_clip() {
        let probe = Probe::default();
        let core = Core::default();
        let limits = Limits { max_samples: 16_000, ..Limits::default() };
        begin(&core, Synth::new(3_000, &probe), &probe, limits).unwrap();
        assert!(wait_until(|| !core.is_recording()));
        assert_eq!(core.end().unwrap().duration_ms, 1000);
        assert_eq!(core.samples().unwrap().len(), 16_000);
    }

    #[test]
    fn wall_clock_backstop_stops_capture() {
        let probe = Probe::default();
        let core = Core::default();
        let limits = Limits { wall: Duration::from_millis(60), ..Limits::default() };
        begin(&core, Synth::new(16, &probe), &probe, limits).unwrap();
        assert!(wait_until(|| !core.is_recording()));
        assert!(probe.closed());
        assert_eq!(lock(&probe.stopped)[0].reason, "max");
        assert!(core.end().is_ok());
    }

    #[test]
    fn stalled_device_is_closed_and_partial_audio_kept() {
        let probe = Probe::default();
        let core = Core::default();
        let mut src = Synth::new(320, &probe);
        src.quiet_after = Some(2);
        let limits = Limits { stall: Duration::from_millis(80), ..Limits::default() };
        begin(&core, src, &probe, limits).unwrap();
        assert!(wait_until(|| !core.is_recording()));
        assert!(probe.closed());
        let stopped = lock(&probe.stopped).clone();
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].reason, "error");
        assert!(stopped[0].message.as_deref().unwrap().contains("stopped sending audio"));
        assert_eq!(core.end().unwrap().duration_ms, duration_ms(640));
    }

    #[test]
    fn device_lost_before_any_audio_is_an_error() {
        let probe = Probe::default();
        let core = Core::default();
        let mut src = Synth::new(320, &probe);
        src.fail_on_read = Some(1);
        src.quiet_after = Some(0);
        begin(&core, src, &probe, Limits::default()).unwrap();
        assert!(wait_until(|| !core.is_recording()));
        assert_eq!(lock(&probe.stopped)[0].reason, "error");
        // Close flushed a tail, so there is a little audio; drop it to exercise the
        // empty case through a source that flushes nothing.
        let _ = core.end();

        let probe = Probe::default();
        let mut src = Synth::new(320, &probe);
        src.fail_on_read = Some(1);
        src.open = false;
        struct NoTail(Synth);
        impl Source for NoTail {
            fn open(&mut self, mic: Option<&str>) -> Result<(), String> {
                self.0.open(mic)
            }
            fn read(&mut self, out: &mut Vec<i16>, wait: Duration) -> Result<(), String> {
                self.0.read(out, wait)
            }
            fn close(&mut self, _out: Option<&mut Vec<i16>>) {
                self.0.close(None)
            }
        }
        core.begin_with(Box::new(NoTail(src)), None, probe.hooks(), Limits::default(), false).unwrap();
        assert!(wait_until(|| !core.is_recording()));
        assert_eq!(core.end().unwrap_err(), "Synthetic device lost");
        assert!(core.samples().is_err());
    }

    #[test]
    fn dropping_state_closes_the_mic() {
        let probe = Probe::default();
        {
            let audio = VoiceAudio::default();
            begin(&audio.core, Synth::new(320, &probe), &probe, Limits::default()).unwrap();
            assert!(wait_until(|| !lock(&probe.levels).is_empty()));
        }
        assert!(probe.closed());
    }

    #[test]
    fn quit_cancel_is_immediate() {
        let probe = Probe::default();
        let audio = VoiceAudio::default();
        begin(&audio.core, Synth::new(320, &probe), &probe, Limits::default()).unwrap();
        let t = Instant::now();
        audio.cancel();
        assert!(t.elapsed() < Duration::from_millis(500));
        assert!(probe.closed());
        assert!(!audio.is_recording());
    }

    #[test]
    fn concurrent_begin_end_cancel_never_leaks_a_live_mic() {
        let probe = Probe::default();
        let audio = Arc::new(VoiceAudio::default());
        let threads: Vec<_> = (0..4)
            .map(|i| {
                let audio = audio.clone();
                let probe = probe.clone();
                std::thread::spawn(move || {
                    for j in 0..25 {
                        match (i + j) % 3 {
                            0 => {
                                let _ = begin(&audio.core, Synth::new(64, &probe), &probe, Limits::default());
                            }
                            1 => {
                                let _ = audio.core.end();
                            }
                            _ => audio.cancel(),
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        audio.cancel();
        assert!(!audio.is_recording());
        assert_eq!(probe.opens.load(Ordering::SeqCst), probe.closes.load(Ordering::SeqCst));
    }

    #[test]
    fn payloads_serialize_to_the_ipc_contract() {
        let end = serde_json::to_value(VoiceEnd { duration_ms: 1500, silent: false }).unwrap();
        assert_eq!(end, serde_json::json!({ "durationMs": 1500, "silent": false }));
        let level = serde_json::to_value(LevelPayload { level: 0.5 }).unwrap();
        assert_eq!(level, serde_json::json!({ "level": 0.5 }));
        let stopped = serde_json::to_value(StoppedPayload { reason: "max", message: None }).unwrap();
        assert_eq!(stopped, serde_json::json!({ "reason": "max", "message": null }));
        let mic = serde_json::to_value(VoiceMic { id: "default".into(), name: "Default microphone".into() }).unwrap();
        assert_eq!(mic, serde_json::json!({ "id": "default", "name": "Default microphone" }));
    }

    #[test]
    fn voice_audio_is_tauri_state_compatible() {
        fn assert_state<T: Default + Send + Sync + 'static>() {}
        assert_state::<VoiceAudio>();
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_delivery_never_auto_injects_and_falls_back_to_copy() {
        let core = Core::default();
        assert_eq!(platform::foreground_external(), None);
        let dummy = Some(WinInfo { hwnd: 0x1234, pid: 200 });
        assert!(!platform::paste_into(dummy, None));
        assert!(!platform::auto_paste_into(dummy, None));

        for destination in ["copy", "paste", "auto"] {
            let mut captured = String::new();
            let res = core
                .deliver_with(
                    0,
                    "hello\nworld",
                    destination,
                    |_, txt| {
                        captured = voice_pcm::unix_clipboard_text(txt);
                        Ok(None)
                    },
                    platform::paste_into,
                    platform::auto_paste_into,
                )
                .unwrap();
            assert_eq!(res, "copied", "destination={destination}");
            assert_eq!(captured, "hello\nworld");
        }
    }

    #[cfg(windows)]
    #[test]
    fn clipboard_sequence_after_close() {
        // A window station owns its clipboard. Run in a child so switching
        // stations cannot affect any other test, even when running in parallel.
        const CHILD: &str = "PULSE_PRIVATE_CLIPBOARD_TEST";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "voice_audio::tests::clipboard_sequence_after_close"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(result.status.success(), "{}{}", String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr));
            return;
        }

        use std::{ffi::c_void, ptr::null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetWindowTextW, SendMessageW, WM_PASTE, WS_POPUP,
        };
        #[link(name = "user32")]
        extern "system" {
            fn CreateWindowStationW(name: *const u16, flags: u32, access: u32, attrs: *mut c_void) -> *mut c_void;
            fn SetProcessWindowStation(station: *mut c_void) -> i32;
            fn GetProcessWindowStation() -> *mut c_void;
            fn CreateDesktopW(name: *const u16, device: *const u16, mode: *mut c_void, flags: u32, access: u32, attrs: *mut c_void) -> *mut c_void;
            fn SetThreadDesktop(desktop: *mut c_void) -> i32;
        }
        let name = to_wide_nul(&format!("PulseTest-{}", uuid::Uuid::new_v4()));
        // SAFETY: all handles are private to the test process and are released
        // at process exit. Never use the interactive station or focus a window.
        unsafe {
            let original = GetProcessWindowStation();
            let station = CreateWindowStationW(name.as_ptr(), 0, 0x000f037f, null_mut());
            assert!(!station.is_null() && station != original);
            assert_ne!(SetProcessWindowStation(station), 0);
            let desktop = CreateDesktopW(name.as_ptr(), null_mut(), null_mut(), 0, 0x000f01ff, null_mut());
            assert!(!desktop.is_null());
            assert_ne!(SetThreadDesktop(desktop), 0);
            let edit = CreateWindowExW(0, to_wide_nul("EDIT").as_ptr(), null_mut(), WS_POPUP,
                0, 0, 100, 30, null_mut(), null_mut(), null_mut(), null_mut());
            assert!(!edit.is_null());
            assert_eq!(GetProcessWindowStation(), station);
            let text = "Pulse test \u{2713}";
            let baseline = platform::set_clipboard(edit as isize, text).unwrap();
            assert!(voice_focus::clipboard_seq_matches(baseline, platform::clipboard_sequence_number()));
            SendMessageW(edit, WM_PASTE, 0, 0);
            let mut out = [0u16; 64];
            let len = GetWindowTextW(edit, out.as_mut_ptr(), out.len() as i32);
            assert_eq!(String::from_utf16_lossy(&out[..len as usize]), text);
            platform::set_clipboard(edit as isize, "replacement").unwrap();
            assert!(!voice_focus::clipboard_seq_matches(baseline, platform::clipboard_sequence_number()));
            DestroyWindow(edit);
        }
    }

    #[cfg(windows)]
    #[test]
    fn win32_struct_layouts_match_mmeapi() {
        let (fmt, hdr, caps) = platform::struct_sizes();
        assert_eq!(fmt, 18);
        assert_eq!(hdr, if cfg!(target_pointer_width = "64") { 48 } else { 32 });
        assert_eq!(caps, 80);
    }
}
