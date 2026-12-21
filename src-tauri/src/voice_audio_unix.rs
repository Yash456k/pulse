//! Non-Windows (Linux + macOS) microphone capture and clipboard backend for Pulse.
//!
//! - Microphone: `cpal 0.15` capture converted to 16 kHz mono signed PCM16 via `voice_pcm`.
//!   `cpal::Stream` is kept on its own local thread because it is `!Send` in `cpal 0.15`.
//! - Clipboard: `arboard 3` (`default-features = false`) hosted on a single persistent
//!   worker thread so `Clipboard` stays confined to one thread (required on macOS where it
//!   is `!Send`) and stays alive to serve Linux X11 selection requests.
//! - Delivery: never injects keystrokes into unknown targets; `foreground_external` returns
//!   `None` and paste helpers return `false`, so callers fall back to clipboard + picker.

use std::collections::HashSet;
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BuildStreamError, PlayStreamError, SampleFormat, SampleRate, Stream, StreamError,
    SupportedStreamConfig,
};

use super::voice_pcm::{
    downmix_interleaved, rank_configs, should_skip_device_name, unix_clipboard_text,
    FormatCandidate, PcmResampler, PcmSample, SampleKind, TARGET_CHUNK_SAMPLES,
};
use super::{dedupe_labels, resolve_label, Source, VoiceMic, WinInfo, SAMPLE_RATE};

const STREAM_CHANNEL_CAPACITY: usize = 256;
const MAX_CONFIG_ATTEMPTS: usize = 6;
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(3);

// ---------------------------------------------------------------------------------------
// Device enumeration and selection
// ---------------------------------------------------------------------------------------

fn enumerate_input_devices(host: &cpal::Host) -> Vec<(cpal::Device, String)> {
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    let is_linux = cfg!(target_os = "linux");
    let mut kept_devices = Vec::new();
    let mut raw_names = Vec::new();
    for (i, device) in devices.enumerate() {
        let name = device
            .name()
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Microphone {}", i + 1));
        if should_skip_device_name(&name, is_linux) {
            continue;
        }
        kept_devices.push(device);
        raw_names.push(name);
    }
    let labels = dedupe_labels(raw_names);
    kept_devices.into_iter().zip(labels).collect()
}

pub fn list_mics() -> Vec<VoiceMic> {
    let mut mics = vec![VoiceMic {
        id: "default".into(),
        name: "Default microphone".into(),
    }];
    let host = cpal::default_host();
    mics.extend(
        enumerate_input_devices(&host)
            .into_iter()
            .map(|(_, label)| VoiceMic {
                id: label.clone(),
                name: label,
            }),
    );
    mics
}

fn pick_input_device(host: &cpal::Host, mic: Option<&str>) -> Result<cpal::Device, String> {
    let requested = mic
        .map(str::trim)
        .filter(|m| !m.is_empty() && *m != "default");
    if requested.is_some() {
        let devices = enumerate_input_devices(host);
        let labels: Vec<String> = devices.iter().map(|(_, label)| label.clone()).collect();
        if let Some(index) = resolve_label(&labels, requested) {
            return Ok(devices.into_iter().nth(index).unwrap().0);
        }
    }
    if let Some(default) = host.default_input_device() {
        return Ok(default);
    }
    Err("No default microphone found. Choose an input in Settings.".into())
}

// ---------------------------------------------------------------------------------------
// Config selection and stream construction
// ---------------------------------------------------------------------------------------

fn sample_kind(format: SampleFormat) -> Option<SampleKind> {
    match format {
        SampleFormat::I16 => Some(SampleKind::I16),
        SampleFormat::F32 => Some(SampleKind::F32),
        SampleFormat::I32 => Some(SampleKind::I32),
        SampleFormat::U16 => Some(SampleKind::U16),
        SampleFormat::F64 => Some(SampleKind::F64),
        SampleFormat::I8 => Some(SampleKind::I8),
        SampleFormat::U8 => Some(SampleKind::U8),
        SampleFormat::I64 => Some(SampleKind::I64),
        SampleFormat::U32 => Some(SampleKind::U32),
        SampleFormat::U64 => Some(SampleKind::U64),
        _ => None,
    }
}

fn candidate_configs(device: &cpal::Device) -> Result<Vec<SupportedStreamConfig>, String> {
    let default_cfg = device.default_input_config().ok().filter(|cfg| {
        cfg.channels() > 0 && cfg.sample_rate().0 > 0 && sample_kind(cfg.sample_format()).is_some()
    });

    let mut ranges: Vec<Option<cpal::SupportedStreamConfigRange>> = device
        .supported_input_configs()
        .map(|iter| iter.map(Some).collect())
        .unwrap_or_default();

    let format_candidates: Vec<FormatCandidate> = ranges
        .iter()
        .enumerate()
        .filter_map(|(index, range)| {
            let r = range.as_ref()?;
            let format = sample_kind(r.sample_format())?;
            Some(FormatCandidate {
                index,
                channels: r.channels(),
                min_rate: r.min_sample_rate().0,
                max_rate: r.max_sample_rate().0,
                format,
            })
        })
        .collect();

    let ranked = rank_configs(&format_candidates, SAMPLE_RATE);

    let mut out = Vec::new();
    let mut seen: HashSet<(u16, u32, SampleKind)> = HashSet::new();
    let mut push_unique = |out: &mut Vec<SupportedStreamConfig>, cfg: SupportedStreamConfig| {
        if let Some(kind) = sample_kind(cfg.sample_format()) {
            let key = (cfg.channels(), cfg.sample_rate().0, kind);
            if seen.insert(key) {
                out.push(cfg);
            }
        }
    };

    // On macOS CoreAudio, prefer the device's active default config first so opening the
    // mic never forces a hardware sample-rate switch across other running apps.
    #[cfg(target_os = "macos")]
    if let Some(cfg) = default_cfg
        .as_ref()
        .filter(|c| super::voice_pcm::is_sane_default_config(c.channels(), c.sample_rate().0))
    {
        push_unique(&mut out, cfg.clone());
    }

    for chosen in ranked {
        if out.len() >= MAX_CONFIG_ATTEMPTS {
            break;
        }
        if let Some(cfg) = ranges[chosen.index]
            .take()
            .and_then(|r| r.try_with_sample_rate(SampleRate(chosen.rate)))
        {
            push_unique(&mut out, cfg);
        }
    }

    if let Some(cfg) = default_cfg {
        if out.len() < MAX_CONFIG_ATTEMPTS {
            push_unique(&mut out, cfg);
        }
    }

    if out.is_empty() {
        return Err("Could not open the microphone: no supported audio format".into());
    }
    Ok(out)
}

fn format_build_error(err: BuildStreamError) -> String {
    match err {
        BuildStreamError::DeviceNotAvailable => {
            "Could not open the microphone: the microphone is unavailable".into()
        }
        BuildStreamError::StreamConfigNotSupported => {
            "Could not open the microphone: audio format is not supported by this device".into()
        }
        BuildStreamError::InvalidArgument => {
            "Could not open the microphone: invalid audio configuration".into()
        }
        BuildStreamError::StreamIdOverflow => {
            "Could not open the microphone: too many open audio streams".into()
        }
        BuildStreamError::BackendSpecific { err } => {
            format!("Could not open the microphone: {}", err.description)
        }
    }
}

fn format_play_error(err: PlayStreamError) -> String {
    match err {
        PlayStreamError::DeviceNotAvailable => {
            "Could not start the microphone: the microphone is unavailable".into()
        }
        PlayStreamError::BackendSpecific { err } => {
            format!("Could not start the microphone: {}", err.description)
        }
    }
}

fn format_stream_error(err: &StreamError) -> String {
    match err {
        StreamError::DeviceNotAvailable => {
            "Microphone audio stopped: the device was disconnected".into()
        }
        StreamError::BackendSpecific { err } => {
            format!("Microphone audio stopped: {}", err.description)
        }
    }
}

enum StreamEvent {
    Mono(Vec<f32>),
    Error,
}

fn build_typed_stream<T: cpal::SizedSample + PcmSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    tx: mpsc::SyncSender<StreamEvent>,
    error_slot: Arc<Mutex<Option<String>>>,
) -> Result<Stream, String> {
    let err_tx = tx.clone();
    let overflow = error_slot.clone();
    device
        .build_input_stream(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| {
                let mut mono = Vec::with_capacity(data.len() / channels.max(1));
                downmix_interleaved(data, channels, &mut mono);
                if !mono.is_empty()
                    && matches!(
                        tx.try_send(StreamEvent::Mono(mono)),
                        Err(mpsc::TrySendError::Full(_))
                    )
                {
                    if let Ok(mut guard) = overflow.try_lock() {
                        guard.get_or_insert_with(|| {
                            "The microphone buffer filled. Try a shorter recording.".into()
                        });
                    }
                }
            },
            move |err| {
                let msg = format_stream_error(&err);
                if let Ok(mut guard) = error_slot.lock() {
                    if guard.is_none() {
                        *guard = Some(msg);
                    }
                }
                let _ = err_tx.try_send(StreamEvent::Error);
            },
            None,
        )
        .map_err(format_build_error)
}

fn open_and_play_stream(
    device: &cpal::Device,
    supported: &SupportedStreamConfig,
    tx: mpsc::SyncSender<StreamEvent>,
    error_slot: Arc<Mutex<Option<String>>>,
) -> Result<Stream, String> {
    let channels = usize::from(supported.channels());
    let config: cpal::StreamConfig = supported.clone().into();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_typed_stream::<f32>(device, &config, channels, tx, error_slot)?,
        SampleFormat::I16 => build_typed_stream::<i16>(device, &config, channels, tx, error_slot)?,
        SampleFormat::I32 => build_typed_stream::<i32>(device, &config, channels, tx, error_slot)?,
        SampleFormat::U16 => build_typed_stream::<u16>(device, &config, channels, tx, error_slot)?,
        SampleFormat::F64 => build_typed_stream::<f64>(device, &config, channels, tx, error_slot)?,
        SampleFormat::I8 => build_typed_stream::<i8>(device, &config, channels, tx, error_slot)?,
        SampleFormat::U8 => build_typed_stream::<u8>(device, &config, channels, tx, error_slot)?,
        SampleFormat::I64 => build_typed_stream::<i64>(device, &config, channels, tx, error_slot)?,
        SampleFormat::U32 => build_typed_stream::<u32>(device, &config, channels, tx, error_slot)?,
        SampleFormat::U64 => build_typed_stream::<u64>(device, &config, channels, tx, error_slot)?,
        other => {
            return Err(format!(
                "Could not open the microphone: unsupported sample format {other:?}"
            ));
        }
    };
    stream.play().map_err(format_play_error)?;
    Ok(stream)
}

// ---------------------------------------------------------------------------------------
// Capture Source
// ---------------------------------------------------------------------------------------

pub fn new_source() -> Result<Box<dyn Source>, String> {
    Ok(Box::new(CpalSource::new()))
}

struct ActiveStream {
    stop_tx: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
    rx: mpsc::Receiver<StreamEvent>,
    error: Arc<Mutex<Option<String>>>,
    resampler: PcmResampler,
}

struct CpalSource {
    active: Option<ActiveStream>,
}

impl CpalSource {
    fn new() -> Self {
        Self { active: None }
    }
}

fn take_stream_error(slot: &Mutex<Option<String>>) -> String {
    slot.lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .unwrap_or_else(|| "Microphone audio stopped".into())
}

fn check_stream_error(slot: &Mutex<Option<String>>) -> Option<String> {
    slot.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

impl Source for CpalSource {
    fn open(&mut self, mic: Option<&str>) -> Result<(), String> {
        self.close(None);

        let wanted_mic = mic.map(str::to_owned);
        let (init_tx, init_rx) = mpsc::channel::<Result<u32, String>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (audio_tx, audio_rx) = mpsc::sync_channel::<StreamEvent>(STREAM_CHANNEL_CAPACITY);
        let error = Arc::new(Mutex::new(None));
        let thread_error = Arc::clone(&error);

        let handle = std::thread::Builder::new()
            .name("pulse-voice-cpal".into())
            .spawn(move || {
                let host = cpal::default_host();
                let device = match pick_input_device(&host, wanted_mic.as_deref()) {
                    Ok(d) => d,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };
                let candidates = match candidate_configs(&device) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };

                let mut opened: Option<(Stream, u32)> = None;
                let mut last_err = None;
                for cfg in &candidates {
                    if let Ok(mut guard) = thread_error.lock() {
                        *guard = None;
                    }
                    match open_and_play_stream(
                        &device,
                        cfg,
                        audio_tx.clone(),
                        Arc::clone(&thread_error),
                    ) {
                        Ok(stream) => {
                            opened = Some((stream, cfg.sample_rate().0));
                            break;
                        }
                        Err(e) => last_err = Some(e),
                    }
                }

                let Some((stream, in_rate)) = opened else {
                    let _ = init_tx.send(Err(
                        last_err.unwrap_or_else(|| "Could not open the microphone".into())
                    ));
                    return;
                };

                if init_tx.send(Ok(in_rate)).is_err() {
                    let _ = stream.pause();
                    drop(stream);
                    return;
                }

                let _ = stop_rx.recv();
                let _ = stream.pause();
                drop(stream);
            })
            .map_err(|e| format!("Could not start the microphone stream thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(in_rate)) => match PcmResampler::new(in_rate, SAMPLE_RATE) {
                Ok(resampler) => {
                    self.active = Some(ActiveStream {
                        stop_tx: Some(stop_tx),
                        handle: Some(handle),
                        rx: audio_rx,
                        error,
                        resampler,
                    });
                    Ok(())
                }
                Err(e) => {
                    let _ = stop_tx.send(());
                    let _ = handle.join();
                    Err(e)
                }
            },
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                Err("Could not open the microphone".into())
            }
        }
    }

    fn read(&mut self, out: &mut Vec<i16>, wait: Duration) -> Result<(), String> {
        let Some(active) = self.active.as_mut() else {
            return Err("The microphone is closed".into());
        };
        let start_len = out.len();
        let deadline = Instant::now() + wait;

        loop {
            loop {
                match active.rx.try_recv() {
                    Ok(StreamEvent::Mono(mono)) => active.resampler.push_mono(&mono, out),
                    Ok(StreamEvent::Error) => return Err(take_stream_error(&active.error)),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        return Err(take_stream_error(&active.error))
                    }
                }
            }
            if let Some(err) = check_stream_error(&active.error) {
                return Err(err);
            }
            if out.len().saturating_sub(start_len) >= TARGET_CHUNK_SAMPLES {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            match active.rx.recv_timeout(remaining) {
                Ok(StreamEvent::Mono(mono)) => active.resampler.push_mono(&mono, out),
                Ok(StreamEvent::Error) => return Err(take_stream_error(&active.error)),
                Err(RecvTimeoutError::Timeout) => return Ok(()),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(take_stream_error(&active.error))
                }
            }
        }
    }

    fn close(&mut self, out: Option<&mut Vec<i16>>) {
        let Some(mut active) = self.active.take() else {
            return;
        };
        if let Some(tx) = active.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = active.handle.take() {
            let _ = handle.join();
        }
        if let Some(buf) = out {
            while let Ok(event) = active.rx.try_recv() {
                if let StreamEvent::Mono(mono) = event {
                    active.resampler.push_mono(&mono, buf);
                }
            }
            active.resampler.flush(buf);
        }
    }
}

impl Drop for CpalSource {
    fn drop(&mut self) {
        self.close(None);
    }
}

// ---------------------------------------------------------------------------------------
// Clipboard and conservative non-Windows delivery
// ---------------------------------------------------------------------------------------

struct ClipboardRequest {
    text: String,
    reply: mpsc::Sender<Result<(), String>>,
}

static CLIPBOARD_TX: OnceLock<Mutex<mpsc::Sender<ClipboardRequest>>> = OnceLock::new();

fn format_clipboard_error(err: arboard::Error) -> String {
    match err {
        arboard::Error::ClipboardNotSupported => {
            "The system clipboard is not available in this session".into()
        }
        arboard::Error::ClipboardOccupied => "The clipboard is busy; try again".into(),
        arboard::Error::ConversionFailure => {
            "Could not format the transcript for the clipboard".into()
        }
        arboard::Error::Unknown { description } if !description.trim().is_empty() => {
            format!("Could not copy to the clipboard: {description}")
        }
        other => format!("Could not copy to the clipboard: {other}"),
    }
}

fn clipboard_sender() -> Result<&'static Mutex<mpsc::Sender<ClipboardRequest>>, String> {
    if let Some(tx) = CLIPBOARD_TX.get() {
        return Ok(tx);
    }
    let (tx, rx) = mpsc::channel::<ClipboardRequest>();
    std::thread::Builder::new()
        .name("pulse-clipboard".into())
        .spawn(move || {
            let mut clipboard: Option<arboard::Clipboard> = None;
            while let Ok(req) = rx.recv() {
                let res = (|| -> Result<(), arboard::Error> {
                    if let Some(cb) = clipboard.as_mut() {
                        if cb.set_text(req.text.clone()).is_ok() {
                            return Ok(());
                        }
                        // Connection may have reset (e.g. X11 display reconnect); retry once.
                        clipboard = None;
                    }
                    let mut fresh = arboard::Clipboard::new()?;
                    fresh.set_text(req.text)?;
                    clipboard = Some(fresh);
                    Ok(())
                })()
                .map_err(format_clipboard_error);
                let _ = req.reply.send(res);
            }
        })
        .map_err(|e| format!("Could not start the clipboard worker: {e}"))?;

    let _ = CLIPBOARD_TX.set(Mutex::new(tx));
    CLIPBOARD_TX
        .get()
        .ok_or_else(|| "Clipboard worker unavailable".into())
}

pub fn set_clipboard(_owner: isize, text: &str) -> Result<Option<u32>, String> {
    let text = unix_clipboard_text(text);
    let sender = clipboard_sender()?;
    let (reply_tx, reply_rx) = mpsc::channel();
    sender
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .send(ClipboardRequest {
            text,
            reply: reply_tx,
        })
        .map_err(|_| "The clipboard worker stopped".to_string())?;
    match reply_rx.recv_timeout(CLIPBOARD_TIMEOUT) {
        Ok(Ok(())) => Ok(None),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("The clipboard did not respond".into()),
    }
}

/// Non-Windows builds do not track external foreground targets or inject keystrokes into
/// unknown windows; callers fall back to clipboard and the Pulse thread picker.
pub fn foreground_external() -> Option<WinInfo> {
    None
}

pub fn paste_into(_target: Option<WinInfo>, _clip_seq: Option<u32>) -> bool {
    false
}

pub fn auto_paste_into(_target: Option<WinInfo>, _clip_seq: Option<u32>) -> bool {
    false
}
