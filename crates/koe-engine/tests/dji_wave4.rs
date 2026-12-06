#![allow(clippy::unwrap_used, clippy::expect_used)]

use koe_engine::dji::align::{
    align_mono_signals, plan_overlap_alignment_window, AlignmentMethod, ALIGN_SAMPLE_RATE,
    DEFAULT_SEARCH_WINDOW_MS,
};
use koe_engine::dji::import::{
    dji_tx_lane_name, dji_tx_speaker_label, match_overlapping_tx_recording, parse_dji_tx_info,
    DjiLocalTimestamp, DjiTxVariant, TxRecordingWindow,
};
use koe_engine::product::{
    CaptureLaneRecord, CaptureSpan, ProductError, ProductWorkspace, RecordOrigin,
};
use koe_engine::wav::{pcm16_wave_mono_window, pcm_wave_format_and_frames};
use std::io::Cursor;

fn synth_speech_like_signal(sample_rate: u32, duration_sec: f32) -> Vec<f32> {
    let n = (sample_rate as f32 * duration_sec) as usize;
    let mut out = vec![0.0f32; n];
    // Deterministic multi-burst modulated signal (realistic speech envelope + broadband carrier).
    let mut rng: u64 = 0x1234_5678_9abc_def0;
    for (i, slot) in out.iter_mut().enumerate() {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let noise = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)) - 1.0;
        let t = i as f32 / sample_rate as f32;
        let burst1 = if (0.4..1.1).contains(&t) { 1.0 } else { 0.05 };
        let burst2 = if (1.6..2.3).contains(&t) { 0.9 } else { 0.0 };
        let burst3 = if (2.9..3.6).contains(&t) { 0.85 } else { 0.0 };
        let env = (burst1 + burst2 + burst3) * (0.6 + 0.4 * (2.0 * std::f32::consts::PI * 3.5 * t).sin());
        let tone = (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 0.5 + noise * 0.5;
        *slot = (env * tone).clamp(-0.95, 0.95);
    }
    out
}

fn synth_uncorrelated_noise(len: usize, mut seed: u64) -> Vec<f32> {
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let v = ((seed >> 33) as f32 / (u32::MAX as f32 / 2.0)) - 1.0;
        out.push(v * 0.4);
    }
    out
}

fn encode_mono_pcm16_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let pcm_bytes = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + pcm_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + pcm_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&pcm_bytes.to_le_bytes());
    for &s in samples {
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        bytes.extend_from_slice(&q.to_le_bytes());
    }
    bytes
}

#[test]
fn parse_dji_tx_info_handles_variants_and_rejects_invalid_stems() {
    let orig = parse_dji_tx_info("TX01_MIC007_20260405_091530_orig").expect("orig stem");
    assert_eq!(orig.slot, 1);
    assert_eq!(orig.mic_index, 7);
    assert_eq!(orig.variant, DjiTxVariant::Orig);
    assert_eq!(
        orig.timestamp,
        DjiLocalTimestamp::new(2026, 4, 5, 9, 15, 30).unwrap()
    );

    let edit = parse_dji_tx_info("tx02_mic123_20260405_091530_EDIT").expect("edit stem");
    assert_eq!(edit.slot, 2);
    assert_eq!(edit.mic_index, 123);
    assert_eq!(edit.variant, DjiTxVariant::Edit);

    let plain = parse_dji_tx_info("TX04_MIC000_20260405_091530").expect("plain stem");
    assert_eq!(plain.slot, 4);
    assert_eq!(plain.mic_index, 0);
    assert_eq!(plain.variant, DjiTxVariant::Plain);

    // Invalid slot, suffix, or date must return None.
    assert!(parse_dji_tx_info("TX00_MIC001_20260405_091530_orig").is_none());
    assert!(parse_dji_tx_info("TX05_MIC001_20260405_091530_orig").is_none());
    assert!(parse_dji_tx_info("TX01_MIC001_20260405_091530_copy").is_none());
    assert!(parse_dji_tx_info("DJI_01_20260405_091530").is_none());
    assert!(parse_dji_tx_info("TX01_MIC001_20260230_091530_orig").is_none());
}

#[test]
fn tx_overlap_matcher_separates_solo_relay_prevents_variant_mispair_and_matches_cross_tx() {
    let base = 1_767_225_600u64;
    let tx1_orig = TxRecordingWindow {
        record_id: "rec-tx1-orig".into(),
        slot: 1,
        variant: DjiTxVariant::Orig,
        start_epoch_sec: base,
        duration_ms: 10_000,
    };

    // Same-slot edit variant MUST NEVER pair with same-slot orig.
    assert!(match_overlapping_tx_recording(
        1,
        DjiTxVariant::Edit,
        base,
        10_000,
        std::slice::from_ref(&tx1_orig),
    )
    .is_none());

    // Cross-slot edit MUST NEVER mis-pair with orig.
    assert!(match_overlapping_tx_recording(
        2,
        DjiTxVariant::Edit,
        base,
        10_000,
        std::slice::from_ref(&tx1_orig),
    )
    .is_none());

    // Non-overlapping TX2 recording (solo relay) MUST NOT merge.
    assert!(match_overlapping_tx_recording(
        2,
        DjiTxVariant::Orig,
        base + 15,
        10_000,
        std::slice::from_ref(&tx1_orig),
    )
    .is_none());

    // Overlapping TX2 recording merges and computes signed coarse offset.
    let matched = match_overlapping_tx_recording(
        2,
        DjiTxVariant::Orig,
        base + 2,
        10_000,
        std::slice::from_ref(&tx1_orig),
    )
    .expect("overlapping TX2 should match TX1");
    assert_eq!(matched.record_id, "rec-tx1-orig");
    assert_eq!(matched.existing_slot, 1);
    assert_eq!(matched.overlap_ms, 8_000);
    assert_eq!(matched.coarse_offset_ms, 2_000);

    // Speaker label helper respects primary_tx_slot preference.
    assert_eq!(dji_tx_speaker_label(1, 1), "我");
    assert_eq!(dji_tx_speaker_label(2, 1), "对方");
    assert_eq!(dji_tx_speaker_label(1, 2), "对方");
    assert_eq!(dji_tx_speaker_label(2, 2), "我");
    assert_eq!(dji_tx_lane_name(1), Some("dji_tx1"));
    assert_eq!(dji_tx_lane_name(2), Some("dji_tx2"));
    assert_eq!(dji_tx_lane_name(3), None);
}

#[test]
fn ncc_alignment_recovers_positive_and_negative_synthetic_lag_and_falls_back_on_low_correlation() {
    let rate = 16_000u32;
    let reference = synth_speech_like_signal(rate, 4.5);

    // Case 1: Secondary starts +325 ms AFTER reference (with bleed attenuation + noise).
    let true_lag_ms = 325i64;
    let shift_samples = (true_lag_ms as usize * rate as usize) / 1_000;
    let bg_noise = synth_uncorrelated_noise(reference.len(), 0xdead_beef);
    let secondary_pos: Vec<f32> = reference[shift_samples..]
        .iter()
        .enumerate()
        .map(|(i, &s)| (s * 0.45 + bg_noise[i] * 0.08).clamp(-1.0, 1.0))
        .collect();

    // Coarse filename timestamp is off by 325 ms (says 0 ms).
    let pos_result = align_mono_signals(
        &reference,
        &secondary_pos,
        rate,
        0,
        DEFAULT_SEARCH_WINDOW_MS,
    );
    assert_eq!(pos_result.method, AlignmentMethod::AcousticNcc);
    assert!(pos_result.confidence > 0.7, "confidence={}", pos_result.confidence);
    assert!(
        (pos_result.lag_ms - true_lag_ms).abs() <= 2,
        "expected lag near +{true_lag_ms}ms, got {}ms",
        pos_result.lag_ms
    );

    // Case 2: Secondary starts -410 ms BEFORE reference, with phase inversion (-0.6x).
    let neg_lag_ms = -410i64;
    let pre_samples = (neg_lag_ms.unsigned_abs() as usize * rate as usize) / 1_000;
    let mut secondary_neg = vec![0.0f32; pre_samples];
    secondary_neg.extend(reference.iter().map(|&s| -0.6 * s));
    let neg_result = align_mono_signals(
        &reference,
        &secondary_neg,
        rate,
        0,
        DEFAULT_SEARCH_WINDOW_MS,
    );
    assert_eq!(neg_result.method, AlignmentMethod::AcousticNcc);
    assert!(neg_result.confidence > 0.7, "confidence={}", neg_result.confidence);
    assert!(
        (neg_result.lag_ms - neg_lag_ms).abs() <= 2,
        "expected lag near {neg_lag_ms}ms, got {}ms",
        neg_result.lag_ms
    );

    // Case 3: Uncorrelated tracks must fall back to coarse filename timestamp delta.
    let uncorr_a = synth_uncorrelated_noise(rate as usize * 3, 0x1111_2222);
    let uncorr_b = synth_uncorrelated_noise(rate as usize * 3, 0x9999_aaaa);
    let fallback = align_mono_signals(
        &uncorr_a,
        &uncorr_b,
        rate,
        1_000,
        DEFAULT_SEARCH_WINDOW_MS,
    );
    assert_eq!(fallback.method, AlignmentMethod::TimestampFallback);
    assert_eq!(fallback.lag_ms, 1_000);
    assert!(fallback.confidence < 0.25);
}

#[test]
fn streaming_wav_window_alignment_recovers_lag_across_large_coarse_offset() {
    let rate = 16_000u32;
    let full = synth_speech_like_signal(rate, 5.0);
    let ref_wav = encode_mono_pcm16_wav(&full, rate);

    // Secondary starts 1.250s after reference, while filename coarse timestamp says +1.000s.
    let shift = (1250usize * rate as usize) / 1_000;
    let sec_wav = encode_mono_pcm16_wav(&full[shift..], rate);

    let mut ref_cur = Cursor::new(&ref_wav);
    let mut sec_cur = Cursor::new(&sec_wav);
    let (r_rate, r_frames) = pcm_wave_format_and_frames(&mut ref_cur, ref_wav.len() as u64).unwrap();
    let (s_rate, s_frames) = pcm_wave_format_and_frames(&mut sec_cur, sec_wav.len() as u64).unwrap();
    assert_eq!(r_rate, rate);
    assert_eq!(s_rate, rate);
    assert_eq!(r_frames, full.len() as u64);
    assert_eq!(s_frames, (full.len() - shift) as u64);

    let (ref_read_start, sec_read_start, read_dur, slice_coarse) =
        plan_overlap_alignment_window(0, 5_000, 1_000, 3_750, DEFAULT_SEARCH_WINDOW_MS).unwrap();
    let ref_slice = pcm16_wave_mono_window(
        &mut ref_cur,
        ref_wav.len() as u64,
        ref_read_start,
        read_dur,
        ALIGN_SAMPLE_RATE,
    )
    .unwrap();
    let sec_slice = pcm16_wave_mono_window(
        &mut sec_cur,
        sec_wav.len() as u64,
        sec_read_start,
        read_dur,
        ALIGN_SAMPLE_RATE,
    )
    .unwrap();
    let aligned = align_mono_signals(
        &ref_slice,
        &sec_slice,
        ALIGN_SAMPLE_RATE,
        slice_coarse,
        DEFAULT_SEARCH_WINDOW_MS,
    );
    let final_lag = aligned.lag_ms + (ref_read_start as i64 - sec_read_start as i64);
    assert_eq!(aligned.method, AlignmentMethod::AcousticNcc);
    assert!(
        (final_lag - 1_250).abs() <= 2,
        "expected ~1250ms lag, got {final_lag}ms"
    );
}

#[test]
fn capture_lane_whitelist_supports_dji_tx1_and_dji_tx2_and_initial_offset() {
    let mut ws = ProductWorkspace::new();
    let tx1_id = format!("import-{}", "a".repeat(64));
    let tx2_id = format!("import-{}", "b".repeat(64));
    ws.insert_record(
        tx1_id.clone(),
        "TX01_MIC001_20260101_080000_orig".into(),
        RecordOrigin::ImportedAudio,
        0,
        1_767_225_600,
        30_000,
    )
    .unwrap();

    // Valid dji_tx1 + dji_tx2 with initial offset > 10s (15s into conversation).
    ws.set_capture_lanes(
        &tx1_id,
        vec![
            CaptureLaneRecord {
                lane: "dji_tx1".into(),
                asset_id: Some(tx1_id.clone()),
                sample_rate: Some(48_000),
                duration_ms: 30_000,
                interruption: None,
                timeline: vec![CaptureSpan {
                    epoch: 0,
                    start_ns: 0,
                    sample_offset: 0,
                    sample_count: 48_000 * 30,
                }],
            },
            CaptureLaneRecord {
                lane: "dji_tx2".into(),
                asset_id: Some(tx2_id.clone()),
                sample_rate: Some(48_000),
                duration_ms: 20_000,
                interruption: None,
                timeline: vec![CaptureSpan {
                    epoch: 0,
                    start_ns: 15_000_000_000,
                    sample_offset: 0,
                    sample_count: 48_000 * 20,
                }],
            },
        ],
    )
    .unwrap();

    let owned = ws.record(&tx1_id).unwrap().owned_audio_filenames();
    assert!(owned.contains(&format!("{tx1_id}.wav")));
    assert!(owned.contains(&format!("{tx2_id}.wav")));

    // Invalid asset ID on dji_tx2 must still be rejected.
    let err = ws
        .set_capture_lanes(
            &tx1_id,
            vec![CaptureLaneRecord {
                lane: "dji_tx2".into(),
                asset_id: Some("../evil".into()),
                sample_rate: Some(48_000),
                duration_ms: 5_000,
                interruption: None,
                timeline: Vec::new(),
            }],
        )
        .unwrap_err();
    assert_eq!(err, ProductError::InvalidPersistedState);
}
