#![allow(clippy::unwrap_used, clippy::expect_used)]

use koe_engine::{
    crypto::{AesCtrStreamDecrypt, DeviceCrypto},
    frame::{ProtocolFrame, RX_MAGIC},
    session::REAL_OPUS_20MS_440HZ_PACKET,
    transport::OPUS_FRAME_BYTES,
};
use koe_runtime::{
    credentials::{CredentialStore, IsolatedCredentials},
    DiagnosticsBundle, KoeRuntime, MicrophonePcmChunk, PcmIngestStatus, RuntimeEnv,
    MAX_FLIGHT_RECORDER_ENTRIES,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-replay-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn dispatch(runtime: &mut KoeRuntime, cmd: Value, now: u64) -> Value {
    serde_json::from_str(&runtime.dispatch_json(&cmd.to_string(), now)).unwrap()
}

fn build_rx_frame(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::from(RX_MAGIC);
    frame.extend_from_slice(&[0x01, cmd_type, cmd_id]);
    frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(ProtocolFrame::checksum(&frame));
    frame
}

fn build_telemetry_rx(recording_status: u8, battery_level: u8) -> Vec<u8> {
    let mut pkt = Vec::from(RX_MAGIC);
    pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00]);
    pkt.push(1);
    pkt.push(battery_level);
    pkt.push(0);
    pkt.extend_from_slice(b"04.92");
    pkt.extend_from_slice(b"D3200REPLAY00001");
    pkt.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
    pkt.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
    pkt.push(0);
    pkt.extend_from_slice(b"2.1.0");
    pkt.push(9);
    pkt.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
    pkt.extend_from_slice(&[0, 0, 0, 0, 0]);
    pkt.push(recording_status);
    pkt.extend_from_slice(b"1.0.0");
    let total_len = (pkt.len() + 1) as u16;
    pkt[7] = (total_len & 0xFF) as u8;
    pkt[8] = ((total_len >> 8) & 0xFF) as u8;
    let csum = ProtocolFrame::checksum(&pkt);
    pkt.push(csum);
    pkt
}

fn connect_deterministic_bean(runtime: &mut KoeRuntime, connection_id: &str, now: u64) -> [u8; 32] {
    let connecting = dispatch(
        runtime,
        json!({
            "type": "device_event",
            "event": "connecting",
            "connectionId": connection_id,
            "deviceName": "Soundcore Work"
        }),
        now,
    );
    assert!(connecting["error"].is_null(), "{connecting}");

    let ready = dispatch(
        runtime,
        json!({
            "type": "device_event",
            "event": "ready",
            "connectionId": connection_id,
            "deviceName": "Soundcore Work"
        }),
        now,
    );
    assert!(ready["error"].is_null(), "{ready}");

    let outbound = runtime.drain_outbound_ble_frames();
    let ecdh_tx = outbound
        .iter()
        .find(|f| f.len() >= 75 && f[5] == 0x2E && f[6] == 0x01)
        .expect("ready event must emit 2E/01 public key frame");
    let client_pub = &ecdh_tx[9..74];

    let bean_priv = [0x24u8; 32];
    let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, client_pub).unwrap();
    let mut ecdh_payload = Vec::with_capacity(97);
    ecdh_payload.extend_from_slice(&bean_pub);
    ecdh_payload.extend_from_slice(&shared);
    let ecdh_rx = build_rx_frame(0x2E, 0x01, &ecdh_payload);

    let derived = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
    let mut session_key = [0u8; 32];
    session_key.copy_from_slice(&derived);

    runtime.ingest_ble_chunk(&ecdh_rx, now);
    runtime.ingest_ble_chunk(&build_telemetry_rx(0, 8), now);
    runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &[0, 0]), now);
    session_key
}

fn build_file_head_rx(
    session_key: &[u8; 32],
    file_id: u32,
    file_size: u32,
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
) -> Vec<u8> {
    let mut key_material = b"soundcored3200".to_vec();
    key_material.extend_from_slice(file_key);
    let session_nonce = [0x33u8; 16];
    let wrapped_key =
        DeviceCrypto::aes_ctr_decrypt(&key_material, session_key, &session_nonce).unwrap();
    let mut payload = file_id.to_le_bytes().to_vec();
    payload.extend_from_slice(&file_size.to_le_bytes());
    payload.extend_from_slice(file_nonce);
    payload.extend_from_slice(&wrapped_key);
    payload.extend_from_slice(&session_nonce);
    payload.push(0);
    build_rx_frame(0x1A, 0x07, &payload)
}

fn build_encrypted_audio_rx(
    sequence: u32,
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
) -> Vec<u8> {
    let mut payload = sequence.to_le_bytes().to_vec();
    payload.push(0);
    let mut opus = [0u8; OPUS_FRAME_BYTES];
    opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    AesCtrStreamDecrypt::new(file_key, file_nonce)
        .unwrap()
        .decrypt_contiguous_in_place(&mut opus, sequence);
    payload.extend_from_slice(&opus);
    payload.push(0);
    build_rx_frame(0x1A, 0x08, &payload)
}

#[test]
fn runtime_env_eliminates_ambient_nondeterminism_for_nonces_ecdh_credentials_and_timezone() {
    let seed = 0xDEAD_BEEF_CAFE_BABEu64;
    let now = 1_767_225_600u64; // 2026-01-01 00:00:00 UTC

    let ws_a = TempWorkspace::new("det-a");
    let ws_b = TempWorkspace::new("det-b");
    let mut rt_a = KoeRuntime::open_with_env(
        &ws_a.0,
        Box::new(IsolatedCredentials::deterministic(seed)),
        RuntimeEnv::deterministic(now, seed, Some(8 * 3600)),
    )
    .unwrap();
    let mut rt_b = KoeRuntime::open_with_env(
        &ws_b.0,
        Box::new(IsolatedCredentials::deterministic(seed)),
        RuntimeEnv::deterministic(now, seed, Some(8 * 3600)),
    )
    .unwrap();

    let mic_a = dispatch(
        &mut rt_a,
        json!({"type": "start_microphone", "inputId": "built-in"}),
        now,
    );
    let mic_b = dispatch(
        &mut rt_b,
        json!({"type": "start_microphone", "inputId": "built-in"}),
        now,
    );
    assert_eq!(mic_a["microphone"]["recordId"], mic_b["microphone"]["recordId"]);
    assert_eq!(mic_a["microphone"]["sessionId"], mic_b["microphone"]["sessionId"]);

    let key_a = connect_deterministic_bean(&mut rt_a, "conn-1", now);
    let key_b = connect_deterministic_bean(&mut rt_b, "conn-1", now);
    assert_eq!(key_a, key_b, "seeded ECDH handshake must derive identical session key");

    let mut creds_a = IsolatedCredentials::deterministic(seed);
    let mut creds_b = IsolatedCredentials::deterministic(seed);
    assert_eq!(
        creds_a.prepare("secret").unwrap(),
        creds_b.prepare("secret").unwrap(),
        "deterministic IsolatedCredentials must generate identical references"
    );

    // 2026-01-01 00:30:00 UTC is 2026-01-01 in UTC+8 and 2025-12-31 in UTC-5.
    let rollover_epoch = 1_767_227_400u64;
    let ws_east = TempWorkspace::new("tz-east");
    let ws_west = TempWorkspace::new("tz-west");
    let rt_east = KoeRuntime::open_with_env(
        &ws_east.0,
        Box::new(IsolatedCredentials::deterministic(1)),
        RuntimeEnv::deterministic(rollover_epoch, 1, Some(8 * 3600)),
    )
    .unwrap();
    let rt_west = KoeRuntime::open_with_env(
        &ws_west.0,
        Box::new(IsolatedCredentials::deterministic(1)),
        RuntimeEnv::deterministic(rollover_epoch, 1, Some(-5 * 3600)),
    )
    .unwrap();
    let snap_east = rt_east.snapshot(rollover_epoch);
    let snap_west = rt_west.snapshot(rollover_epoch);
    assert_eq!(snap_east["workspaces"]["allDay"]["selectedDate"], "2026-01-01");
    assert_eq!(snap_west["workspaces"]["allDay"]["selectedDate"], "2025-12-31");
}

#[test]
fn flight_recorder_bounds_entries_at_2048_and_tracks_dropped_count() {
    let ws = TempWorkspace::new("bounded");
    let now = 1_800_000_000u64;
    let mut rt = KoeRuntime::open_with_env(
        &ws.0,
        Box::new(IsolatedCredentials::deterministic(7)),
        RuntimeEnv::deterministic(now, 7, Some(0)),
    )
    .unwrap();

    for i in 0..(MAX_FLIGHT_RECORDER_ENTRIES + 25) {
        let page = if i % 2 == 0 { "records" } else { "today" };
        let _ = dispatch(&mut rt, json!({"type": "navigate", "page": page}), now + i as u64);
    }

    let bundle = rt.export_diagnostics_bundle(now + 3000);
    assert_eq!(bundle.bundle_version, 1);
    assert_eq!(bundle.flight_recorder.entries.len(), MAX_FLIGHT_RECORDER_ENTRIES);
    assert_eq!(bundle.flight_recorder.dropped_count, 25);
    assert_eq!(
        bundle.doctor["runtimeState"]["flightRecorderEntries"].as_u64(),
        Some(MAX_FLIGHT_RECORDER_ENTRIES as u64)
    );
    assert_eq!(
        bundle.doctor["runtimeState"]["flightRecorderDropped"].as_u64(),
        Some(25)
    );
    assert!(bundle
        .flight_recorder
        .entries
        .windows(2)
        .all(|w| w[1].seq == w[0].seq + 1));
}

#[test]
fn replay_ble_dropped_stop_ack_reproduces_identical_runtime_and_device_state() {
    let seed = 0x1122_3344_5566_7788u64;
    let now = 1_800_050_000u64;
    let file_key = [0x42u8; 32];
    let file_nonce = [0x19u8; 16];

    let ws_live = TempWorkspace::new("ble-live");
    let mut runtime = KoeRuntime::open_with_env(
        &ws_live.0,
        Box::new(IsolatedCredentials::deterministic(seed)),
        RuntimeEnv::deterministic(now, seed, Some(8 * 3600)),
    )
    .unwrap();

    let session_key = connect_deterministic_bean(&mut runtime, "ble-drop-stop", now);
    let started = dispatch(&mut runtime, json!({"type": "device_start"}), now + 1);
    assert!(started["error"].is_null(), "{started}");
    let _ = runtime.drain_outbound_ble_frames();

    runtime.ingest_ble_chunk(
        &build_file_head_rx(&session_key, 901, 0, &file_key, &file_nonce),
        now + 2,
    );
    runtime.ingest_ble_chunk(&build_encrypted_audio_rx(0, &file_key, &file_nonce), now + 2);
    runtime.ingest_ble_chunk(&build_encrypted_audio_rx(1, &file_key, &file_nonce), now + 3);

    let stopping = dispatch(&mut runtime, json!({"type": "device_stop"}), now + 4);
    assert!(stopping["error"].is_null(), "{stopping}");
    assert_eq!(stopping["device"]["stopping"], true);

    // Stop ACK is dropped; advance timers and dispatch a retry stop.
    runtime.poll_timers(2_000, now + 6);
    let retry_stop = dispatch(&mut runtime, json!({"type": "device_stop"}), now + 7);
    assert!(retry_stop["error"].is_null(), "{retry_stop}");
    runtime.poll_timers(3_000, now + 10);

    let bundle_json = runtime.export_diagnostics_json(now + 10);
    let bundle: DiagnosticsBundle = serde_json::from_str(&bundle_json).unwrap();
    assert_eq!(bundle.doctor["runtimeState"]["devicePhase"], "connected");
    assert_eq!(bundle.doctor["runtimeState"]["deviceBusy"], true);
    assert_eq!(bundle.doctor["device"]["stopping"], true);

    let ws_replay = TempWorkspace::new("ble-replay");
    let report = KoeRuntime::replay_bundle(&ws_replay.0, &bundle).unwrap();
    assert_eq!(report.entries_replayed, bundle.flight_recorder.entries.len());
    assert_eq!(
        report.final_generation,
        bundle.doctor["generation"].as_u64().unwrap()
    );
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    assert_eq!(report.doctor["device"], bundle.doctor["device"]);
    assert_eq!(report.snapshot_summary.device_phase, "connected");
    assert!(report.snapshot_summary.device_busy);
    assert!(report.snapshot_summary.device_stopping);
}

#[test]
fn replay_dual_lane_microphone_fault_and_pause_recovery_reproduces_identically_without_pcm_leaks() {
    let seed = 0xA1B2_C3D4_E5F6_0718u64;
    let now = 1_800_060_000u64;

    let ws_live = TempWorkspace::new("mic-live");
    let mut runtime = KoeRuntime::open_with_env(
        &ws_live.0,
        Box::new(IsolatedCredentials::deterministic(seed)),
        RuntimeEnv::deterministic(now, seed, Some(8 * 3600)),
    )
    .unwrap();

    let started = dispatch(
        &mut runtime,
        json!({
            "type": "start_microphone",
            "inputId": "studio-mic",
            "includeSystem": true,
            "clockNs": 1_000_000_000u64
        }),
        now,
    );
    let mic = started["microphone"].clone();
    let record_id = mic["recordId"].as_str().unwrap().to_owned();
    let session_id = mic["sessionId"].as_str().unwrap().to_owned();

    for lane in ["microphone", "system"] {
        let s = dispatch(
            &mut runtime,
            json!({
                "type": "microphone_started",
                "recordId": record_id,
                "sessionId": session_id,
                "lane": lane,
                "sampleRate": 16000
            }),
            now,
        );
        assert!(s["error"].is_null(), "{s}");
    }

    let distinctive_samples: Vec<i16> = (0..160).map(|i| 13_579 - i * 31).collect();
    for lane in ["microphone", "system"] {
        let ok = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane,
            sequence: 0,
            samples: &distinctive_samples,
            timing: Some((0, 1_000_000_000)),
            last_projected_now_sec: 0,
            now,
        });
        assert_eq!(ok.status, PcmIngestStatus::Accepted);
    }

    // Inject out-of-order sequence gap fault on microphone lane, then recover cleanly.
    let gap = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 5,
        samples: &distinctive_samples,
        timing: Some((0, 1_010_000_000)),
        last_projected_now_sec: 0,
        now,
    });
    assert_eq!(gap.status, PcmIngestStatus::Rejected);

    assert!(dispatch(&mut runtime, json!({"type": "pause_microphone"}), now + 1)["error"].is_null());
    for lane in ["microphone", "system"] {
        let paused = dispatch(
            &mut runtime,
            json!({
                "type": "microphone_paused",
                "recordId": record_id,
                "sessionId": session_id,
                "lane": lane,
                "sequence": 1,
                "epoch": 0
            }),
            now + 1,
        );
        assert!(paused["error"].is_null(), "{paused}");
    }
    assert!(
        dispatch(
            &mut runtime,
            json!({"type": "resume_microphone", "clockNs": 2_000_000_000u64}),
            now + 2,
        )["error"]
            .is_null()
    );

    for lane in ["microphone", "system"] {
        let resumed = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane,
            sequence: 1,
            samples: &distinctive_samples,
            timing: Some((1, 2_000_000_000)),
            last_projected_now_sec: 0,
            now: now + 2,
        });
        assert_eq!(resumed.status, PcmIngestStatus::Accepted);
    }

    assert!(dispatch(&mut runtime, json!({"type": "stop_microphone"}), now + 3)["error"].is_null());
    for lane in ["microphone", "system"] {
        let stopped = dispatch(
            &mut runtime,
            json!({
                "type": "microphone_stopped",
                "recordId": record_id,
                "sessionId": session_id,
                "lane": lane,
                "sequence": 2,
                "epoch": 1
            }),
            now + 3,
        );
        assert!(stopped["error"].is_null(), "{stopped}");
    }

    let bundle_json = runtime.export_diagnostics_json(now + 4);
    assert!(
        !bundle_json.contains("13579"),
        "raw PCM sample values must never appear in exported diagnostics bundle"
    );
    let bundle: DiagnosticsBundle = serde_json::from_str(&bundle_json).unwrap();

    let ws_replay = TempWorkspace::new("mic-replay");
    let report = KoeRuntime::replay_bundle(&ws_replay.0, &bundle).unwrap();
    assert_eq!(
        report.final_generation,
        bundle.doctor["generation"].as_u64().unwrap()
    );
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    assert_eq!(report.snapshot_summary.record_count, 1);
    assert_eq!(report.doctor["runtimeState"]["activeCaptureTag"], "idle");
}

#[test]
fn replay_redacts_secrets_and_private_text_while_preserving_quit_blocker_lifecycle() {
    let seed = 0x55AA_66BB_77CC_88DDu64;
    let now = 1_800_070_000u64;

    let ws_live = TempWorkspace::new("secret-live");
    let mut runtime = KoeRuntime::open_with_env(
        &ws_live.0,
        Box::new(IsolatedCredentials::deterministic(seed)),
        RuntimeEnv::deterministic(now, seed, Some(8 * 3600)),
    )
    .unwrap();

    let cfg = dispatch(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": "sk-live-super-secret-99999",
            "deepseekApiKey": "Bearer top-secret-deepseek-token-777",
            "model": "deepseek-flash"
        }),
        now,
    );
    assert!(cfg["error"].is_null(), "{cfg}");

    let note = dispatch(
        &mut runtime,
        json!({
            "type": "create_note",
            "title": "绝密财报标题",
            "text": "高度机密财务数据"
        }),
        now + 1,
    );
    assert!(note["error"].is_null(), "{note}");

    let started = dispatch(
        &mut runtime,
        json!({"type": "start_microphone", "inputId": "built-in"}),
        now + 2,
    );
    assert!(started["error"].is_null(), "{started}");

    let quitting = dispatch(&mut runtime, json!({"type": "request_quit"}), now + 3);
    assert_eq!(quitting["lifecycle"]["quitPhase"], "draining");
    let doctor_quitting = runtime.doctor_snapshot(now + 3);
    assert_eq!(doctor_quitting["runtimeState"]["quitting"], true);
    assert!(
        !doctor_quitting["runtimeState"]["quitBlockers"]
            .as_array()
            .unwrap()
            .is_empty(),
        "active microphone session must surface in quitBlockers"
    );

    let cancelled = dispatch(&mut runtime, json!({"type": "cancel_quit"}), now + 4);
    assert_eq!(cancelled["lifecycle"]["quitPhase"], "running");

    let bundle_json = runtime.export_diagnostics_json(now + 4);
    for forbidden in [
        "sk-live-super-secret-99999",
        "top-secret-deepseek-token-777",
        "绝密财报标题",
        "高度机密财务数据",
    ] {
        assert!(
            !bundle_json.contains(forbidden),
            "sensitive string `{forbidden}` leaked into diagnostics bundle!"
        );
    }
    assert!(bundle_json.contains("[REDACTED]"));
    assert!(bundle_json.contains("[REDACTED_TEXT_"));

    let bundle: DiagnosticsBundle = serde_json::from_str(&bundle_json).unwrap();
    let ws_replay = TempWorkspace::new("secret-replay");
    let report = KoeRuntime::replay_bundle(&ws_replay.0, &bundle).unwrap();
    assert_eq!(
        report.final_generation,
        bundle.doctor["generation"].as_u64().unwrap()
    );
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    assert_eq!(report.doctor["runtimeState"]["quitting"], false);
    assert_eq!(report.snapshot_summary.record_count, 1);
    assert!(!report.truncated);
    assert_eq!(report.dropped_count, 0);
    assert!(!report.non_deterministic_ble_crypto);
    assert!(report.warnings.is_empty());
}

#[test]
fn replay_bundle_rejects_untrusted_oversized_entries_pcm_ble_and_invalid_tz_offset() {
    let ws = TempWorkspace::new("untrusted-source");
    let now = 1_800_080_000u64;
    let runtime = KoeRuntime::open_with_env(
        &ws.0,
        Box::new(IsolatedCredentials::deterministic(1)),
        RuntimeEnv::deterministic(now, 1, Some(0)),
    )
    .unwrap();
    let base_bundle = runtime.export_diagnostics_bundle(now);

    let ws_replay = TempWorkspace::new("untrusted-replay");

    let mut huge_pcm = base_bundle.clone();
    huge_pcm.flight_recorder.entries.push(koe_runtime::FlightRecorderEntry {
        seq: 1,
        generation_after: 2,
        input: koe_runtime::RuntimeInput::IngestMicrophonePcm {
            record_id: "rec-1".into(),
            session_id: "sess-1".into(),
            lane: "microphone".into(),
            sequence: 0,
            sample_count: usize::MAX,
            timing: None,
            now,
        },
    });
    assert!(
        KoeRuntime::replay_bundle(&ws_replay.0, &huge_pcm).is_err(),
        "oversized sample_count must be rejected before allocation"
    );

    let mut huge_entries = base_bundle.clone();
    for seq in 1..=(MAX_FLIGHT_RECORDER_ENTRIES as u64 + 1) {
        huge_entries.flight_recorder.entries.push(koe_runtime::FlightRecorderEntry {
            seq,
            generation_after: seq + 1,
            input: koe_runtime::RuntimeInput::PollTimers { elapsed_ms: 10, now },
        });
    }
    assert!(
        KoeRuntime::replay_bundle(&ws_replay.0, &huge_entries).is_err(),
        "entries exceeding MAX_FLIGHT_RECORDER_ENTRIES must be rejected"
    );

    let mut huge_ble = base_bundle.clone();
    huge_ble.flight_recorder.entries.push(koe_runtime::FlightRecorderEntry {
        seq: 1,
        generation_after: 2,
        input: koe_runtime::RuntimeInput::IngestBleChunk {
            bytes_hex: "aa".repeat(1_048_577),
            now,
        },
    });
    assert!(
        KoeRuntime::replay_bundle(&ws_replay.0, &huge_ble).is_err(),
        "oversized BLE hex chunk must be rejected before decoding"
    );

    let mut bad_tz = base_bundle;
    bad_tz.env.tz_offset_secs = Some(90_000);
    assert!(
        KoeRuntime::replay_bundle(&ws_replay.0, &bad_tz).is_err(),
        "out-of-range timezone offset must be rejected"
    );
}

#[test]
fn export_diagnostics_redacts_speakers_paths_messages_and_url_credentials() {
    let ws = TempWorkspace::new("privacy-redaction");
    let now = 1_800_090_000u64;
    let mut rt = KoeRuntime::open_with_env(
        &ws.0,
        Box::new(IsolatedCredentials::deterministic(2)),
        RuntimeEnv::deterministic(now, 2, Some(0)),
    )
    .unwrap();

    let note = dispatch(
        &mut rt,
        json!({"type": "create_note", "title": "会议纪要", "text": "第一句话"}),
        now,
    );
    let rec_id = note["records"][0]["id"].as_str().unwrap().to_owned();
    let _ = dispatch(
        &mut rt,
        json!({
            "type": "set_segment_speaker",
            "recordId": rec_id,
            "segmentId": "S1",
            "speaker": "张总-董事会主席"
        }),
        now + 1,
    );
    let _ = dispatch(
        &mut rt,
        json!({
            "type": "rename_speaker",
            "recordId": rec_id,
            "fromSpeaker": "张总-董事会主席",
            "toSpeaker": "李明-财务总监"
        }),
        now + 2,
    );
    let _ = dispatch(
        &mut rt,
        json!({
            "type": "import_file",
            "path": "/Users/alice/Documents/SecretBoardDeck.wav"
        }),
        now + 3,
    );
    let _ = dispatch(
        &mut rt,
        json!({
            "type": "configure_provider",
            "asrEndpoint": "https://asruser:asrpass@example.com/v1/asr?key=topsecret_asr#frag",
            "chatEndpoint": "https://chatuser:chatpass@example.com/v1/chat?api_key=topsecret_chat",
            "model": "deepseek-flash"
        }),
        now + 4,
    );
    let _ = dispatch(
        &mut rt,
        json!({
            "type": "adapter_event",
            "event": {
                "type": "local_asr_failed",
                "sessionId": "s1",
                "recordId": rec_id,
                "message": "failed reading /Users/alice/private.wav with detail"
            }
        }),
        now + 5,
    );
    let _ = dispatch(
        &mut rt,
        json!({
            "type": "adapter_event",
            "event": {
                "type": "device_connected",
                "connectionId": "conn-p",
                "deviceName": "Alice Private Bean"
            }
        }),
        now + 6,
    );
    let _ = dispatch(
        &mut rt,
        json!({
            "type": "set_record_project",
            "recordId": rec_id,
            "project": "Project-Phoenix-Confidential"
        }),
        now + 7,
    );

    let exported = rt.export_diagnostics_json(now + 8);
    for forbidden in [
        "张总-董事会主席",
        "李明-财务总监",
        "SecretBoardDeck.wav",
        "/Users/alice",
        "asruser",
        "asrpass",
        "topsecret_asr",
        "chatuser",
        "chatpass",
        "topsecret_chat",
        "Alice Private Bean",
        "Project-Phoenix-Confidential",
        "private.wav",
    ] {
        assert!(
            !exported.contains(forbidden),
            "private or credential fragment `{forbidden}` leaked into diagnostics JSON"
        );
    }
    assert!(exported.contains("https://example.com"));
    assert!(!exported.contains("/v1/asr"));
    assert!(!exported.contains("/v1/chat"));
}

#[test]
fn export_diagnostics_redacts_minutes_vocabulary_and_replays_cleanly() {
    let seed = 0x7711_2233_4455_6688u64;
    let now = 1_800_092_000u64;
    let ws_live = TempWorkspace::new("vocab-redaction-live");
    let mut rt = KoeRuntime::open_with_env(
        &ws_live.0,
        Box::new(IsolatedCredentials::deterministic(seed)),
        RuntimeEnv::deterministic(now, seed, Some(8 * 3600)),
    )
    .unwrap();

    let cfg = dispatch(
        &mut rt,
        json!({
            "type": "configure_provider",
            "model": "deepseek-flash",
            "minutesVocabulary": [
                "Project-Falcon-Secret",
                "Alice-Zhang",
                "Bob-Johnson"
            ]
        }),
        now,
    );
    assert!(cfg["error"].is_null(), "{cfg}");

    let exported = rt.export_diagnostics_json(now + 1);
    for forbidden in ["Project-Falcon-Secret", "Alice-Zhang", "Bob-Johnson"] {
        assert!(
            !exported.contains(forbidden),
            "minutesVocabulary term `{forbidden}` leaked into diagnostics JSON"
        );
    }

    let bundle: DiagnosticsBundle = serde_json::from_str(&exported).unwrap();
    let recorded_terms = bundle
        .flight_recorder
        .entries
        .iter()
        .find_map(|entry| match &entry.input {
            koe_runtime::RuntimeInput::DispatchJson { command, .. }
                if command["type"] == "configure_provider" =>
            {
                command["minutesVocabulary"].as_array()
            }
            _ => None,
        })
        .expect("configure_provider entry must retain redacted minutesVocabulary array");
    assert_eq!(recorded_terms.len(), 3);
    for term in recorded_terms {
        let text = term.as_str().expect("redacted vocabulary term must remain string");
        assert!(
            text.starts_with("[REDACTED_TEXT_") && text.ends_with(']'),
            "unexpected redacted vocabulary token: {text}"
        );
        assert!(
            text.chars().count() <= 64,
            "redacted vocabulary token exceeds 64 chars: {text}"
        );
    }

    let ws_replay = TempWorkspace::new("vocab-redaction-replay");
    let report = KoeRuntime::replay_bundle(&ws_replay.0, &bundle).unwrap();
    assert_eq!(
        report.final_generation,
        bundle.doctor["generation"].as_u64().unwrap()
    );
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    assert!(rt.workspace().revision() >= 1);
    assert_eq!(report.snapshot_summary.revision, rt.workspace().revision());
    assert!(report.snapshot_summary.error.is_none());
}

#[test]
fn export_diagnostics_is_side_effect_free_skips_noop_polls_and_reports_replay_caveats() {
    let ws = TempWorkspace::new("side-effect-free");
    let now = 1_800_095_000u64;
    let mut rt = KoeRuntime::open_with_env(
        &ws.0,
        Box::new(IsolatedCredentials::deterministic(3)),
        RuntimeEnv::deterministic(now, 3, Some(0)),
    )
    .unwrap();

    let _ = dispatch(&mut rt, json!({"type": "navigate", "page": "records"}), now);
    let gen_before = rt.generation();

    for i in 1..=50 {
        rt.poll_timers(100, now + i);
        let receipt = rt.report_playback_progress("missing", 1, 0, false, now + i, now + i);
        assert!(!receipt.applied && !receipt.needs_full_snapshot);
    }

    let bundle1 = rt.export_diagnostics_bundle(now + 100);
    let bundle2 = rt.export_diagnostics_bundle(now + 101);
    assert_eq!(rt.generation(), gen_before);
    assert_eq!(bundle1.flight_recorder.entries.len(), 1);
    assert_eq!(bundle2.flight_recorder.entries.len(), 1);
    assert_eq!(bundle1.flight_recorder.dropped_count, 0);

    let mut caveats_bundle = bundle1;
    caveats_bundle.flight_recorder.dropped_count = 7;
    caveats_bundle.env.rng_seed = None;
    caveats_bundle.flight_recorder.entries.push(koe_runtime::FlightRecorderEntry {
        seq: 2,
        generation_after: gen_before,
        input: koe_runtime::RuntimeInput::IngestBleChunk {
            bytes_hex: "00112233".into(),
            now: now + 2,
        },
    });
    let ws_caveats = TempWorkspace::new("caveats-replay");
    let report = KoeRuntime::replay_bundle(&ws_caveats.0, &caveats_bundle).unwrap();
    assert!(report.truncated);
    assert_eq!(report.dropped_count, 7);
    assert!(report.non_deterministic_ble_crypto);
    assert!(report.warnings.len() >= 2);
}

#[test]
fn ble_diagnostics_scrub_private_fields_in_full_and_split_notifications() {
    let now = 1_800_100_000;
    let mut failures = Vec::new();
    for (mtu, seed) in [(usize::MAX, Some(17)), (20, None), (185, Some(17))] {
        let live = TempWorkspace::new("ble-privacy");
        let env = seed.map_or_else(
            || RuntimeEnv::system().with_tz_offset(Some(0)),
            |seed| RuntimeEnv::deterministic(now, seed, Some(0)),
        );
        let mut runtime = KoeRuntime::open_with_env(
            &live.0,
            Box::new(IsolatedCredentials::deterministic(17)),
            env,
        )
        .unwrap();
        for event in ["connecting", "ready"] {
            let result = dispatch(
                &mut runtime,
                json!({"type": "device_event", "event": event, "connectionId": "AA:BB:CC:DD:EE:FF:fixture"}),
                now,
            );
            assert!(result["error"].is_null(), "{result}");
        }
        let outbound = runtime.drain_outbound_ble_frames();
        let client_pub = &outbound.iter().find(|f| f[5..7] == [0x2E, 1]).unwrap()[9..74];
        let bean_private = [0x37; 32];
        let bean_pub = DeviceCrypto::p256_public_key(&bean_private).unwrap();
        let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_private, client_pub).unwrap();
        let session_key = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
        let handshake = build_rx_frame(0x2E, 1, &[bean_pub.as_slice(), &shared].concat());
        let mut telemetry = build_telemetry_rx(0, 8);
        let serial = b"SN-SECRET-99887766";
        telemetry[17..33].copy_from_slice(&serial[..16]);
        telemetry[48..54].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        let checksum = telemetry.len() - 1;
        telemetry[checksum] = ProtocolFrame::checksum(&telemetry[..checksum]);
        let catalog = build_rx_frame(0x1B, 0x0E, &[0, 0]);
        for notification in [&handshake, &telemetry, &catalog] {
            for chunk in notification.chunks(mtu) {
                runtime.ingest_ble_chunk(chunk, now);
            }
        }
        assert!(
            dispatch(&mut runtime, json!({"type": "device_start"}), now + 1)["error"].is_null()
        );
        let _ = runtime.drain_outbound_ble_frames();

        let file_key = [0xB9; 32];
        let file_nonce = [0xC7; 16];
        let head = build_file_head_rx(
            &session_key.try_into().unwrap(),
            901,
            0,
            &file_key,
            &file_nonce,
        );
        let audio = build_encrypted_audio_rx(0, &file_key, &file_nonce);
        let mut realtime = build_encrypted_audio_rx(1, &file_key, &file_nonce);
        realtime[6] = 0x12;
        realtime[13] = 1;
        let checksum = realtime.len() - 1;
        realtime[checksum] = ProtocolFrame::checksum(&realtime[..checksum]);
        let unknown = build_rx_frame(0xFF, 0x01, b"unknown-private-payload");
        let mut malformed = build_rx_frame(0x1A, 0x08, b"malformed-private-payload");
        *malformed.last_mut().unwrap() ^= 1;
        let trailing = b"trailing-private-payload";
        for notification in [&head, &audio, &realtime, &unknown, &malformed] {
            for chunk in notification.chunks(mtu) {
                runtime.ingest_ble_chunk(chunk, now + 2);
            }
        }
        for chunk in trailing.chunks(mtu) {
            runtime.ingest_ble_chunk(chunk, now + 2);
        }
        assert!(dispatch(&mut runtime, json!({"type": "device_stop"}), now + 3)["error"].is_null());
        let bundle_json = runtime.export_diagnostics_json(now + 3);
        let bundle: DiagnosticsBundle = serde_json::from_str(&bundle_json).unwrap();
        assert_eq!(bundle.doctor["device"]["audioDecryptReady"], true);
        assert_eq!(bundle.doctor["device"]["liveBytes"], 332);
        assert_eq!(bundle.doctor["device"]["batteryPercent"], 90);

        // Look for each contiguous piece present in a notification, even when the field straddles MTUs.
        for (field, frame, start, end) in [
            ("bean_pub", handshake.as_slice(), 9, 74),
            ("shared_secret", handshake.as_slice(), 74, 106),
            ("serial", telemetry.as_slice(), 17, 33),
            ("MAC", telemetry.as_slice(), 48, 54),
            ("file_nonce", head.as_slice(), 17, 33),
            ("wrapped_key", head.as_slice(), 33, 79),
            ("session_nonce", head.as_slice(), 79, 95),
            ("audio_ciphertext", audio.as_slice(), 14, 174),
            ("realtime_ciphertext", realtime.as_slice(), 14, 174),
            ("unknown", unknown.as_slice(), 9, unknown.len() - 1),
            ("malformed", malformed.as_slice(), 9, malformed.len() - 1),
            ("trailing", trailing.as_slice(), 0, trailing.len()),
        ] {
            let leaked = frame.chunks(mtu).enumerate().any(|(index, chunk)| {
                let offset = index * mtu;
                let from = start.max(offset);
                let to = end.min(offset + chunk.len());
                if to < from + 6 {
                    return false;
                }
                let bytes = &frame[from..to];
                let numbers = bytes
                    .iter()
                    .map(u8::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                bundle_json.contains(&test_hex(bytes)) || bundle_json.contains(&numbers)
            });
            if leaked {
                failures.push((mtu, field));
            }
        }
        for (field, forbidden) in [
            ("plaintext_file_key", test_hex(&file_key)),
            (
                "doctor_serial",
                String::from_utf8_lossy(&serial[..16]).to_ascii_lowercase(),
            ),
            ("android_connection_mac", "AA:BB:CC:DD:EE:FF".into()),
        ] {
            if bundle_json.contains(&forbidden) {
                failures.push((mtu, field));
            }
        }
        if failures.is_empty() {
            assert_eq!(bundle.doctor["device"]["serialNumber"], "[REDACTED]");
            let replay = TempWorkspace::new("ble-privacy-replay");
            assert_ble_replay_parity(&replay, &bundle);
        }
    }
    assert!(
        failures.is_empty(),
        "leaked fixture fields (MTU, field): {failures:?}"
    );
}

fn test_hex(bytes: &[u8]) -> String {
    koe_engine::prng::to_hex_upper(bytes).to_ascii_lowercase()
}

fn assert_ble_replay_parity(replay: &TempWorkspace, bundle: &DiagnosticsBundle) {
    let report = KoeRuntime::replay_bundle(&replay.0, bundle).unwrap();
    assert_eq!(
        report.final_generation,
        bundle.doctor["generation"].as_u64().unwrap()
    );
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    assert_eq!(report.doctor["device"], bundle.doctor["device"]);
    assert_eq!(report.snapshot_summary.device_phase, "connected");
    assert!(report.snapshot_summary.device_busy);
    assert!(report.snapshot_summary.device_stopping);
    assert!(!report.non_deterministic_ble_crypto);
}

#[test]
fn consecutive_ble_audio_preserves_recorder_context_and_replay_budget() {
    let now = 1_800_110_000;
    let live = TempWorkspace::new("ble-run");
    let mut runtime = KoeRuntime::open_with_env(
        &live.0,
        Box::new(IsolatedCredentials::deterministic(23)),
        RuntimeEnv::deterministic(now, 23, Some(0)),
    )
    .unwrap();
    let session_key = connect_deterministic_bean(&mut runtime, "ble-run", now);
    assert!(dispatch(&mut runtime, json!({"type": "device_start"}), now + 1)["error"].is_null());
    let _ = runtime.drain_outbound_ble_frames();
    let file_key = [0xBA; 32];
    let file_nonce = [0xC8; 16];
    runtime.ingest_ble_chunk(
        &build_file_head_rx(&session_key, 914, 0, &file_key, &file_nonce),
        now + 1,
    );
    for sequence in 0..1500 {
        let audio = build_encrypted_audio_rx(sequence, &file_key, &file_nonce);
        for chunk in audio.chunks(20) {
            runtime.ingest_ble_chunk(chunk, now + 2 + u64::from(sequence / 50));
        }
    }
    for sequence in (1500..3000).step_by(3) {
        let batch = (sequence..sequence + 3)
            .flat_map(|seq| build_encrypted_audio_rx(seq, &file_key, &file_nonce))
            .collect::<Vec<_>>();
        runtime.ingest_ble_chunk(&batch, now + 2 + u64::from(sequence / 50));
    }
    assert!(dispatch(&mut runtime, json!({"type": "device_stop"}), now + 63)["error"].is_null());
    let bundle = runtime.export_diagnostics_bundle(now + 63);
    assert_eq!(bundle.doctor["device"]["liveBytes"], 3000 * 166);
    assert_eq!(bundle.flight_recorder.dropped_count, 0);
    assert!(bundle.flight_recorder.entries.len() <= 12);
    let value = serde_json::to_value(&bundle).unwrap();
    let entries = value["flightRecorder"]["entries"].as_array().unwrap();
    assert!(entries
        .iter()
        .any(|e| e["input"]["command"]["event"] == "ready"));
    assert!(entries
        .iter()
        .any(|e| e["input"]["command"]["type"] == "device_start"));
    let replay = TempWorkspace::new("ble-run-replay");
    assert_ble_replay_parity(&replay, &bundle);

    let mut run = entries
        .iter()
        .find(|e| e["input"]["kind"] == "ble_audio_run")
        .unwrap()
        .clone();
    let rejected = TempWorkspace::new("ble-run-rejected");
    for (count, runs) in [(u64::MAX, 1), (16_384, 37)] {
        run["input"]["count"] = json!(count);
        let mut malicious = value.clone();
        malicious["flightRecorder"]["entries"] = json!(vec![&run; runs]);
        let crafted: DiagnosticsBundle = serde_json::from_value(malicious).unwrap();
        assert!(KoeRuntime::replay_bundle(&rejected.0, &crafted).is_err());
        assert_eq!(fs::read_dir(&rejected.0).unwrap().count(), 0);
    }
}

#[test]
fn legacy_ble_redaction_discards_unframed_bytes() {
    let legacy = koe_runtime::RuntimeInput::IngestBleChunk {
        bytes_hex: test_hex(b"fixture continuation with no header"),
        now: 1_800_110_000,
    };
    let scrubbed = legacy.redacted();
    assert!(!serde_json::to_string(&scrubbed)
        .unwrap()
        .contains(&test_hex(b"fixture continuation")));
}

fn open_replay_fixture(workspace: &TempWorkspace, now: u64) -> KoeRuntime {
    KoeRuntime::open_with_env(
        &workspace.0,
        Box::new(IsolatedCredentials::deterministic(23)),
        RuntimeEnv::deterministic(now, 23, Some(0)),
    )
    .unwrap()
}

#[test]
fn review_ble_first_fragment_preserves_midnight_rollover() {
    let midnight = 20_840 * 86_400;
    let live = TempWorkspace::new("midnight");
    let mut runtime = open_replay_fixture(&live, midnight - 1);
    let telemetry = build_telemetry_rx(0, 8);
    let initial = runtime.generation();
    runtime.ingest_ble_chunk(&telemetry[..1], midnight - 1);
    assert_eq!(runtime.generation(), initial);
    runtime.ingest_ble_chunk(&telemetry[1..2], midnight);
    assert_eq!(runtime.generation(), initial + 1);
    for byte in &telemetry[2..] {
        runtime.ingest_ble_chunk(std::slice::from_ref(byte), midnight);
    }
    let bundle = runtime.export_diagnostics_bundle(midnight);
    let replay = TempWorkspace::new("midnight-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    assert_eq!(report.final_generation, initial + 2);
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    assert_eq!(report.doctor["device"], bundle.doctor["device"]);
}

#[test]
fn review_ble_duplicate_peer_keeps_key_and_rotated_peer_clears_it() {
    let now = 1_800_120_000;
    let live = TempWorkspace::new("rekey");
    let mut runtime = open_replay_fixture(&live, now);
    for event in ["connecting", "ready"] {
        assert!(dispatch(
            &mut runtime,
            json!({"type": "device_event", "event": event, "connectionId": "rekey"}),
            now
        )["error"]
            .is_null());
    }
    let frames = runtime.drain_outbound_ble_frames();
    let client_pub = &frames
        .iter()
        .find(|frame| frame[5..7] == [0x2E, 1])
        .unwrap()[9..74];
    let reply = |peer: [u8; 32]| {
        let public = DeviceCrypto::p256_public_key(&peer).unwrap();
        let shared = DeviceCrypto::p256_ecdh_shared_secret(&peer, client_pub).unwrap();
        (
            build_rx_frame(0x2E, 1, &[public.as_slice(), &shared].concat()),
            shared,
        )
    };
    let (initial, shared) = reply([0x37; 32]);
    let session_key = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32)
        .try_into()
        .unwrap();
    runtime.ingest_ble_chunk(&initial, now);
    runtime.ingest_ble_chunk(&build_telemetry_rx(0, 8), now);
    runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &[0, 0]), now);
    runtime.ingest_ble_chunk(
        &build_file_head_rx(&session_key, 901, 166, &[0xB9; 32], &[0xC7; 16]),
        now,
    );

    // The scalar n - k produces -P and the same ECDH shared X as k.
    let mut negative = [
        0xffu8, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63,
        0x25, 0x51,
    ];
    let mut borrow = 0i16;
    for byte in negative.iter_mut().rev() {
        let difference = i16::from(*byte) - 0x37 - borrow;
        *byte = difference as u8;
        borrow = i16::from(difference < 0);
    }
    let (opposite, opposite_shared) = reply(negative);
    assert_ne!(opposite[9..74], initial[9..74]);
    assert_eq!(opposite_shared, shared);

    for (frame, key_ready) in [
        (&initial, true),
        (&opposite, true),
        (&reply([0x38; 32]).0, false),
    ] {
        runtime.ingest_ble_chunk(frame, now + 1);
        let bundle: DiagnosticsBundle =
            serde_json::from_str(&runtime.export_diagnostics_json(now + 1)).unwrap();
        assert_eq!(bundle.doctor["device"]["audioDecryptReady"], key_ready);
        let replay = TempWorkspace::new("rekey-replay");
        let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
        assert_eq!(report.doctor["device"]["audioDecryptReady"], key_ready);
        assert_eq!(report.doctor["device"], bundle.doctor["device"]);
        assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    }
}

#[test]
fn review_ble_ignored_frame_run_preserves_following_telemetry() {
    let now = 1_800_120_000;
    let live = TempWorkspace::new("ignored-frames");
    let mut runtime = open_replay_fixture(&live, now);
    let mut notification = build_rx_frame(0xFF, 0x01, &[]).repeat(511);
    notification.extend(build_telemetry_rx(0, 8));
    runtime.ingest_ble_chunk(&notification, now);
    let bundle = runtime.export_diagnostics_bundle(now);
    assert_eq!(bundle.flight_recorder.dropped_count, 0);
    assert!(serde_json::to_vec(&bundle.flight_recorder).unwrap().len() < 1024);
    let replay = TempWorkspace::new("ignored-frames-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    assert!(!report.truncated);
    assert_eq!(report.doctor["device"]["batteryPercent"], 90);
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
}

#[test]
fn review_ble_oversized_inputs_report_content_loss_and_fit_the_budget() {
    let now = 1_800_120_000;
    let live = TempWorkspace::new("oversized-entries");
    let mut runtime = open_replay_fixture(&live, now);
    runtime.ingest_ble_chunk(&build_telemetry_rx(0, 8).repeat(511), now);
    let ble = runtime.export_diagnostics_bundle(now);
    let replay = TempWorkspace::new("oversized-ble-replay");
    let mut failures = Vec::new();
    if !KoeRuntime::replay_bundle(&replay.0, &ble)
        .unwrap()
        .truncated
        || ble.flight_recorder.dropped_count != 1
    {
        failures.push("oversized BLE content loss was not reported");
    }

    dispatch(
        &mut runtime,
        json!({"type": "x".repeat(1_300_000)}),
        now + 1,
    );
    let bundle = runtime.export_diagnostics_bundle(now + 1);
    if bundle.flight_recorder.dropped_count != 2 {
        failures.push("oversized dispatch content loss was not reported");
    }
    if serde_json::to_vec(&bundle.flight_recorder).unwrap().len() > 1_200_000 {
        failures.push("oversized type exceeded the ring byte budget");
    }
    assert!(failures.is_empty(), "{failures:?}");
    for _ in 0..MAX_FLIGHT_RECORDER_ENTRIES {
        dispatch(
            &mut runtime,
            json!({"type": "navigate", "page": "today"}),
            now + 2,
        );
    }
    assert_eq!(
        runtime
            .export_diagnostics_bundle(now + 2)
            .flight_recorder
            .dropped_count,
        2
    );
}

#[test]
fn review_ble_coalesced_file_end_switches_to_plaintext_audio() {
    let now = 1_800_120_000;
    let live = TempWorkspace::new("file-switch");
    let mut runtime = open_replay_fixture(&live, now);
    let session_key = connect_deterministic_bean(&mut runtime, "file-switch", now);
    let file_key = [0xB9; 32];
    let file_nonce = [0xC7; 16];
    runtime.ingest_ble_chunk(
        &build_file_head_rx(&session_key, 901, 166, &file_key, &file_nonce),
        now,
    );
    runtime.ingest_ble_chunk(&build_encrypted_audio_rx(0, &file_key, &file_nonce), now);
    assert_eq!(
        runtime.export_diagnostics_bundle(now).doctor["device"]["audioDecryptReady"],
        true
    );
    let done = build_rx_frame(0x1A, 0x0A, &[]);
    let short_head = build_rx_frame(
        0x1A,
        0x07,
        &[902u32.to_le_bytes(), 166u32.to_le_bytes()].concat(),
    );
    let mut audio = [0; 166];
    audio[5..5 + REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    let plain = build_rx_frame(0x1A, 0x08, &audio);
    runtime.ingest_ble_chunk(&[&done[..], &short_head, &plain, &done].concat(), now + 1);
    let bundle = runtime.export_diagnostics_bundle(now + 1);
    let replay = TempWorkspace::new("file-switch-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    assert_eq!(report.snapshot_summary.record_count, 2);
    assert_eq!(opus_digest(&replay, 902), opus_digest(&live, 902));
}

fn opus_digest(workspace: &TempWorkspace, file_id: u32) -> String {
    let prefix = format!("bean-{file_id}-");
    let path = fs::read_dir(workspace.0.join("audio"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&prefix)
                && path
                    .extension()
                    .is_some_and(|extension| extension == "opus")
        })
        .expect("recording must have a persisted Opus asset");
    koe_engine::sha256_hex(&fs::read(path).unwrap())
}

#[test]
fn review_ble_premature_done_keeps_encrypted_audio_within_notification() {
    let now = 1_800_120_000;
    let live = TempWorkspace::new("premature-done");
    let mut runtime = open_replay_fixture(&live, now);
    let session_key = connect_deterministic_bean(&mut runtime, "premature-done", now);
    let key = [0xB9; 32];
    let nonce = [0xC7; 16];
    runtime.ingest_ble_chunk(
        &build_file_head_rx(&session_key, 901, 332, &key, &nonce),
        now,
    );
    runtime.ingest_ble_chunk(&build_encrypted_audio_rx(0, &key, &nonce), now);
    let done = build_rx_frame(0x1A, 0x0A, &[]);
    let audio = build_encrypted_audio_rx(1, &key, &nonce);
    runtime.ingest_ble_chunk(&[&done[..], &audio, &done].concat(), now + 1);
    let bundle = runtime.export_diagnostics_bundle(now + 1);
    let replay = TempWorkspace::new("premature-done-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    assert_eq!(report.snapshot_summary.record_count, 1);
    assert_eq!(opus_digest(&replay, 901), opus_digest(&live, 901));
}

#[test]
fn review_ble_replays_65_reconnects_within_recorder_capacity() {
    let now = 1_800_120_000;
    let live = TempWorkspace::new("many-reconnects");
    let mut runtime = open_replay_fixture(&live, now);
    for i in 0..=65 {
        if i > 0 {
            dispatch(
                &mut runtime,
                json!({"type": "device_event", "event": "disconnected", "connectionId": "reconnect"}),
                now + i,
            );
        }
        connect_deterministic_bean(&mut runtime, "reconnect", now + i);
    }
    let bundle = runtime.export_diagnostics_bundle(now + 65);
    assert_eq!(bundle.flight_recorder.dropped_count, 0);
    let replay = TempWorkspace::new("many-reconnects-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    assert_eq!(report.doctor["runtimeState"], bundle.doctor["runtimeState"]);
    assert_eq!(report.doctor["device"], bundle.doctor["device"]);

    let rejected_reply = json!({"cmd": 46, "sub": 1, "status": 1, "payload": {"type": "handshake", "data": {"accepted": false}}});
    let rejected_only = bundle_with_ble_frames(now, &[vec![rejected_reply; 513]]);
    let rejected_replay = TempWorkspace::new("rejected-replies-replay");
    assert!(KoeRuntime::replay_bundle(&rejected_replay.0, &rejected_only).is_ok());
}

#[test]
fn review_ble_preflight_rejects_total_catalog_metadata_before_open() {
    let now = 1_800_120_000;
    let page = json!({"cmd": 27, "sub": 14, "status": 1, "payload": {"type": "metadata", "data": vec![0u8; 32_768]}});
    let groups = vec![vec![page]; 9];
    let bundle = bundle_with_ble_frames(now, &groups);
    let replay = TempWorkspace::new("total-catalog-metadata");
    let error = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap_err();
    assert!(error.contains("元数据总量"), "{error}");
    assert_eq!(fs::read_dir(&replay.0).unwrap().count(), 0);
}

fn bundle_with_ble_frames(now: u64, frame_groups: &[Vec<Value>]) -> DiagnosticsBundle {
    let live = TempWorkspace::new("crafted-source");
    let runtime = open_replay_fixture(&live, now);
    let mut bundle = serde_json::to_value(runtime.export_diagnostics_bundle(now)).unwrap();
    bundle["flightRecorder"]["entries"] = Value::Array(
        frame_groups
            .iter()
            .enumerate()
            .map(|(index, frames)| {
                json!({
                    "seq": index + 1, "generationAfter": index + 2,
                    "input": {"kind": "ingest_scrubbed_ble", "frames": frames, "now": now}
                })
            })
            .collect(),
    );
    serde_json::from_value(bundle).unwrap()
}

#[test]
fn review_ble_preflight_rejects_handshake_and_metadata_work_before_open() {
    let now = 1_800_120_000;
    let handshake = json!({"cmd": 46, "sub": 1, "status": 1, "payload": {"type": "handshake", "data": {"accepted": true}}});
    let metadata = json!({"cmd": 1, "sub": 1, "status": 1, "payload": {"type": "metadata", "data": vec![0u8; 65_536]}});
    let mut failures = Vec::new();
    for (name, frames) in [
        ("handshakes", vec![handshake; 10_000]),
        ("metadata", vec![metadata]),
    ] {
        let bundle = bundle_with_ble_frames(now, &[frames]);
        let replay = TempWorkspace::new(name);
        if KoeRuntime::replay_bundle(&replay.0, &bundle).is_ok()
            || fs::read_dir(&replay.0).unwrap().count() != 0
        {
            failures.push(name);
        }
    }
    let ignored = json!({"cmd": 255, "sub": 1, "status": 1, "payload": {"type": "ignored_run", "data": 13_000}});
    let groups = vec![vec![ignored.clone()]; 11];
    let bundle = bundle_with_ble_frames(now, &groups);
    let replay = TempWorkspace::new("total-ignored-frames");
    let error = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap_err();
    assert!(error.contains("帧数"), "{error}");
    assert_eq!(fs::read_dir(&replay.0).unwrap().count(), 0);

    let mut bundle = bundle_with_ble_frames(now, &[vec![ignored]]);
    let run = koe_runtime::FlightRecorderEntry {
        seq: 2,
        generation_after: 3,
        input: koe_runtime::RuntimeInput::BleAudioRun {
            packet: [1, 0x1A, 0x08],
            start_sequence: 0,
            count: 16_384,
            slices_per_frame: vec![1],
            timeline: vec![(0, now, 0)],
        },
    };
    bundle.flight_recorder.entries.extend(vec![run; 36]);
    let error = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap_err();
    assert!(error.contains("帧数"), "{error}");
    assert_eq!(fs::read_dir(&replay.0).unwrap().count(), 0);

    let mut legacy = bundle_with_ble_frames(now, &[]);
    let wire = build_rx_frame(0x2E, 1, &[0; 97]).repeat(513);
    let (prefix, rest) = wire.split_at(3);
    for (index, chunk) in std::iter::once(prefix).chain(rest.chunks(185)).enumerate() {
        legacy
            .flight_recorder
            .entries
            .push(koe_runtime::FlightRecorderEntry {
                seq: index as u64 + 1,
                generation_after: 1,
                input: koe_runtime::RuntimeInput::IngestBleChunk {
                    bytes_hex: test_hex(chunk),
                    now,
                },
            });
    }
    let error = KoeRuntime::replay_bundle(&replay.0, &legacy).unwrap_err();
    assert!(error.contains("握手帧数"), "{error}");
    assert_eq!(fs::read_dir(&replay.0).unwrap().count(), 0);
    assert!(
        failures.is_empty(),
        "accepted or opened workspace for {failures:?}"
    );
}

#[test]
fn review_ble_file_key_requires_established_session() {
    let now = 1_800_120_000;
    let head = json!({"cmd": 26, "sub": 7, "status": 1, "payload": {"type": "file_head", "data": {
        "file_id": 901, "file_size": 166, "flag": 0, "sealed": true,
        "key_available": true, "realtime_flag": null
    }}});
    let bundle = bundle_with_ble_frames(now, &[vec![head]]);
    let replay = TempWorkspace::new("no-session-key");
    let error = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap_err();
    assert!(error.contains("会话密钥"), "{error}");
}

#[test]
fn a1_invalid_koepack_minutes_do_not_expose_claim_in_diagnostics() {
    use koe_engine::hash::sha256_hex;
    use koe_engine::koepack::{decode_koepack, MaterialPackError, KOEPACK_FORMAT_NAME, KOEPACK_MAGIC};

    let ws = TempWorkspace::new("a1-invalid-pack");
    let now = 1_800_090_000;
    let mut rt = KoeRuntime::open_with_env(
        &ws.0,
        Box::new(IsolatedCredentials::deterministic(2)),
        RuntimeEnv::deterministic(now, 2, Some(0)),
    )
    .unwrap();
    let private = "synthetic private claim";
    let transcript = "completion reached 180%";
    let manifest = json!({
        "format": KOEPACK_FORMAT_NAME, "version": 2, "exportedAt":"2026-11-20T10:00:00Z",
        "material": {"contentHash":"a".repeat(64),"title":"fixture"},
        "minutes": {"current": {
            "text": json!({
                "schemaVersion":2,"title":"fixture","overview":"review","topics":[],
                "decisions":[{"text":format!("{private} 80%"),"sources":["S1"]}],
                "actions":[],"questions":[]
            }).to_string(),
            "sourceHash":sha256_hex(transcript.as_bytes()),"model":"fixture","instruction":"review",
            "sources":[transcript],"createdAt":"2026-11-20T09:30:00Z","templateVersion":1,
            "isDraft":false
        },"history":[]},
        "audio":{"included":false}
    })
    .to_string();
    let pack = format!("{KOEPACK_MAGIC}\n{}\n{manifest}", manifest.len());
    let path = ws.0.join("invalid.koepack");
    fs::write(&path, &pack).unwrap();

    let error = decode_koepack(pack.as_bytes()).unwrap_err();
    assert!(matches!(error, MaterialPackError::InvalidMinutesEvidence(_)));
    let snapshot = dispatch(&mut rt, json!({"type":"import_file","path":path}), now);
    let bundle = rt.export_diagnostics_bundle(now);
    assert!(snapshot["error"].as_str().unwrap().contains("纪要"));
    assert!(bundle.doctor["error"].as_str().unwrap().contains("纪要"));
    assert!(!format!("{error:?} {error}").contains(private));
    assert!(!snapshot["error"].as_str().unwrap().contains(private));
    assert!(!rt.export_diagnostics_json(now).contains(private));
}

#[test]
fn a1_diagnostics_hide_custom_endpoint_path_segments() {
    let ws = TempWorkspace::new("a1-endpoint-path");
    let now = 1_800_090_000;
    let mut rt = KoeRuntime::open_with_env(
        &ws.0,
        Box::new(IsolatedCredentials::deterministic(2)),
        RuntimeEnv::deterministic(now, 2, Some(0)),
    )
    .unwrap();
    let result = dispatch(
        &mut rt,
        json!({
            "type":"configure_provider",
            "chatEndpoint":"https://example.com/gateway/fixture-path-segment",
            "model":"fixture"
        }),
        now,
    );
    assert!(result["error"].is_null());
    let exported = rt.export_diagnostics_json(now);
    assert!(exported.contains("https://example.com"));
    assert!(!exported.contains("fixture-path-segment"));
}
