//! Cheap pause detector used to split long dictation into chunks at natural
//! pauses. Works on 16 kHz mono i16 PCM in 20 ms frames, incrementally: each
//! `push` only analyses frames it has not seen yet and never allocates.
//!
//! Classification per frame (RMS energy) against an adaptive noise floor (the
//! minimum frame energy over the last ~1.5-3 s, via two rolling blocks):
//! * speech: `e > floor * 3 + 100`
//! * quiet:  `e <= floor * 2 + 40`
//! * anything in between is ambiguous: it breaks a quiet run but is not speech.
//!
//! A boundary is reported only inside an unbroken quiet run of >= 200 ms (so
//! >= 100 ms of quiet on each side of the cut), once the current segment holds
//! some real speech and the cut would make it >= 2 s long. No pause, no cut.

const RATE: usize = 16_000;
const FRAME: usize = RATE / 50; // 20 ms
const MIN_SEGMENT: usize = 2 * RATE;
const MIN_GAP: usize = 10 * FRAME; // 200 ms quiet run => 100 ms padding per side
const MIN_SPEECH_FRAMES: u32 = 15; // 300 ms of speech-classified frames
const FLOOR_BLOCK: u32 = 75; // 1.5 s per min-tracking block
const SPEECH_RATIO: f32 = 3.0;
const SPEECH_ABS: f32 = 100.0;
const QUIET_RATIO: f32 = 2.0;
const QUIET_ABS: f32 = 40.0;

#[derive(Default)]
pub(crate) struct PauseDetector {
    pos: usize,         // next unanalysed sample (frame aligned)
    seg_start: usize,   // last returned boundary (0 initially)
    speech_frames: u32, // speech frames since seg_start
    quiet_start: Option<usize>,
    quiet_peak: f32,
    cur_min: f32,
    prev_min: f32,
    block_n: u32,
    have_prev: bool,
}

fn rms(frame: &[i16]) -> f32 {
    let sum: i64 = frame.iter().map(|&s| (s as i64) * (s as i64)).sum();
    ((sum as f64 / frame.len().max(1) as f64).sqrt()) as f32
}

impl PauseDetector {
    /// Feed the whole (growing) recording. Returns at most one new absolute,
    /// exclusive split index per call; call again to continue analysis.
    pub(crate) fn push(&mut self, pcm: &[i16]) -> Option<usize> {
        if pcm.len() < self.pos {
            *self = Self::default(); // buffer was replaced; start over
        }
        while self.pos + FRAME <= pcm.len() {
            let start = self.pos;
            let e = rms(&pcm[start..start + FRAME]);
            self.pos += FRAME;

            self.cur_min = if self.block_n == 0 {
                e
            } else {
                self.cur_min.min(e)
            };
            self.block_n += 1;
            let floor = if self.have_prev {
                self.prev_min.min(self.cur_min)
            } else {
                self.cur_min
            };
            if self.block_n == FLOOR_BLOCK {
                self.prev_min = self.cur_min;
                self.have_prev = true;
                self.block_n = 0;
            }

            if e > floor * SPEECH_RATIO + SPEECH_ABS {
                self.speech_frames += 1;
                self.quiet_start = None;
                continue;
            }
            // A sustained vowel can itself become the rolling minimum.
            // Never mistake loud steady audio for a gap.
            if e > 650.0 || e > floor * QUIET_RATIO + QUIET_ABS {
                self.quiet_start = None;
                continue;
            }
            // The first real silence after sustained speech can lower the
            // noise estimate. Exclude soft syllables that only qualified under
            // the old, noisier threshold before accepting the shorter gap.
            if self.quiet_start.is_none() || self.quiet_peak > floor * QUIET_RATIO + QUIET_ABS {
                self.quiet_start = Some(start);
                self.quiet_peak = e;
            }
            self.quiet_peak = self.quiet_peak.max(e);
            let qs = self.quiet_start.unwrap();
            if self.speech_frames >= MIN_SPEECH_FRAMES && self.pos - qs >= MIN_GAP {
                let cut = qs + (self.pos - qs) / 2;
                if cut >= self.seg_start + MIN_SEGMENT {
                    self.seg_start = cut;
                    self.speech_frames = 0;
                    return Some(cut);
                }
            }
        }
        None
    }
}

/// Conservative check for a final leftover chunk: false only when it looks
/// like silence/steady noise throughout. Biased towards `true`.
pub(crate) fn has_speech(pcm: &[i16]) -> bool {
    let frames = || pcm.chunks(FRAME).filter(|f| f.len() >= FRAME / 4);
    let floor = frames().map(rms).fold(f32::MAX, f32::min);
    if floor == f32::MAX {
        return false; // under 5 ms of audio
    }
    if floor > 400.0 {
        return true; // loud throughout: cannot tell, keep it
    }
    let thresh = (floor * QUIET_RATIO + QUIET_ABS).max(60.0);
    frames().filter(|f| rms(f) > thresh).take(2).count() >= 2
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
        }
    }

    /// Builds a signal; tracks speech intervals so cuts can be validated.
    struct Sig {
        pcm: Vec<i16>,
        speech: Vec<(usize, usize)>,
        rng: Rng,
        noise: f32,
    }
    impl Sig {
        fn new(noise: f32) -> Self {
            Sig {
                pcm: vec![],
                speech: vec![],
                rng: Rng(0x9e3779b97f4a7c15),
                noise,
            }
        }
        fn quiet(&mut self, ms: usize) -> &mut Self {
            self.add(ms, 0.0)
        }
        fn talk(&mut self, ms: usize, amp: f32) -> &mut Self {
            let s = self.pcm.len();
            self.add(ms, amp);
            self.speech.push((s, self.pcm.len()));
            self
        }
        fn add(&mut self, ms: usize, amp: f32) -> &mut Self {
            for _ in 0..ms * RATE / 1000 {
                let t = self.pcm.len();
                // syllables: 160 ms on, 40 ms at 25 %
                let env = if t % 3200 < 2560 { 1.0 } else { 0.25 };
                let ph = t as f32 * 2.0 * std::f32::consts::PI / RATE as f32;
                let v = amp * env * (0.6 * (ph * 180.0).sin() + 0.4 * (ph * 540.0).sin())
                    + self.noise * self.rng.next() * 1.7;
                self.pcm.push(v.clamp(-32768.0, 32767.0) as i16);
            }
            self
        }
        fn set_noise(&mut self, n: f32) -> &mut Self {
            self.noise = n;
            self
        }
        /// every cut must sit >= 100 ms away from any speech
        fn check(&self, cuts: &[usize]) {
            for &c in cuts {
                for &(a, b) in &self.speech {
                    assert!(
                        c + 1600 <= a || c >= b + 1600,
                        "cut {c} too close to speech {a}..{b}"
                    );
                }
            }
            assert!(cuts.windows(2).all(|w| w[0] < w[1]));
        }
    }

    fn run(pcm: &[i16], step: usize) -> Vec<usize> {
        let mut d = PauseDetector::default();
        let mut cuts = vec![];
        let mut n = 0;
        while n < pcm.len() {
            n = (n + step).min(pcm.len());
            while let Some(c) = d.push(&pcm[..n]) {
                cuts.push(c);
            }
        }
        cuts
    }

    fn sentences(noise: f32) -> Sig {
        let mut s = Sig::new(noise);
        s.quiet(500);
        for _ in 0..4 {
            s.talk(2000, 3000.0)
                .quiet(400)
                .talk(2500, 2500.0)
                .quiet(350)
                .talk(2000, 3500.0)
                .quiet(700);
        }
        s
    }

    #[test]
    fn cuts_at_pauses_after_two_seconds() {
        let s = sentences(30.0);
        let cuts = run(&s.pcm, 800);
        s.check(&cuts);
        assert!(cuts.len() >= 3, "{cuts:?}");
        let mut prev = 0;
        for &c in &cuts {
            assert!(c - prev >= MIN_SEGMENT);
            assert!(has_speech(&s.pcm[prev..c]));
            prev = c;
        }
    }

    #[test]
    fn chunk_size_independent() {
        let s = sentences(80.0);
        let base = run(&s.pcm, 800);
        assert!(!base.is_empty());
        for step in [1, 321, 777, 7919, s.pcm.len()] {
            assert_eq!(run(&s.pcm, step), base, "step {step}");
        }
    }

    #[test]
    fn a_fifth_of_a_second_is_enough_for_a_natural_boundary() {
        let mut s = Sig::new(10.0);
        s.quiet(200).talk(2200, 3000.0).quiet(200);
        assert_eq!(run(&s.pcm, 800), [RATE * 5 / 2]);
    }

    #[test]
    fn varying_noise() {
        let mut s = Sig::new(20.0);
        s.quiet(500).talk(6500, 3000.0).quiet(600);
        s.set_noise(300.0).quiet(3000).talk(7000, 4000.0).quiet(700);
        s.set_noise(60.0).quiet(1000).talk(6500, 1500.0).quiet(800);
        let cuts = run(&s.pcm, 800);
        s.check(&cuts);
        assert!(cuts.len() >= 2, "{cuts:?}");
    }

    #[test]
    fn continuous_speech_never_cut() {
        let mut s = Sig::new(100.0);
        s.quiet(300).talk(20_000, 3000.0);
        assert!(run(&s.pcm, 800).is_empty());
        let mut held = s.pcm[..5 * RATE].to_vec();
        held.extend(vec![2500; 5 * RATE]);
        assert!(run(&held, 800).is_empty());
        // short (< 200 ms) pauses do not qualify either
        let mut s = Sig::new(50.0);
        for _ in 0..10 {
            s.talk(1500, 3000.0).quiet(160);
        }
        assert!(run(&s.pcm, 800).is_empty());
    }

    #[test]
    fn repeated_silence_no_duplicates() {
        let mut s = Sig::new(40.0);
        s.talk(7000, 3000.0).quiet(10_000).quiet(5_000);
        let cuts = run(&s.pcm, 800);
        assert_eq!(cuts.len(), 1);
        s.check(&cuts);
        // pure silence never cuts
        let q = Sig::new(40.0).quiet(30_000).pcm.clone();
        assert!(run(&q, 800).is_empty());
        // more speech later gives exactly one more, after it
        s.talk(6500, 3000.0).quiet(2000);
        let cuts2 = run(&s.pcm, 800);
        assert_eq!(cuts2.len(), 2);
        assert_eq!(cuts2[0], cuts[0]);
        s.check(&cuts2);
    }

    #[test]
    fn has_speech_quiet_tail() {
        assert!(!has_speech(&[]));
        assert!(!has_speech(&vec![0; 16000]));
        assert!(!has_speech(&Sig::new(40.0).quiet(2000).pcm));
        assert!(!has_speech(&Sig::new(200.0).quiet(2000).pcm));
        assert!(has_speech(
            &Sig::new(40.0).quiet(800).talk(300, 250.0).quiet(800).pcm
        ));
        assert!(has_speech(&Sig::new(5.0).talk(400, 3000.0).pcm)); // all speech
        assert!(has_speech(&Sig::new(500.0).quiet(1000).pcm)); // loud: keep
    }

    #[test]
    fn buffer_reset() {
        let s = sentences(30.0);
        let mut d = PauseDetector::default();
        while d.push(&s.pcm).is_some() {}
        assert_eq!(d.push(&s.pcm[..1000]), None);
        assert_eq!(run(&s.pcm, 800)[0], {
            let mut d2 = PauseDetector::default();
            d2.push(&s.pcm).unwrap()
        });
    }
}
