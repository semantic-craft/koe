//! Streaming voice activity detection and rollover for all-day mono PCM capture.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Timing thresholds for all-day capture, in milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct VadSegmenterConfig {
    /// Earliest point at which a quiet valley can end the segment.
    pub soft_min_ms: u64,
    /// Unconditional maximum duration of a segment.
    pub hard_max_ms: u64,
    /// Recorded quiet time required after confirmed speech.
    pub min_silence_ms: u64,
    /// Analysis frame duration.
    pub frame_ms: u64,
    /// Consecutive voice-like input required to confirm speech.
    pub speech_onset_ms: u64,
    /// Quiet time before leaving the voice retention state.
    pub hangover_ms: u64,
}

impl Default for VadSegmenterConfig {
    fn default() -> Self {
        Self {
            soft_min_ms: 120_000,
            hard_max_ms: 300_000,
            min_silence_ms: 2_000,
            frame_ms: 20,
            speech_onset_ms: 160,
            hangover_ms: 400,
        }
    }
}

/// Current state of the voice detector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VadPhase {
    /// No confirmed speech is active.
    Silence,
    /// Voice activity passed onset confirmation.
    Speech,
    /// Recent speech may resume during this quiet transition.
    Hangover,
}

/// Rollover requested by the current segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentDecision {
    /// Keep recording the current segment.
    Continue,
    /// The soft window is open and a post-speech quiet valley was reached.
    RotateOnSilence,
    /// The segment reached its maximum duration.
    RotateOnHardCap,
}

const NOISE_MIN: f64 = 0.001;
const NOISE_MAX: f64 = 0.05;
const COLD_START_NOISE_CAP: f64 = 0.0065;
const SHORT_RMS_ALPHA: f64 = 0.25;
const STATS_ALPHA: f64 = 0.02;
const MIN_STATS_FRAMES: u32 = 10;
const STATIONARY_MAX_RMS_CV: f64 = 0.28;
const STATIONARY_MIN_ZCR_STD_HZ: f64 = 150.0;
const SUB_WINDOW_COUNT: usize = 8;
const SUB_WINDOW_MS: u64 = 500;
const MIN_FLOOR_BIAS: f64 = 1.15;
const SILENCE_DOWN_ALPHA: f64 = 0.15;
const SILENCE_UP_ALPHA: f64 = 0.06;
const ACTIVE_UP_ALPHA: f64 = 0.015;

#[derive(Clone)]
struct NoiseFloorTracker {
    floor: f64,
    initialized: bool,
    short_rms: f64,
    rms_mean: f64,
    rms_var: f64,
    zcr_mean: f64,
    zcr_var: f64,
    stats_frames: u32,
    sub_mins: [f64; SUB_WINDOW_COUNT],
    sub_idx: usize,
    sub_elapsed_ms: u64,
    completed_sub_windows: usize,
}

impl NoiseFloorTracker {
    fn new() -> Self {
        Self {
            floor: NOISE_MIN,
            initialized: false,
            short_rms: NOISE_MIN,
            rms_mean: NOISE_MIN,
            rms_var: 0.0,
            zcr_mean: 0.0,
            zcr_var: 0.0,
            stats_frames: 0,
            sub_mins: [f64::INFINITY; SUB_WINDOW_COUNT],
            sub_idx: 0,
            sub_elapsed_ms: 0,
            completed_sub_windows: 0,
        }
    }

    fn floor(&self) -> f64 {
        self.floor
    }

    fn is_stationary_broadband(&self) -> bool {
        if self.stats_frames < MIN_STATS_FRAMES {
            return false;
        }
        let rms_cv = self.rms_var.max(0.0).sqrt() / self.rms_mean.max(1e-9);
        let zcr_std = self.zcr_var.max(0.0).sqrt();
        rms_cv <= STATIONARY_MAX_RMS_CV && zcr_std >= STATIONARY_MIN_ZCR_STD_HZ
    }

    fn begin_frame(&mut self, rms: f64, crossings_hz: f64, frame_ms: u64) {
        if !self.initialized {
            self.initialized = true;
            self.short_rms = rms;
            self.floor = rms.clamp(NOISE_MIN, COLD_START_NOISE_CAP);
        } else {
            self.short_rms += SHORT_RMS_ALPHA * (rms - self.short_rms);
        }
        if self.stats_frames == 0 {
            self.rms_mean = rms;
            self.rms_var = 0.0;
            self.zcr_mean = crossings_hz;
            self.zcr_var = 0.0;
        } else {
            let alpha = STATS_ALPHA.max(1.0 / f64::from(self.stats_frames + 1));
            let d_rms = rms - self.rms_mean;
            self.rms_mean += alpha * d_rms;
            self.rms_var = (1.0 - alpha) * (self.rms_var + alpha * d_rms * d_rms);
            let d_zcr = crossings_hz - self.zcr_mean;
            self.zcr_mean += alpha * d_zcr;
            self.zcr_var = (1.0 - alpha) * (self.zcr_var + alpha * d_zcr * d_zcr);
        }
        self.stats_frames = self.stats_frames.saturating_add(1);
        self.sub_mins[self.sub_idx] = self.sub_mins[self.sub_idx].min(self.short_rms);
        self.sub_elapsed_ms = self.sub_elapsed_ms.saturating_add(frame_ms);
    }

    fn finish_frame(&mut self, rms: f64, phase: VadPhase, voice_like: bool) {
        let stationary = self.is_stationary_broadband();
        if phase == VadPhase::Silence && !voice_like {
            let target = rms.clamp(NOISE_MIN, NOISE_MAX);
            if target < self.floor {
                self.floor += SILENCE_DOWN_ALPHA * (target - self.floor);
            } else if stationary {
                self.floor += SILENCE_UP_ALPHA * (target - self.floor);
            }
        } else if self.completed_sub_windows >= SUB_WINDOW_COUNT && stationary {
            let sliding_min = self
                .sub_mins
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min);
            if sliding_min.is_finite() {
                let min_target = (sliding_min * MIN_FLOOR_BIAS).clamp(NOISE_MIN, NOISE_MAX);
                if min_target > self.floor {
                    self.floor += ACTIVE_UP_ALPHA * (min_target - self.floor);
                }
            }
        }
        if self.sub_elapsed_ms >= SUB_WINDOW_MS {
            self.sub_idx = (self.sub_idx + 1) % SUB_WINDOW_COUNT;
            self.sub_mins[self.sub_idx] = f64::INFINITY;
            self.sub_elapsed_ms = 0;
            self.completed_sub_windows = (self.completed_sub_windows + 1).min(SUB_WINDOW_COUNT);
        }
    }

    fn on_pause_resume(&mut self) {
        self.short_rms = self.floor;
        self.rms_mean = self.floor;
        self.rms_var = 0.0;
        self.zcr_mean = 0.0;
        self.zcr_var = 0.0;
        self.stats_frames = 0;
        self.sub_mins = [f64::INFINITY; SUB_WINDOW_COUNT];
        self.sub_idx = 0;
        self.sub_elapsed_ms = 0;
        self.completed_sub_windows = 0;
    }
}

/// Stateful mono PCM16 analyzer with no I/O or external dependencies.
#[derive(Clone)]
pub struct AllDayVadSegmenter {
    config: VadSegmenterConfig,
    sample_rate: u64,
    frame_ticks: u64,
    hard_cap_samples: u64,
    soft_min_samples: u64,
    segment_samples: u64,
    high_pass_pole: f64,
    previous_input: Option<f64>,
    high_pass: f64,
    frame_clock: u64,
    frame_samples: u64,
    energy: f64,
    crossings: u64,
    sign: i8,
    noise_tracker: NoiseFloorTracker,
    phase: VadPhase,
    onset_ms: u64,
    seen_speech: bool,
    trailing_silence_ms: u64,
}

impl AllDayVadSegmenter {
    /// Creates an analyzer for a native sample rate from 8 through 96 kHz.
    /// Invalid rates, zero thresholds and an inverted rollover window are rejected.
    pub fn new(sample_rate: u32, config: VadSegmenterConfig) -> Result<Self, &'static str> {
        if !(8000..=96000).contains(&sample_rate) {
            return Err("VAD sample rate must be between 8 and 96 kHz");
        }
        if config.soft_min_ms == 0
            || config.soft_min_ms > config.hard_max_ms
            || config.frame_ms == 0
            || config.frame_ms > config.hard_max_ms
            || config.min_silence_ms == 0
            || config.speech_onset_ms == 0
            || config.hangover_ms == 0
        {
            return Err("invalid VAD timing");
        }
        let sample_rate = u64::from(sample_rate);
        let hard_cap_samples = config
            .hard_max_ms
            .checked_mul(sample_rate)
            .ok_or("VAD timing exceeds sample counter")?
            .div_ceil(1000);
        let frame_ticks = config
            .frame_ms
            .checked_mul(sample_rate)
            .filter(|&ticks| ticks <= u64::MAX - 1000)
            .ok_or("VAD frame exceeds sample clock")?;
        Ok(Self {
            config,
            sample_rate,
            frame_ticks,
            hard_cap_samples,
            soft_min_samples: (config.soft_min_ms * sample_rate).div_ceil(1000),
            segment_samples: 0,
            high_pass_pole: 0.995_f64.powf(16_000.0 / sample_rate as f64),
            previous_input: None,
            high_pass: 0.0,
            frame_clock: 0,
            frame_samples: 0,
            energy: 0.0,
            crossings: 0,
            sign: 0,
            noise_tracker: NoiseFloorTracker::new(),
            phase: VadPhase::Silence,
            onset_ms: 0,
            seen_speech: false,
            trailing_silence_ms: 0,
        })
    }

    /// Analyzes all samples, then decides using the caller's segment duration.
    /// Incomplete analysis frames are retained across calls.
    pub fn feed_pcm16(&mut self, samples: &[i16], segment_duration_ms: u64) -> SegmentDecision {
        self.analyze(samples);
        self.decision(
            segment_duration_ms >= self.config.soft_min_ms,
            segment_duration_ms >= self.config.hard_max_ms,
        )
    }

    /// Analyzes the prefix through the first rollover boundary, or the entire input.
    ///
    /// Use this when a producer callback can straddle a segment boundary. After
    /// successfully sealing the prefix, reset the segment and feed the remainder.
    /// The sample clock counts audio supplied since construction or the last reset.
    pub fn feed_until_rotation(&mut self, samples: &[i16]) -> (usize, SegmentDecision) {
        let mut consumed = 0;
        loop {
            let decision = self.decision(
                self.segment_samples >= self.soft_min_samples,
                self.segment_samples >= self.hard_cap_samples,
            );
            if decision != SegmentDecision::Continue || consumed == samples.len() {
                return (consumed, decision);
            }
            let mut count = (self.frame_ticks - self.frame_clock)
                .div_ceil(1000)
                .min(self.hard_cap_samples.saturating_sub(self.segment_samples));
            if self.segment_samples < self.soft_min_samples {
                count = count.min(self.soft_min_samples - self.segment_samples);
            }
            let end = consumed + count.min((samples.len() - consumed) as u64) as usize;
            self.analyze(&samples[consumed..end]);
            consumed = end;
        }
    }

    fn decision(&self, soft_window_open: bool, at_hard_cap: bool) -> SegmentDecision {
        if at_hard_cap {
            SegmentDecision::RotateOnHardCap
        } else if soft_window_open
            && self.seen_speech
            && self.phase == VadPhase::Silence
            && self.trailing_silence_ms >= self.config.min_silence_ms
        {
            SegmentDecision::RotateOnSilence
        } else {
            SegmentDecision::Continue
        }
    }

    fn analyze(&mut self, samples: &[i16]) {
        self.segment_samples = self.segment_samples.saturating_add(samples.len() as u64);
        for &sample in samples {
            let input = f64::from(sample) / 32768.0;
            let delta = input - self.previous_input.unwrap_or(input);
            self.previous_input = Some(input);
            let filtered = delta + self.high_pass_pole * self.high_pass;
            self.high_pass = if filtered.abs() < 1e-12 {
                0.0
            } else {
                filtered
            };
            let sign = i8::from(self.high_pass > 0.0) - i8::from(self.high_pass < 0.0);
            if sign != 0 {
                self.crossings += u64::from(self.sign != 0 && sign != self.sign);
                self.sign = sign;
            }
            self.energy += self.high_pass * self.high_pass;
            self.frame_samples += 1;
            self.frame_clock += 1000;
            if self.frame_clock >= self.frame_ticks {
                let rms = (self.energy / self.frame_samples as f64).sqrt();
                let crossings_hz =
                    self.crossings as f64 * self.sample_rate as f64 / self.frame_samples as f64;
                self.observe_frame(rms, crossings_hz);
                // Carry fractional samples so rates such as 11.025 kHz stay on the frame clock.
                self.frame_clock -= self.frame_ticks;
                self.clear_frame();
            }
        }
    }

    fn observe_frame(&mut self, rms: f64, crossings_hz: f64) {
        self.noise_tracker
            .begin_frame(rms, crossings_hz, self.config.frame_ms);
        let (ratio, minimum) = match self.phase {
            VadPhase::Silence => (2.0, 0.004),
            VadPhase::Speech | VadPhase::Hangover => (1.5, 0.003),
        };
        let voice_like = (80.0..=3400.0).contains(&crossings_hz)
            && rms >= (ratio * self.noise_tracker.floor()).max(minimum);
        if voice_like {
            self.trailing_silence_ms = 0;
            self.onset_ms = self.onset_ms.saturating_add(self.config.frame_ms);
            if self.phase != VadPhase::Silence || self.onset_ms >= self.config.speech_onset_ms {
                self.phase = VadPhase::Speech;
                self.seen_speech = true;
            }
        } else {
            self.onset_ms = 0;
            self.trailing_silence_ms = self
                .trailing_silence_ms
                .saturating_add(self.config.frame_ms);
            self.phase = match self.phase {
                VadPhase::Speech | VadPhase::Hangover
                    if self.trailing_silence_ms < self.config.hangover_ms =>
                {
                    VadPhase::Hangover
                }
                _ => VadPhase::Silence,
            };
        }
        self.noise_tracker.finish_frame(rms, self.phase, voice_like);
    }

    /// Clears segment evidence after successful rollover while preserving the noise floor
    /// and the high-pass history of the continuous input.
    pub fn reset_segment(&mut self) {
        self.clear_short_term_state();
        self.segment_samples = 0;
        self.seen_speech = false;
        self.phase = VadPhase::Silence;
    }

    /// Discards partial frames and short-term timing across a capture discontinuity.
    /// Confirmed speech and the learned noise floor survive the gap.
    pub fn on_pause_resume(&mut self) {
        self.clear_short_term_state();
        self.previous_input = None;
        self.high_pass = 0.0;
        self.noise_tracker.on_pause_resume();
    }

    fn clear_short_term_state(&mut self) {
        self.frame_clock = 0;
        self.clear_frame();
        self.onset_ms = 0;
        self.trailing_silence_ms = 0;
    }

    fn clear_frame(&mut self) {
        self.frame_samples = 0;
        self.energy = 0.0;
        self.crossings = 0;
        self.sign = 0;
    }

    /// Returns the number of PCM samples analyzed in the current segment.
    pub fn segment_samples(&self) -> u64 {
        self.segment_samples
    }

    /// Returns the current detector phase.
    pub fn phase(&self) -> VadPhase {
        self.phase
    }

    /// Returns whether confirmed speech was observed in the current segment.
    pub fn seen_speech(&self) -> bool {
        self.seen_speech
    }

    /// Returns the duration of the current run of non-voice frames.
    pub fn trailing_silence_ms(&self) -> u64 {
        self.trailing_silence_ms
    }

    /// Returns the learned background RMS, normalized to full-scale PCM16.
    pub fn noise_floor(&self) -> f64 {
        self.noise_tracker.floor()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    const RATE: u32 = 16_000;
    const CONFIG: VadSegmenterConfig = VadSegmenterConfig {
        soft_min_ms: 400,
        hard_max_ms: 1000,
        min_silence_ms: 120,
        frame_ms: 20,
        speech_onset_ms: 160,
        hangover_ms: 80,
    };

    fn segmenter(rate: u32) -> AllDayVadSegmenter {
        AllDayVadSegmenter::new(rate, CONFIG).unwrap_or_else(|error| panic!("{error}"))
    }

    fn tone(rate: u32, ms: u32, peak: f64) -> Vec<i16> {
        (0..rate * ms / 1000)
            .map(|i| (peak * (TAU * 400.0 * f64::from(i) / f64::from(rate)).sin()) as i16)
            .collect()
    }

    fn noise(len: usize, peak: f64) -> Vec<i16> {
        let mut state = 123u32;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((f64::from(state >> 16) / 32768.0 - 1.0) * peak) as i16
            })
            .collect()
    }

    fn colored_room_noise(len: usize, rms_target: f64, seed: u32) -> Vec<i16> {
        let mut state = seed;
        let mut lp1 = 0.0f64;
        let mut lp2 = 0.0f64;
        let mut raw = Vec::with_capacity(len);
        for _ in 0..len {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let white = f64::from(state >> 16) / 32_768.0 - 1.0;
            lp1 = 0.84 * lp1 + 0.16 * white;
            lp2 = 0.84 * lp2 + 0.16 * lp1;
            raw.push(lp2);
        }
        let mean_sq = raw.iter().map(|v| v * v).sum::<f64>() / (raw.len().max(1) as f64);
        let scale = rms_target / mean_sq.max(1e-12).sqrt();
        raw.into_iter()
            .map(|v| (v * scale * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16)
            .collect()
    }

    #[test]
    fn rejects_frame_ticks_without_room_for_a_full_sample_step() {
        let rate = 8004;
        let frame_ms = u64::MAX / u64::from(rate);
        assert!(AllDayVadSegmenter::new(
            rate,
            VadSegmenterConfig {
                hard_max_ms: frame_ms,
                frame_ms,
                ..CONFIG
            }
        )
        .is_err());
    }

    #[test]
    fn validates_supported_rates_and_inverted_or_nonadvancing_windows() {
        for rate in [0, 7999, 96_001] {
            assert!(AllDayVadSegmenter::new(rate, CONFIG).is_err());
        }
        for config in [
            VadSegmenterConfig {
                frame_ms: 0,
                ..CONFIG
            },
            VadSegmenterConfig {
                soft_min_ms: 0,
                ..CONFIG
            },
            VadSegmenterConfig {
                hard_max_ms: 100,
                ..CONFIG
            },
            VadSegmenterConfig {
                hard_max_ms: u64::MAX,
                ..CONFIG
            },
        ] {
            assert!(AllDayVadSegmenter::new(RATE, config).is_err());
        }
        for rate in [8000, 11_025, 44_100, 96_000] {
            assert!(AllDayVadSegmenter::new(rate, CONFIG).is_ok());
        }
    }

    #[test]
    fn onset_hangover_and_soft_window_are_independent_gates() {
        let mut vad = segmenter(RATE);
        assert_eq!(
            vad.feed_pcm16(&tone(RATE, 140, 5000.0), 140),
            SegmentDecision::Continue
        );
        assert!(!vad.seen_speech());
        vad.feed_pcm16(&[0; 320], 160);
        assert!(!vad.seen_speech());
        vad.feed_pcm16(&tone(RATE, 160, 5000.0), 320);
        assert_eq!(vad.phase(), VadPhase::Speech);
        assert!(vad.seen_speech());

        vad.feed_pcm16(&[0; 960], 380);
        assert_eq!(vad.phase(), VadPhase::Hangover);
        vad.feed_pcm16(&[0; 320], 400);
        assert_eq!(vad.phase(), VadPhase::Silence);
        assert_eq!(vad.trailing_silence_ms(), 80);
        assert_eq!(vad.feed_pcm16(&[0; 320], 420), SegmentDecision::Continue);
        assert_eq!(
            vad.feed_pcm16(&[0; 320], 440),
            SegmentDecision::RotateOnSilence
        );

        let mut early = segmenter(RATE);
        early.feed_pcm16(&tone(RATE, 160, 5500.0), 160);
        assert_eq!(early.feed_pcm16(&[0; 1920], 280), SegmentDecision::Continue);
        assert_eq!(early.feed_pcm16(&[], 400), SegmentDecision::RotateOnSilence);
        assert_eq!(
            early.feed_pcm16(&[], 1000),
            SegmentDecision::RotateOnHardCap
        );
    }

    #[test]
    fn dc_steps_and_white_noise_never_arm_a_valley() {
        for rate in [8000, RATE, 48_000, 96_000] {
            let mut vad = segmenter(rate);
            let half = rate as usize / 2;
            vad.feed_pcm16(&vec![i16::MAX; half], 500);
            assert_eq!(
                vad.feed_pcm16(&vec![-1200; half], 999),
                SegmentDecision::Continue
            );
            assert_eq!(
                vad.feed_pcm16(&noise(half, 5500.0), 999),
                SegmentDecision::Continue
            );
            assert!(!vad.seen_speech(), "{rate}");
            assert_eq!(vad.feed_pcm16(&[], 1000), SegmentDecision::RotateOnHardCap);
        }
    }

    #[test]
    fn learns_background_freezes_during_speech_and_keeps_the_floor_at_rollover() {
        let mut vad = segmenter(RATE);
        let background = noise(32_000, 1800.0);
        vad.feed_pcm16(&background, 0);
        assert!(!vad.seen_speech());
        let floor = vad.noise_floor();
        assert!((0.025..0.04).contains(&floor), "{floor}");
        let voice: Vec<_> = tone(RATE, 300, 6000.0)
            .into_iter()
            .zip(&background)
            .map(|(v, n)| v + n)
            .collect();
        assert_eq!(vad.feed_pcm16(&voice, 300), SegmentDecision::Continue);
        assert_eq!(vad.phase(), VadPhase::Speech);
        assert_eq!(vad.noise_floor(), floor);
        assert_eq!(
            vad.feed_pcm16(&background[..3200], 500),
            SegmentDecision::RotateOnSilence
        );
        let learned = vad.noise_floor();
        vad.reset_segment();
        assert!(!vad.seen_speech());
        assert_eq!(vad.trailing_silence_ms(), 0);
        assert_eq!(vad.noise_floor(), learned);
        assert_eq!(vad.feed_pcm16(&[0; 3200], 500), SegmentDecision::Continue);
        assert!(vad.noise_floor() < learned / 3.0);
    }

    #[test]
    fn pause_drops_a_partial_onset_and_quiet_streak_but_keeps_confirmed_speech() {
        let mut vad = segmenter(RATE);
        vad.feed_pcm16(&tone(RATE, 159, 5000.0), 159);
        vad.on_pause_resume();
        vad.feed_pcm16(&tone(RATE, 21, 5000.0), 180);
        assert!(!vad.seen_speech());

        vad.feed_pcm16(&tone(RATE, 200, 5000.0), 380);
        vad.feed_pcm16(&[0; 960], 440);
        let floor = vad.noise_floor();
        vad.on_pause_resume();
        assert!(vad.seen_speech());
        assert_eq!(vad.noise_floor(), floor);
        assert_eq!(vad.feed_pcm16(&[0; 960], 500), SegmentDecision::Continue);
        assert_eq!(
            vad.feed_pcm16(&[0; 960], 560),
            SegmentDecision::RotateOnSilence
        );
    }

    #[test]
    fn first_cut_is_sample_exact_across_chunk_sizes_and_fractional_frame_rates() {
        for rate in [8000, 11_025, RATE, 48_000, 96_000] {
            let mut corpus = tone(rate, 400, 5500.0);
            corpus.resize(rate as usize, 0);
            for chunk_size in [1, 320, 1024, 8000, 8192] {
                let mut vad = segmenter(rate);
                let mut cut = None;
                let mut cursor = 0;
                for input in corpus.chunks(chunk_size) {
                    let (used, decision) = vad.feed_until_rotation(input);
                    cursor += used;
                    if decision != SegmentDecision::Continue {
                        cut = Some((cursor, decision));
                        break;
                    }
                }
                let expected = (rate as usize * 520).div_ceil(1000);
                assert_eq!(
                    cut,
                    Some((expected, SegmentDecision::RotateOnSilence)),
                    "{rate} Hz, chunk {chunk_size}"
                );
            }
        }
    }

    #[test]
    fn study_colored_ambient_never_locks_into_speech_or_falsely_rotates() {
        let mut vad = AllDayVadSegmenter::new(RATE, VadSegmenterConfig::default()).unwrap();
        let ambient = colored_room_noise(RATE as usize * 150, 0.0055, 701);
        let mut speech_frames = 0u64;
        let mut total_frames = 0u64;
        for (idx, frame) in ambient.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            let decision = vad.feed_pcm16(frame, elapsed_ms);
            assert_eq!(
                decision,
                SegmentDecision::Continue,
                "quiet study ambient must not rotate at {elapsed_ms}ms"
            );
            total_frames += 1;
            if vad.phase() == VadPhase::Speech {
                speech_frames += 1;
            }
        }
        assert!(
            !vad.seen_speech(),
            "quiet study ambient falsely triggered speech ({speech_frames}/{total_frames} frames)"
        );
        assert!(
            (0.004..=0.007).contains(&vad.noise_floor()),
            "noise floor did not track study ambient: {}",
            vad.noise_floor()
        );
    }

    #[test]
    fn sparse_reading_in_study_ambient_rotates_on_natural_pause_without_hard_cap() {
        let mut vad = AllDayVadSegmenter::new(RATE, VadSegmenterConfig::default()).unwrap();
        let mut pcm = colored_room_noise(RATE as usize * 180, 0.0055, 702);
        for &(start_s, dur_ms, peak) in &[(15usize, 4_000u32, 2_500.0), (110, 4_000, 2_500.0)] {
            let burst = tone(RATE, dur_ms, peak);
            let offset = start_s * RATE as usize;
            for (i, sample) in burst.into_iter().enumerate() {
                pcm[offset + i] = pcm[offset + i].saturating_add(sample);
            }
        }
        let mut rotated = None;
        for (idx, frame) in pcm.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            let decision = vad.feed_pcm16(frame, elapsed_ms);
            if decision != SegmentDecision::Continue {
                rotated = Some((elapsed_ms, decision));
                break;
            }
        }
        let Some((cut_ms, decision)) = rotated else {
            panic!("expected RotateOnSilence after sparse reading pause");
        };
        assert_eq!(decision, SegmentDecision::RotateOnSilence);
        assert!(
            (120_000..=125_000).contains(&cut_ms),
            "expected rotation right after 120s soft window, got {cut_ms}ms"
        );
    }

    #[test]
    fn ambient_step_up_during_speech_unlocks_via_sliding_minimum_and_rotates() {
        let mut vad = AllDayVadSegmenter::new(RATE, VadSegmenterConfig::default()).unwrap();
        let mut pcm = colored_room_noise(RATE as usize * 10, 0.001, 703);
        let mut loud_part = colored_room_noise(RATE as usize * 140, 0.0085, 704);
        let burst = tone(RATE, 6_000, 3_500.0);
        for (i, sample) in burst.into_iter().enumerate() {
            loud_part[i] = loud_part[i].saturating_add(sample);
        }
        pcm.extend_from_slice(&loud_part);

        let mut rotated = None;
        for (idx, frame) in pcm.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            let decision = vad.feed_pcm16(frame, elapsed_ms);
            if decision != SegmentDecision::Continue {
                rotated = Some((elapsed_ms, decision));
                break;
            }
        }
        let Some((cut_ms, decision)) = rotated else {
            panic!(
                "detector stayed locked after ambient step-up (phase={:?}, floor={:.5})",
                vad.phase(),
                vad.noise_floor()
            );
        };
        assert_eq!(decision, SegmentDecision::RotateOnSilence);
        assert!(
            (120_000..=130_000).contains(&cut_ms),
            "expected unlock and rotation near 120s, got {cut_ms}ms"
        );
    }

    #[test]
    fn voiced_bursts_shorter_than_onset_reset_trailing_silence_instead_of_cutting_mid_speech() {
        let mut vad = AllDayVadSegmenter::new(RATE, VadSegmenterConfig::default()).unwrap();
        let mut pcm = colored_room_noise(RATE as usize * 130, 0.005, 707);
        let first = tone(RATE, 4_000, 3_000.0);
        for (i, sample) in first.into_iter().enumerate() {
            pcm[10 * RATE as usize + i] = pcm[10 * RATE as usize + i].saturating_add(sample);
        }
        let mut cursor_ms = 119_000usize;
        while cursor_ms < 125_000 {
            let burst = tone(RATE, 120, 3_600.0);
            let offset = cursor_ms * (RATE as usize / 1000);
            for (i, sample) in burst.into_iter().enumerate() {
                if offset + i < pcm.len() {
                    pcm[offset + i] = pcm[offset + i].saturating_add(sample);
                }
            }
            cursor_ms += 140;
        }
        let mut cut = None;
        for (idx, frame) in pcm.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            let decision = vad.feed_pcm16(frame, elapsed_ms);
            if decision != SegmentDecision::Continue {
                cut = Some((elapsed_ms, decision));
                break;
            }
        }
        let Some((cut_ms, decision)) = cut else {
            panic!("expected RotateOnSilence after bursts end at 125s");
        };
        assert_eq!(decision, SegmentDecision::RotateOnSilence);
        assert!(
            cut_ms >= 126_800,
            "rotated mid-speech during 120ms bursts at {cut_ms}ms"
        );
    }

    #[test]
    fn noisy_room_with_speech_bursts_adapts_floor_and_rotates_on_pause() {
        let mut vad = AllDayVadSegmenter::new(RATE, VadSegmenterConfig::default()).unwrap();
        let mut pcm = colored_room_noise(RATE as usize * 150, 0.020, 705);
        for &(start_s, dur_ms) in &[(10usize, 8_000u32), (112, 8_000)] {
            let burst = tone(RATE, dur_ms, 5_000.0);
            let offset = start_s * RATE as usize;
            for (i, sample) in burst.into_iter().enumerate() {
                pcm[offset + i] = pcm[offset + i].saturating_add(sample);
            }
        }
        let mut rotated = None;
        for (idx, frame) in pcm.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            let decision = vad.feed_pcm16(frame, elapsed_ms);
            if decision != SegmentDecision::Continue {
                rotated = Some((elapsed_ms, decision));
                break;
            }
        }
        let Some((cut_ms, decision)) = rotated else {
            panic!("noisy room with pauses failed to rotate");
        };
        assert_eq!(decision, SegmentDecision::RotateOnSilence);
        assert!(
            (122_000..=125_000).contains(&cut_ms),
            "expected rotation right after 120s utterance + 2s pause, got {cut_ms}ms"
        );
        assert!(
            (0.015..=0.024).contains(&vad.noise_floor()),
            "noise floor did not track noisy room: {}",
            vad.noise_floor()
        );
    }

    #[test]
    fn continuous_speech_reaches_hard_cap_without_premature_silence_cut() {
        let mut vad = AllDayVadSegmenter::new(RATE, VadSegmenterConfig::default()).unwrap();
        let mut pcm = colored_room_noise(RATE as usize * 305, 0.005, 706);
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t = i as f64 / f64::from(RATE);
            let env = 0.35 + 0.65 * (TAU * 3.8 * t).sin().max(0.0);
            let voice = (env * 4_500.0 * (TAU * 220.0 * t).sin()).round() as i16;
            *sample = sample.saturating_add(voice);
        }
        let mut rotated = None;
        for (idx, frame) in pcm.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            let decision = vad.feed_pcm16(frame, elapsed_ms);
            if decision != SegmentDecision::Continue {
                rotated = Some((elapsed_ms, decision));
                break;
            }
        }
        assert_eq!(rotated, Some((300_000, SegmentDecision::RotateOnHardCap)));
        assert!(vad.seen_speech());
        assert!(
            vad.noise_floor() <= 0.01,
            "continuous speech must not inflate noise floor: {}",
            vad.noise_floor()
        );
    }

    #[test]
    fn loud_to_soft_speaker_handoff_and_post_hard_cap_segment_never_lose_speech() {
        let mut vad = AllDayVadSegmenter::new(RATE, VadSegmenterConfig::default()).unwrap();
        let mut pcm = colored_room_noise(RATE as usize * 150, 0.005, 708);
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t = i as f64 / f64::from(RATE);
            let env = 0.35 + 0.65 * (TAU * 3.8 * t).sin().max(0.0);
            let amp = if i < 20 * RATE as usize {
                4_200.0
            } else {
                2_600.0
            };
            let voice = (env * amp * (TAU * 210.0 * t).sin()).round() as i16;
            *sample = sample.saturating_add(voice);
        }
        for (idx, frame) in pcm.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            assert_eq!(
                vad.feed_pcm16(frame, elapsed_ms),
                SegmentDecision::Continue,
                "speaker handoff falsely rotated at {elapsed_ms}ms (floor={:.5})",
                vad.noise_floor()
            );
        }
        assert!(vad.noise_floor() <= 0.01);

        // Simulate rollover after hard cap: segment 2 must still detect speech and rotate on silence.
        vad.reset_segment();
        let mut seg2 = colored_room_noise(RATE as usize * 135, 0.005, 709);
        for (i, sample) in seg2[..125 * RATE as usize].iter_mut().enumerate() {
            let t = i as f64 / f64::from(RATE);
            let env = 0.35 + 0.65 * (TAU * 3.8 * t).sin().max(0.0);
            let voice = (env * 3_500.0 * (TAU * 220.0 * t).sin()).round() as i16;
            *sample = sample.saturating_add(voice);
        }
        let mut seg2_cut = None;
        for (idx, frame) in seg2.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            let decision = vad.feed_pcm16(frame, elapsed_ms);
            if decision != SegmentDecision::Continue {
                seg2_cut = Some((elapsed_ms, decision));
                break;
            }
        }
        let Some((cut_ms, decision)) = seg2_cut else {
            panic!("segment 2 after hard-cap rollover failed to detect speech and rotate");
        };
        assert_eq!(decision, SegmentDecision::RotateOnSilence);
        assert!(
            (126_800..=128_000).contains(&cut_ms),
            "expected segment 2 rotation at 125s + 2s pause, got {cut_ms}ms"
        );
    }

    #[test]
    fn cold_start_moderate_speech_is_detected_without_floor_masking() {
        let mut vad = AllDayVadSegmenter::new(RATE, VadSegmenterConfig::default()).unwrap();
        let mut pcm = colored_room_noise(RATE as usize * 10, 0.005, 710);
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t = i as f64 / f64::from(RATE);
            let env = 0.35 + 0.65 * (TAU * 3.8 * t).sin().max(0.0);
            let voice = (env * 1_600.0 * (TAU * 200.0 * t).sin()).round() as i16;
            *sample = sample.saturating_add(voice);
        }
        let mut first_speech_ms = None;
        for (idx, frame) in pcm.as_chunks::<320>().0.iter().enumerate() {
            let elapsed_ms = (idx as u64 + 1) * 20;
            vad.feed_pcm16(frame, elapsed_ms);
            if first_speech_ms.is_none() && vad.seen_speech() {
                first_speech_ms = Some(elapsed_ms);
            }
        }
        assert_eq!(first_speech_ms, Some(160));
        assert!(vad.noise_floor() <= 0.01);
    }
}
