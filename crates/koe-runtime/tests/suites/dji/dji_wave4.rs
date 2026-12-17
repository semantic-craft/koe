#![allow(clippy::unwrap_used, clippy::expect_used)]

use koe_client_services::recording_assets;
use koe_engine::dji::duml::{crc16_duml, crc8_duml};
use koe_runtime::{KoeRuntime, LocalAsrEffect, MicrophonePcmChunk, RuntimeEnv, RecordQuery};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

const NOW: u64 = 1_767_225_600; // 2026-01-01 00:00:00 UTC = 2026-01-01 08:00:00 +08:00
const TZ_OFFSET: i32 = 8 * 3600;
const RX: [u8; 54] = [
    0x55, 0x36, 4, 0x3d, 0x5a, 2, 0xb4, 0xec, 0, 0x5b, 3, 3, 0x26, 0, 3, 0, 0, 0, 0, 0x20, 0x80,
    0x31, 0x0c, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0x12, 0,
    0, 0, 0xd2, 0x90,
];

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "koe-dji-w4-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_rt(root: &Path) -> KoeRuntime {
    KoeRuntime::open_with_env(
        root,
        Box::<koe_runtime::credentials::IsolatedCredentials>::default(),
        RuntimeEnv::deterministic(NOW, 1, Some(TZ_OFFSET)),
    )
    .unwrap()
}

fn send_at(rt: &mut KoeRuntime, msg: Value, now: u64) -> Value {
    serde_json::from_str(&rt.dispatch_json(&msg.to_string(), now)).unwrap()
}

fn send(rt: &mut KoeRuntime, msg: Value) -> Value {
    send_at(rt, msg, NOW)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn frame(set: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    let n = (payload.len() + 13) as u16;
    let mut b = vec![
        0x55,
        n as u8,
        (n >> 8) as u8 | 4,
        0,
        0x5a,
        2,
        1,
        0,
        0,
        set,
        id,
    ];
    b[3] = crc8_duml(&b[..3]);
    b.extend(payload);
    b.extend(crc16_duml(&b).to_le_bytes());
    b
}

fn dual_tx_rx_packet(stereo: bool, tx1_charging: bool, tx2_charging: bool) -> Vec<u8> {
    let mut p = RX[11..52].to_vec();
    p[10] = (p[10] & !0x0c) | if stereo { 0x04 } else { 0x00 };
    for (unit_mask, charging) in [(1u8, tx1_charging), (2u8, tx2_charging)] {
        let mut slot = [0u8; 32];
        slot[0] = 2;
        slot[1] = unit_mask;
        slot[7] = 4 | if charging { 2 } else { 0 };
        p.extend(slot);
    }
    frame(0x5b, 3, &p)
}

fn encode_mono_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    encode_mono_depth(samples, sample_rate, 16)
}

fn encode_mono_depth(samples: &[f32], sample_rate: u32, bits: u16) -> Vec<u8> {
    let format = if bits == 32 { 3u16 } else { 1u16 };
    let width = bits / 8;
    let pcm_bytes = samples.len() as u32 * u32::from(width);
    let mut b = Vec::with_capacity(44 + pcm_bytes as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + pcm_bytes).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&format.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&sample_rate.to_le_bytes());
    b.extend_from_slice(&(sample_rate * u32::from(width)).to_le_bytes());
    b.extend_from_slice(&width.to_le_bytes());
    b.extend_from_slice(&bits.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&pcm_bytes.to_le_bytes());
    for &s in samples {
        match bits {
            32 => b.extend_from_slice(&s.to_le_bytes()),
            24 => b.extend_from_slice(&((s * 8_388_607.0).round() as i32).to_le_bytes()[..3]),
            _ => b.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()),
        }
    }
    b
}

fn synth_voice(sample_rate: u32, duration_sec: f32, seed_init: u64) -> Vec<f32> {
    let n = (sample_rate as f32 * duration_sec) as usize;
    let mut out = vec![0.0f32; n];
    let mut rng = seed_init;
    for (i, s) in out.iter_mut().enumerate() {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let noise = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)) - 1.0;
        let t = i as f32 / sample_rate as f32;
        let env = if (0.5..1.4).contains(&t) || (2.0..3.1).contains(&t) {
            0.8
        } else {
            0.05
        };
        *s = (env * (0.5 * (2.0 * std::f32::consts::PI * 240.0 * t).sin() + 0.5 * noise))
            .clamp(-0.95, 0.95);
    }
    out
}

fn wait_for_import_done(rt: &mut KoeRuntime) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        rt.poll_timers(100, NOW);
        let snap: Value = serde_json::from_str(&rt.snapshot_json(NOW)).unwrap();
        let any_importing = snap["dji"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["importing"].as_bool().unwrap_or(false));
        if !any_importing {
            return snap;
        }
        assert!(Instant::now() < deadline, "timed out waiting for DJI import");
        thread::sleep(Duration::from_millis(10));
    }
}

fn next_apple_start_op(rt: &mut KoeRuntime) -> u64 {
    rt.drain_local_asr_effects()
        .into_iter()
        .find_map(|effect| match effect {
            LocalAsrEffect::Start { operation_id, .. } => Some(operation_id),
            _ => None,
        })
        .expect("expected LocalAsrEffect::Start")
}

#[test]
fn cross_volume_non_overlapping_tx1_tx2_stay_independent_solo_relay_with_primary_speaker() {
    let ws_dir = Temp::new();
    let vol_tx1 = Temp::new();
    let vol_tx2 = Temp::new();
    let rate = 16_000u32;

    let tx1_name = "TX01_MIC001_20260101_080000_orig.wav";
    let tx2_name = "TX02_MIC001_20260101_080100_orig.wav"; // 60s later -> non-overlapping
    fs::write(
        vol_tx1.0.join(tx1_name),
        encode_mono_wav(&synth_voice(rate, 4.0, 0x1111), rate),
    )
    .unwrap();
    fs::write(
        vol_tx2.0.join(tx2_name),
        encode_mono_wav(&synth_voice(rate, 4.0, 0x2222), rate),
    )
    .unwrap();

    let mut rt = open_rt(&ws_dir.0);

    // Mount TWO separate FAT32 "NO NAME" volumes (exact DJI Mic Mini 2S charging case topology).
    send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [
                {
                    "volumeId": "vol-tx1",
                    "label": "NO NAME",
                    "mountPath": vol_tx1.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx1_name]
                },
                {
                    "volumeId": "vol-tx2",
                    "label": "NO NAME",
                    "mountPath": vol_tx2.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx2_name]
                }
            ]
        }),
    );

    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx1"}));
    wait_for_import_done(&mut rt);
    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx2"}));
    wait_for_import_done(&mut rt);

    // Non-overlapping TX1 & TX2 MUST remain two independent solo-relay records.
    assert_eq!(rt.query_records(RecordQuery::All).len(), 2);
    for record in rt.query_records(RecordQuery::All).into_iter() {
        assert!(record.capture_lanes.is_empty());
    }

    // Transcribe both solo-relay records via AppleSpeech -> both attributed to "我".
    send(&mut rt, json!({"type": "configure_speech", "engine": "apple_speech"}));
    send(
        &mut rt,
        json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}),
    );
    let ids: Vec<String> = rt.query_headers(RecordQuery::All).into_iter().map(|r| r.id().to_owned()).collect();
    for (idx, record_id) in ids.iter().enumerate() {
        if rt.active_local_speech_jobs().iter().all(|j| j.record_id != *record_id) {
            let snap = send(&mut rt, json!({"type": "transcribe", "recordId": record_id}));
            assert!(snap["error"].is_null(), "transcribe error: {}", snap["error"]);
        }
        let op = next_apple_start_op(&mut rt);
        send(
            &mut rt,
            json!({
                "type": "local_asr_result",
                "operationId": op,
                "text": format!("单人接力第 {} 段", idx + 1),
                "startMs": 100,
                "endMs": 1500,
                "isFinal": true
            }),
        );
        send(&mut rt, json!({"type": "local_asr_finished", "operationId": op}));
        let record = rt.record(record_id).unwrap();
        let segs: Vec<_> = record.aggregate.spine.iter().collect();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].speaker.as_deref(), Some("我"));
    }
}

#[test]
fn cross_volume_overlapping_tx1_tx2_auto_merges_with_ncc_alignment_speakers_rename_and_safe_cleanup()
{
    let ws_dir = Temp::new();
    let vol_tx1 = Temp::new();
    let vol_tx2 = Temp::new();
    let rate = 16_000u32;

    // Synthesize TX1 + acoustically shifted TX2 (+350ms lag while filename timestamps match at 08:00:00).
    let tx1_signal = synth_voice(rate, 4.5, 0xabcd_ef01);
    let shift_samples = (350usize * rate as usize) / 1_000;
    let tx2_signal: Vec<f32> = tx1_signal[shift_samples..].iter().map(|&s| s * 0.5).collect();

    let tx1_name = "TX01_MIC001_20260101_080000_orig.wav";
    let tx2_name = "TX02_MIC001_20260101_080000_orig.wav";
    let tx2_unimported = "TX02_MIC002_20260101_090000_orig.wav";
    fs::write(vol_tx1.0.join(tx1_name), encode_mono_wav(&tx1_signal, rate)).unwrap();
    fs::write(vol_tx2.0.join(tx2_name), encode_mono_wav(&tx2_signal, rate)).unwrap();
    fs::write(
        vol_tx2.0.join(tx2_unimported),
        encode_mono_wav(&synth_voice(rate, 2.0, 0x9999), rate),
    )
    .unwrap();

    let mut rt = open_rt(&ws_dir.0);
    // Keep Cloud unconfigured during import so auto_transcribe doesn't fire before both volumes land.
    send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [
                {
                    "volumeId": "vol-tx1",
                    "label": "NO NAME",
                    "mountPath": vol_tx1.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx1_name]
                },
                {
                    "volumeId": "vol-tx2",
                    "label": "NO NAME",
                    "mountPath": vol_tx2.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx2_name]
                }
            ]
        }),
    );

    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx1"}));
    wait_for_import_done(&mut rt);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);

    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx2"}));
    let snap = wait_for_import_done(&mut rt);

    // Overlapping TX1 + TX2 MUST merge into ONE conversation record!
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
    let record = rt.query_records(RecordQuery::All).into_iter().next().unwrap().clone();
    let record_id = record.aggregate.recording_id.clone();
    assert_eq!(record.capture_lanes.len(), 2);

    let lane1 = record.capture_lanes.iter().find(|l| l.lane == "dji_tx1").unwrap();
    let lane2 = record.capture_lanes.iter().find(|l| l.lane == "dji_tx2").unwrap();
    assert!(lane1.asset_id.is_some());
    assert!(lane2.asset_id.is_some());
    assert_ne!(lane1.asset_id, lane2.asset_id);
    assert!(lane2.interruption.is_none(), "high-confidence NCC should have no fallback warning");
    let tx2_start_ms = lane2.timeline[0].start_ns / 1_000_000;
    assert!(
        (tx2_start_ms as i64 - 350).abs() <= 3,
        "expected NCC-recovered ~350ms offset on dji_tx2, got {tx2_start_ms}ms"
    );

    // Reopen workspace -> merged lanes & both WAV assets survive without orphan deletion!
    let tx2_asset_id = lane2.asset_id.clone().unwrap();
    drop(rt);
    let mut rt = open_rt(&ws_dir.0);
    assert!(recording_assets::audio_path(&ws_dir.0, &record_id).unwrap().is_file());
    assert!(recording_assets::audio_path(&ws_dir.0, &tx2_asset_id).unwrap().is_file());
    assert_eq!(rt.record(&record_id).unwrap().capture_lanes.len(), 2);

    // Transcribe merged dual-TX record via AppleSpeech -> chronological merge + "我"/"对方" labels!
    send(&mut rt, json!({"type": "configure_speech", "engine": "apple_speech"}));
    send(
        &mut rt,
        json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}),
    );
    let started = send(&mut rt, json!({"type": "transcribe", "recordId": record_id}));
    assert!(started["error"].is_null(), "transcribe err: {}", started["error"]);

    // Track 1 (dji_tx1, offset=0ms, speaker="我"): segment at 1000..2000ms.
    let op1 = next_apple_start_op(&mut rt);
    send(
        &mut rt,
        json!({
            "type": "local_asr_result",
            "operationId": op1,
            "text": "我们今天对齐一下架构",
            "startMs": 1000,
            "endMs": 2000,
            "isFinal": true
        }),
    );
    send(&mut rt, json!({"type": "local_asr_finished", "operationId": op1}));

    // Track 2 (dji_tx2, offset≈350ms, speaker="对方"): segment at 100..600ms -> timeline ~450..950ms (BEFORE TX1!).
    let op2 = next_apple_start_op(&mut rt);
    send(
        &mut rt,
        json!({
            "type": "local_asr_result",
            "operationId": op2,
            "text": "好的我先说结论",
            "startMs": 100,
            "endMs": 600,
            "isFinal": true
        }),
    );
    send(
        &mut rt,
        json!({"type":"local_asr_result","operationId":op2,"text":"房间串音",
            "startMs":700,"endMs":1500,"isFinal":true}),
    );
    send(&mut rt, json!({"type": "local_asr_finished", "operationId": op2}));

    let record = rt.record(&record_id).unwrap();
    let segs: Vec<_> = record.aggregate.spine.iter().collect();
    assert_eq!(segs.len(), 2);
    // Must be sorted chronologically: TX2 (~450ms) first, then TX1 (1000ms)!
    assert_eq!(segs[0].text, "好的我先说结论");
    assert_eq!(segs[0].speaker.as_deref(), Some("对方"));
    assert!((segs[0].start_ms as i64 - 450).abs() <= 3);
    assert_eq!(segs[1].text, "我们今天对齐一下架构");
    assert_eq!(segs[1].speaker.as_deref(), Some("我"));
    assert_eq!(segs[1].start_ms, 1000);

    // RenameSpeaker works seamlessly on hardware-labeled "对方"!
    let renamed = send(
        &mut rt,
        json!({
            "type": "rename_speaker",
            "recordId": record_id,
            "fromSpeaker": "对方",
            "toSpeaker": "王总"
        }),
    );
    assert!(renamed["error"].is_null(), "rename_speaker error: {}", renamed["error"]);
    let record = rt.record(&record_id).unwrap();
    let segs: Vec<_> = record.aggregate.spine.iter().collect();
    assert_eq!(segs[0].speaker.as_deref(), Some("王总"));
    assert_eq!(segs[1].speaker.as_deref(), Some("我"));

    // Safe cleanup MUST recognize WAVs owned via dji_tx1 and dji_tx2 lanes, while preserving unimported files!
    send(&mut rt, json!({"type": "configure_dji", "autoImport": false}));
    let remounted = send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [
                {
                    "volumeId": "vol-tx1",
                    "label": "NO NAME",
                    "mountPath": vol_tx1.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx1_name]
                },
                {
                    "volumeId": "vol-tx2",
                    "label": "NO NAME",
                    "mountPath": vol_tx2.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx2_name, tx2_unimported]
                }
            ]
        }),
    );
    let vols = remounted["dji"]["volumes"].as_array().unwrap();
    let token_tx1 = vols
        .iter()
        .find(|v| v["volumeId"] == "vol-tx1")
        .unwrap()["cleanConfirmToken"]
        .as_str()
        .unwrap()
        .to_owned();
    let token_tx2 = vols
        .iter()
        .find(|v| v["volumeId"] == "vol-tx2")
        .unwrap()["cleanConfirmToken"]
        .as_str()
        .unwrap()
        .to_owned();

    let clean1 = send(
        &mut rt,
        json!({
            "type": "dji_action",
            "action": "clean_verified_volume",
            "volumeId": "vol-tx1",
            "confirmToken": token_tx1
        }),
    );
    assert!(clean1["error"].is_null(), "{}", clean1["error"]);
    assert!(!vol_tx1.0.join(tx1_name).exists(), "verified dji_tx1 file should be cleaned");

    let clean2 = send(
        &mut rt,
        json!({
            "type": "dji_action",
            "action": "clean_verified_volume",
            "volumeId": "vol-tx2",
            "confirmToken": token_tx2
        }),
    );
    assert!(clean2["error"].is_null(), "{}", clean2["error"]);
    assert!(!vol_tx2.0.join(tx2_name).exists(), "verified dji_tx2 file should be cleaned");
    assert!(
        vol_tx2.0.join(tx2_unimported).exists(),
        "unimported TX2 file MUST be preserved"
    );
    let _ = snap;
}

#[test]
fn live_desktop_rx_stereo_lr_split_persists_both_lanes_respects_primary_tx_and_keeps_mono_intact() {
    let ws_dir = Temp::new();
    let mut rt = open_rt(&ws_dir.0);

    // Sync DJI audio input + USB connected.
    send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true}
            ]
        }),
    );
    send(&mut rt, json!({"type": "dji_usb_connected", "productId": 0x4015}));

    // 1. In Mono mode with 2 online TXs -> must stay normal single "microphone" lane.
    send(
        &mut rt,
        json!({"type": "dji_usb_packet", "hex": hex(&dual_tx_rx_packet(false, false, false))}),
    );
    let mono_snap = send(
        &mut rt,
        json!({"type": "start_microphone", "inputId": "2CA3:4015"}),
    );
    assert_eq!(mono_snap["microphone"]["stereoSplit"], false);
    assert_eq!(mono_snap["microphone"]["lane"], "microphone");
    assert!(mono_snap["microphone"]["lanes"]["microphone"].is_object());
    assert!(mono_snap["microphone"]["lanes"]["dji_tx1"].is_null());
    send(&mut rt, json!({"type": "cancel_microphone"}));
    let mono_rec = mono_snap["microphone"]["recordId"].as_str().unwrap();
    let mono_sess = mono_snap["microphone"]["sessionId"].as_str().unwrap();
    send(
        &mut rt,
        json!({
            "type": "microphone_stopped",
            "recordId": mono_rec,
            "sessionId": mono_sess,
            "lane": "microphone",
            "sequence": 0
        }),
    );

    // 2. Switch primary TX preference to TX2 ("我" = TX2, "对方" = TX1) and verify validation.
    let bad_slot = send(&mut rt, json!({"type": "configure_dji", "primaryTxSlot": 3}));
    assert!(bad_slot["error"].is_string());
    let primary2 = send(&mut rt, json!({"type": "configure_dji", "primaryTxSlot": 2}));
    assert!(primary2["error"].is_null());
    assert_eq!(primary2["dji"]["primaryTxSlot"], 2);

    // 3. Switch RX to Stereo mode with 2 online non-charging TXs -> live stereo L/R split!
    send(
        &mut rt,
        json!({"type": "dji_usb_packet", "hex": hex(&dual_tx_rx_packet(true, false, false))}),
    );
    let stereo_snap = send(
        &mut rt,
        json!({"type": "start_microphone", "inputId": "2CA3:4015"}),
    );
    assert!(stereo_snap["error"].is_null(), "{}", stereo_snap["error"]);
    assert_eq!(stereo_snap["microphone"]["stereoSplit"], true);
    assert_eq!(stereo_snap["microphone"]["lane"], "dji_tx1");
    assert!(stereo_snap["microphone"]["lanes"]["dji_tx1"].is_object());
    assert!(stereo_snap["microphone"]["lanes"]["dji_tx2"].is_object());

    let rec_id = stereo_snap["microphone"]["recordId"].as_str().unwrap().to_owned();
    let sess_id = stereo_snap["microphone"]["sessionId"].as_str().unwrap().to_owned();
    let base_clock = 1_000_000_000u64;
    send(
        &mut rt,
        json!({
            "type": "microphone_prepared",
            "recordId": rec_id,
            "sessionId": sess_id,
            "epoch": 0,
            "clockNs": base_clock
        }),
    );
    for lane in ["dji_tx1", "dji_tx2"] {
        send(
            &mut rt,
            json!({
                "type": "microphone_started",
                "recordId": rec_id,
                "sessionId": sess_id,
                "lane": lane,
                "sampleRate": 16_000
            }),
        );
    }

    // Deliver distinct Left (dji_tx1) & Right (dji_tx2) chunks with the EXACT same capturedStartNs!
    let left_pcm = vec![2000i16; 1600];
    let right_pcm = vec![-3000i16; 1600];
    for seq in 0..5u64 {
        let start_ns = base_clock + seq * 100_000_000;
        let r1 = rt.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &rec_id,
            session_id: &sess_id,
            lane: "dji_tx1",
            sequence: seq,
            samples: &left_pcm,
            timing: Some((0, start_ns)),
            last_projected_now_sec: 0,
            now: NOW,
        });
        assert_eq!(r1.next_sequence, seq + 1);
        let r2 = rt.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &rec_id,
            session_id: &sess_id,
            lane: "dji_tx2",
            sequence: seq,
            samples: &right_pcm,
            timing: Some((0, start_ns)),
            last_projected_now_sec: 0,
            now: NOW,
        });
        assert_eq!(r2.next_sequence, seq + 1);
    }

    send(&mut rt, json!({"type": "stop_microphone"}));
    for lane in ["dji_tx1", "dji_tx2"] {
        send(
            &mut rt,
            json!({
                "type": "microphone_stopped",
                "recordId": rec_id,
                "sessionId": sess_id,
                "lane": lane,
                "sequence": 5,
                "epoch": 0
            }),
        );
    }

    let saved = rt.record(&rec_id).expect("saved stereo record");
    assert_eq!(saved.capture_lanes.len(), 2);
    let tx1_lane = saved.capture_lanes.iter().find(|l| l.lane == "dji_tx1").unwrap();
    let tx2_lane = saved.capture_lanes.iter().find(|l| l.lane == "dji_tx2").unwrap();
    assert_eq!(tx1_lane.asset_id.as_deref(), Some(rec_id.as_str()));
    assert_eq!(
        tx2_lane.asset_id.as_deref(),
        Some(format!("{rec_id}-dji-tx2").as_str())
    );
    assert!(recording_assets::audio_path(&ws_dir.0, &rec_id).unwrap().is_file());
    assert!(recording_assets::audio_path(&ws_dir.0, &format!("{rec_id}-dji-tx2")).unwrap().is_file());

    // Playback exposes both dji_tx1 and dji_tx2 lanes and allows switching.
    let selected = send(&mut rt, json!({"type": "select_record", "recordId": rec_id}));
    assert_eq!(selected["detail"]["source"], "DJI Mic Mini 2S");
    let lane_ids: Vec<&str> = selected["playback"]["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert!(lane_ids.contains(&"dji_tx1"));
    assert!(lane_ids.contains(&"dji_tx2"));
    let switched = send(&mut rt, json!({"type": "select_playback_lane", "lane": "dji_tx2"}));
    assert_eq!(switched["playback"]["lane"], "dji_tx2");

    // Transcribe live stereo record via AppleSpeech -> primary_tx_slot == 2 means TX2="我", TX1="对方"!
    send(&mut rt, json!({"type": "configure_speech", "engine": "apple_speech"}));
    send(
        &mut rt,
        json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}),
    );
    send(&mut rt, json!({"type": "transcribe", "recordId": rec_id}));

    let op1 = next_apple_start_op(&mut rt);
    send(
        &mut rt,
        json!({
            "type": "local_asr_result",
            "operationId": op1,
            "text": "左声道发言",
            "startMs": 100,
            "endMs": 400,
            "isFinal": true
        }),
    );
    send(&mut rt, json!({"type": "local_asr_finished", "operationId": op1}));

    let op2 = next_apple_start_op(&mut rt);
    send(
        &mut rt,
        json!({
            "type": "local_asr_result",
            "operationId": op2,
            "text": "右声道发言",
            "startMs": 200,
            "endMs": 480,
            "isFinal": true
        }),
    );
    send(&mut rt, json!({"type": "local_asr_finished", "operationId": op2}));

    let record = rt.record(&rec_id).unwrap();
    let segs: Vec<_> = record.aggregate.spine.iter().collect();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0].text, "左声道发言");
    assert_eq!(segs[0].speaker.as_deref(), Some("对方"));
    assert_eq!(segs[1].text, "右声道发言");
    assert_eq!(segs[1].speaker.as_deref(), Some("我"));
}

#[test]
fn uncorrelated_overlapping_tx1_tx2_falls_back_to_timestamp_with_explicit_low_confidence_metadata_and_idempotent_reimport()
{
    let ws_dir = Temp::new();
    let vol_tx1 = Temp::new();
    let vol_tx2 = Temp::new();
    let rate = 16_000u32;

    // Two completely uncorrelated independent noise tracks overlapping with +1s coarse timestamp delta.
    let mut noise_a = Vec::with_capacity(rate as usize * 4);
    let mut noise_b = Vec::with_capacity(rate as usize * 4);
    let (mut sa, mut sb) = (0x1010_2020u64, 0xfedc_ba98u64);
    for _ in 0..(rate as usize * 4) {
        sa = sa.wrapping_mul(6364136223846793005).wrapping_add(1);
        sb = sb.wrapping_mul(6364136223846793005).wrapping_add(3);
        noise_a.push((((sa >> 33) as f32 / (u32::MAX as f32 / 2.0)) - 1.0) * 0.4);
        noise_b.push((((sb >> 33) as f32 / (u32::MAX as f32 / 2.0)) - 1.0) * 0.4);
    }

    let tx1_name = "TX01_MIC001_20260101_080000_orig.wav";
    let tx2_name = "TX02_MIC001_20260101_080001_orig.wav";
    fs::write(vol_tx1.0.join(tx1_name), encode_mono_wav(&noise_a, rate)).unwrap();
    fs::write(vol_tx2.0.join(tx2_name), encode_mono_wav(&noise_b, rate)).unwrap();

    let mut rt = open_rt(&ws_dir.0);
    send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [
                {
                    "volumeId": "vol-tx1",
                    "label": "NO NAME",
                    "mountPath": vol_tx1.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx1_name]
                },
                {
                    "volumeId": "vol-tx2",
                    "label": "NO NAME",
                    "mountPath": vol_tx2.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx2_name]
                }
            ]
        }),
    );

    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx1"}));
    wait_for_import_done(&mut rt);
    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx2"}));
    wait_for_import_done(&mut rt);

    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
    let record = rt.query_records(RecordQuery::All).into_iter().next().unwrap();
    let lane2 = record.capture_lanes.iter().find(|l| l.lane == "dji_tx2").unwrap();
    assert_eq!(lane2.timeline[0].start_ns, 1_000_000_000);
    assert!(
        lane2
            .interruption
            .as_deref()
            .is_some_and(|note| note.contains("低相关性")),
        "expected explicit low-confidence fallback metadata, got {:?}",
        lane2.interruption
    );

    // Re-importing vol-tx2 MUST be idempotent (0 newly imported, 1 skipped, still 1 record).
    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx2"}));
    let reimport = wait_for_import_done(&mut rt);
    let vol2 = reimport["dji"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["volumeId"] == "vol-tx2")
        .unwrap();
    assert_eq!(vol2["lastImportedCount"], 0);
    assert_eq!(vol2["lastSkippedCount"], 1);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
}

fn spawn_mock_deepseek_asr(responses: Vec<&'static str>) -> (String, thread::JoinHandle<usize>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut served = 0usize;
        for text in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut req_buf = Vec::new();
            let mut header_end = None;
            let mut content_length = 0usize;
            let mut chunk = [0u8; 4096];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_buf.extend_from_slice(&chunk[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let end = pos + 4;
                                header_end = Some(end);
                                let headers = String::from_utf8_lossy(&req_buf[..end]);
                                for line in headers.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("content-length") {
                                            content_length = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(end) = header_end {
                            if req_buf.len() >= end + content_length {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let body = json!({ "text": text }).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            served += 1;
        }
        served
    });
    (format!("http://{addr}/v1/audio/transcriptions"), handle)
}

#[test]
fn cloud_retry_preserves_dual_tx_tracks_lanes_and_speaker_labels() {
    let ws_dir = Temp::new();
    let vol_tx1 = Temp::new();
    let vol_tx2 = Temp::new();
    let rate = 16_000u32;

    let tx1_signal = synth_voice(rate, 3.5, 0x3333_4444);
    let shift_samples = (250usize * rate as usize) / 1_000;
    let tx2_signal: Vec<f32> = tx1_signal[shift_samples..].iter().map(|&s| s * 0.6).collect();
    let tx1_name = "TX01_MIC001_20260101_080000_orig.wav";
    let tx2_name = "TX02_MIC001_20260101_080000_orig.wav";
    fs::write(vol_tx1.0.join(tx1_name), encode_mono_wav(&tx1_signal, rate)).unwrap();
    fs::write(vol_tx2.0.join(tx2_name), encode_mono_wav(&tx2_signal, rate)).unwrap();

    let mut rt = open_rt(&ws_dir.0);
    send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [
                {
                    "volumeId": "vol-tx1",
                    "label": "NO NAME",
                    "mountPath": vol_tx1.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx1_name]
                },
                {
                    "volumeId": "vol-tx2",
                    "label": "NO NAME",
                    "mountPath": vol_tx2.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx2_name]
                }
            ]
        }),
    );
    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx1"}));
    wait_for_import_done(&mut rt);
    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "vol-tx2"}));
    wait_for_import_done(&mut rt);

    let orig_id = rt.query_headers(RecordQuery::All).into_iter().map(|r| r.id().to_owned()).next().unwrap();
    assert_eq!(rt.record(&orig_id).unwrap().capture_lanes.len(), 2);

    // Seed an existing transcript via AppleSpeech so a subsequent Cloud transcribe takes the `-retry-` path.
    send(&mut rt, json!({"type": "configure_speech", "engine": "apple_speech"}));
    send(
        &mut rt,
        json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}),
    );
    send(&mut rt, json!({"type": "transcribe", "recordId": orig_id}));
    let op1 = next_apple_start_op(&mut rt);
    send(
        &mut rt,
        json!({"type": "local_asr_result", "operationId": op1, "text": "旧稿一", "startMs": 0, "endMs": 500, "isFinal": true}),
    );
    send(&mut rt, json!({"type": "local_asr_finished", "operationId": op1}));
    let op2 = next_apple_start_op(&mut rt);
    send(
        &mut rt,
        json!({"type": "local_asr_result", "operationId": op2, "text": "旧稿二", "startMs": 0, "endMs": 500, "isFinal": true}),
    );
    send(&mut rt, json!({"type": "local_asr_finished", "operationId": op2}));
    assert_eq!(rt.record(&orig_id).unwrap().aggregate.spine.len(), 2);

    // Now configure Cloud DeepSeek ASR and retry transcription on the dual-TX record.
    let (endpoint, server) = spawn_mock_deepseek_asr(vec!["云端重转TX1内容", "云端重转TX2内容"]);
    send(
        &mut rt,
        json!({
            "type": "configure_provider",
            "apiKey": "retry-fixture",
            "asrProvider": "deepseek",
            "model": "deepseek-chat",
            "asrEndpoint": endpoint
        }),
    );
    send(&mut rt, json!({"type": "configure_speech", "engine": "cloud"}));
    send(
        &mut rt,
        json!({"type": "set_meeting_audio_policy", "policy": "cloud_allowed"}),
    );

    let retried = send(&mut rt, json!({"type": "transcribe", "recordId": orig_id}));
    assert!(retried["error"].is_null(), "retry error: {}", retried["error"]);
    let retry_id = retried["selectedRecordId"].as_str().unwrap().to_owned();
    assert!(retry_id.starts_with(&format!("{orig_id}-retry-")));

    // Wait for both cloud ASR track requests to complete on the retry record.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        rt.poll_timers(100, NOW);
        let rec = rt.record(&retry_id).unwrap();
        if !rec.has_pending_analysis() && !rec.aggregate.spine.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for dual-TX cloud retry");
        thread::sleep(Duration::from_millis(20));
    }

    let retry_record = rt.record(&retry_id).unwrap();
    // Retry copy MUST preserve BOTH dji_tx1 & dji_tx2 capture lanes AND transcribe BOTH speakers!
    assert_eq!(retry_record.capture_lanes.len(), 2);
    assert!(retry_record.capture_lanes.iter().any(|l| l.lane == "dji_tx1"));
    assert!(retry_record.capture_lanes.iter().any(|l| l.lane == "dji_tx2"));
    let segs: Vec<_> = retry_record.aggregate.spine.iter().collect();
    assert_eq!(segs.len(), 2, "both TX1 and TX2 must be transcribed on cloud retry: {segs:?}");
    assert_eq!(segs[0].text, "云端重转TX1内容");
    assert_eq!(segs[0].speaker.as_deref(), Some("我"));
    assert_eq!(segs[1].text, "云端重转TX2内容");
    assert_eq!(segs[1].speaker.as_deref(), Some("对方"));
    assert!(
        (segs[1].start_ms as i64 - 250).abs() <= 3,
        "retry TX2 segment must preserve aligned ~250ms offset, got {}ms",
        segs[1].start_ms
    );
    assert_eq!(server.join().unwrap(), 2);
}

fn channel_report(rt: &mut KoeRuntime, stereo: bool, charging: bool) {
    send(
        rt,
        json!({"type":"dji_usb_packet","hex":hex(&dual_tx_rx_packet(stereo,false,charging))}),
    );
    rt.poll_timers(250, NOW);
}

fn channel_commands(rt: &KoeRuntime) -> Vec<String> {
    rt.snapshot(NOW)["dji"]["pendingOutbound"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["hex"].as_str()?.get(32..40))
        .filter(|s| s.starts_with("080001"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn late_stereo_readback_after_docking_reverts_to_mono() {
    let dir = Temp::new();
    let mut rt = open_rt(&dir.0);
    send(
        &mut rt,
        json!({"type":"dji_usb_connected","productId":16405}),
    );
    channel_report(&mut rt, false, true);
    channel_report(&mut rt, false, false);
    channel_report(&mut rt, false, true);
    channel_report(&mut rt, true, true);
    assert_eq!(channel_commands(&rt), ["08000102", "08000100"]);
}

#[test]
fn undocking_again_before_mono_readback_starts_a_new_dual_session() {
    let dir = Temp::new();
    let mut rt = open_rt(&dir.0);
    send(
        &mut rt,
        json!({"type":"dji_usb_connected","productId":16405}),
    );
    channel_report(&mut rt, false, false);
    channel_report(&mut rt, true, true);
    channel_report(&mut rt, true, false);
    channel_report(&mut rt, false, false);
    assert_eq!(channel_commands(&rt), ["08000102", "08000100", "08000102"]);
}

#[test]
fn dual_tx_channel_policy_obeys_session_edges_and_manual_override() {
    for (enabled, manual, recording) in [
        (true, false, false),
        (true, true, false),
        (false, false, false),
        (true, false, true),
    ] {
        let dir = Temp::new();
        let mut rt = open_rt(&dir.0);
        if !enabled {
            send(
                &mut rt,
                json!({"type":"configure_dji","autoStereoOnDualTx":false}),
            );
            drop(rt);
            rt = open_rt(&dir.0);
        }
        let snapshot = send(
            &mut rt,
            json!({"type":"dji_usb_connected","productId":16405}),
        );
        assert_eq!(snapshot["dji"]["autoStereoOnDualTx"], enabled);
        channel_report(&mut rt, false, true);
        if recording {
            let started = send(
                &mut rt,
                json!({"type":"start_microphone","inputId":"fixture"}),
            );
            assert!(started["error"].is_null());
        }
        channel_report(&mut rt, false, false);
        if !enabled || recording {
            assert!(channel_commands(&rt).is_empty());
            continue;
        }
        assert_eq!(channel_commands(&rt), ["08000102"]);
        channel_report(&mut rt, true, false);
        if manual {
            send(
                &mut rt,
                json!({"type":"configure_dji","rxChannelMode":"mono"}),
            );
            channel_report(&mut rt, false, false);
            channel_report(&mut rt, false, false);
        }
        channel_report(&mut rt, !manual, true);
        assert_eq!(channel_commands(&rt), ["08000102", "08000100"]);
    }
}

#[test]
fn simultaneous_case_volumes_auto_transcribe_both_tracks_with_consent() {
    let root = Temp::new();
    let tx1 = Temp::new();
    let tx2 = Temp::new();
    let first = "TX01_MIC001_20261207_080000_orig.wav";
    let second = "TX02_MIC001_20261207_080000_orig.wav";
    for (dir, name, seed) in [(&tx1, first, 123), (&tx2, second, 456)] {
        fs::write(
            dir.0.join(name),
            encode_mono_wav(&synth_voice(16_000, 2.0, seed), 16_000),
        )
        .unwrap();
    }
    let mut rt = open_rt(&root.0);
    let (endpoint, server) = spawn_mock_deepseek_asr(vec!["first track", "second track"]);
    send(
        &mut rt,
        json!({"type":"configure_provider","asrProvider":"deepseek","deepseekApiKey":"fixture",
        "model":"fixture","asrEndpoint":endpoint,"chatEndpoint":endpoint}),
    );
    send(&mut rt, json!({"type":"configure_speech","engine":"cloud"}));
    send(
        &mut rt,
        json!({"type":"set_meeting_audio_policy","policy":"cloud_allowed"}),
    );
    send(
        &mut rt,
        json!({"type":"dji_volumes_changed","volumes":[
            {"volumeId":"tx1","label":"NO NAME","mountPath":tx1.0,"isRemovable":true,"relativeWavPaths":[first]},
            {"volumeId":"tx2","label":"NO NAME","mountPath":tx2.0,"isRemovable":true,"relativeWavPaths":[second]}
        ]}),
    );
    wait_for_import_done(&mut rt);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.poll_timers(5, NOW);
        let record = rt.query_records(RecordQuery::All).into_iter().next().unwrap();
        let spine = &record.aggregate.spine;
        if spine.len() == 2 {
            for (text, speaker) in [("first track", "我"), ("second track", "对方")] {
                assert!(spine
                    .iter()
                    .any(|s| s.text == text && s.speaker.as_deref() == Some(speaker)));
            }
            break;
        }
        assert!(Instant::now() < deadline, "missing second automatic track");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(server.join().unwrap(), 2);
}

#[test]
fn later_tx_preserves_finished_transcript_and_gets_its_own_transcription() {
    let root = Temp::new();
    let volume = Temp::new();
    let mut rt = open_rt(&root.0);
    send(
        &mut rt,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    send(
        &mut rt,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    let mut first_id: Option<String> = None;
    for slot in [1, 2] {
        let name = format!("TX0{slot}_MIC001_20261207_080000_orig.wav");
        fs::write(
            volume.0.join(&name),
            encode_mono_wav(&synth_voice(16_000, 2.0, slot), 16_000),
        )
        .unwrap();
        send(
            &mut rt,
            json!({"type":"dji_volumes_changed","volumes":[{
                "volumeId":format!("tx{slot}"),"label":"NO NAME","mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name]
            }]}),
        );
        wait_for_import_done(&mut rt);
        let op = next_apple_start_op(&mut rt);
        let id = rt
            .active_local_speech_jobs()
            .iter()
            .find(|j| j.operation_id == op)
            .unwrap()
            .record_id
            .clone();
        send(
            &mut rt,
            json!({"type":"local_asr_result","operationId":op,"text":format!("track {slot}"),"isFinal":true,"startMs":0,"endMs":1000}),
        );
        send(
            &mut rt,
            json!({"type":"local_asr_finished","operationId":op}),
        );
        if let Some(first) = first_id {
            assert_ne!(first, id);
            assert_eq!(
                rt.record(&first)
                    .unwrap()
                    .aggregate
                    .spine
                    .first()
                    .unwrap()
                    .text,
                "track 1"
            );
        }
        first_id = Some(id);
    }
    assert_eq!(rt.query_records(RecordQuery::All).len(), 2);
}

#[test]
fn newly_authorized_tx_does_not_upload_an_older_local_only_track() {
    let root = Temp::new();
    let volume = Temp::new();
    let (endpoint, server) = spawn_mock_deepseek_asr(vec!["authorized TX2"]);
    let mut rt = open_rt(&root.0);
    send(&mut rt, json!({"type":"configure_speech","engine":"cloud"}));
    send(&mut rt, json!({"type":"configure_provider","asrProvider":"deepseek","deepseekApiKey":"fixture",
        "model":"fixture","asrEndpoint":endpoint,"chatEndpoint":endpoint}));
    for (slot, policy) in [(1, "local_only"), (2, "cloud_allowed")] {
        send(&mut rt, json!({"type":"set_meeting_audio_policy","policy":policy}));
        let name = format!("TX0{slot}_MIC001_20261207_080000_orig.wav");
        fs::write(volume.0.join(&name), encode_mono_wav(&synth_voice(16_000, 1.0, slot),16_000)).unwrap();
        send(&mut rt, json!({"type":"dji_volumes_changed","volumes":[{
            "volumeId":format!("tx{slot}"),"label":"NO NAME","mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name]
        }]}));
        wait_for_import_done(&mut rt);
    }
    assert_eq!(rt.query_records(RecordQuery::All).len(), 2);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.poll_timers(5,NOW);
        if rt.query_records(RecordQuery::All).into_iter().any(|r| r.title.contains("TX02") && !r.aggregate.spine.is_empty()) {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(server.join().unwrap(), 1);
}

#[test]
fn all_day_rollover_attaches_dji_backup_to_sealed_segment1_and_skips_active_segment2() {
    let ws_dir = Temp::new();
    let case_dir = Temp::new();
    let mut rt = open_rt(&ws_dir.0);

    let start_snap = send_at(
        &mut rt,
        json!({"type": "start_all_day", "source": "microphone", "inputId": "fixture"}),
        NOW,
    );
    assert!(start_snap["error"].is_null(), "{start_snap}");
    let seg1_id = start_snap["microphone"]["recordId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session_id = start_snap["microphone"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let started = send_at(
        &mut rt,
        json!({
            "type": "microphone_started",
            "recordId": seg1_id,
            "sessionId": session_id,
            "lane": "microphone",
            "sampleRate": 16_000
        }),
        NOW,
    );
    assert!(started["error"].is_null(), "{started}");

    // Feed 300s (hard cap = 4,800,000 samples at 16 kHz) to seal AllDay segment 1 and rotate to segment 2.
    let mut sequence = 0u64;
    let mut samples = 0usize;
    let filler = vec![100i16; 8192];
    while samples < 4_800_000 {
        let n = 8192.min(4_800_000 - samples);
        let receipt = rt.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &seg1_id,
            session_id: &session_id,
            lane: "microphone",
            sequence,
            samples: &filler[..n],
            timing: None,
            last_projected_now_sec: 0,
            now: NOW,
        });
        assert_eq!(receipt.next_sequence, sequence + 1);
        sequence += 1;
        samples += n;
    }

    // Feed 5s into active segment 2 starting at NOW + 300 (08:05:00 +08:00), and mark a highlight so
    // segment 2 has a nonzero duration_ms in store while still in-flight.
    let seg2_chunk = vec![100i16; 8000];
    for _ in 0..10 {
        let receipt = rt.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &seg1_id,
            session_id: &session_id,
            lane: "microphone",
            sequence,
            samples: &seg2_chunk,
            timing: None,
            last_projected_now_sec: 0,
            now: NOW + 300,
        });
        assert_eq!(receipt.next_sequence, sequence + 1);
        sequence += 1;
    }
    let marked = send_at(&mut rt, json!({"type": "mark_active_capture"}), NOW + 305);
    assert!(marked["error"].is_null(), "{marked}");
    assert_eq!(marked["microphone"]["recordId"], seg1_id);

    let seg1 = rt.record(&seg1_id).unwrap().clone();
    assert_eq!(seg1.aggregate.duration_ms, 300_000);
    assert_eq!(seg1.all_day.as_ref().map(|g| g.ordinal), Some(1));
    let seg2 = rt
        .query_records(RecordQuery::All)
        .into_iter()
        .find(|r| r.aggregate.recording_id != seg1_id)
        .unwrap()
        .clone();
    let seg2_id = seg2.aggregate.recording_id.clone();
    assert_eq!(seg2.all_day.as_ref().map(|g| g.ordinal), Some(2));
    assert_eq!(seg2.aggregate.duration_ms, 5_000);
    assert!(seg2.capture_lanes.is_empty());

    // Mount a DJI charging case while segment 2 is still actively recording:
    // - wav_seg1 overlaps sealed segment 1 (08:00:00) -> MUST attach as dji_backup on segment 1.
    // - wav_seg2 overlaps active segment 2 (08:05:00) -> MUST NOT attach to in-flight segment 2.
    let wav_seg1 = "TX01_MIC001_20260101_080000_orig.wav";
    let wav_seg2 = "TX01_MIC002_20260101_080500_orig.wav";
    fs::write(
        case_dir.0.join(wav_seg1),
        encode_mono_wav(&synth_voice(16_000, 5.0, 0x1111), 16_000),
    )
    .unwrap();
    fs::write(
        case_dir.0.join(wav_seg2),
        encode_mono_wav(&synth_voice(16_000, 5.0, 0x2222), 16_000),
    )
    .unwrap();

    send_at(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-allday-rollover",
                "label": "NO NAME",
                "mountPath": case_dir.0,
                "isRemovable": true,
                "relativeWavPaths": [wav_seg1, wav_seg2]
            }]
        }),
        NOW + 305,
    );
    let import_snap = wait_for_import_done(&mut rt);
    let vol = &import_snap["dji"]["volumes"][0];
    assert_eq!(vol["lastImportedCount"], 2);
    assert_eq!(vol["lastFailedCount"], 0);

    // Segment 1 (sealed) must have gained dji_backup; segment 2 (active) must remain untouched;
    // wav_seg2 must become the only standalone ImportedAudio record (3 records total).
    let seg1_after = rt.record(&seg1_id).unwrap();
    assert!(
        seg1_after
            .capture_lanes
            .iter()
            .any(|l| l.lane == "dji_backup"
                && l.asset_id.as_deref().is_some_and(|id| id.starts_with("import-"))),
        "sealed AllDay segment 1 should receive dji_backup during active segment 2: {:?}",
        seg1_after.capture_lanes
    );
    let seg2_after = rt.record(&seg2_id).unwrap();
    assert!(
        seg2_after.capture_lanes.is_empty(),
        "in-flight AllDay segment 2 must not get dji_backup: {:?}",
        seg2_after.capture_lanes
    );
    let all_records = rt.query_records(RecordQuery::All);
    assert_eq!(all_records.len(), 3);
    assert!(all_records.iter().any(|r| {
        r.origin == koe_engine::product::RecordOrigin::ImportedAudio
            && r.title.contains("080500")
    }));

    // Finish AllDay session cleanly and confirm segment 1 keeps dji_backup while segment 2 saves only microphone.
    send_at(&mut rt, json!({"type": "stop_all_day"}), NOW + 306);
    let stopped = send_at(
        &mut rt,
        json!({
            "type": "microphone_stopped",
            "recordId": seg1_id,
            "sessionId": session_id,
            "lane": "microphone",
            "sequence": sequence,
            "epoch": 0
        }),
        NOW + 306,
    );
    assert!(stopped["error"].is_null(), "{stopped}");
    assert_eq!(rt.query_records(RecordQuery::All).len(), 3);
    assert!(rt
        .record(&seg1_id)
        .unwrap()
        .capture_lanes
        .iter()
        .any(|l| l.lane == "dji_backup"));
    let seg2 = rt.record(&seg2_id).unwrap();
    let seg2_final_lanes: Vec<&str> = seg2
        .capture_lanes
        .iter()
        .map(|l| l.lane.as_str())
        .collect();
    assert_eq!(seg2_final_lanes, ["microphone"]);
}

#[test]
fn staged_read_only_batch_merges_before_transcription_and_never_allows_clean() {
    let ws = Temp::new();
    let tx1 = Temp::new();
    let tx2 = Temp::new();
    let mut rt = open_rt(&ws.0);
    send(&mut rt, json!({"type":"configure_speech","engine":"apple_speech"}));
    let signal = synth_voice(16_000, 4.5, 0xabcd_ef01);
    let mut volumes = Vec::new();
    for (slot, dir, start, depth) in [(2, &tx2, 5600, 32), (1, &tx1, 0, 24)] {
        let name = format!("TX0{slot}_MIC001_20260101_080000_orig.wav");
        fs::write(dir.0.join(&name), encode_mono_depth(&signal[start..], 16_000, depth)).unwrap();
        volumes.push(json!({
            "volumeId": format!("tx{slot}"), "label":"NO NAME","mountPath":dir.0,
            "isRemovable":true,"stagedReadOnly":true,"relativeWavPaths":[name]
        }));
    }
    for pass in 0..2 {
        let mounted = if pass == 0 {
            let partial = send(&mut rt, json!({
                "type":"dji_volumes_changed","batch":{"index":0,"last":false},"volumes":[volumes[0]]
            }));
            assert_eq!(partial["dji"]["volumes"], json!([]));
            send(&mut rt, json!({
                "type":"dji_volumes_changed","batch":{"index":1,"last":true},"volumes":[volumes[1]]
            }))
        } else {
            send(&mut rt, json!({"type":"configure_dji","autoImport":false}));
            send(&mut rt, json!({
                "type":"dji_volumes_changed","batch":{"index":0,"last":true},"volumes":volumes
            }))
        };
        assert_eq!(mounted["dji"]["volumes"].as_array().unwrap().len(), 2, "{:?}", mounted["error"]);
        let done = wait_for_import_done(&mut rt);
        for v in done["dji"]["volumes"].as_array().unwrap() {
            assert_eq!(v["stagedReadOnly"], true);
            assert!(v["cleanConfirmToken"].is_null());
            assert_eq!(v["lastSkippedCount"], pass);
            assert_eq!(v["importedCount"], 1);
        }
        let records = rt.query_records(RecordQuery::All);
        assert_eq!(records.len(), 1);
        let lanes = &records[0].capture_lanes;
        assert_eq!(lanes.len(), 2);
        assert_eq!(lanes[1].lane, "dji_tx2");
        assert!(lanes[1].timeline[0].start_ns.abs_diff(350_000_000) <= 3_000_000);
        let prep = rt.call_mcp_tool_step("prepare_destructive_action",
            &json!({"operation":"clean_verified_volume","volume_id":"tx1"}), NOW).unwrap();
        assert!(matches!(prep, koe_runtime::McpToolCallState::Completed(Err(e)) if e.contains("只读暂存卷")));
        let clean = send(&mut rt, json!({"type":"dji_action","action":"clean_verified_volume",
            "volumeId":"tx1","confirmToken":"clean:tx1:1"}));
        assert!(clean["error"].as_str().unwrap().contains("只读暂存卷"));
        assert!(tx1.0.join(volumes[1]["relativeWavPaths"][0].as_str().unwrap()).exists());
        send(&mut rt, json!({"type":"dji_volumes_changed","volumes":[]}));
    }
}
