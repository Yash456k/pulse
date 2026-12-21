//! Portable PCM conversion, streaming resampling and device-config ranking for Pulse.
//!
//! Kept free of OS and audio-driver crates so the conversion pipeline and its tests
//! compile and run identically on Windows, Linux and macOS.

use super::SAMPLE_RATE;

/// Converts a raw audio sample into normalized floating-point range `[-1.0, 1.0]`.
pub(crate) trait PcmSample: Copy {
    fn to_f32(self) -> f32;
}

impl PcmSample for f32 {
    #[inline]
    fn to_f32(self) -> f32 {
        if self.is_finite() {
            self.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
}

impl PcmSample for f64 {
    #[inline]
    fn to_f32(self) -> f32 {
        if self.is_finite() {
            (self as f32).clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
}

impl PcmSample for i8 {
    #[inline]
    fn to_f32(self) -> f32 {
        f32::from(self) / 128.0
    }
}

impl PcmSample for i16 {
    #[inline]
    fn to_f32(self) -> f32 {
        f32::from(self) / 32768.0
    }
}

impl PcmSample for i32 {
    #[inline]
    fn to_f32(self) -> f32 {
        (f64::from(self) / 2_147_483_648.0) as f32
    }
}

impl PcmSample for i64 {
    #[inline]
    fn to_f32(self) -> f32 {
        (self as f64 / 9_223_372_036_854_775_808.0) as f32
    }
}

impl PcmSample for u8 {
    #[inline]
    fn to_f32(self) -> f32 {
        (f32::from(self) - 128.0) / 128.0
    }
}

impl PcmSample for u16 {
    #[inline]
    fn to_f32(self) -> f32 {
        (f32::from(self) - 32768.0) / 32768.0
    }
}

impl PcmSample for u32 {
    #[inline]
    fn to_f32(self) -> f32 {
        ((f64::from(self) - 2_147_483_648.0) / 2_147_483_648.0) as f32
    }
}

impl PcmSample for u64 {
    #[inline]
    fn to_f32(self) -> f32 {
        ((self as f64 - 9_223_372_036_854_775_808.0) / 9_223_372_036_854_775_808.0) as f32
    }
}

/// Quantizes a normalized `[-1.0, 1.0]` sample to signed PCM16.
///
/// Uses a `32768.0` scale factor so every `i16` value round-trips bit-exact through
/// `PcmSample::to_f32` and `f32_to_i16`. Non-finite inputs become silence (`0`).
#[inline]
pub(crate) fn f32_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    (sample * 32768.0)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Averages interleaved multi-channel samples into mono `f32` frames.
/// Any trailing partial frame is ignored.
pub(crate) fn downmix_interleaved<T: PcmSample>(
    interleaved: &[T],
    channels: usize,
    out: &mut Vec<f32>,
) {
    if channels == 0 || interleaved.is_empty() {
        return;
    }
    if channels == 1 {
        out.reserve(interleaved.len());
        out.extend(interleaved.iter().copied().map(PcmSample::to_f32));
        return;
    }
    let frames = interleaved.len() / channels;
    out.reserve(frames);
    let inv = 1.0 / channels as f64;
    for frame in interleaved.chunks_exact(channels) {
        let sum: f64 = frame.iter().copied().map(|s| f64::from(s.to_f32())).sum();
        out.push((sum * inv) as f32);
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

enum ResampleMode {
    Passthrough,
    /// Exact rational box-filter integrator (`num > den`): averages each output interval
    /// of length `num / den` input samples so downsampling (e.g. 48/44.1 kHz -> 16 kHz)
    /// stays phase-exact with built-in anti-aliasing and zero floating-point drift.
    Downsample {
        num: u64,
        den: u64,
        rem: u64,
        acc: f64,
    },
    /// Exact rational linear interpolator (`num < den`) for low-rate mics (e.g. 8 kHz HFP).
    Upsample {
        num: u64,
        den: u64,
        prev: Option<f64>,
        phase: u64,
    },
}

/// Streaming mono resampler that emits signed 16-bit PCM at `out_rate` (normally 16 kHz).
pub(crate) struct PcmResampler {
    mode: ResampleMode,
}

impl PcmResampler {
    pub(crate) fn new(in_rate: u32, out_rate: u32) -> Result<Self, String> {
        if in_rate == 0 || out_rate == 0 {
            return Err("Invalid microphone sample rate".into());
        }
        let g = gcd(u64::from(in_rate), u64::from(out_rate));
        let num = u64::from(in_rate) / g;
        let den = u64::from(out_rate) / g;
        let mode = if num == den {
            ResampleMode::Passthrough
        } else if num > den {
            ResampleMode::Downsample {
                num,
                den,
                rem: num,
                acc: 0.0,
            }
        } else {
            ResampleMode::Upsample {
                num,
                den,
                prev: None,
                phase: 0,
            }
        };
        Ok(Self { mode })
    }

    pub(crate) fn push_mono(&mut self, mono: &[f32], out: &mut Vec<i16>) {
        if mono.is_empty() {
            return;
        }
        match &mut self.mode {
            ResampleMode::Passthrough => {
                out.reserve(mono.len());
                out.extend(mono.iter().copied().map(f32_to_i16));
            }
            ResampleMode::Downsample { num, den, rem, acc } => {
                let n = *num;
                let d = *den;
                let inv_num = 1.0 / (n as f64);
                let est = ((mono.len() as u64).saturating_mul(d) / n) as usize + 1;
                out.reserve(est);
                for &raw in mono {
                    let x = if raw.is_finite() {
                        f64::from(raw.clamp(-1.0, 1.0))
                    } else {
                        0.0
                    };
                    if *rem > d {
                        *acc += x * (d as f64);
                        *rem -= d;
                    } else {
                        *acc += x * (*rem as f64);
                        out.push(f32_to_i16((*acc * inv_num) as f32));
                        let leftover = d - *rem;
                        *acc = x * (leftover as f64);
                        *rem = n - leftover;
                    }
                }
            }
            ResampleMode::Upsample {
                num,
                den,
                prev,
                phase,
            } => {
                let n = *num;
                let d = *den;
                let inv_den = 1.0 / (d as f64);
                let est = ((mono.len() as u64).saturating_mul(d) / n) as usize + 2;
                out.reserve(est);
                for &raw in mono {
                    let curr = if raw.is_finite() {
                        f64::from(raw.clamp(-1.0, 1.0))
                    } else {
                        0.0
                    };
                    let Some(p) = *prev else {
                        out.push(f32_to_i16(curr as f32));
                        *prev = Some(curr);
                        *phase = n;
                        continue;
                    };
                    while *phase < d {
                        let frac = (*phase as f64) * inv_den;
                        let val = p + (curr - p) * frac;
                        out.push(f32_to_i16(val as f32));
                        *phase += n;
                    }
                    *phase -= d;
                    *prev = Some(curr);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn push_interleaved<T: PcmSample>(
        &mut self,
        interleaved: &[T],
        channels: usize,
        out: &mut Vec<i16>,
    ) {
        let mut mono = Vec::new();
        downmix_interleaved(interleaved, channels, &mut mono);
        self.push_mono(&mono, out);
    }

    /// Emits any buffered final sample when capture finishes cleanly.
    pub(crate) fn flush(&mut self, out: &mut Vec<i16>) {
        match &mut self.mode {
            ResampleMode::Passthrough => {}
            ResampleMode::Downsample { num, rem, acc, .. } => {
                let filled = num.saturating_sub(*rem);
                if filled > 0 && filled.saturating_mul(2) >= *num {
                    out.push(f32_to_i16((*acc / (filled as f64)) as f32));
                }
                *acc = 0.0;
                *rem = *num;
            }
            ResampleMode::Upsample {
                num,
                den,
                prev,
                phase,
            } => {
                if let Some(last) = prev.take() {
                    while *phase < *den {
                        out.push(f32_to_i16(last as f32));
                        *phase += *num;
                    }
                }
                *phase = 0;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Device-format selection and Unix helper rules
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SampleKind {
    I16,
    F32,
    I32,
    U16,
    F64,
    I8,
    U8,
    I64,
    U32,
    U64,
}

impl SampleKind {
    fn rank(self) -> u8 {
        match self {
            Self::I16 => 0,
            Self::F32 => 1,
            Self::I32 => 2,
            Self::U16 => 3,
            Self::F64 => 4,
            Self::I8 => 5,
            Self::U8 => 6,
            Self::I64 => 7,
            Self::U32 => 8,
            Self::U64 => 9,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FormatCandidate {
    pub index: usize,
    pub channels: u16,
    pub min_rate: u32,
    pub max_rate: u32,
    pub format: SampleKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChosenFormat {
    pub index: usize,
    pub rate: u32,
}

/// Picks the best sample rate within `[min_rate, max_rate]` for converting to `target_rate`.
pub(crate) fn choose_rate_in_range(min_rate: u32, max_rate: u32, target_rate: u32) -> Option<u32> {
    if min_rate == 0 || max_rate == 0 || min_rate > max_rate || target_rate == 0 {
        return None;
    }
    let preferred = [
        target_rate,
        48_000,
        32_000,
        44_100,
        24_000,
        22_050,
        96_000,
        88_200,
        12_000,
        8_000,
    ];
    for rate in preferred {
        if min_rate <= rate && rate <= max_rate {
            return Some(rate);
        }
    }
    if min_rate >= target_rate {
        Some(min_rate)
    } else {
        Some(max_rate)
    }
}

/// Ranks supported device format ranges from best to worst for 16 kHz mono speech capture.
pub(crate) fn rank_configs(candidates: &[FormatCandidate], target_rate: u32) -> Vec<ChosenFormat> {
    let mut ranked: Vec<((u8, u8, u16, u32, u8, usize), ChosenFormat)> = candidates
        .iter()
        .filter(|c| c.channels > 0)
        .filter_map(|c| {
            let rate = choose_rate_in_range(c.min_rate, c.max_rate, target_rate)?;
            let rate_rank = if rate == target_rate {
                0
            } else if rate > target_rate && rate % target_rate == 0 && rate <= 96_000 {
                1
            } else if rate > target_rate && rate <= 96_000 {
                2
            } else if rate > 96_000 {
                3
            } else {
                4
            };
            let channel_rank = match c.channels {
                1 => 0,
                2 => 1,
                3..=8 => 2,
                _ => 3,
            };
            let key = (
                rate_rank,
                channel_rank,
                c.channels,
                // Do less resampling before using the sample format as a tie breaker.
                rate.abs_diff(target_rate),
                c.format.rank(),
                c.index,
            );
            Some((
                key,
                ChosenFormat {
                    index: c.index,
                    rate,
                },
            ))
        })
        .collect();
    ranked.sort_by_key(|(key, _)| *key);
    ranked.into_iter().map(|(_, chosen)| chosen).collect()
}

/// `prepare_text` normalizes line endings to CRLF for Windows controls; convert back to LF
/// before writing to Linux and macOS clipboards.
pub(crate) fn unix_clipboard_text(prepared_text: &str) -> String {
    prepared_text.replace("\r\n", "\n")
}

/// Avoids duplicate `"default"` IDs (already exposed as the top system-default choice)
/// and skips Linux ALSA's silent `"null"` sink/source plugin.
pub(crate) fn should_skip_device_name(name: &str, is_linux: bool) -> bool {
    let trimmed = name.trim();
    trimmed == "default" || (is_linux && trimmed == "null")
}

/// True when a default stream config is within normal speech capture bounds.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn is_sane_default_config(channels: u16, rate: u32) -> bool {
    (1..=8).contains(&channels) && (8_000..=192_000).contains(&rate)
}

pub(crate) const TARGET_CHUNK_SAMPLES: usize = SAMPLE_RATE as usize / 20;

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn sine_f32(rate: u32, freq_hz: f64, frames: usize, amp: f64) -> Vec<f32> {
        (0..frames)
            .map(|i| ((i as f64 * freq_hz * TAU / f64::from(rate)).sin() * amp) as f32)
            .collect()
    }

    fn zero_crossings(pcm: &[i16]) -> usize {
        pcm.windows(2)
            .filter(|w| (w[0] <= 0 && w[1] > 0) || (w[0] >= 0 && w[1] < 0))
            .count()
    }

    #[test]
    fn i16_round_trips_bit_exact() {
        for sample in i16::MIN..=i16::MAX {
            assert_eq!(f32_to_i16(sample.to_f32()), sample);
        }
    }

    #[test]
    fn sample_formats_convert_and_clamp_safely() {
        assert_eq!(f32_to_i16(0.0f32.to_f32()), 0);
        assert_eq!(f32_to_i16(1.0f32.to_f32()), i16::MAX);
        assert_eq!(f32_to_i16((-1.0f32).to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(2.5f32.to_f32()), i16::MAX);
        assert_eq!(f32_to_i16((-2.5f32).to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(f32::NAN.to_f32()), 0);
        assert_eq!(f32_to_i16(f32::INFINITY.to_f32()), 0);
        assert_eq!(f32_to_i16(f32::NEG_INFINITY.to_f32()), 0);
        assert_eq!(f32_to_i16(f32::NAN), 0);
        assert_eq!(f32_to_i16(f32::INFINITY), 0);

        assert_eq!(f32_to_i16(0.5f64.to_f32()), 16384);
        assert_eq!(f32_to_i16(f64::NAN.to_f32()), 0);

        assert_eq!(f32_to_i16(0i8.to_f32()), 0);
        assert_eq!(f32_to_i16(i8::MIN.to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(127i8.to_f32()), 32512);

        assert_eq!(f32_to_i16(0i32.to_f32()), 0);
        assert_eq!(f32_to_i16(i32::MIN.to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(i32::MAX.to_f32()), i16::MAX);

        assert_eq!(f32_to_i16(0i64.to_f32()), 0);
        assert_eq!(f32_to_i16(i64::MIN.to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(i64::MAX.to_f32()), i16::MAX);

        assert_eq!(f32_to_i16(128u8.to_f32()), 0);
        assert_eq!(f32_to_i16(0u8.to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(255u8.to_f32()), 32512);

        assert_eq!(f32_to_i16(32768u16.to_f32()), 0);
        assert_eq!(f32_to_i16(0u16.to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(u16::MAX.to_f32()), i16::MAX);

        assert_eq!(f32_to_i16((1u32 << 31).to_f32()), 0);
        assert_eq!(f32_to_i16(0u32.to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(u32::MAX.to_f32()), i16::MAX);

        assert_eq!(f32_to_i16((1u64 << 63).to_f32()), 0);
        assert_eq!(f32_to_i16(0u64.to_f32()), i16::MIN);
        assert_eq!(f32_to_i16(u64::MAX.to_f32()), i16::MAX);
    }

    #[test]
    fn downmix_averages_channels_and_handles_edge_cases() {
        let mut out = Vec::new();
        downmix_interleaved::<f32>(&[0.5, -0.5, 1.0, 0.0, 0.25, 0.75], 2, &mut out);
        assert_eq!(out, vec![0.0, 0.5, 0.5]);

        out.clear();
        downmix_interleaved::<f32>(&[1.0, 0.0, 0.0, 0.0, 0.4, 0.4, 0.4, 0.4], 4, &mut out);
        assert!((out[0] - 0.25).abs() < 1e-6);
        assert!((out[1] - 0.4).abs() < 1e-6);

        // Trailing incomplete frame and zero channels never panic.
        out.clear();
        downmix_interleaved::<f32>(&[0.5, 0.5, 0.9], 2, &mut out);
        assert_eq!(out, vec![0.5]);

        out.clear();
        downmix_interleaved::<f32>(&[0.5, 0.5], 0, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn passthrough_preserves_16khz_i16_exactly() {
        let input: Vec<i16> = vec![i16::MIN, -12345, -1, 0, 1, 12345, i16::MAX];
        let mut r = PcmResampler::new(16_000, 16_000).unwrap();
        let mut out = Vec::new();
        r.push_interleaved(&input, 1, &mut out);
        r.flush(&mut out);
        assert_eq!(out, input);
    }

    #[test]
    fn downsamples_48k_44k1_and_96k_to_exact_16k_counts() {
        for rate in [48_000u32, 44_100, 96_000, 32_000] {
            let tone = sine_f32(rate, 440.0, rate as usize, 0.5);
            let mut r = PcmResampler::new(rate, SAMPLE_RATE).unwrap();
            let mut out = Vec::new();
            r.push_mono(&tone, &mut out);
            r.flush(&mut out);
            assert_eq!(out.len(), SAMPLE_RATE as usize, "rate={rate}");

            // 1 second of 440 Hz tone has ~880 zero crossings and ~16384 peak.
            let crossings = zero_crossings(&out);
            assert!(
                (870..=890).contains(&crossings),
                "rate={rate} crossings={crossings}"
            );
            let peak = out.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!((15_500..=16_500).contains(&peak), "rate={rate} peak={peak}");
        }
    }

    #[test]
    fn downsample_box_filter_attenuates_nyquist_noise() {
        // 48 kHz alternating full-scale Nyquist tone (+0.8, -0.8, ...). Naive 3:1
        // decimation aliases it at full amplitude (26214); 3-sample averaging cuts it by 3x.
        let nyquist: Vec<f32> = (0..4800)
            .map(|i| if i % 2 == 0 { 0.8 } else { -0.8 })
            .collect();
        let mut r = PcmResampler::new(48_000, SAMPLE_RATE).unwrap();
        let mut out = Vec::new();
        r.push_mono(&nyquist, &mut out);
        let peak = out.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(
            peak < 10_000,
            "expected box filter attenuation, got peak {peak}"
        );
    }

    #[test]
    fn upsamples_8k_and_11025_to_exact_16k_and_preserves_dc() {
        for rate in [8_000u32, 11_025] {
            let dc = vec![0.25f32; rate as usize];
            let mut r = PcmResampler::new(rate, SAMPLE_RATE).unwrap();
            let mut out = Vec::new();
            r.push_mono(&dc, &mut out);
            r.flush(&mut out);
            assert_eq!(out.len(), SAMPLE_RATE as usize, "rate={rate}");
            assert!(
                out.iter().all(|&s| s == 8192),
                "rate={rate} drifted from DC"
            );
        }

        // 8 kHz -> 16 kHz interpolates midpoints cleanly.
        let mut r = PcmResampler::new(8_000, 16_000).unwrap();
        let mut out = Vec::new();
        r.push_mono(&[0.0, 0.5, 1.0], &mut out);
        r.flush(&mut out);
        assert_eq!(out, vec![0, 8192, 16384, 24576, 32767, 32767]);
    }

    #[test]
    fn resampling_is_invariant_to_streaming_chunk_boundaries() {
        for rate in [48_000u32, 44_100, 8_000] {
            let mono = sine_f32(rate, 330.0, 2000, 0.6);
            // Interleave into stereo where L = mono and R = mono * 0.5.
            let stereo: Vec<f32> = mono.iter().flat_map(|&s| [s, s * 0.5]).collect();

            let mut whole_r = PcmResampler::new(rate, SAMPLE_RATE).unwrap();
            let mut whole = Vec::new();
            whole_r.push_interleaved(&stereo, 2, &mut whole);
            whole_r.flush(&mut whole);

            for chunk_frames in [1usize, 7, 13, 128, 512] {
                let mut stream_r = PcmResampler::new(rate, SAMPLE_RATE).unwrap();
                let mut streamed = Vec::new();
                for slice in stereo.chunks(chunk_frames * 2) {
                    stream_r.push_interleaved(slice, 2, &mut streamed);
                }
                stream_r.flush(&mut streamed);
                assert_eq!(streamed, whole, "rate={rate} chunk_frames={chunk_frames}");
            }
        }
    }

    #[test]
    fn flush_emits_only_substantial_tail_and_is_idempotent() {
        let mut r = PcmResampler::new(48_000, 16_000).unwrap();
        let mut out = Vec::new();
        // 1 of 3 samples (< half bin): should not emit.
        r.push_mono(&[0.5], &mut out);
        r.flush(&mut out);
        assert!(out.is_empty());

        // 2 of 3 samples (>= half bin): should emit average (0.5 -> 16384).
        r.push_mono(&[0.5, 0.5], &mut out);
        r.flush(&mut out);
        assert_eq!(out, vec![16384]);
        // Second flush is a no-op.
        r.flush(&mut out);
        assert_eq!(out, vec![16384]);

        assert!(PcmResampler::new(0, 16_000).is_err());
        assert!(PcmResampler::new(16_000, 0).is_err());
    }

    #[test]
    fn config_selection_prefers_16k_mono_and_handles_alsa_and_coreaudio_ranges() {
        // Wide ALSA plugin range must pick 16 kHz instead of u32::MAX.
        assert_eq!(choose_rate_in_range(1, u32::MAX, SAMPLE_RATE), Some(16_000));
        assert_eq!(
            choose_rate_in_range(44_100, 48_000, SAMPLE_RATE),
            Some(48_000)
        );
        assert_eq!(
            choose_rate_in_range(44_100, 44_100, SAMPLE_RATE),
            Some(44_100)
        );
        assert_eq!(choose_rate_in_range(8_000, 8_000, SAMPLE_RATE), Some(8_000));
        assert_eq!(choose_rate_in_range(0, 48_000, SAMPLE_RATE), None);
        assert_eq!(choose_rate_in_range(48_000, 16_000, SAMPLE_RATE), None);

        let candidates = vec![
            FormatCandidate {
                index: 0,
                channels: 2,
                min_rate: 44_100,
                max_rate: 44_100,
                format: SampleKind::F32,
            },
            FormatCandidate {
                index: 1,
                channels: 1,
                min_rate: 48_000,
                max_rate: 48_000,
                format: SampleKind::F32,
            },
            FormatCandidate {
                index: 2,
                channels: 1,
                min_rate: 96_000,
                max_rate: 96_000,
                format: SampleKind::I16,
            },
            FormatCandidate {
                index: 3,
                channels: 0,
                min_rate: 16_000,
                max_rate: 16_000,
                format: SampleKind::I16,
            },
            FormatCandidate {
                index: 4,
                channels: 1,
                min_rate: 8_000,
                max_rate: 8_000,
                format: SampleKind::I16,
            },
        ];
        let ranked = rank_configs(&candidates, SAMPLE_RATE);
        assert_eq!(ranked.len(), 4);
        assert_eq!(
            ranked[0],
            ChosenFormat {
                index: 1,
                rate: 48_000
            }
        );
        assert_eq!(
            ranked[1],
            ChosenFormat {
                index: 2,
                rate: 96_000
            }
        );
        assert_eq!(
            ranked[2],
            ChosenFormat {
                index: 0,
                rate: 44_100
            }
        );
        assert_eq!(
            ranked[3],
            ChosenFormat {
                index: 4,
                rate: 8_000
            }
        );

        // Native 16 kHz mono I16 beats 48 kHz mono F32.
        let with_native = vec![
            candidates[1],
            FormatCandidate {
                index: 5,
                channels: 1,
                min_rate: 16_000,
                max_rate: 16_000,
                format: SampleKind::I16,
            },
        ];
        let ranked = rank_configs(&with_native, SAMPLE_RATE);
        assert_eq!(
            ranked[0],
            ChosenFormat {
                index: 5,
                rate: 16_000
            }
        );
    }

    #[test]
    fn unix_helpers_normalize_newlines_and_filter_reserved_names() {
        assert_eq!(unix_clipboard_text("a\r\nb\r\nc"), "a\nb\nc");
        assert_eq!(unix_clipboard_text("plain"), "plain");

        assert!(should_skip_device_name("default", true));
        assert!(should_skip_device_name(" default ", false));
        assert!(should_skip_device_name("null", true));
        assert!(!should_skip_device_name("null", false));
        assert!(!should_skip_device_name("MacBook Pro Microphone", false));
        assert!(!should_skip_device_name("pipewire", true));

        assert!(is_sane_default_config(1, 48_000));
        assert!(is_sane_default_config(2, 44_100));
        assert!(!is_sane_default_config(0, 48_000));
        assert!(!is_sane_default_config(16, 48_000));
        assert!(!is_sane_default_config(1, 384_000));
    }
}
