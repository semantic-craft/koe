#![forbid(unsafe_code)]
//! Offline evaluation driver for `AllDayVadSegmenter` and `SilenceSqueezePlan`.
//!
//! Reads 16 kHz mono signed 16-bit little-endian PCM from stdin and prints a single
//! JSON summary line to stdout.

use std::io::{self, Read};
use std::process::ExitCode;

use koe_engine::audio::silence_squeeze::SilenceSqueezePlan;
use koe_engine::{AllDayVadSegmenter, SegmentDecision, VadPhase, VadSegmenterConfig};

const SAMPLE_RATE: u32 = 16_000;
const FRAME_SAMPLES: usize = 320;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn frame_metrics(samples: &[i16], high_pass_pole: f64, prev_in: &mut Option<f64>, hp: &mut f64) -> (f64, f64, f64) {
    let mut raw_energy = 0.0f64;
    let mut hp_energy = 0.0f64;
    let mut crossings = 0u64;
    let mut prev_sign = 0i8;
    for &sample in samples {
        let input = f64::from(sample) / 32_768.0;
        raw_energy += input * input;
        let delta = input - prev_in.unwrap_or(input);
        *prev_in = Some(input);
        let filtered = delta + high_pass_pole * *hp;
        *hp = if filtered.abs() < 1e-12 { 0.0 } else { filtered };
        let sign = i8::from(*hp > 0.0) - i8::from(*hp < 0.0);
        if sign != 0 {
            crossings += u64::from(prev_sign != 0 && sign != prev_sign);
            prev_sign = sign;
        }
        hp_energy += *hp * *hp;
    }
    let n = samples.len().max(1) as f64;
    let raw_rms = (raw_energy / n).sqrt();
    let hp_rms = (hp_energy / n).sqrt();
    let zcr_hz = crossings as f64 * f64::from(SAMPLE_RATE) / n;
    (raw_rms, hp_rms, zcr_hz)
}

fn run() -> Result<(), String> {
    let mut pcm_bytes = Vec::new();
    io::stdin()
        .read_to_end(&mut pcm_bytes)
        .map_err(|err| format!("failed to read stdin: {err}"))?;
    let total_samples = pcm_bytes.len() / 2;
    let mut samples = Vec::with_capacity(total_samples);
    for &pair in pcm_bytes.as_chunks::<2>().0 {
        samples.push(i16::from_le_bytes(pair));
    }

    let config = VadSegmenterConfig::default();
    let mut vad = AllDayVadSegmenter::new(SAMPLE_RATE, config).map_err(str::to_owned)?;
    let pole = 0.995_f64;
    let mut prev_in = None;
    let mut hp = 0.0;

    let mut raw_rms_frames = Vec::with_capacity(total_samples.div_ceil(FRAME_SAMPLES));
    let mut hp_rms_frames = Vec::with_capacity(total_samples.div_ceil(FRAME_SAMPLES));
    let mut zcr_in_band_frames = 0u64;

    let mut total_frames = 0u64;
    let mut speech_frames = 0u64;
    let mut hangover_frames = 0u64;
    let mut silence_frames = 0u64;
    let mut first_speech_ms: Option<u64> = None;
    let mut current_speech_streak_frames = 0u64;
    let mut max_speech_streak_frames = 0u64;
    let mut floor_min = f64::INFINITY;
    let mut floor_max = 0.0f64;

    let mut seg_start_ms = 0u64;
    let mut cuts: Vec<(u64, u64, &'static str)> = Vec::new();

    for chunk in samples.chunks(FRAME_SAMPLES) {
        if chunk.len() < FRAME_SAMPLES {
            break;
        }
        let (raw_rms, hp_rms, zcr_hz) = frame_metrics(chunk, pole, &mut prev_in, &mut hp);
        raw_rms_frames.push(raw_rms);
        hp_rms_frames.push(hp_rms);
        if (80.0..=3400.0).contains(&zcr_hz) {
            zcr_in_band_frames += 1;
        }

        total_frames += 1;
        let elapsed_ms = total_frames * config.frame_ms;
        let seg_duration_ms = elapsed_ms - seg_start_ms;
        let decision = vad.feed_pcm16(chunk, seg_duration_ms);

        match vad.phase() {
            VadPhase::Speech => {
                speech_frames += 1;
                if first_speech_ms.is_none() {
                    first_speech_ms = Some(elapsed_ms);
                }
                current_speech_streak_frames += 1;
                max_speech_streak_frames = max_speech_streak_frames.max(current_speech_streak_frames);
            }
            VadPhase::Hangover => {
                hangover_frames += 1;
                current_speech_streak_frames = 0;
            }
            VadPhase::Silence => {
                silence_frames += 1;
                current_speech_streak_frames = 0;
            }
        }

        let floor = vad.noise_floor();
        floor_min = floor_min.min(floor);
        floor_max = floor_max.max(floor);

        if decision != SegmentDecision::Continue {
            let reason = match decision {
                SegmentDecision::RotateOnSilence => "silence",
                SegmentDecision::RotateOnHardCap => "hard_cap",
                SegmentDecision::Continue => "continue",
            };
            cuts.push((elapsed_ms, seg_duration_ms, reason));
            seg_start_ms = elapsed_ms;
            vad.reset_segment();
        }
    }

    raw_rms_frames.sort_by(f64::total_cmp);
    hp_rms_frames.sort_by(f64::total_cmp);
    let squeeze = SilenceSqueezePlan::analyze_pcm16(&samples);

    let duration_ms = total_frames * config.frame_ms;
    let speech_pct = if total_frames > 0 {
        speech_frames as f64 * 100.0 / total_frames as f64
    } else {
        0.0
    };
    let silence_pct = if total_frames > 0 {
        silence_frames as f64 * 100.0 / total_frames as f64
    } else {
        0.0
    };
    let zcr_in_band_pct = if total_frames > 0 {
        zcr_in_band_frames as f64 * 100.0 / total_frames as f64
    } else {
        0.0
    };

    let cuts_json: Vec<String> = cuts
        .iter()
        .map(|(at_ms, seg_ms, reason)| {
            format!(r#"{{"at_ms":{at_ms},"seg_ms":{seg_ms},"reason":"{reason}"}}"#)
        })
        .collect();
    let first_speech_json = match first_speech_ms {
        Some(ms) => ms.to_string(),
        None => "null".to_string(),
    };
    if !floor_min.is_finite() {
        floor_min = 0.0;
    }

    println!(
        concat!(
            "{{",
            r#""duration_ms":{},"#,
            r#""raw_rms_p10":{:.6},"raw_rms_p50":{:.6},"raw_rms_p90":{:.6},"raw_rms_p99":{:.6},"#,
            r#""hp_rms_p10":{:.6},"hp_rms_p50":{:.6},"hp_rms_p90":{:.6},"hp_rms_p99":{:.6},"#,
            r#""zcr_in_band_pct":{:.2},"#,
            r#""speech_pct":{:.2},"hangover_frames":{},"silence_pct":{:.2},"#,
            r#""first_speech_ms":{},"max_speech_streak_ms":{},"#,
            r#""floor_min":{:.6},"floor_max":{:.6},"floor_final":{:.6},"#,
            r#""squeeze_reduction_pct":{:.2},"#,
            r#""cuts":[{}]"#,
            "}}"
        ),
        duration_ms,
        percentile(&raw_rms_frames, 0.10),
        percentile(&raw_rms_frames, 0.50),
        percentile(&raw_rms_frames, 0.90),
        percentile(&raw_rms_frames, 0.99),
        percentile(&hp_rms_frames, 0.10),
        percentile(&hp_rms_frames, 0.50),
        percentile(&hp_rms_frames, 0.90),
        percentile(&hp_rms_frames, 0.99),
        zcr_in_band_pct,
        speech_pct,
        hangover_frames,
        silence_pct,
        first_speech_json,
        max_speech_streak_frames * config.frame_ms,
        floor_min,
        floor_max,
        vad.noise_floor(),
        squeeze.reduction_ratio() * 100.0,
        cuts_json.join(","),
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("vad_eval error: {err}");
            ExitCode::FAILURE
        }
    }
}
