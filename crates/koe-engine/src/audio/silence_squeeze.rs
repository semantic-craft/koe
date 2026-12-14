//! Deterministic Pre-ASR silence squeezing and monotonic timestamp remapping for 16 kHz mono PCM16.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::f64::consts::PI;

/// Required sample rate (Hz) for Pre-ASR silence squeezing.
pub const SILENCE_SQUEEZE_SAMPLE_RATE: u32 = 16_000;

/// Analysis frame duration in milliseconds (`320` samples at 16 kHz).
pub const SILENCE_SQUEEZE_FRAME_MS: u64 = 20;

/// Samples per 20 ms analysis frame at 16 kHz mono.
pub const SILENCE_SQUEEZE_FRAME_SAMPLES: usize = 320;

/// Normalized RMS threshold corresponding to approximately `-54 dBFS` (`0.002`).
pub const SILENCE_SQUEEZE_RMS_THRESHOLD: f64 = 0.002;

/// Minimum contiguous silence duration (ms) before collapsing.
pub const SILENCE_SQUEEZE_MAX_SILENCE_MS: u64 = 2_000;

/// Leading and trailing silence (ms) preserved on each side of a collapsed pause (`250 + 250 = 500 ms`).
pub const SILENCE_SQUEEZE_KEEP_EDGE_MS: u64 = 250;

/// Raised-cosine fade duration (ms) applied on each side of a splice boundary.
pub const SILENCE_SQUEEZE_FADE_MS: u64 = 10;

const SAMPLES_PER_MS: usize = (SILENCE_SQUEEZE_SAMPLE_RATE as usize) / 1_000;

/// Tuning parameters for [`SilenceSqueezePlan`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SilenceSqueezeConfig {
    /// Normalized RMS gate (`[0.0, 1.0]`); frames strictly below this threshold are silent.
    pub rms_threshold: f64,
    /// Contiguous silent runs strictly longer than this duration (ms) are collapsed.
    pub max_silence_ms: u64,
    /// Silence kept on both the leading and trailing edges of a collapsed pause (ms).
    pub keep_edge_ms: u64,
    /// Raised-cosine fade ramp duration (ms) applied at splice boundaries.
    pub fade_ms: u64,
}

impl Default for SilenceSqueezeConfig {
    fn default() -> Self {
        Self {
            rms_threshold: SILENCE_SQUEEZE_RMS_THRESHOLD,
            max_silence_ms: SILENCE_SQUEEZE_MAX_SILENCE_MS,
            keep_edge_ms: SILENCE_SQUEEZE_KEEP_EDGE_MS,
            fade_ms: SILENCE_SQUEEZE_FADE_MS,
        }
    }
}

/// One contiguous slice of original audio retained in the squeezed timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqueezedSpan {
    /// Start offset in the squeezed timeline, in milliseconds.
    pub squeezed_start_ms: u64,
    /// Start offset in the original audio timeline, in milliseconds.
    pub orig_start_ms: u64,
    /// Duration of this retained span, in milliseconds.
    pub len_ms: u64,
    orig_start_sample: usize,
    sample_len: usize,
}

impl SqueezedSpan {
    /// Start sample index in the original 16 kHz mono buffer.
    #[must_use]
    pub const fn orig_start_sample(self) -> usize {
        self.orig_start_sample
    }

    /// Number of 16 kHz mono samples in this span.
    #[must_use]
    pub const fn sample_len(self) -> usize {
        self.sample_len
    }
}

/// Piecewise-linear plan collapsing long pauses while preserving exact original timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilenceSqueezePlan {
    original_samples: usize,
    squeezed_samples: usize,
    fade_samples: usize,
    spans: Vec<SqueezedSpan>,
}

impl SilenceSqueezePlan {
    /// Analyzes 16 kHz mono PCM16 samples with [`SilenceSqueezeConfig::default`].
    #[must_use]
    pub fn analyze_pcm16(samples: &[i16]) -> Self {
        Self::analyze_pcm16_with_config(samples, SilenceSqueezeConfig::default())
    }

    /// Analyzes 16 kHz mono PCM16 samples with custom configuration.
    #[must_use]
    pub fn analyze_pcm16_with_config(samples: &[i16], config: SilenceSqueezeConfig) -> Self {
        let threshold_sq = normalized_threshold_sq(config.rms_threshold);
        let frame_count = samples.len().div_ceil(SILENCE_SQUEEZE_FRAME_SAMPLES);
        let mut silent_frames = Vec::with_capacity(frame_count);
        for chunk in samples.chunks(SILENCE_SQUEEZE_FRAME_SAMPLES) {
            silent_frames.push(frame_is_silent_i16(chunk, threshold_sq));
        }
        build_plan(samples.len(), &silent_frames, config)
    }

    /// Analyzes little-endian 16 kHz mono PCM16 bytes with [`SilenceSqueezeConfig::default`].
    #[must_use]
    pub fn analyze_pcm16_le(pcm_le: &[u8]) -> Self {
        Self::analyze_pcm16_le_with_config(pcm_le, SilenceSqueezeConfig::default())
    }

    /// Analyzes little-endian 16 kHz mono PCM16 bytes with custom configuration.
    #[must_use]
    pub fn analyze_pcm16_le_with_config(pcm_le: &[u8], config: SilenceSqueezeConfig) -> Self {
        let total_samples = pcm_le.len() / 2;
        let threshold_sq = normalized_threshold_sq(config.rms_threshold);
        let frame_bytes = SILENCE_SQUEEZE_FRAME_SAMPLES * 2;
        let frame_count = total_samples.div_ceil(SILENCE_SQUEEZE_FRAME_SAMPLES);
        let mut silent_frames = Vec::with_capacity(frame_count);
        let aligned = &pcm_le[..total_samples * 2];
        for chunk in aligned.chunks(frame_bytes) {
            silent_frames.push(frame_is_silent_le(chunk, threshold_sq));
        }
        build_plan(total_samples, &silent_frames, config)
    }

    /// Returns `true` when at least one long silent gap was collapsed.
    #[must_use]
    pub const fn was_squeezed(&self) -> bool {
        self.squeezed_samples < self.original_samples
    }

    /// Original audio duration in milliseconds.
    #[must_use]
    pub const fn original_duration_ms(&self) -> u64 {
        (self.original_samples / SAMPLES_PER_MS) as u64
    }

    /// Squeezed audio duration in milliseconds.
    #[must_use]
    pub const fn squeezed_duration_ms(&self) -> u64 {
        (self.squeezed_samples / SAMPLES_PER_MS) as u64
    }

    /// Ratio `squeezed / original` in `[0.0, 1.0]` (`1.0` for empty or unsqueezed audio).
    #[must_use]
    pub fn compression_ratio(&self) -> f64 {
        if self.original_samples == 0 {
            1.0
        } else {
            self.squeezed_samples as f64 / self.original_samples as f64
        }
    }

    /// Fractional duration reduction `1.0 - compression_ratio()` in `[0.0, 1.0]`.
    #[must_use]
    pub fn reduction_ratio(&self) -> f64 {
        (1.0 - self.compression_ratio()).max(0.0)
    }

    /// Monotonic kept spans mapping squeezed offsets back to original wall-clock offsets.
    #[must_use]
    pub fn spans(&self) -> &[SqueezedSpan] {
        &self.spans
    }

    /// Maps a timestamp (ms) on the squeezed audio timeline back to the original audio timeline.
    #[must_use]
    pub fn map_squeezed_ms_to_original_ms(&self, squeezed_ms: u64) -> u64 {
        if self.spans.is_empty() {
            return 0;
        }
        let idx = self
            .spans
            .partition_point(|span| span.squeezed_start_ms <= squeezed_ms)
            .saturating_sub(1);
        let span = self.spans[idx];
        let delta = squeezed_ms.saturating_sub(span.squeezed_start_ms).min(span.len_ms);
        span.orig_start_ms.saturating_add(delta)
    }

    /// Builds a contiguous squeezed PCM16 buffer with raised-cosine splice fades.
    #[must_use]
    pub fn squeeze_pcm16(&self, orig_samples: &[i16]) -> Vec<i16> {
        if self.spans.is_empty() {
            return Vec::new();
        }
        if !self.was_squeezed() {
            let take = self.original_samples.min(orig_samples.len());
            return orig_samples[..take].to_vec();
        }
        let mut out = Vec::with_capacity(self.squeezed_samples);
        let last_idx = self.spans.len().saturating_sub(1);
        for (idx, span) in self.spans.iter().enumerate() {
            let start = span.orig_start_sample.min(orig_samples.len());
            let end = start.saturating_add(span.sample_len).min(orig_samples.len());
            let base = out.len();
            out.extend_from_slice(&orig_samples[start..end]);
            let slice = &mut out[base..];
            if idx > 0 {
                apply_fade_in(slice, self.fade_samples);
            }
            if idx < last_idx {
                apply_fade_out(slice, self.fade_samples);
            }
        }
        out
    }

    /// Builds a contiguous squeezed little-endian PCM16 byte buffer with raised-cosine splice fades.
    #[must_use]
    pub fn squeeze_pcm16_le(&self, orig_pcm_le: &[u8]) -> Vec<u8> {
        if self.spans.is_empty() {
            return Vec::new();
        }
        if !self.was_squeezed() {
            let take_bytes = (self.original_samples * 2).min(orig_pcm_le.len());
            return orig_pcm_le[..take_bytes].to_vec();
        }
        let mut out = Vec::with_capacity(self.squeezed_samples * 2);
        let last_idx = self.spans.len().saturating_sub(1);
        for (idx, span) in self.spans.iter().enumerate() {
            let start_byte = (span.orig_start_sample * 2).min(orig_pcm_le.len());
            let end_byte = start_byte
                .saturating_add(span.sample_len * 2)
                .min(orig_pcm_le.len());
            let base = out.len();
            out.extend_from_slice(&orig_pcm_le[start_byte..end_byte]);
            let slice = &mut out[base..];
            if idx > 0 {
                apply_fade_in_le(slice, self.fade_samples);
            }
            if idx < last_idx {
                apply_fade_out_le(slice, self.fade_samples);
            }
        }
        out
    }

    /// Extracts one kept span as little-endian PCM16 bytes with boundary cosine fades applied.
    #[must_use]
    pub fn extract_span_pcm16_le(&self, orig_pcm_le: &[u8], span_index: usize) -> Option<Vec<u8>> {
        let span = *self.spans.get(span_index)?;
        let start_byte = (span.orig_start_sample * 2).min(orig_pcm_le.len());
        let end_byte = start_byte
            .saturating_add(span.sample_len * 2)
            .min(orig_pcm_le.len());
        let mut buf = orig_pcm_le[start_byte..end_byte].to_vec();
        if self.was_squeezed() {
            if span_index > 0 {
                apply_fade_in_le(&mut buf, self.fade_samples);
            }
            if span_index + 1 < self.spans.len() {
                apply_fade_out_le(&mut buf, self.fade_samples);
            }
        }
        Some(buf)
    }

    /// Splits little-endian PCM16 bytes into `(orig_start_ms, pcm_le)` chunks for each kept span.
    #[must_use]
    pub fn split_squeezed_segments_le(&self, orig_pcm_le: &[u8]) -> Vec<(u64, Vec<u8>)> {
        let mut out = Vec::with_capacity(self.spans.len());
        for (idx, span) in self.spans.iter().enumerate() {
            if let Some(buf) = self.extract_span_pcm16_le(orig_pcm_le, idx) {
                if !buf.is_empty() {
                    out.push((span.orig_start_ms, buf));
                }
            }
        }
        out
    }
}

fn normalized_threshold_sq(rms_threshold: f64) -> f64 {
    let clamped = if rms_threshold.is_finite() {
        rms_threshold.clamp(0.0, 1.0)
    } else {
        SILENCE_SQUEEZE_RMS_THRESHOLD
    };
    let scaled = clamped * 32_768.0;
    scaled * scaled
}

fn frame_is_silent_i16(samples: &[i16], threshold_sq: f64) -> bool {
    if samples.is_empty() {
        return true;
    }
    let mut sum_sq = 0.0f64;
    for &sample in samples {
        let v = f64::from(sample);
        sum_sq += v * v;
    }
    (sum_sq / samples.len() as f64) < threshold_sq
}

fn frame_is_silent_le(bytes: &[u8], threshold_sq: f64) -> bool {
    let sample_count = bytes.len() / 2;
    if sample_count == 0 {
        return true;
    }
    let mut sum_sq = 0.0f64;
    for i in 0..sample_count {
        let off = i * 2;
        let v = f64::from(i16::from_le_bytes([bytes[off], bytes[off + 1]]));
        sum_sq += v * v;
    }
    (sum_sq / sample_count as f64) < threshold_sq
}

fn build_plan(
    total_samples: usize,
    silent_frames: &[bool],
    config: SilenceSqueezeConfig,
) -> SilenceSqueezePlan {
    let fade_samples = (config.fade_ms as usize).saturating_mul(SAMPLES_PER_MS);
    if total_samples == 0 {
        return SilenceSqueezePlan {
            original_samples: 0,
            squeezed_samples: 0,
            fade_samples,
            spans: Vec::new(),
        };
    }

    let max_silence_samples = (config.max_silence_ms as usize).saturating_mul(SAMPLES_PER_MS);
    let mut keep_edge_samples = (config.keep_edge_ms as usize).saturating_mul(SAMPLES_PER_MS);
    if keep_edge_samples.saturating_mul(2) >= max_silence_samples {
        keep_edge_samples = (max_silence_samples / 2).saturating_sub(1);
    }

    let mut cut_ranges: Vec<(usize, usize)> = Vec::new();
    let mut frame_idx = 0usize;
    while frame_idx < silent_frames.len() {
        if !silent_frames[frame_idx] {
            frame_idx += 1;
            continue;
        }
        let run_start_frame = frame_idx;
        while frame_idx < silent_frames.len() && silent_frames[frame_idx] {
            frame_idx += 1;
        }
        let run_start_sample = run_start_frame.saturating_mul(SILENCE_SQUEEZE_FRAME_SAMPLES);
        let run_end_sample = frame_idx
            .saturating_mul(SILENCE_SQUEEZE_FRAME_SAMPLES)
            .min(total_samples);
        let run_len = run_end_sample.saturating_sub(run_start_sample);
        if run_len > max_silence_samples {
            let cut_start = run_start_sample.saturating_add(keep_edge_samples);
            let cut_end = run_end_sample.saturating_sub(keep_edge_samples);
            if cut_end > cut_start {
                cut_ranges.push((cut_start, cut_end));
            }
        }
    }

    let mut spans: Vec<SqueezedSpan> = Vec::with_capacity(cut_ranges.len() + 1);
    let mut cursor = 0usize;
    let mut squeezed_cursor = 0usize;
    for (cut_start, cut_end) in cut_ranges {
        if cut_start > cursor {
            let sample_len = cut_start - cursor;
            spans.push(SqueezedSpan {
                squeezed_start_ms: (squeezed_cursor / SAMPLES_PER_MS) as u64,
                orig_start_ms: (cursor / SAMPLES_PER_MS) as u64,
                len_ms: (sample_len / SAMPLES_PER_MS) as u64,
                orig_start_sample: cursor,
                sample_len,
            });
            squeezed_cursor = squeezed_cursor.saturating_add(sample_len);
        }
        cursor = cut_end;
    }
    if total_samples > cursor {
        let sample_len = total_samples - cursor;
        spans.push(SqueezedSpan {
            squeezed_start_ms: (squeezed_cursor / SAMPLES_PER_MS) as u64,
            orig_start_ms: (cursor / SAMPLES_PER_MS) as u64,
            len_ms: (sample_len / SAMPLES_PER_MS) as u64,
            orig_start_sample: cursor,
            sample_len,
        });
        squeezed_cursor = squeezed_cursor.saturating_add(sample_len);
    }

    if spans.is_empty() {
        let fallback_samples = total_samples.min(keep_edge_samples.saturating_mul(2).max(SILENCE_SQUEEZE_FRAME_SAMPLES));
        spans.push(SqueezedSpan {
            squeezed_start_ms: 0,
            orig_start_ms: 0,
            len_ms: (fallback_samples / SAMPLES_PER_MS) as u64,
            orig_start_sample: 0,
            sample_len: fallback_samples,
        });
        squeezed_cursor = fallback_samples;
    }

    SilenceSqueezePlan {
        original_samples: total_samples,
        squeezed_samples: squeezed_cursor,
        fade_samples,
        spans,
    }
}

fn fade_in_gain(index: usize, count: usize) -> f64 {
    0.5 * (1.0 - (PI * (index + 1) as f64 / count as f64).cos())
}

fn fade_out_gain(index: usize, count: usize) -> f64 {
    0.5 * (1.0 + (PI * (index + 1) as f64 / count as f64).cos())
}

fn scale_sample(sample: i16, gain: f64) -> i16 {
    (f64::from(sample) * gain)
        .round()
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

fn apply_fade_in(samples: &mut [i16], fade_samples: usize) {
    let count = fade_samples.min(samples.len() / 2);
    if count == 0 {
        return;
    }
    for (i, sample) in samples.iter_mut().take(count).enumerate() {
        *sample = scale_sample(*sample, fade_in_gain(i, count));
    }
}

fn apply_fade_out(samples: &mut [i16], fade_samples: usize) {
    let count = fade_samples.min(samples.len() / 2);
    if count == 0 {
        return;
    }
    let start = samples.len() - count;
    for (i, sample) in samples[start..].iter_mut().enumerate() {
        *sample = scale_sample(*sample, fade_out_gain(i, count));
    }
}

fn apply_fade_in_le(bytes: &mut [u8], fade_samples: usize) {
    let total = bytes.len() / 2;
    let count = fade_samples.min(total / 2);
    if count == 0 {
        return;
    }
    for i in 0..count {
        let off = i * 2;
        let sample = i16::from_le_bytes([bytes[off], bytes[off + 1]]);
        let scaled = scale_sample(sample, fade_in_gain(i, count)).to_le_bytes();
        bytes[off] = scaled[0];
        bytes[off + 1] = scaled[1];
    }
}

fn apply_fade_out_le(bytes: &mut [u8], fade_samples: usize) {
    let total = bytes.len() / 2;
    let count = fade_samples.min(total / 2);
    if count == 0 {
        return;
    }
    let start = total - count;
    for i in 0..count {
        let off = (start + i) * 2;
        let sample = i16::from_le_bytes([bytes[off], bytes[off + 1]]);
        let scaled = scale_sample(sample, fade_out_gain(i, count)).to_le_bytes();
        bytes[off] = scaled[0];
        bytes[off + 1] = scaled[1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sine_samples(duration_ms: u64, amplitude: f64) -> Vec<i16> {
        let count = (duration_ms as usize) * SAMPLES_PER_MS;
        (0..count)
            .map(|i| {
                let t = i as f64 / f64::from(SILENCE_SQUEEZE_SAMPLE_RATE);
                (amplitude * (2.0 * PI * 440.0 * t).sin()).round() as i16
            })
            .collect()
    }

    fn samples_to_le(samples: &[i16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    #[test]
    fn five_minute_35_percent_speech_reduces_duration_and_maps_timestamps_accurately() {
        let mut pcm = Vec::with_capacity(300_000 * SAMPLES_PER_MS);
        let mut utterance_starts_ms = Vec::new();
        let speech_ms = 10_500u64;
        let pause_ms = 19_500u64;
        let speech = sine_samples(speech_ms, 8_000.0);
        let silence = vec![0i16; (pause_ms as usize) * SAMPLES_PER_MS];

        for i in 0..10u64 {
            let orig_start = i * (speech_ms + pause_ms);
            utterance_starts_ms.push(orig_start);
            pcm.extend_from_slice(&speech);
            pcm.extend_from_slice(&silence);
        }
        assert_eq!(pcm.len(), 300_000 * SAMPLES_PER_MS);

        let started = Instant::now();
        let plan = SilenceSqueezePlan::analyze_pcm16(&pcm);
        let squeezed = plan.squeeze_pcm16(&pcm);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;

        assert!(plan.was_squeezed());
        assert_eq!(plan.original_duration_ms(), 300_000);
        assert_eq!(squeezed.len(), (plan.squeezed_duration_ms() as usize) * SAMPLES_PER_MS);
        assert!(
            plan.reduction_ratio() >= 0.45,
            "expected >= 45% duration reduction, got {:.2}%",
            plan.reduction_ratio() * 100.0
        );
        assert!(
            plan.compression_ratio() <= 0.55,
            "unexpected compression ratio {}",
            plan.compression_ratio()
        );

        let mut prev_orig = 0u64;
        for ms in (0..=plan.squeezed_duration_ms()).step_by(50) {
            let mapped = plan.map_squeezed_ms_to_original_ms(ms);
            assert!(mapped >= prev_orig, "timestamp map must be monotonic");
            prev_orig = mapped;
        }

        for (idx, &expected_orig_start) in utterance_starts_ms.iter().enumerate() {
            let expected_squeezed_start = if idx == 0 {
                0
            } else {
                (idx as u64) * (speech_ms + 500)
            };
            let mapped_start = plan.map_squeezed_ms_to_original_ms(expected_squeezed_start);
            let err_start = mapped_start.abs_diff(expected_orig_start);
            assert!(
                err_start <= 20,
                "utterance {idx} start error {err_start}ms exceeded 20ms (mapped={mapped_start}, expected={expected_orig_start})"
            );
            let mapped_mid = plan.map_squeezed_ms_to_original_ms(expected_squeezed_start + 5_000);
            let err_mid = mapped_mid.abs_diff(expected_orig_start + 5_000);
            assert!(err_mid <= 20, "utterance {idx} mid error {err_mid}ms exceeded 20ms");
        }

        let le_bytes = samples_to_le(&pcm);
        let le_plan = SilenceSqueezePlan::analyze_pcm16_le(&le_bytes);
        assert_eq!(le_plan, plan);
        assert_eq!(le_plan.squeeze_pcm16_le(&le_bytes), samples_to_le(&squeezed));

        eprintln!(
            "silence_squeeze 5m 35%-speech: orig={}ms squeezed={}ms reduction={:.1}% cpu={elapsed_ms:.2}ms",
            plan.original_duration_ms(),
            plan.squeezed_duration_ms(),
            plan.reduction_ratio() * 100.0
        );
    }

    #[test]
    fn continuous_speech_passes_through_unchanged_and_pure_silence_stays_bounded() {
        let speech = sine_samples(6_000, 10_000.0);
        let speech_plan = SilenceSqueezePlan::analyze_pcm16(&speech);
        assert!(!speech_plan.was_squeezed());
        assert_eq!(speech_plan.spans().len(), 1);
        assert_eq!(speech_plan.compression_ratio(), 1.0);
        assert_eq!(speech_plan.squeeze_pcm16(&speech), speech);
        assert_eq!(speech_plan.map_squeezed_ms_to_original_ms(3_456), 3_456);

        let all_silence = vec![0i16; 30_000 * SAMPLES_PER_MS];
        let silence_plan = SilenceSqueezePlan::analyze_pcm16(&all_silence);
        assert!(silence_plan.was_squeezed());
        assert_eq!(silence_plan.squeezed_duration_ms(), 500);
        let squeezed_silence = silence_plan.squeeze_pcm16(&all_silence);
        assert_eq!(squeezed_silence.len(), 500 * SAMPLES_PER_MS);
        assert!(!squeezed_silence.is_empty());

        let empty_plan = SilenceSqueezePlan::analyze_pcm16(&[]);
        assert!(!empty_plan.was_squeezed());
        assert_eq!(empty_plan.compression_ratio(), 1.0);
        assert_eq!(empty_plan.map_squeezed_ms_to_original_ms(500), 0);
        assert!(empty_plan.squeeze_pcm16(&[]).is_empty());
    }

    #[test]
    fn splice_boundary_applies_smooth_cosine_fade_without_dc_jump() {
        let mut pcm = Vec::new();
        pcm.extend_from_slice(&sine_samples(1_000, 12_000.0));
        pcm.extend(std::iter::repeat_n(40i16, 4_000 * SAMPLES_PER_MS));
        pcm.extend_from_slice(&sine_samples(1_000, 12_000.0));

        let plan = SilenceSqueezePlan::analyze_pcm16(&pcm);
        assert_eq!(plan.spans().len(), 2);
        let squeezed = plan.squeeze_pcm16(&pcm);
        let splice_idx = plan.spans()[0].sample_len();
        assert_eq!(squeezed[splice_idx - 1], 0, "fade-out must end at zero");
        assert!(
            squeezed[splice_idx].abs() <= 2,
            "fade-in must start near zero, got {}",
            squeezed[splice_idx]
        );
    }

    #[test]
    fn short_pause_at_or_below_two_seconds_is_never_cut() {
        let mut pcm = Vec::new();
        pcm.extend_from_slice(&sine_samples(1_000, 9_000.0));
        pcm.extend(std::iter::repeat_n(0i16, 2_000 * SAMPLES_PER_MS));
        pcm.extend_from_slice(&sine_samples(1_000, 9_000.0));

        let plan = SilenceSqueezePlan::analyze_pcm16(&pcm);
        assert!(!plan.was_squeezed());
        assert_eq!(plan.spans().len(), 1);
        assert_eq!(plan.squeezed_duration_ms(), 4_000);
    }
}
