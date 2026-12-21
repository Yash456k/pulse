//! Native GGUF speech models: the pinned catalogue, discovery of copies already
//! on this PC, sha256 verification, and atomic cancellable downloads.
//!
//! Search order for a catalogue file (exact filename, exact size):
//! 1. `%LOCALAPPDATA%\Pulse\models` (Pulse's own folder, the only one written)
//! 2. `%USERPROFILE%\.t3\userdata\speech\models` (T3 Code, read only)
//! 3. `%APPDATA%\com.pais.handy\models` (Handy, read only)
//!
//! A file is only used once its sha256 matches the pinned digest. Verified
//! identities (path, size, mtime) are cached in memory and in a small
//! `<filename>.verified` marker inside Pulse's own folder, so a 2 GB file is
//! hashed once, not on every transcription.
//!
//! Downloads stream into `<filename>.part` in Pulse's folder, resume with HTTP
//! Range after network failures, are verified against the pinned size and
//! sha256, and only then renamed into place. An explicit cancel or a bad
//! checksum deletes the `.part`; nothing ever overwrites a verified model.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tokio::sync::watch;

/// Progress event: `{ id, received, total }`.
pub const EVT_VOICE_DOWNLOAD: &str = "voice:download";

const USER_AGENT: &str = concat!("Pulse/", env!("CARGO_PKG_VERSION"));
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Time allowed for response headers, and for each body chunk after that.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Consecutive attempts that receive no new bytes before giving up.
const DOWNLOAD_ATTEMPTS: u32 = 3;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
const HASH_BUFFER: usize = 1 << 20;
/// Smallest plausible GGUF file (magic + version + counts).
const GGUF_MIN_BYTES: u64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// Stable id used by the frontend.
    pub id: &'static str,
    pub name: &'static str,
    /// Hugging Face repository.
    pub repo: &'static str,
    /// Pinned commit.
    pub revision: &'static str,
    pub filename: &'static str,
    pub bytes: u64,
    /// Lowercase hex sha256 of the whole file.
    pub sha256: &'static str,
}

/// Pinned to t3code `apps/server/src/speech/catalog.json` (@handy-computer/models 0.5.0).
/// Order is the UI order.
pub const CATALOG: [ModelSpec; 4] = [
    ModelSpec {
        id: "parakeet",
        name: "Parakeet Unified EN 0.6B Q8",
        repo: "handy-computer/parakeet-unified-en-0.6b-gguf",
        revision: "7e948f21b7bdbac698d3318db9d350f1096f3b6c",
        filename: "parakeet-unified-en-0.6b-Q8_0.gguf",
        bytes: 731_357_568,
        sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
    },
    ModelSpec {
        id: "cohere",
        name: "Cohere Transcribe 2.0 Q8",
        repo: "handy-computer/cohere-transcribe-2.0-gguf",
        revision: "c5ee570b152bafdede71a08da15a10526d889209",
        filename: "cohere-transcribe-2.0-Q8_0.gguf",
        bytes: 2_352_361_856,
        sha256: "5541edf296d1c2eac72aa299d653ad750dc1161c8986e1a3df560c3f1507d9ca",
    },
    ModelSpec {
        id: "nano",
        name: "Cohere Transcribe 2.0 Nano Q8",
        repo: "handy-computer/cohere-transcribe-2.0-nano-gguf",
        revision: "e964315c3683c5c767418452ccce0819f455ac11",
        filename: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        bytes: 527_797_280,
        sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
    },
    ModelSpec {
        id: "qwen",
        name: "Qwen3-ASR-1.7B Q8",
        repo: "handy-computer/Qwen3-ASR-1.7B-gguf",
        revision: "92282af1610a2db19d66f2bef1e260f5deca782d",
        filename: "Qwen3-ASR-1.7B-Q8_0.gguf",
        bytes: 2_185_030_624,
        sha256: "9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7",
    },
];

/// Catalogue entry for a model id.
pub fn spec(id: &str) -> Option<&'static ModelSpec> {
    CATALOG.iter().find(|m| m.id == id)
}

/// Pinned Hugging Face URL for a catalogue entry.
pub fn download_url(spec: &ModelSpec) -> String {
    format!("https://huggingface.co/{}/resolve/{}/{}", spec.repo, spec.revision, spec.filename)
}

// ------------------------------------------------------------------ folders

/// `%LOCALAPPDATA%\Pulse\models`: the only folder Pulse writes models to.
pub fn models_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|b| b.data_local_dir().join("Pulse").join("models"))
}

/// Every folder searched for catalogue files, in priority order.
pub fn search_dirs() -> Vec<PathBuf> {
    let Some(base) = directories::BaseDirs::new() else { return Vec::new() };
    vec![
        base.data_local_dir().join("Pulse").join("models"),
        // Read-only cache from pre-release builds. Never inherit server settings here.
        base.data_local_dir().join("T3 Pulse").join("models"),
        base.home_dir().join(".t3").join("userdata").join("speech").join("models"),
        // Roaming AppData on Windows (Tauri's app data dir for Handy).
        base.data_dir().join("com.pais.handy").join("models"),
    ]
}

fn part_path(own: &Path, spec: &ModelSpec) -> PathBuf {
    own.join(format!("{}.part", spec.filename))
}

fn marker_path(own: &Path, spec: &ModelSpec) -> PathBuf {
    own.join(format!("{}.verified", spec.filename))
}

// ------------------------------------------------------------------ identity + verification cache

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileIdentity {
    size: u64,
    modified_ns: u128,
}

/// Size and mtime of a regular file (symlinks followed).
fn identity(path: &Path) -> Option<FileIdentity> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified_ns = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    Some(FileIdentity { size: meta.len(), modified_ns })
}

type IdentityCache = Mutex<HashMap<PathBuf, (FileIdentity, &'static str)>>;

/// Paths whose current identity hashed to the pinned digest.
fn verified_cache() -> &'static IdentityCache {
    static CACHE: OnceLock<IdentityCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Paths whose current identity failed the digest, so listings stop calling them installed.
fn corrupt_cache() -> &'static IdentityCache {
    static CACHE: OnceLock<IdentityCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn cache_has(cache: &IdentityCache, path: &Path, ident: &FileIdentity, sha: &str) -> bool {
    let map = cache.lock().unwrap_or_else(|e| e.into_inner());
    map.get(path).is_some_and(|(i, s)| i == ident && *s == sha)
}

fn cache_put(cache: &IdentityCache, path: &Path, ident: FileIdentity, sha: &'static str) {
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_path_buf(), (ident, sha));
}

fn read_marker(own: &Path, spec: &ModelSpec) -> Option<(String, FileIdentity)> {
    let text = fs::read_to_string(marker_path(own, spec)).ok()?;
    let mut lines = text.lines();
    if lines.next()? != "v1" || lines.next()? != spec.sha256 {
        return None;
    }
    let size = lines.next()?.parse().ok()?;
    let modified_ns = lines.next()?.parse().ok()?;
    let path = lines.next()?.to_string();
    Some((path, FileIdentity { size, modified_ns }))
}

/// Best effort: a missing marker only costs one more hash later.
fn write_marker(own: &Path, spec: &ModelSpec, path: &Path, ident: &FileIdentity) {
    if fs::create_dir_all(own).is_err() {
        return;
    }
    let body = format!("v1\n{}\n{}\n{}\n{}\n", spec.sha256, ident.size, ident.modified_ns, path.to_string_lossy());
    let tmp = own.join(format!(".{}.verified.tmp-{}", spec.filename, uuid::Uuid::new_v4().simple()));
    let ok = fs::write(&tmp, body).is_ok() && fs::rename(&tmp, marker_path(own, spec)).is_ok();
    if !ok {
        let _ = fs::remove_file(&tmp);
    }
}

fn record_verified(own: Option<&Path>, spec: &'static ModelSpec, path: &Path, ident: FileIdentity) {
    if let Some(own) = own {
        write_marker(own, spec, path, &ident);
    }
    cache_put(verified_cache(), path, ident, spec.sha256);
}

/// True when `path` was already verified at its current identity (no hashing).
fn known_verified(spec: &'static ModelSpec, path: &Path, own: Option<&Path>) -> bool {
    let Some(ident) = identity(path) else { return false };
    if ident.size != spec.bytes {
        return false;
    }
    if cache_has(verified_cache(), path, &ident, spec.sha256) {
        return true;
    }
    let from_marker = own
        .and_then(|own| read_marker(own, spec))
        .is_some_and(|(p, i)| p == path.to_string_lossy() && i == ident);
    if from_marker {
        cache_put(verified_cache(), path, ident, spec.sha256);
    }
    from_marker
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Match,
    Mismatch,
    Cancelled,
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Streams the file through sha256; checks size first so a wrong file costs nothing.
fn verify_file(path: &Path, bytes: u64, sha256: &str, cancel: Option<&AtomicBool>) -> Result<Verdict, String> {
    let mut file = File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let len = file.metadata().map_err(|e| format!("Could not read {}: {e}", path.display()))?.len();
    if len != bytes {
        return Ok(Verdict::Mismatch);
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUFFER];
    let mut total = 0u64;
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Ok(Verdict::Cancelled);
        }
        let n = file.read(&mut buf).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    if total != bytes {
        return Ok(Verdict::Mismatch);
    }
    Ok(if to_hex(&hasher.finalize()).eq_ignore_ascii_case(sha256) { Verdict::Match } else { Verdict::Mismatch })
}

/// Files named like the catalogue entry, with its exact size, not known corrupt.
fn candidates(spec: &ModelSpec, dirs: &[PathBuf]) -> Vec<(PathBuf, FileIdentity)> {
    dirs.iter()
        .map(|d| d.join(spec.filename))
        .filter_map(|p| identity(&p).map(|i| (p, i)))
        .filter(|(p, i)| i.size == spec.bytes && !cache_has(corrupt_cache(), p, i, spec.sha256))
        .collect()
}

/// First candidate whose sha256 matches, hashing only files not verified before.
/// Returns `Ok(None)` when no copy matches, `Err("canceled")` when cancelled.
fn find_verified(
    spec: &'static ModelSpec,
    dirs: &[PathBuf],
    own: Option<&Path>,
    cancel: Option<&AtomicBool>,
) -> Result<Option<PathBuf>, String> {
    for (path, ident) in candidates(spec, dirs) {
        if known_verified(spec, &path, own) {
            return Ok(Some(path));
        }
        match verify_file(&path, spec.bytes, spec.sha256, cancel) {
            Ok(Verdict::Match) => {
                // Record the identity seen before hashing; a file replaced mid-hash is re-hashed next time.
                if identity(&path).as_ref() == Some(&ident) {
                    record_verified(own, spec, &path, ident);
                }
                return Ok(Some(path));
            }
            Ok(Verdict::Mismatch) => cache_put(corrupt_cache(), &path, ident, spec.sha256),
            Ok(Verdict::Cancelled) => return Err(CANCELED.into()),
            // Unreadable (locked, permissions): try the next location.
            Err(_) => {}
        }
    }
    Ok(None)
}

const CANCELED: &str = "Download canceled.";

// ------------------------------------------------------------------ listing + resolution

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceModelInfo {
    pub id: String,
    pub name: String,
    pub bytes: u64,
    pub installed: bool,
}

fn list_in(dirs: &[PathBuf]) -> Vec<VoiceModelInfo> {
    CATALOG
        .iter()
        .map(|m| VoiceModelInfo {
            id: m.id.into(),
            name: m.name.into(),
            bytes: m.bytes,
            installed: !candidates(m, dirs).is_empty(),
        })
        .collect()
}

/// Catalogue in UI order. Cheap: `installed` means a file with the pinned name
/// and size exists and has not failed verification; the digest itself is
/// checked by `resolve_model` (once per file identity) and by downloads.
pub fn list_models() -> Vec<VoiceModelInfo> {
    list_in(&search_dirs())
}

/// Path the native engine should load.
///
/// - catalogue id (`parakeet`, `cohere`, `nano`, `qwen`): first verified copy
///   in [`search_dirs`]. May hash a large file the first time it sees it
///   (seconds), so call it from a blocking context (`spawn_blocking`).
/// - `gguf`: `model_path` validated as an absolute local `.gguf` file with the
///   GGUF magic. Surrounding whitespace and quotes ("Copy as path") are removed.
pub fn resolve_model(id: &str, model_path: &str) -> Result<PathBuf, String> {
    match id {
        "gguf" => validate_gguf_path(model_path),
        "custom" => Err("The custom endpoint does not use a local model file.".into()),
        _ => {
            let spec = spec(id).ok_or_else(|| format!("Unknown voice model \"{id}\"."))?;
            let own = models_dir();
            resolve_in(spec, &search_dirs(), own.as_deref())
        }
    }
}

fn resolve_in(spec: &'static ModelSpec, dirs: &[PathBuf], own: Option<&Path>) -> Result<PathBuf, String> {
    let had_candidates = !candidates(spec, dirs).is_empty();
    match find_verified(spec, dirs, own, None)? {
        Some(path) => Ok(path),
        None if had_candidates => {
            Err(format!("{} failed its checksum. Download it again in Settings > Voice.", spec.name))
        }
        None => Err(format!("{} is not installed. Download it in Settings > Voice.", spec.name)),
    }
}

/// Validates a user-chosen GGUF file path.
pub fn validate_gguf_path(raw: &str) -> Result<PathBuf, String> {
    let mut s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s = s[1..s.len() - 1].trim();
    }
    if s.is_empty() {
        return Err("Choose a GGUF model file first.".into());
    }
    // UNC and device paths: opening them can reach other machines.
    if s.starts_with("\\\\") || s.starts_with("//") {
        return Err("Network paths are not supported. Use a .gguf file on this PC.".into());
    }
    let path = PathBuf::from(s);
    if !path.is_absolute() {
        return Err("Use the full path to the .gguf file.".into());
    }
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) {
        return Err("The model file must end in .gguf.".into());
    }
    let meta = fs::metadata(&path).map_err(|_| format!("Model file not found: {s}"))?;
    if !meta.is_file() {
        return Err(format!("Not a file: {s}"));
    }
    if meta.len() < GGUF_MIN_BYTES {
        return Err("That file is too small to be a GGUF model.".into());
    }
    let mut magic = [0u8; 4];
    File::open(&path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map_err(|e| format!("Could not read the model file: {e}"))?;
    if &magic != b"GGUF" {
        return Err("That file is not a GGUF model.".into());
    }
    Ok(path)
}

// ------------------------------------------------------------------ cancellation + registry

#[derive(Clone)]
struct Cancel {
    flag: Arc<AtomicBool>,
    tx: Arc<watch::Sender<bool>>,
}

impl Cancel {
    fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { flag: Arc::new(AtomicBool::new(false)), tx: Arc::new(tx) }
    }

    fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.tx.send_replace(true);
    }

    fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Resolves once cancelled.
    async fn wait(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|c| *c).await;
    }
}

fn active() -> &'static Mutex<HashMap<String, Cancel>> {
    static ACTIVE: OnceLock<Mutex<HashMap<String, Cancel>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

/// Registry entry for one in-flight download; removed on drop.
struct ActiveDownload {
    id: String,
    cancel: Cancel,
}

impl Drop for ActiveDownload {
    fn drop(&mut self) {
        let mut map = active().lock().unwrap_or_else(|e| e.into_inner());
        if map.get(&self.id).is_some_and(|c| Arc::ptr_eq(&c.flag, &self.cancel.flag)) {
            map.remove(&self.id);
        }
    }
}

fn register(id: &str) -> Result<ActiveDownload, String> {
    let mut map = active().lock().unwrap_or_else(|e| e.into_inner());
    if map.contains_key(id) {
        return Err("This model is already downloading.".into());
    }
    let cancel = Cancel::new();
    map.insert(id.to_string(), cancel.clone());
    Ok(ActiveDownload { id: id.to_string(), cancel })
}

/// True while a download for `id` is running.
#[cfg(test)]
pub fn is_downloading(id: &str) -> bool {
    active().lock().unwrap_or_else(|e| e.into_inner()).contains_key(id)
}

/// Stops a running download (its `.part` is deleted and `download` returns
/// `Err("Download canceled.")`). With nothing running, deletes a leftover
/// `.part` from an interrupted download instead. Returns true if one was running.
pub fn cancel_download(id: &str) -> bool {
    if let Some(c) = active().lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        c.cancel();
        return true;
    }
    if let (Some(spec), Some(own)) = (spec(id), models_dir()) {
        let _ = fs::remove_file(part_path(&own, spec));
    }
    false
}

// ------------------------------------------------------------------ downloads

fn allowed_download_url(url: &url::Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    let host = host.to_ascii_lowercase();
    ["huggingface.co", "hf.co"].iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

fn download_client(https_only: bool) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(USER_AGENT)
        .https_only(https_only)
        // Hugging Face redirects LFS files to its CDN; follow only to its own hosts over https.
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("too many redirects")
            } else if allowed_download_url(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("redirected to an unexpected host")
            }
        }))
        .build()
        .map_err(|e| format!("Could not start the download: {e}"))
}

/// Downloads a catalogue model into Pulse's models folder with the same code
/// the app uses (no Tauri app needed). Returns immediately when a verified
/// copy already exists in any searched folder.
#[cfg(test)]
#[allow(dead_code)]
pub async fn download(id: &str) -> Result<(), String> {
    download_with(id, |_, _| {}).await
}

/// [`download`] with progress callbacks `(received, total)`, throttled to ~5/s
/// plus the first and last.
pub async fn download_with<F>(id: &str, mut on_progress: F) -> Result<(), String>
where
    F: FnMut(u64, u64) + Send,
{
    let spec = spec(id).ok_or_else(|| format!("Unknown voice model \"{id}\"."))?;
    let own = models_dir().ok_or("Could not find the local app data folder.")?;
    let entry = register(id)?;
    let client = download_client(true)?;
    let url = download_url(spec);
    download_core(&client, &url, spec, &own, &search_dirs(), &entry.cancel, &mut on_progress).await.map(|_| ())
}

enum FetchError {
    Cancelled,
    /// Transport trouble; the `.part` is kept and the attempt retried.
    Retry(String),
    /// Bad response; retried no further. `discard` deletes the `.part`.
    Fatal { message: String, discard: bool },
}

fn fatal(message: impl Into<String>, discard: bool) -> FetchError {
    FetchError::Fatal { message: message.into(), discard }
}

/// Parses `bytes start-end/total`.
fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.trim().parse().ok()?, end.trim().parse().ok()?, total.trim().parse().ok()?))
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

async fn hash_in_background(path: PathBuf, spec: &'static ModelSpec, cancel: &Cancel) -> Result<Verdict, String> {
    let flag = cancel.flag.clone();
    tokio::task::spawn_blocking(move || verify_file(&path, spec.bytes, spec.sha256, Some(&*flag)))
        .await
        .map_err(|e| format!("Verification failed: {e}"))?
}

async fn download_core<F>(
    client: &reqwest::Client,
    url: &str,
    spec: &'static ModelSpec,
    own: &Path,
    dirs: &[PathBuf],
    cancel: &Cancel,
    on_progress: &mut F,
) -> Result<PathBuf, String>
where
    F: FnMut(u64, u64) + Send,
{
    // A verified copy anywhere (ours, T3 Code's, Handy's) means nothing to download.
    let existing = {
        let (dirs, own_dir, flag) = (dirs.to_vec(), own.to_path_buf(), cancel.flag.clone());
        tokio::task::spawn_blocking(move || find_verified(spec, &dirs, Some(own_dir.as_path()), Some(&*flag)))
            .await
            .map_err(|e| format!("Could not check installed models: {e}"))??
    };
    if let Some(path) = existing {
        on_progress(spec.bytes, spec.bytes);
        return Ok(path);
    }

    fs::create_dir_all(own).map_err(|e| format!("Could not create {}: {e}", own.display()))?;
    let part = part_path(own, spec);
    let final_path = own.join(spec.filename);
    let discard = |part: &Path| {
        let _ = fs::remove_file(part);
    };

    let mut failures = 0u32;
    loop {
        if cancel.is_cancelled() {
            discard(&part);
            return Err(CANCELED.into());
        }
        let mut offset = file_len(&part);
        if offset > spec.bytes {
            discard(&part);
            offset = 0;
        }
        on_progress(offset, spec.bytes);
        if offset == spec.bytes {
            break;
        }
        match fetch_into(client, url, spec, &part, offset, cancel, on_progress).await {
            Ok(()) => break,
            Err(FetchError::Cancelled) => {
                discard(&part);
                return Err(CANCELED.into());
            }
            Err(FetchError::Fatal { message, discard: drop_part }) => {
                if drop_part {
                    discard(&part);
                }
                return Err(message);
            }
            Err(FetchError::Retry(message)) => {
                failures = if file_len(&part) > offset { 0 } else { failures + 1 };
                if failures >= DOWNLOAD_ATTEMPTS {
                    // The .part stays so the next attempt resumes.
                    return Err(message);
                }
                let backoff = Duration::from_millis(750 * u64::from(failures.max(1)));
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    _ = cancel.wait() => {}
                }
            }
        }
    }

    match hash_in_background(part.clone(), spec, cancel).await {
        Ok(Verdict::Match) => {}
        Ok(Verdict::Cancelled) => {
            discard(&part);
            return Err(CANCELED.into());
        }
        Ok(Verdict::Mismatch) => {
            discard(&part);
            return Err(format!("{} failed its checksum after downloading. Try again.", spec.name));
        }
        Err(e) => return Err(e),
    }
    fs::rename(&part, &final_path).map_err(|e| format!("Could not install {}: {e}", spec.filename))?;
    if let Some(ident) = identity(&final_path) {
        record_verified(Some(own), spec, &final_path, ident);
    }
    on_progress(spec.bytes, spec.bytes);
    Ok(final_path)
}

/// One HTTP attempt appending to (or restarting) `part`. `Ok` only when the
/// file holds exactly `spec.bytes` bytes, synced to disk.
async fn fetch_into<F>(
    client: &reqwest::Client,
    url: &str,
    spec: &ModelSpec,
    part: &Path,
    offset: u64,
    cancel: &Cancel,
    on_progress: &mut F,
) -> Result<(), FetchError>
where
    F: FnMut(u64, u64) + Send,
{
    let total = spec.bytes;
    let mut request = client.get(url);
    if offset > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={offset}-"));
    }
    let response = tokio::select! {
        r = tokio::time::timeout(STALL_TIMEOUT, request.send()) => r,
        _ = cancel.wait() => return Err(FetchError::Cancelled),
    };
    let response = match response {
        Err(_) => return Err(FetchError::Retry("Hugging Face did not respond. Check your connection.".into())),
        Ok(Err(e)) => return Err(FetchError::Retry(format!("Download failed: {e}"))),
        Ok(Ok(r)) => r,
    };

    let status = response.status().as_u16();
    let (mut file, mut written) = match status {
        206 if offset > 0 => {
            let range = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range);
            if range != Some((offset, total - 1, total)) {
                return Err(fatal("Hugging Face sent an unexpected byte range. Try again.", true));
            }
            let file = OpenOptions::new()
                .append(true)
                .open(part)
                .map_err(|e| fatal(format!("Could not write the model file: {e}"), false))?;
            (file, offset)
        }
        200 => {
            if response.content_length().is_some_and(|len| len != total) {
                return Err(fatal("Hugging Face sent a file of the wrong size.", true));
            }
            let file = File::create(part).map_err(|e| fatal(format!("Could not write the model file: {e}"), false))?;
            (file, 0)
        }
        // The partial file no longer fits the remote one; start over.
        416 => {
            let _ = fs::remove_file(part);
            return Err(FetchError::Retry("Restarting the download.".into()));
        }
        408 | 429 | 500..=599 => return Err(FetchError::Retry(format!("Hugging Face returned HTTP {status}."))),
        _ => return Err(fatal(format!("Hugging Face returned HTTP {status}."), false)),
    };

    let mut stream = response.bytes_stream();
    let mut last_emit: Option<Instant> = None;
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.wait() => return Err(FetchError::Cancelled),
            n = tokio::time::timeout(STALL_TIMEOUT, stream.next()) => n,
        };
        let chunk = match next {
            Err(_) => return Err(FetchError::Retry("The download stalled.".into())),
            Ok(None) => break,
            Ok(Some(Err(e))) => return Err(FetchError::Retry(format!("Download interrupted: {e}"))),
            Ok(Some(Ok(chunk))) => chunk,
        };
        if written + chunk.len() as u64 > total {
            return Err(fatal("Hugging Face sent more bytes than expected.", true));
        }
        file.write_all(&chunk).map_err(|e| fatal(format!("Could not write the model file: {e}"), false))?;
        written += chunk.len() as u64;
        if last_emit.map_or(true, |t| t.elapsed() >= PROGRESS_INTERVAL) || written == total {
            last_emit = Some(Instant::now());
            on_progress(written, total);
        }
    }
    if written != total {
        return Err(FetchError::Retry("The connection closed before the download finished.".into()));
    }
    file.sync_all().map_err(|e| fatal(format!("Could not write the model file: {e}"), false))?;
    Ok(())
}

// ------------------------------------------------------------------ Tauri commands

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceDownloadProgress {
    pub id: String,
    pub received: u64,
    pub total: u64,
}

/// `invoke("voice_models")` → `{id,name,bytes,installed}[]` in UI order.
#[tauri::command]
pub async fn voice_models() -> Vec<VoiceModelInfo> {
    tokio::task::spawn_blocking(list_models).await.unwrap_or_else(|_| list_in(&[]))
}

/// `invoke("voice_download", {id})`; emits `voice:download` `{id,received,total}`.
#[tauri::command]
pub async fn voice_download(app: AppHandle, id: String) -> Result<(), String> {
    let event_id = id.clone();
    download_with(&id, move |received, total| {
        let _ = app.emit(EVT_VOICE_DOWNLOAD, VoiceDownloadProgress { id: event_id.clone(), received, total });
    })
    .await
}

/// `invoke("voice_cancel_download", {id})`.
#[tauri::command]
pub fn voice_cancel_download(id: String) {
    cancel_download(&id);
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pulse-voice-test-{name}-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sha_hex(data: &[u8]) -> String {
        to_hex(&Sha256::digest(data))
    }

    /// Synthetic catalogue entry for `data` (leaked: tests only).
    fn fake_spec(data: &[u8]) -> &'static ModelSpec {
        let id: &'static str = Box::leak(format!("fake-{}", uuid::Uuid::new_v4().simple()).into_boxed_str());
        let filename: &'static str = Box::leak(format!("{id}.gguf").into_boxed_str());
        let sha256: &'static str = Box::leak(sha_hex(data).into_boxed_str());
        Box::leak(Box::new(ModelSpec {
            id,
            name: "Fake",
            repo: "test/fake",
            revision: "0000000000000000000000000000000000000000",
            filename,
            bytes: data.len() as u64,
            sha256,
        }))
    }

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn catalogue_matches_contract() {
        let ids: Vec<_> = CATALOG.iter().map(|m| m.id).collect();
        assert_eq!(ids, ["parakeet", "cohere", "nano", "qwen"]);
        for m in CATALOG {
            assert_eq!(m.sha256.len(), 64);
            assert!(m.sha256.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert_eq!(m.revision.len(), 40);
            assert!(m.filename.ends_with("-Q8_0.gguf"));
            assert!(m.repo.starts_with("handy-computer/"));
            assert!(m.bytes > 100_000_000);
        }
        assert_eq!(
            download_url(spec("nano").unwrap()),
            "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf"
        );
        assert!(spec("custom").is_none() && spec("gguf").is_none());
    }

    #[test]
    fn listing_shape_is_camel_case_in_order() {
        let list = list_in(&[]);
        assert_eq!(list.len(), 4);
        assert!(list.iter().all(|m| !m.installed));
        assert_eq!(
            serde_json::to_value(&list[0]).unwrap(),
            serde_json::json!({"id":"parakeet","name":"Parakeet Unified EN 0.6B Q8","bytes":731357568u64,"installed":false})
        );
        let p = VoiceDownloadProgress { id: "nano".into(), received: 1, total: 2 };
        assert_eq!(serde_json::to_value(p).unwrap(), serde_json::json!({"id":"nano","received":1,"total":2}));
    }

    #[test]
    fn redirect_hosts_are_limited_to_hugging_face_https() {
        let ok = |u: &str| allowed_download_url(&url::Url::parse(u).unwrap());
        assert!(ok("https://huggingface.co/x"));
        assert!(ok("https://cdn-lfs.huggingface.co/x"));
        assert!(ok("https://cas-bridge.xethub.hf.co/x"));
        assert!(!ok("http://huggingface.co/x"));
        assert!(!ok("https://huggingface.co.evil.com/x"));
        assert!(!ok("https://evilhuggingface.co/x"));
        assert!(!ok("https://127.0.0.1/x"));
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range("bytes 10-99/100"), Some((10, 99, 100)));
        assert_eq!(parse_content_range("bytes */100"), None);
        assert_eq!(parse_content_range("items 1-2/3"), None);
    }

    #[test]
    fn gguf_path_validation() {
        let dir = tmp_dir("gguf");
        let good = dir.join("My Model.GGUF");
        let mut body = b"GGUF".to_vec();
        body.extend_from_slice(&[0u8; 60]);
        fs::write(&good, &body).unwrap();
        let bad_magic = dir.join("bad.gguf");
        fs::write(&bad_magic, [0u8; 64]).unwrap();
        let tiny = dir.join("tiny.gguf");
        fs::write(&tiny, b"GGUF").unwrap();
        let wrong_ext = dir.join("model.bin");
        fs::write(&wrong_ext, &body).unwrap();

        let g = good.to_string_lossy().to_string();
        assert_eq!(validate_gguf_path(&g).unwrap(), good);
        assert_eq!(validate_gguf_path(&format!("  \"{g}\" \n")).unwrap(), good);
        assert!(validate_gguf_path("").unwrap_err().contains("Choose"));
        assert!(validate_gguf_path("model.gguf").unwrap_err().contains("full path"));
        assert!(validate_gguf_path(r"\\server\share\m.gguf").unwrap_err().contains("Network"));
        assert!(validate_gguf_path("//server/share/m.gguf").unwrap_err().contains("Network"));
        assert!(validate_gguf_path(&bad_magic.to_string_lossy()).unwrap_err().contains("not a GGUF"));
        assert!(validate_gguf_path(&tiny.to_string_lossy()).unwrap_err().contains("too small"));
        assert!(validate_gguf_path(&wrong_ext.to_string_lossy()).unwrap_err().contains(".gguf"));
        assert!(validate_gguf_path(&dir.join("missing.gguf").to_string_lossy()).unwrap_err().contains("not found"));
        assert!(validate_gguf_path(&dir.to_string_lossy()).is_err());
        assert_eq!(resolve_model("gguf", &g).unwrap(), good);
        assert!(resolve_model("custom", "").is_err());
        assert!(resolve_model("whisper", "").unwrap_err().contains("Unknown"));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn finds_and_remembers_verified_copies_without_writing_elsewhere() {
        let body = data(4096);
        let spec = fake_spec(&body);
        let (own, t3, handy) = (tmp_dir("own"), tmp_dir("t3"), tmp_dir("handy"));
        let dirs = vec![own.clone(), t3.clone(), handy.clone()];

        assert!(candidates(spec, &dirs).is_empty());
        assert!(resolve_in(spec, &dirs, Some(&own)).unwrap_err().contains("not installed"));

        // Same size, wrong bytes in T3's folder; the real file in Handy's.
        let mut wrong = body.clone();
        wrong[0] ^= 0xff;
        fs::write(t3.join(spec.filename), &wrong).unwrap();
        fs::write(handy.join(spec.filename), &body).unwrap();
        assert_eq!(candidates(spec, &dirs).len(), 2);

        let found = resolve_in(spec, &dirs, Some(&own)).unwrap();
        assert_eq!(found, handy.join(spec.filename));
        // The corrupt copy is no longer offered; the marker lives only in our folder.
        assert_eq!(candidates(spec, &dirs).len(), 1);
        assert!(marker_path(&own, spec).exists());
        assert_eq!(fs::read_dir(&handy).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&t3).unwrap().count(), 1);

        // Marker is honoured without the memory cache.
        verified_cache().lock().unwrap().remove(&found);
        assert!(known_verified(spec, &found, Some(&own)));

        // A same-size replacement with other bytes is re-hashed and rejected.
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&found, &wrong).unwrap();
        assert!(!known_verified(spec, &found, Some(&own)));
        assert!(resolve_in(spec, &dirs, Some(&own)).unwrap_err().contains("checksum"));
        for d in dirs {
            fs::remove_dir_all(d).ok();
        }
    }

    #[test]
    fn registry_rejects_duplicates_and_cleans_up() {
        let id = format!("reg-{}", uuid::Uuid::new_v4().simple());
        let first = register(&id).unwrap();
        assert!(is_downloading(&id));
        assert!(register(&id).is_err());
        assert!(cancel_download(&id));
        assert!(first.cancel.is_cancelled());
        drop(first);
        assert!(!is_downloading(&id));
        assert!(register(&id).is_ok());
    }

    // --------------------------------------------------------- loopback mock server

    #[derive(Clone)]
    enum Mode {
        /// Serve the body, honouring Range.
        Full(Vec<u8>),
        /// 200 with all bytes but a lying Content-Length.
        WrongLength(Vec<u8>),
        /// Send the first `n` bytes then hold the connection open.
        Stall(Vec<u8>, usize),
    }

    async fn read_head(sock: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            if sock.read(&mut byte).await.unwrap_or(0) == 0 {
                break;
            }
            buf.push(byte[0]);
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    fn range_start(head: &str) -> Option<u64> {
        head.lines()
            .find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_string))
            .and_then(|r| r.trim_end_matches('-').trim().parse().ok())
    }

    /// Returns the URL and a log of Range starts seen.
    async fn serve(mode: Mode) -> (String, Arc<Mutex<Vec<Option<u64>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/model.gguf", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let mode = mode.clone();
                let seen = seen.clone();
                tokio::spawn(async move {
                    let head = read_head(&mut sock).await;
                    let start = range_start(&head);
                    seen.lock().unwrap().push(start);
                    match mode {
                        Mode::Full(body) => {
                            let s = start.unwrap_or(0) as usize;
                            let head = if start.is_some() {
                                format!(
                                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                                    body.len() - s, s, body.len() - 1, body.len()
                                )
                            } else {
                                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
                            };
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(&body[s..]).await;
                        }
                        Mode::WrongLength(body) => {
                            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len() + 1);
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(&body).await;
                        }
                        Mode::Stall(body, n) => {
                            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(&body[..n]).await;
                            let _ = sock.flush().await;
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });
        (url, log)
    }

    #[tokio::test]
    async fn downloads_verifies_and_installs_atomically() {
        let body = data(300_000);
        let spec = fake_spec(&body);
        let own = tmp_dir("dl-ok");
        let (url, _) = serve(Mode::Full(body.clone())).await;
        let client = download_client(false).unwrap();
        let mut events = Vec::new();
        let path = download_core(&client, &url, spec, &own, std::slice::from_ref(&own), &Cancel::new(), &mut |r, t| events.push((r, t)))
            .await
            .unwrap();
        assert_eq!(path, own.join(spec.filename));
        assert_eq!(fs::read(&path).unwrap(), body);
        assert!(!part_path(&own, spec).exists());
        assert_eq!(events.last(), Some(&(body.len() as u64, body.len() as u64)));
        assert!(events.windows(2).all(|w| w[0].0 <= w[1].0));
        assert!(known_verified(spec, &path, Some(&own)));

        // Second call finds the verified copy and does not touch the network.
        let (dead_url, log) = serve(Mode::Full(Vec::new())).await;
        download_core(&client, &dead_url, spec, &own, std::slice::from_ref(&own), &Cancel::new(), &mut |_, _| {}).await.unwrap();
        assert!(log.lock().unwrap().is_empty());
        fs::remove_dir_all(own).ok();
    }

    #[tokio::test]
    async fn resumes_a_partial_file_with_range() {
        let body = data(200_000);
        let spec = fake_spec(&body);
        let own = tmp_dir("dl-resume");
        fs::write(part_path(&own, spec), &body[..70_000]).unwrap();
        let (url, log) = serve(Mode::Full(body.clone())).await;
        let client = download_client(false).unwrap();
        let path = download_core(&client, &url, spec, &own, std::slice::from_ref(&own), &Cancel::new(), &mut |_, _| {}).await.unwrap();
        assert_eq!(fs::read(path).unwrap(), body);
        assert_eq!(log.lock().unwrap().as_slice(), &[Some(70_000)]);
        fs::remove_dir_all(own).ok();
    }

    #[tokio::test]
    async fn checksum_mismatch_leaves_nothing_behind() {
        let body = data(50_000);
        let spec = fake_spec(&body);
        let mut tampered = body.clone();
        tampered[123] ^= 1;
        let own = tmp_dir("dl-bad");
        let (url, _) = serve(Mode::Full(tampered)).await;
        let client = download_client(false).unwrap();
        let err = download_core(&client, &url, spec, &own, std::slice::from_ref(&own), &Cancel::new(), &mut |_, _| {})
            .await
            .unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        assert!(!own.join(spec.filename).exists());
        assert!(!part_path(&own, spec).exists());
        fs::remove_dir_all(own).ok();
    }

    #[tokio::test]
    async fn wrong_length_is_rejected_before_writing() {
        let body = data(10_000);
        let spec = fake_spec(&body);
        let own = tmp_dir("dl-len");
        let (url, _) = serve(Mode::WrongLength(body)).await;
        let client = download_client(false).unwrap();
        let err = download_core(&client, &url, spec, &own, std::slice::from_ref(&own), &Cancel::new(), &mut |_, _| {})
            .await
            .unwrap_err();
        assert!(err.contains("wrong size"), "{err}");
        assert!(!own.join(spec.filename).exists() && !part_path(&own, spec).exists());
        fs::remove_dir_all(own).ok();
    }

    #[tokio::test]
    async fn cancel_mid_stream_removes_the_partial_file() {
        let body = data(400_000);
        let spec = fake_spec(&body);
        let own = tmp_dir("dl-cancel");
        let (url, _) = serve(Mode::Stall(body, 100_000)).await;
        let client = download_client(false).unwrap();
        let cancel = Cancel::new();
        let trigger = cancel.clone();
        let err = download_core(&client, &url, spec, &own, std::slice::from_ref(&own), &cancel, &mut |r, _| {
            if r > 0 {
                trigger.cancel();
            }
        })
        .await
        .unwrap_err();
        assert_eq!(err, CANCELED);
        assert!(!part_path(&own, spec).exists());
        assert!(!own.join(spec.filename).exists());
        fs::remove_dir_all(own).ok();
    }

    /// Real download through the production path. Windows harness only:
    /// `set PULSE_VOICE_DOWNLOAD=nano` then
    /// `cargo test --lib voice_models::tests::live_download -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "downloads a real model from Hugging Face"]
    async fn live_download() {
        let Ok(id) = std::env::var("PULSE_VOICE_DOWNLOAD") else {
            eprintln!("PULSE_VOICE_DOWNLOAD not set; skipping");
            return;
        };
        let started = Instant::now();
        let mut last = Instant::now() - Duration::from_secs(10);
        download_with(&id, |r, t| {
            if last.elapsed() >= Duration::from_secs(2) || r == t {
                last = Instant::now();
                eprintln!("{id}: {r}/{t} bytes ({:.1}%)", r as f64 * 100.0 / t.max(1) as f64);
            }
        })
        .await
        .unwrap();
        let path = resolve_model(&id, "").unwrap();
        eprintln!("{id}: verified at {} in {:?}", path.display(), started.elapsed());
        assert!(list_models().iter().any(|m| m.id == id && m.installed));
    }
}
