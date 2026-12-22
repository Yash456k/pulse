//! Rolling Nano recognition. Only finish() can return any text.
//! The complete PCM never leaves the recorder until stop, so a failed part,
//! a changed model or a retry can always take the regular one-shot path.
use super::{Pass, Request, Transcript, VoiceEngine, CANCELLED, LIMIT};
use crate::voice_pauses::{has_speech, PauseDetector};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::{runtime::Handle, sync::watch, task::JoinHandle};

#[derive(Clone, Deserialize)]
pub(crate) struct BackgroundOptions {
    device: String,
    words: String,
}

impl BackgroundOptions {
    fn request(&self) -> Request<'_> {
        Request {
            model: "nano",
            model_path: "",
            endpoint: "",
            custom_model: "",
            words: &self.words,
            device: &self.device,
        }
    }

    fn matches(&self, request: Request<'_>) -> bool {
        request.model == "nano" && request.device == self.device && request.words == self.words
    }
}

const RATE: usize = 16_000;
// Decode ~2.4 s of new audio per pass. The overlap gives both decodes
// enough context around a shared word, even if a window ends mid-syllable.
const STRIDE: usize = RATE * 24 / 10;
const OVERLAP: usize = RATE * 16 / 10;
const MIN_PHRASE: usize = RATE * 2;
type Job = JoinHandle<Result<Transcript, String>>;

struct Window<T> {
    start: usize,
    end: usize,
    value: T,
}

pub(crate) struct Background {
    detector: PauseDetector,
    runtime: Handle,
    engine: VoiceEngine,
    cancellation: watch::Receiver<u64>,
    settings: BackgroundOptions,
    through: usize,
    next_start: usize,
    check_at: usize,
    loading: Option<Job>,
    parts: Vec<Window<Job>>,
}

impl Background {
    pub(crate) fn new(engine: &VoiceEngine, settings: BackgroundOptions) -> Option<Self> {
        Some(Self {
            detector: PauseDetector::default(),
            runtime: Handle::try_current().ok()?,
            engine: engine.clone(),
            cancellation: engine.cancel.subscribe(),
            settings,
            through: 0,
            next_start: 0,
            check_at: STRIDE,
            loading: None,
            parts: Vec::new(),
        })
    }

    pub(crate) fn start(mut self) -> Self {
        // Load in parallel with opening the microphone, never before dictation.
        self.loading = Some(self.submit(Vec::new(), Pass::Warm));
        self
    }

    fn submit(&self, samples: Vec<i16>, pass: Pass) -> Job {
        let engine = self.engine.clone();
        let settings = self.settings.clone();
        let cancel = self.cancellation.clone();
        let limit = if pass == Pass::Warm {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(12)
        };
        self.runtime.spawn(async move {
            engine
                .recognize_part(
                    &samples,
                    settings.request(),
                    cancel,
                    limit,
                    pass,
                )
                .await
        })
    }

    pub(crate) fn push(&mut self, pcm: &[i16]) {
        let pause = self
            .detector
            .push(pcm)
            .filter(|cut| *cut >= self.through + MIN_PHRASE);
        if pause.is_none() && pcm.len() < self.check_at {
            return;
        }
        // Never block the capture thread or queue a backlog. If a job is still
        // running the next pass includes everything since the last offset.
        if self.loading.as_ref().is_some_and(|job| !job.is_finished())
            || self.parts.last().is_some_and(|w| !w.value.is_finished())
            || self.cancellation.has_changed().unwrap_or(true)
        {
            return;
        }
        let end = pause.unwrap_or(pcm.len());
        if pause.is_none() && !has_speech(&pcm[self.through..end]) {
            // Do not repeatedly scan a growing stretch of silence on every tick.
            self.check_at = pcm.len() + RATE / 4;
            return;
        }
        let start = self.next_start;
        let value = self.submit(pcm[start..end].to_vec(), Pass::Window);
        self.parts.push(Window { start, end, value });
        self.through = end;
        self.next_start = if pause.is_some() { end } else { end - OVERLAP };
        self.check_at = end + STRIDE;
    }

    pub(super) async fn finish(
        self,
        pcm: &[i16],
        request: Request<'_>,
    ) -> Result<Transcript, String> {
        let started = Instant::now();
        if let Some(load) = self.loading {
            let _ = load.await;
        }
        let mut usable =
            !self.parts.is_empty() && self.settings.matches(request) && self.through <= pcm.len();
        let mut decoded = Vec::new();
        for Window { start, end, value } in self.parts {
            match value.await {
                Ok(Ok(value)) if usable => decoded.push(Window { start, end, value }),
                _ => usable = false,
            }
        }
        if self.cancellation.has_changed().unwrap_or(true) {
            return Err(CANCELLED.into());
        }

        // If a timed pass ended inside speech, retain its overlap in the final
        // decode. An actual pause already has quiet on each side.
        if usable && has_speech(&pcm[self.through..]) {
            match self
                .engine
                .recognize_part(
                    &pcm[self.next_start..],
                    request,
                    self.cancellation.clone(),
                    LIMIT.saturating_sub(started.elapsed()),
                    Pass::Window,
                )
                .await
            {
                Ok(value) => decoded.push(Window {
                    start: self.next_start,
                    end: pcm.len(),
                    value,
                }),
                Err(_) => usable = false,
            }
        }
        if usable {
            if let Some(mut transcript) = stitch(&decoded) {
                #[cfg(test)]
                println!("rolling join: {} windows", decoded.len());
                transcript.text =
                    super::apply_spellings(&transcript.text, &super::vocabulary(request.words)?);
                transcript.elapsed_ms = started.elapsed().as_millis() as u64;
                return Ok(transcript);
            }
        }
        #[cfg(test)]
        println!("full-clip fallback: {} decoded windows", decoded.len());
        // No confident seam, a missing word timeline, changed settings or a
        // failed subtask: prefer a full pass over silently losing a word.
        self.engine
            .recognize_part(
                pcm,
                request,
                self.cancellation,
                LIMIT.saturating_sub(started.elapsed()),
                Pass::Whole,
            )
            .await
    }
}

fn find_case_insensitive(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if let Some(pos) = haystack.find(needle) {
        return Some((pos, pos + needle.len()));
    }
    if needle.is_ascii() {
        let h_bytes = haystack.as_bytes();
        let n_bytes = needle.as_bytes();
        if n_bytes.len() <= h_bytes.len() {
            for start in 0..=(h_bytes.len() - n_bytes.len()) {
                if haystack.is_char_boundary(start)
                    && haystack.is_char_boundary(start + n_bytes.len())
                    && h_bytes[start..start + n_bytes.len()].eq_ignore_ascii_case(n_bytes)
                {
                    return Some((start, start + n_bytes.len()));
                }
            }
        }
    }
    let lower_needle = needle.to_lowercase();
    for (start, _) in haystack.char_indices() {
        let mut end = start;
        let mut matched = String::new();
        for ch in haystack[start..].chars() {
            matched.extend(ch.to_lowercase());
            end += ch.len_utf8();
            if matched.len() >= lower_needle.len() {
                break;
            }
        }
        if matched == lower_needle {
            return Some((start, end));
        }
    }
    None
}

// Map word times back to byte positions without rebuilding the transcript
// from tokens. Tolerates minor casing/punctuation mismatch without dropping the whole window.
fn anchors(window: &Window<Transcript>) -> Option<Vec<(usize, usize, String)>> {
    let mut offset = 0;
    let mut out = vec![];
    for (word, from, to) in &window.value.words {
        let token = word.trim();
        if token.is_empty() {
            continue;
        }
        let cleaned = token.trim_matches(|c: char| !c.is_alphanumeric());
        let found = find_case_insensitive(&window.value.text[offset..], token)
            .or_else(|| {
                (!cleaned.is_empty() && cleaned.len() != token.len())
                    .then(|| find_case_insensitive(&window.value.text[offset..], cleaned))
                    .flatten()
            });
        let Some((rel_pos, rel_end)) = found else {
            continue;
        };
        offset += rel_end;
        let _ = rel_pos;
        let key = cleaned.to_lowercase();
        if !key.is_empty() && to >= from {
            out.push((
                window.start / 16 + (*from as usize + *to as usize) / 2,
                offset,
                key,
            ));
        }
    }
    (!out.is_empty()).then_some(out)
}

fn text_words(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut in_word = false;
    let mut start = 0;
    for (idx, ch) in text.char_indices() {
        let is_w = ch.is_alphanumeric() || ch == '\'';
        if is_w && !in_word {
            in_word = true;
            start = idx;
        } else if !is_w && in_word {
            in_word = false;
            let key = text[start..idx].trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
            if !key.is_empty() {
                out.push((idx, key));
            }
        }
    }
    if in_word {
        let end = text.len();
        let key = text[start..end].trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        if !key.is_empty() {
            out.push((end, key));
        }
    }
    out
}

fn text_overlap_seam(left_text: &str, right_text: &str) -> Option<(usize, usize)> {
    let left_all = text_words(left_text);
    let right_all = text_words(right_text);
    if left_all.len() < 2 || right_all.len() < 2 {
        return None;
    }
    let left_tail_start = left_all.len().saturating_sub(10);
    let left_tail = &left_all[left_tail_start..];
    let right_head_len = right_all.len().min(10);
    let right_head = &right_all[..right_head_len];
    let max_k = left_tail.len().min(right_head.len());
    for k in (2..=max_k).rev() {
        for li in 0..=(left_tail.len() - k) {
            for ri in 0..=(right_head.len() - k) {
                let matched = (0..k).all(|d| left_tail[li + d].1 == right_head[ri + d].1);
                if matched {
                    // Cut after the first word of the matched overlap so the right window
                    // supplies the cleaner mid-sentence continuation without fake boundary punctuation.
                    return Some((left_tail[li].0, right_head[ri].0));
                }
            }
        }
    }
    None
}

// Match the same spoken phrase/word in both timelines, favoring bigrams and the
// center of the overlap. Falls back to contiguous text overlap (>= 2 words) if
// timestamps drifted past 350 ms or were omitted.
fn seam(left: &Window<Transcript>, right: &Window<Transcript>) -> Option<(usize, usize)> {
    if let (Some(left_words), Some(right_words)) = (anchors(left), anchors(right)) {
        let center = (left.end + right.start) / 32;
        let min_t = right.start / 16 + 60;
        let max_t = left.end / 16;
        let mut best_bigram: Option<(usize, usize, usize)> = None;
        if left_words.len() >= 2 && right_words.len() >= 2 {
            for li in 0..(left_words.len() - 1) {
                let (t1, end1, ref k1) = left_words[li];
                let (t2, _, ref k2) = left_words[li + 1];
                if t2 < min_t || t1 + 60 > max_t {
                    continue;
                }
                for ri in 0..(right_words.len() - 1) {
                    let (nt1, nend1, ref nk1) = right_words[ri];
                    let (nt2, _, ref nk2) = right_words[ri + 1];
                    if k1 != nk1 || k2 != nk2 {
                        continue;
                    }
                    let drift1 = t1.abs_diff(nt1);
                    let drift2 = t2.abs_diff(nt2);
                    if drift1 > 350 || drift2 > 350 {
                        continue;
                    }
                    let cost = t1.abs_diff(center) + (drift1 + drift2) * 2;
                    if best_bigram.map_or(true, |(score, _, _)| cost < score) {
                        // Cut after the first word of the bigram to avoid fake end-of-window punctuation on left.
                        best_bigram = Some((cost, end1, nend1));
                    }
                }
            }
        }
        if let Some((_, a, b)) = best_bigram {
            return Some((a, b));
        }

        let mut best = None;
        for (time, end, key) in left_words {
            if time < min_t || time + 60 > max_t {
                continue;
            }
            for &(next_time, next_end, ref next_key) in &right_words {
                let drift = time.abs_diff(next_time);
                if &key != next_key || drift > 350 {
                    continue;
                }
                let cost = time.abs_diff(center) + drift * 3;
                if best.map_or(true, |(score, _, _)| cost < score) {
                    best = Some((cost, end, next_end));
                }
            }
        }
        if let Some((_, a, b)) = best {
            return Some((a, b));
        }
    }
    text_overlap_seam(&left.value.text, &right.value.text)
}

fn stitch(parts: &[Window<Transcript>]) -> Option<Transcript> {
    let mut result = None;
    let mut skip = 0;
    for (i, part) in parts.iter().enumerate() {
        let (end, next_skip) = match parts.get(i + 1) {
            Some(next) if next.start < part.end => seam(part, next)?,
            Some(next) if next.start != part.end => return None,
            _ => (part.value.text.len(), 0),
        };
        let text = part.value.text.get(skip..end)?.trim();
        if !text.is_empty() {
            append(
                &mut result,
                Transcript {
                    text: text.into(),
                    backend: part.value.backend.clone(),
                    elapsed_ms: 0,
                    words: vec![],
                },
            );
        }
        skip = next_skip;
    }
    result
}

// After resolving overlap, preserve each remaining word. Do not delete repeated words
// or invent punctuation, even when two phrases start/end with the same word.
fn append(result: &mut Option<Transcript>, part: Transcript) {
    if let Some(previous) = result {
        let cjk =
            |c: char| matches!(c, 'ぁ'..='ヿ' | '㐀'..='鿿' | '。' | '、' | '，' | '！' | '？');
        if !part
            .text
            .starts_with([',', '.', ';', ':', '!', '?', '。', '、', '，'])
            && !(previous.text.ends_with(cjk) && part.text.starts_with(cjk))
        {
            previous.text.push(' ');
        }
        previous.text.push_str(&part.text);
    } else {
        *result = Some(part);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> BackgroundOptions {
        BackgroundOptions {
            device: "cpu".into(),
            words: "T3 Code, PowerShell".into(),
        }
    }

    fn part(text: &str) -> Transcript {
        Transcript {
            text: text.into(),
            elapsed_ms: 55,
            backend: "CPU".into(),
            words: vec![],
        }
    }

    fn fake(job: Job, start: usize, end: usize) -> Window<Job> {
        Window {
            start,
            end,
            value: job,
        }
    }

    #[tokio::test]
    async fn finishes_pending_parts_in_order_without_replaying_silence() {
        let engine = VoiceEngine::default();
        let mut job = Background::new(&engine, settings()).unwrap();
        job.parts
            .push(fake(tokio::spawn(async { Ok(part("Very")) }), 0, 8000));
        job.parts.push(fake(
            tokio::spawn(async { Ok(part("very good.")) }),
            8000,
            16000,
        ));
        job.through = 16000;
        let mut pcm = vec![2000; 16000];
        pcm.resize(21000, 0);
        let result = job.finish(&pcm, settings().request()).await.unwrap();
        assert_eq!(result.text, "Very very good.");
    }

    #[tokio::test]
    async fn failed_and_mismatched_parts_fall_back_to_the_original() {
        let engine = VoiceEngine::default();
        for failure in [true, false] {
            let mut job = Background::new(&engine, settings()).unwrap();
            job.parts.push(fake(
                tokio::spawn(async { Ok(part("do not deliver")) }),
                0,
                3000,
            ));
            if failure {
                job.parts.push(fake(
                    tokio::spawn(async { Err("test error".to_owned()) }),
                    3000,
                    6000,
                ));
            } else {
                job.settings.words = "different vocabulary".into();
            }
            // Silent PCM fails the normal recognizer before starting any engine.
            let error = job
                .finish(&[0; 8000], settings().request())
                .await
                .unwrap_err();
            assert!(error.starts_with("No speech detected"));
        }
    }

    #[tokio::test]
    async fn escape_prevents_partial_results_and_late_starts() {
        let engine = VoiceEngine::default();
        let mut job = Background::new(&engine, settings()).unwrap();
        job.parts.push(fake(
            tokio::spawn(async { Ok(part("never delivered")) }),
            0,
            3000,
        ));
        engine.interrupt();
        let result = engine
            .recognize_part(
                &[0; 8000],
                settings().request(),
                job.cancellation.clone(),
                LIMIT,
                Pass::Whole,
            )
            .await;
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(
            job.finish(&[0; 8000], settings().request())
                .await
                .unwrap_err(),
            CANCELLED
        );
    }

    #[test]
    fn joins_cjk_without_extra_spaces() {
        let mut result = Some(part("第一句。"));
        append(&mut result, part("第二句。"));
        assert_eq!(result.unwrap().text, "第一句。第二句。");
    }

    #[tokio::test]
    async fn busy_worker_never_blocks_or_advances_the_capture_offset() {
        let engine = VoiceEngine::default();
        let mut job = Background::new(&engine, settings()).unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        job.parts
            .push(fake(tokio::spawn(async move { rx.await.unwrap() }), 0, 100));
        job.through = 100;
        let mut pcm = vec![0; 3200];
        pcm.extend(vec![3000; 16000 * 6]);
        pcm.extend(vec![0; 16000]);
        job.push(&pcm);
        assert_eq!(job.through, 100);
        assert_eq!(job.parts.len(), 1);
        tx.send(Ok(part("First"))).unwrap();
        engine.interrupt();
        assert_eq!(
            job.finish(&pcm, settings().request()).await.unwrap_err(),
            CANCELLED
        );
    }

    #[test]
    fn aligns_overlapping_words_without_removing_intentional_repeats() {
        let mut a = part("Please check the server server log.");
        a.words = vec![
            ("server".into(), 900, 1200),
            ("server".into(), 1260, 1530),
            ("log.".into(), 1600, 1950),
        ];
        let mut b = part("Server log files again.");
        b.words = vec![
            ("Server".into(), 240, 550),
            ("log".into(), 610, 1000),
            ("files".into(), 1050, 1500),
        ];
        let mut windows = [
            Window {
                start: 0,
                end: 2 * RATE,
                value: a,
            },
            Window {
                start: RATE,
                end: 3 * RATE,
                value: b,
            },
        ];
        assert_eq!(
            stitch(&windows).unwrap().text,
            "Please check the server server log files again."
        );
        windows[1].value.words.clear();
        // Text-overlap fallback still stitches when contiguous >= 2 words overlap ("server log").
        assert_eq!(
            stitch(&windows).unwrap().text,
            "Please check the server server log files again."
        );
        windows[1].value.text = "Completely different tail.".into();
        assert!(stitch(&windows).is_none());
    }

    #[test]
    fn tolerates_250ms_drift_casing_punctuation_and_prefers_bigram_over_single_word() {
        let mut a = part("Take the first the blue route now.");
        a.words = vec![
            ("the".into(), 600, 750),
            ("first".into(), 760, 950),
            ("the".into(), 980, 1100),
            ("blue".into(), 1120, 1340),
            ("route".into(), 1360, 1600),
            ("now.".into(), 1620, 1900),
        ];
        // Shifted +250 ms and changed casing/punctuation ("Blue," vs "blue").
        let mut b = part("BLUE, route now and stop.");
        b.words = vec![
            ("Blue,".into(), 370, 590),
            ("route".into(), 610, 850),
            ("now".into(), 870, 1150),
            ("and".into(), 1180, 1360),
            ("stop.".into(), 1380, 1650),
        ];
        let windows = [
            Window { start: 0, end: 2 * RATE, value: a },
            Window { start: RATE, end: 3 * RATE, value: b },
        ];
        assert_eq!(
            stitch(&windows).unwrap().text,
            "Take the first the blue route now and stop."
        );
    }

    #[test]
    fn anchors_skips_unmatched_token_instead_of_dropping_window() {
        let mut a = part("Check foo bar baz ok.");
        a.words = vec![
            ("Check".into(), 100, 250),
            ("missingtoken".into(), 260, 300),
            ("bar".into(), 310, 500),
            ("baz".into(), 520, 750),
        ];
        let w = Window { start: 0, end: 2 * RATE, value: a };
        let parsed = anchors(&w).unwrap();
        assert_eq!(parsed.iter().map(|x| x.2.as_str()).collect::<Vec<_>>(), vec!["check", "bar", "baz"]);
    }

    #[tokio::test]
    async fn steady_speech_schedules_an_overlapping_window_before_stop() {
        let engine = VoiceEngine::default();
        let mut job = Background::new(&engine, settings()).unwrap();
        let audio = vec![2500; STRIDE];
        job.push(&audio);
        assert_eq!(job.through, STRIDE);
        assert_eq!(job.next_start, STRIDE - OVERLAP);
        // Interrupt before yielding so this test never starts a real recognizer.
        engine.interrupt();
        assert_eq!(
            job.finish(&audio, settings().request()).await.unwrap_err(),
            CANCELLED
        );
        assert!(!*engine.ready.borrow());
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires Windows, T3 Desktop and Nano on disk"]
    async fn windows_pause_latency() {
        replay(false).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires Windows, T3 Desktop and Nano on disk"]
    async fn windows_continuous_latency() {
        replay(true).await;
    }

    // SAPI generates the whole fixture in memory. Replay at wall-clock speed
    // with a cold worker and compare the wait after stop with a warm full pass.
    #[cfg(windows)]
    async fn replay(continuous: bool) {
        let script = r#"
          $ErrorActionPreference='Stop'
          Add-Type -AssemblyName System.Speech
          $s=New-Object System.Speech.Synthesis.SpeechSynthesizer
          $m=New-Object IO.MemoryStream
          $s.SetOutputToAudioStream($m,[System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(16000,16,1))
          if ($env:PULSE_CONTINUOUS -eq 'yes') {
            $s.Speak('First open the project in the editor and check the database connection before you start the server and then open the terminal and run the complete test suite for the application on the development machine before you review the changes in the configuration file and update the documentation for the next release and save the report.')
          } else {
          $s.Speak('First open the project in the editor and check the database connection before you start the server.')
          $m.Write((New-Object byte[] 24000),0,24000)
          $s.Speak('Next open the terminal and run the complete test suite for the application on the development machine.')
          $m.Write((New-Object byte[] 24000),0,24000)
          $s.Speak('Finally review the changes in the configuration file and update the documentation for the next release.')
          $m.Write((New-Object byte[] 24000),0,24000)
          $s.Speak('Save the report.')
          }
          $s.Dispose()
          $a=$m.ToArray()
          [Console]::OpenStandardOutput().Write($a,0,$a.Length)
        "#;
        let audio = tokio::process::Command::new("powershell.exe")
            .args(["-NonInteractive", "-NoProfile", "-Command", script])
            .env("PULSE_CONTINUOUS", if continuous { "yes" } else { "no" })
            .creation_flags(0x08000000)
            .output()
            .await
            .unwrap();
        assert!(audio.status.success());
        let pcm: Vec<_> = audio
            .stdout
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert!(pcm.len() > 16_000 * 15);
        let engine = VoiceEngine::default();
        let config = settings();
        let mut job = Background::new(&engine, settings()).unwrap().start();
        let mut warm_ms = None;
        let start = tokio::time::Instant::now();
        for end in (800..pcm.len()).step_by(800) {
            tokio::time::sleep_until(start + Duration::from_micros(end as u64 * 1000 / 16)).await;
            job.push(&pcm[..end]);
            if warm_ms.is_none() && *engine.ready.borrow() {
                warm_ms = Some(start.elapsed().as_millis());
            }
        }
        let done = job
            .parts
            .iter()
            .filter(|task| task.value.is_finished())
            .count();
        let through = job.through;
        let overlaps = job
            .parts
            .windows(2)
            .filter(|pair| pair[0].end > pair[1].start)
            .count();
        let stop = Instant::now();
        let result = job.finish(&pcm, config.request()).await.unwrap();
        let wait = stop.elapsed().as_millis();
        let baseline = engine.recognize(&pcm, config.request()).await.unwrap();
        println!("continuous={continuous} warm_ms={warm_ms:?} overlaps={overlaps}");
        assert!(warm_ms.is_some());
        if continuous {
            assert!(overlaps > 0);
        }
        println!(
            "clip_ms={} completed_before_stop={} split_ms={} full_ms={} stop_ms={}",
            pcm.len() / 16,
            done,
            through / 16,
            baseline.elapsed_ms,
            wait
        );
        println!("Baseline (synthetic): {}", baseline.text);
        println!("Rolling (synthetic): {}", result.text);
        assert!(done >= 1);
        assert!(result.words.is_empty());
        let text = result.text.to_lowercase();
        for word in ["database", "terminal", "documentation", "report"] {
            assert_eq!(text.matches(word).count(), 1, "{word}");
        }
    }
}
