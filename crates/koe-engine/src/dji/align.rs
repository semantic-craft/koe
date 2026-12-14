//! Pure DSP normalized cross-correlation (NCC) fine alignment for dual-TX DJI recordings.
//!
//! DJI Mic Mini 2S has no hardware SMPTE timecode. Offline dual-TX alignment combines:
//! 1. Coarse start delta from Koe-synced filenames (`encode_set_time`), and
//! 2. Multi-stage normalized cross-correlation (waveform + amplitude envelope) over the
//!    overlapping region within `±search_window_ms`, falling back cleanly to the filename
//!    timestamp delta with explicit low-confidence metadata when acoustic correlation is weak.

/// Target sample rate for fine cross-correlation alignment (2 kHz = 0.5 ms resolution).
pub const ALIGN_SAMPLE_RATE: u32 = 2_000;

/// Default half-window around coarse filename timestamp delta (`±2.0` seconds).
pub const DEFAULT_SEARCH_WINDOW_MS: u64 = 2_000;

/// Maximum overlap duration analyzed during NCC alignment (20 seconds).
pub const MAX_ANALYSIS_DURATION_MS: u64 = 20_000;

/// Minimum normalized cross-correlation score required to accept acoustic fine alignment.
pub const MIN_NCC_CONFIDENCE: f32 = 0.30;

/// Minimum peak-to-RMS prominence ratio required to distinguish a genuine acoustic peak
/// from random noise maxima across the search window.
const MIN_PEAK_PROMINENCE: f32 = 2.2;

/// How the final dual-TX time lag was determined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignmentMethod {
    /// Refined via acoustic normalized cross-correlation (NCC).
    AcousticNcc,
    /// Low acoustic correlation; fell back to coarse filename timestamp difference.
    TimestampFallback,
}

/// Result of aligning a secondary TX track against a reference TX track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlignmentResult {
    /// Refined lag in samples at `sample_rate` (`secondary_start - reference_start`).
    /// Positive means `secondary` started later than `reference`.
    pub lag_samples: i64,
    /// Refined lag in milliseconds (`secondary_start - reference_start`).
    pub lag_ms: i64,
    /// Sample rate associated with `lag_samples`.
    pub sample_rate: u32,
    /// Peak normalized cross-correlation score in `[0.0, 1.0]`.
    pub confidence: f32,
    /// Whether acoustic NCC succeeded or fell back to coarse filename timestamp delta.
    pub method: AlignmentMethod,
}

/// Aligns `secondary` against `reference` (both mono signals in `[-1.0, 1.0]` at `sample_rate`)
/// around `coarse_offset_ms` within `±search_window_ms`.
#[must_use]
pub fn align_mono_signals(
    reference: &[f32],
    secondary: &[f32],
    sample_rate: u32,
    coarse_offset_ms: i64,
    search_window_ms: u64,
) -> AlignmentResult {
    let fallback = |confidence: f32| AlignmentResult {
        lag_samples: ms_to_samples(coarse_offset_ms, sample_rate),
        lag_ms: coarse_offset_ms,
        sample_rate,
        confidence: confidence.clamp(0.0, 1.0),
        method: AlignmentMethod::TimestampFallback,
    };

    if sample_rate < 200 || reference.len() < 32 || secondary.len() < 32 {
        return fallback(0.0);
    }

    let work_rate = sample_rate.min(ALIGN_SAMPLE_RATE);
    let ref_work = downsample_boxcar(reference, sample_rate, work_rate);
    let sec_work = downsample_boxcar(secondary, sample_rate, work_rate);
    if ref_work.len() < 32 || sec_work.len() < 32 {
        return fallback(0.0);
    }

    let coarse_lag_work = ms_to_samples(coarse_offset_ms, work_rate);
    let window_work = ms_to_samples(search_window_ms as i64, work_rate).max(1);

    // Stage 1A: Coarse waveform NCC at <= 500 Hz across the full ±search_window_ms.
    let wf_rate = work_rate.min(500);
    let ref_wf = downsample_boxcar(&ref_work, work_rate, wf_rate);
    let sec_wf = downsample_boxcar(&sec_work, work_rate, wf_rate);
    let wf_coarse = ms_to_samples(coarse_offset_ms, wf_rate);
    let wf_window = ms_to_samples(search_window_ms as i64, wf_rate).max(1);
    let wf_cap = (wf_rate as usize) * 6;
    let wf_min_overlap = min_overlap_samples(ref_wf.len(), sec_wf.len(), wf_rate);
    let best_wf_coarse = search_ncc_range(
        &ref_wf,
        &sec_wf,
        wf_coarse - wf_window,
        wf_coarse + wf_window,
        wf_min_overlap,
        wf_cap,
        true,
    );

    // Stage 1B: Coarse RMS envelope NCC at <= 200 Hz across the full ±search_window_ms.
    let env_rate = work_rate.min(200);
    let ref_env = rms_envelope(&ref_work, work_rate, env_rate);
    let sec_env = rms_envelope(&sec_work, work_rate, env_rate);
    let env_coarse = ms_to_samples(coarse_offset_ms, env_rate);
    let env_window = ms_to_samples(search_window_ms as i64, env_rate).max(1);
    let env_cap = (env_rate as usize) * 20;
    let env_min_overlap = min_overlap_samples(ref_env.len(), sec_env.len(), env_rate);
    let best_env = search_ncc_range(
        &ref_env,
        &sec_env,
        env_coarse - env_window,
        env_coarse + env_window,
        env_min_overlap,
        env_cap,
        false,
    );

    // Collect deduplicated candidate centers in `work_rate` samples for Stage 2 fine refinement.
    let mut centers = vec![coarse_lag_work];
    if let Some(hit) = best_wf_coarse {
        centers.push(rescale_lag(hit.lag, wf_rate, work_rate));
    }
    if let Some(hit) = best_env {
        centers.push(rescale_lag(hit.lag, env_rate, work_rate));
    }
    centers.sort_unstable();
    centers.dedup_by(|a, b| a.abs_diff(*b) <= (work_rate as u64 / 200).max(2));

    let fine_half = ms_to_samples(25, work_rate).max(4);
    let min_lag = coarse_lag_work - window_work;
    let max_lag = coarse_lag_work + window_work;
    let fine_min_overlap = min_overlap_samples(ref_work.len(), sec_work.len(), work_rate);
    let fine_cap = (work_rate as usize) * 8;

    let mut best_fine: Option<NccHit> = None;
    for center in centers {
        let lo = (center - fine_half).max(min_lag);
        let hi = (center + fine_half).min(max_lag);
        if lo > hi {
            continue;
        }
        if let Some(hit) = search_ncc_range(
            &ref_work,
            &sec_work,
            lo,
            hi,
            fine_min_overlap,
            fine_cap,
            true,
        ) {
            if best_fine.is_none_or(|best| hit.score > best.score) {
                best_fine = Some(hit);
            }
        }
    }

    let fine_score = best_fine.map_or(0.0, |h| h.score);
    let env_score = best_env.map_or(0.0, |h| h.score);

    if let Some(fine) = best_fine {
        if fine.score >= MIN_NCC_CONFIDENCE
            && fine.prominence >= MIN_PEAK_PROMINENCE
            && fine.score >= env_score * 0.75
        {
            let lag_ms = samples_to_ms(fine.lag, work_rate);
            let lag_samples = rescale_lag(fine.lag, work_rate, sample_rate);
            return AlignmentResult {
                lag_samples,
                lag_ms,
                sample_rate,
                confidence: fine.score.clamp(0.0, 1.0),
                method: AlignmentMethod::AcousticNcc,
            };
        }
    }

    if let Some(env) = best_env {
        if env.score >= MIN_NCC_CONFIDENCE && env.prominence >= MIN_PEAK_PROMINENCE {
            let lag_ms = samples_to_ms(env.lag, env_rate);
            let lag_samples = rescale_lag(env.lag, env_rate, sample_rate);
            return AlignmentResult {
                lag_samples,
                lag_ms,
                sample_rate,
                confidence: env.score.clamp(0.0, 1.0),
                method: AlignmentMethod::AcousticNcc,
            };
        }
    }

    fallback(fine_score.max(env_score))
}

/// Computes the exact window read offsets `[ref_read_start_ms, sec_read_start_ms]` and
/// slice-relative coarse offset for streaming alignment of two long WAV files.
#[must_use]
pub fn plan_overlap_alignment_window(
    ref_start_ms: u64,
    ref_duration_ms: u64,
    sec_start_ms: u64,
    sec_duration_ms: u64,
    search_window_ms: u64,
) -> Option<(u64, u64, u64, i64)> {
    let ref_end = ref_start_ms.saturating_add(ref_duration_ms);
    let sec_end = sec_start_ms.saturating_add(sec_duration_ms);
    let overlap_start = ref_start_ms.max(sec_start_ms);
    let overlap_end = ref_end.min(sec_end);
    if overlap_end <= overlap_start {
        return None;
    }
    let window_start = overlap_start.saturating_sub(search_window_ms);
    let read_duration = overlap_end
        .saturating_sub(overlap_start)
        .min(MAX_ANALYSIS_DURATION_MS)
        .saturating_add(search_window_ms.saturating_mul(2));
    let ref_read_start = window_start.saturating_sub(ref_start_ms);
    let sec_read_start = window_start.saturating_sub(sec_start_ms);
    let actual_ref_start = ref_start_ms.saturating_add(ref_read_start);
    let actual_sec_start = sec_start_ms.saturating_add(sec_read_start);
    let slice_coarse_offset = actual_sec_start as i64 - actual_ref_start as i64;
    Some((
        ref_read_start,
        sec_read_start,
        read_duration,
        slice_coarse_offset,
    ))
}

fn ms_to_samples(ms: i64, sample_rate: u32) -> i64 {
    ((i128::from(ms) * i128::from(sample_rate)) / 1_000) as i64
}

fn samples_to_ms(samples: i64, sample_rate: u32) -> i64 {
    let rate = i128::from(sample_rate);
    let scaled = i128::from(samples) * 1_000;
    let rounded = if scaled >= 0 {
        (scaled + rate / 2) / rate
    } else {
        (scaled - rate / 2) / rate
    };
    rounded as i64
}

fn rescale_lag(lag: i64, from_rate: u32, to_rate: u32) -> i64 {
    if from_rate == to_rate {
        return lag;
    }
    let from = i128::from(from_rate);
    let scaled = i128::from(lag) * i128::from(to_rate);
    let rounded = if scaled >= 0 {
        (scaled + from / 2) / from
    } else {
        (scaled - from / 2) / from
    };
    rounded as i64
}

fn downsample_boxcar(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate <= dst_rate {
        return samples.to_vec();
    }
    let out_len = (samples.len() as u64 * u64::from(dst_rate) / u64::from(src_rate)) as usize;
    let mut out = Vec::with_capacity(out_len);
    for idx in 0..out_len {
        let start = (idx as u64 * u64::from(src_rate) / u64::from(dst_rate)) as usize;
        let end = (((idx + 1) as u64 * u64::from(src_rate) / u64::from(dst_rate)) as usize)
            .max(start + 1)
            .min(samples.len());
        let sum: f32 = samples[start..end].iter().copied().sum();
        out.push(sum / (end - start) as f32);
    }
    out
}

fn rms_envelope(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    let out_len = (samples.len() as u64 * u64::from(dst_rate) / u64::from(src_rate)) as usize;
    let mut out = Vec::with_capacity(out_len);
    for idx in 0..out_len {
        let start = (idx as u64 * u64::from(src_rate) / u64::from(dst_rate)) as usize;
        let end = (((idx + 1) as u64 * u64::from(src_rate) / u64::from(dst_rate)) as usize)
            .max(start + 1)
            .min(samples.len());
        let sum_sq: f64 = samples[start..end]
            .iter()
            .map(|&s| {
                let v = f64::from(s);
                v * v
            })
            .sum();
        out.push((sum_sq / (end - start) as f64).sqrt() as f32);
    }
    out
}

#[derive(Clone, Copy)]
struct NccHit {
    lag: i64,
    score: f32,
    prominence: f32,
}

fn min_overlap_samples(ref_len: usize, sec_len: usize, rate: u32) -> usize {
    let shorter = ref_len.min(sec_len);
    let desired = (rate as usize).min(shorter / 2);
    desired.max((rate as usize / 4).min(shorter)).max(16)
}

fn search_ncc_range(
    reference: &[f32],
    secondary: &[f32],
    min_lag: i64,
    max_lag: i64,
    min_overlap: usize,
    max_samples: usize,
    use_abs: bool,
) -> Option<NccHit> {
    let ref_len = reference.len() as i64;
    let sec_len = secondary.len() as i64;
    let mut best: Option<(i64, f32)> = None;
    let mut sum_sq = 0.0f64;
    let mut evaluated = 0u64;

    for lag in min_lag..=max_lag {
        let i_start = 0i64.max(lag);
        let i_end = ref_len.min(sec_len + lag);
        if i_end <= i_start {
            continue;
        }
        let overlap = (i_end - i_start) as usize;
        if overlap < min_overlap {
            continue;
        }
        let len = overlap.min(max_samples);
        let r_off = i_start as usize;
        let s_off = (i_start - lag) as usize;
        let r_slice = &reference[r_off..r_off + len];
        let s_slice = &secondary[s_off..s_off + len];

        let mut sum_r = 0.0f64;
        let mut sum_s = 0.0f64;
        for (&r, &s) in r_slice.iter().zip(s_slice.iter()) {
            sum_r += f64::from(r);
            sum_s += f64::from(s);
        }
        let n = len as f64;
        let mean_r = sum_r / n;
        let mean_s = sum_s / n;

        let mut num = 0.0f64;
        let mut den_r = 0.0f64;
        let mut den_s = 0.0f64;
        for (&r, &s) in r_slice.iter().zip(s_slice.iter()) {
            let dr = f64::from(r) - mean_r;
            let ds = f64::from(s) - mean_s;
            num += dr * ds;
            den_r += dr * dr;
            den_s += ds * ds;
        }
        let denom = (den_r * den_s).sqrt();
        if denom < 1e-12 {
            continue;
        }
        let raw = (num / denom) as f32;
        let score = if use_abs { raw.abs() } else { raw };
        sum_sq += f64::from(score.max(0.0)) * f64::from(score.max(0.0));
        evaluated += 1;
        if best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((lag, score));
        }
    }
    best.map(|(lag, score)| {
        let rms = if evaluated > 0 {
            (sum_sq / evaluated as f64).sqrt() as f32
        } else {
            0.0
        };
        let prominence = if rms > 1e-6 { score / rms } else { 0.0 };
        NccHit {
            lag,
            score,
            prominence,
        }
    })
}

/// Cumulative square energy at each complete millisecond of the mono 16 kHz
/// PCM16 stream used by file ASR. Offsets share the transcript's clock.
#[derive(Clone)]
pub struct TrackEnergy {
    offset_ms: u64,
    prefix: Vec<f64>,
    partial: Vec<u8>,
}

impl TrackEnergy {
    /// Creates an empty cumulative energy tracker starting at `offset_ms`.
    #[must_use]
    pub fn new(offset_ms: u64) -> Self {
        Self {
            offset_ms,
            prefix: vec![0.0],
            partial: Vec::new(),
        }
    }

    /// Index the ASR samples once, before their buffer is consumed.
    pub fn from_pcm16(pcm: &[u8], offset_ms: u64) -> Self {
        let mut tracker = Self {
            offset_ms,
            prefix: Vec::with_capacity(pcm.len() / 32 + 1),
            partial: Vec::new(),
        };
        tracker.prefix.push(0.0);
        tracker.append_pcm16(pcm);
        tracker
    }

    /// Appends incremental 16 kHz mono PCM16 LE bytes onto this energy tracker.
    pub fn append_pcm16(&mut self, pcm: &[u8]) {
        if pcm.is_empty() {
            return;
        }
        let mut sum = self.prefix.last().copied().unwrap_or(0.0);
        let mut remaining = pcm;
        if !self.partial.is_empty() {
            let need = 32 - self.partial.len();
            let take = need.min(remaining.len());
            self.partial.extend_from_slice(&remaining[..take]);
            remaining = &remaining[take..];
            if self.partial.len() == 32 {
                for s in self.partial.as_chunks::<2>().0 {
                    let v = f64::from(i16::from_le_bytes(*s));
                    sum += v * v;
                }
                self.prefix.push(sum);
                self.partial.clear();
            }
        }
        let (chunks, tail) = remaining.as_chunks::<32>();
        self.prefix.reserve(chunks.len());
        for ms in chunks {
            for s in ms.as_chunks::<2>().0 {
                let v = f64::from(i16::from_le_bytes(*s));
                sum += v * v;
            }
            self.prefix.push(sum);
        }
        if !tail.is_empty() {
            self.partial.extend_from_slice(tail);
        }
    }

    /// Exclusive end timestamp in milliseconds covered by complete frames.
    #[must_use]
    pub fn end_ms(&self) -> u64 {
        self.offset_ms
            .saturating_add(self.prefix.len().saturating_sub(1) as u64)
    }

    /// Number of complete milliseconds currently retained in the prefix buffer.
    #[must_use]
    pub fn retained_ms(&self) -> usize {
        self.prefix.len().saturating_sub(1)
    }

    /// Advances the tracker across a genuine capture gap so subsequent PCM stays
    /// aligned on the session clock, resetting if the gap exceeds `max_window_ms`.
    pub fn advance_to_ms(&mut self, target_ms: u64, max_window_ms: u64) {
        let end = self.end_ms();
        let gap = target_ms.saturating_sub(end);
        if gap <= 50 {
            return;
        }
        self.partial.clear();
        if gap >= max_window_ms {
            self.offset_ms = target_ms;
            self.prefix.clear();
            self.prefix.push(0.0);
            return;
        }
        let last = self.prefix.last().copied().unwrap_or(0.0);
        let pad = usize::try_from(gap).unwrap_or(0);
        self.prefix.reserve(pad);
        self.prefix.extend(std::iter::repeat_n(last, pad));
    }

    /// Drops cumulative energy history earlier than `cutoff_ms` and re-bases the
    /// remaining prefix sums to bound memory and prevent precision drift.
    pub fn trim_before_ms(&mut self, cutoff_ms: u64) {
        if cutoff_ms <= self.offset_ms {
            return;
        }
        let drop_ms = usize::try_from(cutoff_ms - self.offset_ms).unwrap_or(usize::MAX);
        if drop_ms >= self.prefix.len().saturating_sub(1) {
            self.offset_ms = self.end_ms().max(cutoff_ms);
            self.prefix.clear();
            self.prefix.push(0.0);
            return;
        }
        let base = self.prefix[drop_ms];
        self.prefix.drain(0..drop_ms);
        for value in &mut self.prefix {
            *value -= base;
        }
        self.offset_ms = cutoff_ms;
    }

    fn window(&self, start: u64, end: u64) -> Option<&[f64]> {
        let start = usize::try_from(start.checked_sub(self.offset_ms)?).ok()?;
        let end = usize::try_from(end.checked_sub(self.offset_ms)?).ok()?;
        self.prefix.get(start..=end)
    }

    /// Total squared sample energy over `[start, end)` when fully covered by this track.
    #[must_use]
    pub fn window_energy(&self, start: u64, end: u64) -> Option<f64> {
        if start >= end {
            return None;
        }
        let samples = self.window(start, end)?;
        Some(samples[samples.len() - 1] - samples[0])
    }

    /// Both tracks must cover the whole interval. Keep a mixed ASR sentence
    /// intact when the candidate mic becomes dominant for a sustained 150 ms.
    pub fn dominated_by(&self, other: &Self, start: u64, end: u64) -> bool {
        if start >= end {
            return false;
        }
        let (Some(own), Some(peer)) = (self.window(start, end), other.window(start, end)) else {
            return false;
        };
        let last = own.len() - 1;
        let energy = own[last] - own[0];
        let peer_energy = peer[last] - peer[0];
        // 10^(6 / 10) in power equals 6 dB RMS dominance.
        const DOMINANCE: f64 = 3.981_071_705_534_972;
        if peer_energy == 0.0 || peer_energy < energy * DOMINANCE {
            return false;
        }
        let mut own_dominant_ms = 0;
        for a in (0..last).step_by(50) {
            let b = (a + 50).min(last);
            let local = own[b] - own[a];
            if local > 0.0 && local >= (peer[b] - peer[a]) * DOMINANCE {
                own_dominant_ms += b - a;
                if own_dominant_ms >= 150 {
                    return false;
                }
            } else {
                own_dominant_ms = 0;
            }
        }
        true
    }
}

#[cfg(test)]
mod dominance_tests {
    use super::TrackEnergy;

    fn energy(levels: &[i16], offset: u64) -> TrackEnergy {
        let pcm: Vec<_> = levels
            .iter()
            .flat_map(|level| std::iter::repeat_n(level.to_le_bytes(), 16 * 200).flatten())
            .collect();
        TrackEnergy::from_pcm16(&pcm, offset)
    }

    #[test]
    fn dominance_uses_aligned_full_windows_and_keeps_mixed_sentences() {
        assert!(!energy(&[1000, 100], 0).dominated_by(&energy(&[3000, 0], 0), 0, 400));
        let first = energy(&[0, 2000, 1990, 8000, 300], 0);
        let second = energy(&[1000, 1000, 1000, 1600], 200);
        assert!(second.dominated_by(&first, 200, 400));
        assert!(!second.dominated_by(&first, 400, 600));
        assert!(!second.dominated_by(&first, 600, 1000));
        assert!(first.dominated_by(&second, 800, 1000));
        assert!(!first.dominated_by(&second, 100, 400));
        assert!(!first.dominated_by(&second, 800, 1100));
    }

    #[test]
    fn incremental_append_pcm16_matches_batch_from_pcm16() {
        let pcm: Vec<u8> = [1000i16, 4000, 500]
            .into_iter()
            .flat_map(|lvl| std::iter::repeat_n(lvl.to_le_bytes(), 16 * 100).flatten())
            .collect();
        let batch = TrackEnergy::from_pcm16(&pcm, 250);
        let mut streaming = TrackEnergy::new(250);
        for chunk in pcm.chunks(19) {
            streaming.append_pcm16(chunk);
        }
        assert_eq!(
            streaming.window_energy(250, 550),
            batch.window_energy(250, 550)
        );
        assert_eq!(
            streaming.window_energy(350, 450),
            batch.window_energy(350, 450)
        );
    }

    #[test]
    fn trim_before_ms_and_advance_preserve_recent_window_energy() {
        let mut tracker = TrackEnergy::new(0);
        let chunk = |lvl: i16, ms: usize| -> Vec<u8> {
            std::iter::repeat_n(lvl.to_le_bytes(), 16 * ms)
                .flatten()
                .collect()
        };
        tracker.append_pcm16(&chunk(1000, 300));
        tracker.append_pcm16(&chunk(4000, 300));
        let before = tracker.window_energy(350, 550);
        tracker.trim_before_ms(300);
        assert_eq!(tracker.retained_ms(), 300);
        assert_eq!(tracker.window_energy(100, 250), None);
        assert_eq!(tracker.window_energy(350, 550), before);

        tracker.advance_to_ms(1000, 5000);
        tracker.append_pcm16(&chunk(2000, 200));
        assert_eq!(tracker.window_energy(650, 950), Some(0.0));
        assert!(tracker.window_energy(1000, 1200).unwrap_or(0.0) > 0.0);
    }
}
