//! Dictation is a foreground user action. The renderer never sees raw audio,
//! file handles, or a token. Only one local model stays warm between requests.
use crate::{voice_audio::VoiceAudio, voice_endpoint, voice_models};
use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::State;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{watch, Mutex};

#[path = "voice_background.rs"]
mod background;
pub(crate) use background::{Background, BackgroundOptions};

const IDLE: Duration = Duration::from_secs(30 * 60);
const LIMIT: Duration = Duration::from_secs(120);
const WORKER: &str = include_str!("speech_worker.cjs");
const PIPE_ERROR: &str = "The local speech worker stopped. Try CPU or reopen T3 Code.";
const CANCELLED: &str = "Dictation cancelled.";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    text: String,
    elapsed_ms: u64,
    backend: String,
    #[serde(skip)]
    words: Vec<(String, u32, u32)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Pass {
    Warm,
    Window,
    Whole,
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    words: Vec<(String, u32, u32)>,
    text: Option<String>,
    backend: Option<String>,
    error: Option<String>,
}

struct Worker {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    used: Instant,
    cpu_only: bool,
    sleeper: Option<tokio::task::JoinHandle<()>>,
}

#[cfg(not(windows))]
#[path = "speech_runtime.rs"]
mod speech_runtime;
#[cfg(not(windows))]
use speech_runtime::engine_paths;

#[cfg(windows)]
fn engine_paths() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    static CACHED: std::sync::OnceLock<(PathBuf, PathBuf, PathBuf)> = std::sync::OnceLock::new();
    if let Some(paths) = CACHED.get() {
        return Ok(paths.clone());
    }
    let found = find_engine_paths()?;
    let _ = CACHED.set(found.clone());
    Ok(found)
}

#[cfg(windows)]
fn find_engine_paths() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let roots = ["LOCALAPPDATA", "ProgramFiles"]
        .into_iter()
        .filter_map(|var| {
            std::env::var_os(var).map(|p| {
                if var == "LOCALAPPDATA" {
                    PathBuf::from(p).join("Programs")
                } else {
                    PathBuf::from(p)
                }
            })
        });
    for root in roots {
        for folder in ["t3code", "t3code-nightly", "T3 Code", "T3 Code (Nightly)"] {
            let dir = root.join(folder);
            for name in ["T3 Code (Nightly).exe", "T3 Code.exe", "T3 Code (Beta).exe"] {
                let exe = dir.join(name);
                if !exe.is_file() {
                    continue;
                }
                for bundle in ["server.asar", "app.asar"] {
                    let archive = dir.join("resources").join(bundle);
                    let native = dir
                        .join("resources")
                        .join(format!("{bundle}.unpacked"))
                        .join("node_modules/@transcribe-cpp/win32-x64-cpu-vulkan/transcribe.dll");
                    if archive.is_file() && native.is_file() {
                        return Ok((
                            exe,
                            archive.join("node_modules/transcribe-cpp/dist/index.js"),
                            native,
                        ));
                    }
                }
            }
        }
    }
    Err("Local models need T3 Code Desktop with voice support. Install the Windows x64 app or choose your own endpoint.".into())
}

impl Worker {
    fn new(cpu_only: bool) -> Result<Self, String> {
        let (exe, package, native) = engine_paths()?;
        // Use the matching packaged desktop engine in Node mode. Never evaluate
        // text, vocabulary or filenames as part of the command line.
        let mut cmd = Command::new(&exe);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000 | 0x00004000); // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
        cmd.arg("-e")
            .arg(WORKER)
            .current_dir(exe.parent().unwrap())
            .env("ELECTRON_RUN_AS_NODE", "1")
            .env("PULSE_SPEECH_PACKAGE", package)
            .env("TRANSCRIBE_LIBRARY", native)
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH")
            .env_remove("TRANSCRIBE_BACKENDS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if cpu_only {
            cmd.env("TRANSCRIBE_BACKENDS", "cpu");
        }
        let mut child = cmd
            .spawn()
            .map_err(|_| "Could not start T3's local speech engine.")?;
        let input = child.stdin.take().ok_or(PIPE_ERROR)?;
        let output = BufReader::new(child.stdout.take().ok_or(PIPE_ERROR)?);
        Ok(Self {
            child,
            input,
            output,
            used: Instant::now(),
            cpu_only,
            sleeper: None,
        })
    }

    async fn run(
        &mut self,
        path: &Path,
        device: &str,
        terms: &[&str],
        pcm: &[i16],
        pass: Pass,
    ) -> Result<Answer, String> {
        let meta =
            serde_json::to_vec(&serde_json::json!({"path":path,"device":device,"words":terms,"timed":pass == Pass::Window}))
                .map_err(|_| "Invalid speech settings.")?;
        if meta.len() > 65536 {
            return Err("Please shorten the vocabulary or model path.".into());
        }
        let bytes: Vec<u8> = pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
        self.input
            .write_u32_le(meta.len() as u32)
            .await
            .map_err(|_| PIPE_ERROR)?;
        self.input
            .write_u32_le(bytes.len() as u32)
            .await
            .map_err(|_| PIPE_ERROR)?;
        self.input.write_all(&meta).await.map_err(|_| PIPE_ERROR)?;
        self.input.write_all(&bytes).await.map_err(|_| PIPE_ERROR)?;
        self.input.flush().await.map_err(|_| PIPE_ERROR)?;
        let mut lines = (&mut self.output).take(256 * 1024);
        loop {
            let mut line = String::new();
            if lines.read_line(&mut line).await.map_err(|_| PIPE_ERROR)? == 0 {
                return Err(PIPE_ERROR.into());
            }
            let Some(json) = line.strip_prefix("pulse:") else {
                continue;
            };
            let reply: Answer = serde_json::from_str(json).map_err(|_| PIPE_ERROR)?;
            if let Some(error) = reply.error {
                return Err(error);
            }
            return Ok(reply);
        }
    }
}

#[derive(Clone)]
pub struct VoiceEngine {
    slot: Arc<Mutex<Option<Worker>>>,
    cancel: watch::Sender<u64>,
    ready: watch::Sender<bool>,
}

impl Default for VoiceEngine {
    fn default() -> Self {
        Self {
            slot: Arc::new(Mutex::new(None)),
            cancel: watch::channel(0).0,
            ready: watch::channel(false).0,
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(task) = self.sleeper.take() {
            task.abort();
        }
    }
}

#[tauri::command]
pub fn voice_nano_ready(engine: State<'_, VoiceEngine>) -> bool {
    *engine.ready.borrow()
}

impl VoiceEngine {
    pub fn readiness(&self) -> watch::Receiver<bool> {
        self.ready.subscribe()
    }

    pub fn interrupt(&self) {
        self.cancel.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn busy(&self) -> bool {
        self.slot.try_lock().is_err()
    }

    async fn recognize(&self, pcm: &[i16], request: Request<'_>) -> Result<Transcript, String> {
        self.recognize_part(pcm, request, self.cancel.subscribe(), LIMIT, Pass::Whole)
            .await
    }

    // All parts of one recording inherit the same cancellation epoch, including
    // a job scheduled just before Escape that has not started running yet.
    async fn recognize_part(
        &self,
        pcm: &[i16],
        request: Request<'_>,
        mut cancellation: watch::Receiver<u64>,
        limit: Duration,
        pass: Pass,
    ) -> Result<Transcript, String> {
        if cancellation.has_changed().unwrap_or(true) {
            return Err(CANCELLED.into());
        }
        let mut slot = self
            .slot
            .try_lock()
            .map_err(|_| "Already transcribing. Try again in a moment.")?;
        if pcm.len() > 90 * 16000 {
            return Err("Recording exceeds 90 seconds.".into());
        }
        if pass != Pass::Warm && (pcm.len() < 1600 || !pcm.iter().any(|s| s.unsigned_abs() > 60)) {
            return Err("No speech detected. Check your microphone and try again.".into());
        }
        let words = vocabulary(request.words)?;
        let started = Instant::now();
        let local = request.model != "custom";
        let task = async {
            if !local {
                let text = voice_endpoint::transcribe(
                    request.endpoint,
                    request.custom_model,
                    request.words,
                    pcm,
                )
                .await?;
                return Ok(Answer {
                    text: Some(text),
                    backend: Some("Local API".to_owned()),
                    words: vec![],
                    error: None,
                });
            }
            // The first resolution of an existing GGUF can hash several GB.
            // Keep that off the UI and out of the async runtime's worker pool.
            let id = request.model.to_owned();
            let source = request.model_path.to_owned();
            let path =
                tokio::task::spawn_blocking(move || voice_models::resolve_model(&id, &source))
                    .await
                    .map_err(|_| "Could not check the speech model.")??;
            let device = match request.device {
                "auto" | "cpu" | "gpu" => request.device,
                _ => return Err("Invalid recognition device.".to_owned()),
            };
            let cpu_only = device == "cpu";
            if let Some(worker) = slot.as_mut() {
                if worker.cpu_only != cpu_only || worker.child.try_wait().ok().flatten().is_some() {
                    self.ready.send_replace(false);
                    let _ = worker.child.kill().await;
                    *slot = None;
                }
            }
            if slot.is_none() {
                let worker = tokio::task::spawn_blocking(move || Worker::new(cpu_only))
                    .await
                    .map_err(|_| "Could not start T3's local speech engine.")??;
                *slot = Some(worker);
            }
            let trimmed;
            let input_pcm = if pass == Pass::Whole {
                trimmed = trim_silence(pcm);
                trimmed.as_slice()
            } else {
                pcm
            };
            slot.as_mut()
                .unwrap()
                .run(&path, device, &words, input_pcm, pass)
                .await
        };
        let result = tokio::select! {
            biased;
            _ = cancellation.changed() => Err(CANCELLED.into()),
            res = tokio::time::timeout(limit, task) => res.unwrap_or_else(|_| Err("Transcription timed out. Try CPU or a shorter recording.".into())),
        };
        if local {
            if result.is_err() {
                *slot = None;
            }
            let loaded = slot.is_some() && request.model == "nano";
            self.ready.send_if_modified(|r| {
                let changed = *r != loaded;
                *r = loaded;
                changed
            });
            if let Some(worker) = slot.as_mut() {
                // A rolling recording makes many requests. Keep one idle timer.
                if let Some(old) = worker.sleeper.take() {
                    old.abort();
                }
                let used = Instant::now();
                worker.used = used;
                let weak = Arc::downgrade(&self.slot);
                let ready = self.ready.clone();
                worker.sleeper = Some(tokio::spawn(async move {
                    tokio::time::sleep(IDLE).await;
                    if let Some(slot) = weak.upgrade() {
                        let mut guard = slot.lock().await;
                        if guard.as_ref().is_some_and(|w| w.used == used) {
                            *guard = None;
                            ready.send_replace(false);
                        }
                    }
                }));
            }
        }
        let answer = result?;
        let text = answer.text.ok_or(PIPE_ERROR)?;
        let backend = answer.backend.ok_or(PIPE_ERROR)?;
        if pass != Pass::Warm && text.trim().is_empty() {
            return Err("No speech detected. Try again.".to_owned());
        }
        Ok(Transcript {
            // Window offsets refer to the unmodified recognizer output. Apply
            // vocabulary once after joining to avoid shifting word positions.
            text: if pass == Pass::Window {
                text
            } else {
                apply_spellings(text.trim(), &words)
            },
            words: answer.words,
            backend,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }
}

#[derive(Clone, Copy)]
struct Request<'a> {
    model: &'a str,
    model_path: &'a str,
    endpoint: &'a str,
    custom_model: &'a str,
    words: &'a str,
    device: &'a str,
}

/// Trim leading/trailing digital silence (> 300 ms at abs <= 80), preserving 150 ms padding.
fn trim_silence(pcm: &[i16]) -> Vec<i16> {
    const THRESH: u16 = 80;
    const MIN_TRIM: usize = 16_000 * 3 / 10; // 300 ms
    const PAD: usize = 16_000 * 15 / 100;    // 150 ms
    let Some(first) = pcm.iter().position(|s| s.unsigned_abs() > THRESH) else {
        return pcm.to_vec();
    };
    let last = pcm.iter().rposition(|s| s.unsigned_abs() > THRESH).unwrap_or(first);
    let start = if first > MIN_TRIM { first.saturating_sub(PAD) } else { 0 };
    let end = if pcm.len().saturating_sub(last + 1) > MIN_TRIM {
        (last + 1 + PAD).min(pcm.len())
    } else {
        pcm.len()
    };
    pcm[start..end].to_vec()
}

fn vocabulary(words: &str) -> Result<Vec<&str>, String> {
    if words.len() > 8192 {
        return Err("Vocabulary is too long.".into());
    }
    let mut list: Vec<_> = words
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if list.len() > 100 || list.iter().any(|s| s.len() > 128) {
        return Err("Use up to 100 short vocabulary entries.".into());
    }
    list.sort_by_key(|s| std::cmp::Reverse(s.len()));
    Ok(list)
}

// Restore only explicit dictionary spellings at word boundaries. For example,
// "tail scale" -> "Tailscale". Do not guess similar sounding words inside code.
fn apply_spellings(text: &str, terms: &[&str]) -> String {
    if terms.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut boundary = true;
    while !rest.is_empty() {
        let mut matched = false;
        if boundary {
            for term in terms {
                let mut tail = rest;
                let mut starts = true;
                for ch in term.chars().filter(|c| !c.is_whitespace()) {
                    if !starts {
                        tail = tail.trim_start_matches([' ', '\t']);
                    }
                    starts = false;
                    let Some(c) = tail.chars().next() else {
                        tail = rest;
                        break;
                    };
                    if !c.eq_ignore_ascii_case(&ch) {
                        tail = rest;
                        break;
                    }
                    tail = &tail[c.len_utf8()..];
                }
                if tail.len() == rest.len()
                    || tail.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                {
                    continue;
                }
                out.push_str(term);
                rest = tail;
                boundary = false;
                matched = true;
                break;
            }
        }
        if !matched {
            let c = rest.chars().next().unwrap();
            boundary = !c.is_alphanumeric() && c != '_';
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn voice_transcribe(
    engine: State<'_, VoiceEngine>,
    recording: State<'_, VoiceAudio>,
    model: String,
    model_path: String,
    endpoint: String,
    custom_model: String,
    words: String,
    device: String,
) -> Result<Transcript, String> {
    let (pcm, background) = recording.take_for_transcription()?;
    let request = Request {
        model: &model,
        model_path: &model_path,
        endpoint: &endpoint,
        custom_model: &custom_model,
        words: &words,
        device: &device,
    };
    match background {
        Some(job) => job.finish(&pcm, request).await,
        None => engine.recognize(&pcm, request).await,
    }
}

#[tauri::command]
pub async fn voice_unload(engine: State<'_, VoiceEngine>) -> Result<(), String> {
    engine.interrupt();
    let mut slot = engine.slot.lock().await;
    *slot = None;
    engine.ready.send_replace(false);
    Ok(())
}

#[tauri::command]
pub async fn voice_cancel(
    engine: State<'_, VoiceEngine>,
    recording: State<'_, VoiceAudio>,
) -> Result<(), String> {
    engine.interrupt();
    crate::voice_audio::release_capture(recording).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[tokio::test]
    #[ignore = "requires T3 Code, a verified Nano GGUF and PULSE_TEST_PCM (16 kHz mono s16le)"]
    async fn desktop_nano() {
        let raw = std::fs::read(std::env::var_os("PULSE_TEST_PCM").unwrap()).unwrap();
        let pcm: Vec<_> = raw.chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect();
        let engine = VoiceEngine::default();
        for _ in 0..2 {
            let result = engine.recognize(&pcm, Request {
                model: "nano", model_path: "", endpoint: "", custom_model: "",
                words: "", device: "cpu",
            }).await.unwrap();
            println!("Nano {} ms on {}", result.elapsed_ms, result.backend);
            let expected = std::env::var("PULSE_TEST_EXPECT").unwrap_or_else(|_| "test".into());
            assert!(result.text.to_lowercase().contains(&expected.to_lowercase()));
        }
    }

    // End-to-end smoke on the Windows host. Speech is generated in memory
    // with SAPI. No microphone, desktop focus, clipboard or server required.
    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires Windows, T3 Desktop and the installed local GGUFs"]
    async fn windows_local_models() {
        let script = r#"
          $ErrorActionPreference='Stop'
          Add-Type -AssemblyName System.Speech
          $s=New-Object System.Speech.Synthesis.SpeechSynthesizer
          $m=New-Object IO.MemoryStream
          $s.SetOutputToAudioStream($m,[System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(16000,16,1))
          $s.Speak('Open T three Code, enable Tailscale, then run the test suite in PowerShell.')
          $s.Dispose()
          $a=$m.ToArray()
          [Console]::OpenStandardOutput().Write($a,0,$a.Length)
        "#;
        let audio = Command::new("powershell.exe")
            .args(["-NonInteractive", "-NoProfile", "-Command", script])
            .creation_flags(0x08000000)
            .output()
            .await
            .unwrap();
        assert!(audio.status.success() && audio.stdout.len() > 32000);
        let pcm = audio
            .stdout
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        let engine = VoiceEngine::default();
        let mut count = 0;
        for item in voice_models::list_models()
            .into_iter()
            .filter(|m| m.installed)
        {
            let id = item.id.as_str();
            let path = voice_models::resolve_model(id, "").unwrap();
            for mode in [id, "gguf"] {
                let result = engine
                    .recognize(
                        &pcm,
                        Request {
                            model: mode,
                            model_path: path.to_str().unwrap(),
                            endpoint: "",
                            custom_model: "",
                            words: "T3 Code, Tailscale, PowerShell",
                            device: "cpu",
                        },
                    )
                    .await
                    .unwrap();
                println!(
                    "{id} {mode} {} ms {} {:?}",
                    result.elapsed_ms, result.backend, result.text
                );
                assert!(result.text.to_lowercase().contains("test"));
            }
            count += 1;
        }
        assert!(count >= 2, "install at least two comparison models first");
    }

    #[test]
    fn exact_terms_across_word_breaks() {
        let terms = vocabulary("T3 Code, T3\nTypeScript, GitHub, Rust, C++").unwrap();
        assert_eq!(
            apply_spellings(
                "T3 code, type script, git hub. RUST rusted, _rust, C++!",
                &terms
            ),
            "T3 Code, TypeScript, GitHub. Rust rusted, _rust, C++!"
        );
        assert_eq!(
            apply_spellings("t3code, не-тест, type scripts, trust.", &terms),
            "T3 Code, не-тест, type scripts, trust."
        );
        assert!(vocabulary(&"x,".repeat(101)).is_err());
    }
    #[tokio::test]
    async fn silent_audio_never_transcribed() {
        assert!(VoiceEngine::default()
            .recognize(
                &[0; 16000],
                Request {
                    model: "custom",
                    model_path: "",
                    endpoint: "",
                    custom_model: "",
                    words: "",
                    device: "auto"
                }
            )
            .await
            .unwrap_err()
            .contains("No speech"));
    }
}
