#![allow(clippy::unwrap_used)]

use koe_client_services::{product_store::ProductStore, recording_assets};
use koe_engine::{
    crypto::{AesCtrStreamDecrypt, DeviceCrypto},
    frame::{ProtocolFrame, RX_MAGIC},
    minutes::parse_meeting_minutes_json,
    ogg_opus::OggOpus,
    product::SearchScope,
    product::{
        AllDaySegment, AnalysisStage, ItemKind, RecordMode, RecordOrigin, ReviewDecision, SourceRef,
    },
    session::REAL_OPUS_20MS_440HZ_PACKET,
    transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES},
};
use koe_runtime::{credentials::IsolatedCredentials, KoeRuntime, LocalAsrEffect, RuntimeEnv};
use serde_json::{json, Value};
use std::{
    fs,
    hint::black_box,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

const NOW: u64 = 1_800_057_600;
const WIRE_BYTES: u32 = SLICE_RECORD_BYTES as u32;
const FILE_KEY: [u8; 32] = [0xba; 32];
const FILE_NONCE: [u8; 16] = [0xc8; 16];

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-w3c-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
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
        .unwrap();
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

fn runtime(workspace: &TempWorkspace) -> KoeRuntime {
    KoeRuntime::open_with_env(
        &workspace.0,
        Box::new(IsolatedCredentials::deterministic(23)),
        RuntimeEnv::deterministic(NOW, 23, Some(0)),
    )
    .unwrap()
}

fn send(rt: &mut KoeRuntime, command: Value) -> Value {
    let snapshot = dispatch(rt, command, NOW);
    assert!(snapshot["error"].is_null(), "{}", snapshot["error"]);
    snapshot
}

fn snapshot(rt: &KoeRuntime) -> Value {
    let json: Value = serde_json::from_str(&rt.snapshot_json(NOW)).unwrap();
    assert_eq!(json, rt.snapshot(NOW));
    json
}

// Hash the canonical 83a8f11 snapshot after replacing its temporary audio path.
fn snapshot_digest(mut state: Value) -> String {
    assert!(state["capture"]["audioStorage"]["path"].is_string());
    state["capture"]["audioStorage"]["path"] = json!("<workspace>/audio");
    koe_engine::sha256_hex(state.to_string().as_bytes())
}

fn catalog(rt: &mut KoeRuntime, files: impl ExactSizeIterator<Item = (u32, u32)>) {
    let count = files.len();
    let mut payload = (count as u16).to_le_bytes().to_vec();
    for (file_id, end_time) in files {
        payload.extend_from_slice(&file_id.to_le_bytes());
        payload.extend_from_slice(&end_time.to_le_bytes());
        payload.extend_from_slice(&60_000u32.to_le_bytes());
    }
    rt.ingest_ble_chunk(&build_rx_frame(0x1b, 0x0e, &payload), NOW);
    if count >= 10 {
        rt.ingest_ble_chunk(&build_rx_frame(0x1b, 0x0e, &[0, 0]), NOW);
    }
}

fn plain_head(file_id: u32, size: u32) -> Vec<u8> {
    build_rx_frame(
        0x1a,
        0x07,
        &[file_id.to_le_bytes(), size.to_le_bytes()].concat(),
    )
}

fn opus_packet() -> [u8; OPUS_FRAME_BYTES] {
    let mut opus = [0; OPUS_FRAME_BYTES];
    opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    opus
}

fn audio(sub: u8, sequence: u32, mark: bool, encrypted: bool) -> Vec<u8> {
    let mut payload = sequence.to_le_bytes().to_vec();
    payload.push(u8::from(mark));
    let mut opus = opus_packet();
    if encrypted {
        AesCtrStreamDecrypt::new(&FILE_KEY, &FILE_NONCE)
            .unwrap()
            .decrypt_contiguous_in_place(&mut opus, sequence);
    }
    payload.extend_from_slice(&opus);
    payload.push(0);
    build_rx_frame(0x1a, sub, &payload)
}

fn finish_offline(rt: &mut KoeRuntime, file_id: u32) {
    rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x0a, &file_id.to_le_bytes()), NOW);
}

#[test]
fn offline_progress_is_throttled_and_replays_with_original_notification_boundaries() {
    const COUNT: u32 = 3_000;
    const FILE: u32 = 901;
    let mut generations = Vec::new();
    for encrypted in [false, true] {
        let live = TempWorkspace::new("offline");
        let mut rt = runtime(&live);
        let key = connect_deterministic_bean(&mut rt, "offline", NOW);
        catalog(&mut rt, [(FILE, NOW as u32)].into_iter());
        let head = if encrypted {
            build_file_head_rx(&key, FILE, COUNT * WIRE_BYTES, &FILE_KEY, &FILE_NONCE)
        } else {
            plain_head(FILE, COUNT * WIRE_BYTES)
        };
        rt.ingest_ble_chunk(&head, NOW);
        assert_eq!(snapshot(&rt)["device"]["files"][0]["downloading"], true);
        let before = rt.generation();
        rt.ingest_ble_chunk(&audio(8, 0, false, encrypted), NOW);
        let first = rt.generation();
        rt.ingest_ble_chunk(&audio(8, 1, false, encrypted), NOW);
        let second = rt.generation();
        rt.doctor_snapshot(NOW);
        let zero_poll = rt.generation();
        rt.poll_timers(1, NOW);
        let positive_poll = rt.generation();
        for sequence in 2..COUNT - 3 {
            let notification = audio(8, sequence, false, encrypted);
            if sequence % 100 == 0 {
                for fragment in notification.chunks(20) {
                    rt.ingest_ble_chunk(fragment, NOW);
                }
            } else {
                rt.ingest_ble_chunk(&notification, NOW);
            }
        }
        let batch: Vec<_> = (COUNT - 3..COUNT)
            .flat_map(|sequence| audio(8, sequence, false, encrypted))
            .collect();
        rt.ingest_ble_chunk(&batch, NOW);
        let delta = rt.generation() - before;
        println!("offline encrypted={encrypted} slices={COUNT} generation_delta={delta}");
        let before_finish = rt.generation();
        finish_offline(&mut rt, FILE);
        assert_eq!(rt.generation(), before_finish + 1);
        let device = snapshot(&rt)["device"].clone();
        let row = &device["files"][0];
        assert_eq!(row["synced"], true);
        assert_eq!(row["downloading"], false);
        let record_id = row["recordId"].as_str().unwrap();
        assert_eq!(
            rt.workspace().record(record_id).unwrap().aggregate.file_id,
            FILE
        );
        let saved = fs::read(recording_assets::opus_path(&live.0, record_id).unwrap()).unwrap();
        assert!(saved == OggOpus::mux_raw_frames(&opus_packet().repeat(COUNT as usize)));

        let bundle = rt.export_diagnostics_bundle(NOW);
        assert_eq!(bundle.flight_recorder.dropped_count, 0);
        let replay = TempWorkspace::new("replay");
        let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
        assert_eq!(
            Some(report.final_generation),
            bundle.doctor["generation"].as_u64()
        );
        assert_eq!(report.doctor["device"], bundle.doctor["device"]);
        assert_eq!(first, before + 1);
        assert_eq!(zero_poll, second);
        generations.push((delta, first, second, positive_poll));
    }
    for (delta, first, second, positive_poll) in generations {
        assert!(
            delta <= 120,
            "published {delta} times for {COUNT} offline slices"
        );
        assert_eq!(second, first);
        assert_eq!(positive_poll, second + 1);
    }
}

#[test]
fn realtime_progress_is_throttled_and_caption_mark_stop_and_error_publish_immediately() {
    let live = TempWorkspace::new("realtime");
    let mut rt = runtime(&live);
    let key = connect_deterministic_bean(&mut rt, "realtime", NOW);
    send(
        &mut rt,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    send(
        &mut rt,
        json!({"type":"local_asr_readiness","state":"ready","message":"fixture ready"}),
    );
    send(&mut rt, json!({"type": "device_start"}));
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(
        &build_file_head_rx(&key, 902, 0, &FILE_KEY, &FILE_NONCE),
        NOW,
    );
    let before = rt.generation();
    for sequence in 0..200 {
        rt.ingest_ble_chunk(&audio(0x12, sequence, false, true), NOW);
    }
    let delta = rt.generation() - before;
    println!("realtime slices=200 generation_delta={delta}");
    assert_eq!(snapshot(&rt)["device"]["liveDurationMs"], 4_000);
    let operation = rt
        .drain_local_asr_effects()
        .into_iter()
        .find_map(|effect| match effect {
            LocalAsrEffect::Start { operation_id, .. } => Some(operation_id),
            _ => None,
        })
        .unwrap();
    let before_caption = rt.generation();
    let caption = send(
        &mut rt,
        json!({"type":"local_asr_result","operationId":operation,
        "text":"实时字幕已保存。","startMs":0,"endMs":20,"isFinal":true}),
    );
    assert_eq!(rt.generation(), before_caption + 1);
    assert_eq!(caption["liveCaption"]["text"], "实时字幕已保存。");

    let before_mark = rt.generation();
    rt.ingest_ble_chunk(&audio(0x12, 200, true, true), NOW);
    assert_eq!(rt.generation(), before_mark + 1);
    let before_stop = rt.generation();
    rt.ingest_ble_chunk(&build_rx_frame(0x18, 0x82, &[0]), NOW);
    assert_eq!(rt.generation(), before_stop + 1);
    assert_eq!(snapshot(&rt)["device"]["recording"], false);
    let mut failed_head = build_file_head_rx(&key, 902, 0, &FILE_KEY, &FILE_NONCE);
    let error_code = failed_head.len() - 2;
    failed_head[error_code] = 2;
    let last = failed_head.len() - 1;
    failed_head[last] = ProtocolFrame::checksum(&failed_head[..last]);
    let before_error = rt.generation();
    rt.ingest_ble_chunk(&failed_head, NOW);
    assert_eq!(rt.generation(), before_error + 1);
    assert_eq!(snapshot(&rt)["device"]["transferErrorCode"], 2);
    assert!(
        delta <= 10,
        "published {delta} times for 200 realtime slices"
    );
}

#[test]
fn all_mode_snapshots_preserve_schema_and_evidence_order() {
    let dir = TempWorkspace::new("schema");
    let mut store = ProductStore::open(&dir.0).unwrap();
    store.transact(|w| {
        let mut sources = Vec::new();
        for (id, date, mode) in [
            ("note", NOW, RecordMode::QuickNote),
            ("day-today", NOW, RecordMode::AllDay),
            ("day-yesterday", NOW - 86_400, RecordMode::AllDay),
            ("meeting", NOW, RecordMode::Meeting),
            ("trash", NOW - 1, RecordMode::QuickNote),
        ] {
            w.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, date, 80_000)?;
            w.set_record_mode(id, mode)?;
            if mode == RecordMode::AllDay {
                w.group_all_day(id, AllDaySegment { run_id: id.into(), ordinal: 1 })?;
            }
            let segment_id = w.append_transcript(id, "核对交付时间", 0, 80_000, "manual")?;
            let source = SourceRef { record_id: id.into(), segment_id };
            if id == "meeting" {
                w.add_highlight(source.clone())?;
                w.finish_capture(id, 80_000, &[20_000])?;
            }
            if id != "trash" {
                sources.push(source);
                let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
                let minutes = parse_meeting_minutes_json(
                    r#"{"schemaVersion":2,"title":"交付","overview":"安排交付","topics":[{"text":"时间","summary":"核对交付时间","sources":["S1"]}],"decisions":[{"text":"核对交付时间","sources":["S1"]}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                    &w.record(id).unwrap().aggregate.spine,
                ).unwrap();
                w.complete_summary(&key, minutes)?;
            }
        }
        w.set_record_project("note", Some("交付"))?;
        let task = w.propose_item(ItemKind::Task, "确认时间", sources.clone())?;
        w.review_item(&task, ReviewDecision::Accept)?;
        let memory = w.propose_item(ItemKind::Memory, "记得核对", sources)?;
        w.review_item(&memory, ReviewDecision::Dismiss)?;
        let ask = w.begin_ask(SearchScope::All, "交付", NOW)?.unwrap();
        w.complete_ask(ask.operation, "已核对交付时间 [S1]")?;
        Ok(())
    }).unwrap();
    drop(store);

    let mut rt = runtime(&dir);
    send(
        &mut rt,
        json!({"type":"select_record","recordId":"meeting"}),
    );
    let state = snapshot(&rt);
    let workspaces = &state["workspaces"];
    assert_eq!(workspaces["quickNote"]["selectedRecordId"], "note");
    assert_eq!(
        workspaces["quickNote"]["projects"],
        json!([{"name":"交付","count":1}])
    );
    assert_eq!(
        workspaces["allDay"]["spans"][0]["primaryRecordId"],
        "day-today"
    );
    assert!(workspaces["allDay"]["reviewMemories"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["text"] != "记得核对"));
    assert_eq!(workspaces["allDay"]["reviewTasks"][0]["kind"], "task");
    assert_eq!(
        workspaces["liveMinutes"]["liveSections"],
        state["detail"]["summary"]
    );
    assert_eq!(
        workspaces["liveMinutes"]["liveSections"],
        workspaces["liveMinutes"]["finalSections"]
    );
    assert_eq!(
        workspaces["liveMinutes"]["liveSections"][0]["text"],
        "安排交付"
    );
    let items = workspaces["liveMinutes"]["actionItems"].as_array().unwrap();
    let task = items.iter().find(|row| row["text"] == "确认时间").unwrap();
    assert_eq!(
        task["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|source| source["recordId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["day-today", "day-yesterday", "meeting", "note"]
    );
    assert_eq!(state["detail"]["highlights"].as_array().unwrap().len(), 1);
    assert!(state["detail"]["audioPath"].is_null());
    assert!(state["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["text"] == "确认时间" && row["state"] == "accepted"));
    assert!(state["memories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["text"] == "记得核对" && row["state"] == "dismissed"));
    assert_eq!(state["ask"]["messages"][1]["text"], "已核对交付时间 [S1]");
    assert_eq!(
        snapshot_digest(state),
        "d3327be6a24dab3d2ba9de9c654055f096c8ea0c492e33020cfd2785170d1401"
    );

    let yesterday = chrono::DateTime::from_timestamp(NOW as i64 - 86_400, 0)
        .unwrap()
        .date_naive()
        .to_string();
    send(
        &mut rt,
        json!({"type":"select_all_day_date","date":yesterday}),
    );
    send(&mut rt, json!({"type":"trash_record","recordId":"trash"}));
    let state = snapshot(&rt);
    assert_eq!(
        state["workspaces"]["allDay"]["spans"][0]["primaryRecordId"],
        "day-yesterday"
    );
    assert_eq!(
        state["workspaces"]["picker"]["cards"][1]["metricText"],
        "今日 1 个事件，已录 1 分钟"
    );
    assert_eq!(state["trashRecords"][0]["id"], "trash");
    assert_eq!(
        state["undoTrash"],
        json!({"recordId":"trash","title":"trash"})
    );
    assert!(state["notice"].is_null());
    let notice = send(
        &mut rt,
        json!({"type":"create_note","title":"通知","text":"已保存"}),
    );
    assert_eq!(notice["notice"], "记录已保存");
    assert_eq!(
        snapshot_digest(state),
        "599199f100761637f24fd37aff852f2095b99fa61ee52aa2dba181e82fa5542f"
    );
    let _ = dispatch(
        &mut rt,
        json!({"type":"select_record","recordId":"missing"}),
        NOW,
    );
    let error_state = snapshot(&rt);
    assert!(error_state["error"].is_string());
    assert_eq!(
        snapshot_digest(error_state),
        "41ae5e7d468673c4b69f7da69c184ef515f7de1823394c050accc7acf9464064"
    );
}

#[test]
fn catalog_custody_and_latest_live_record_match_disk_and_detail_stays_fresh() {
    let dir = TempWorkspace::new("catalog");
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            for (id, file_id, created) in [
                ("saved", 11, NOW - 1),
                ("live-newest", 11, NOW),
                ("live-caption", 12, NOW),
            ] {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::Bean,
                    file_id,
                    created,
                    60_000,
                )?;
                w.append_transcript(id, "实时字幕", 0, 20, "fixture")?;
            }
            Ok(())
        })
        .unwrap();
    drop(store);
    fs::create_dir_all(dir.0.join("audio")).unwrap();
    fs::write(
        recording_assets::opus_path(&dir.0, "saved").unwrap(),
        OggOpus::mux_raw_frames(&opus_packet()),
    )
    .unwrap();
    let wav = recording_assets::audio_path(&dir.0, "live-caption").unwrap();
    fs::write(&wav, b"fixture").unwrap();
    let mut rt = runtime(&dir);
    catalog(&mut rt, [(11, 0), (12, 0), (13, 0)].into_iter());
    send(
        &mut rt,
        json!({"type":"select_record","recordId":"live-caption"}),
    );
    let state = snapshot(&rt);
    let files = state["device"]["files"].as_array().unwrap();
    assert_eq!(
        files[0],
        json!({"id":11,"title":"录音 11","durationMs":60000,"synced":true,"downloading":false,"recordId":"live-newest"})
    );
    assert_eq!(files[1]["synced"], false);
    assert!(files[1]["recordId"].is_null());
    assert_eq!(state["detail"]["audioPath"], wav.to_string_lossy().as_ref());
    fs::remove_file(&wav).unwrap();
    assert!(snapshot(&rt)["detail"]["audioPath"].is_null());

    rt.ingest_ble_chunk(&plain_head(13, WIRE_BYTES), NOW);
    assert_eq!(snapshot(&rt)["device"]["files"][2]["downloading"], true);
    rt.ingest_ble_chunk(&audio(8, 0, false, false), NOW);
    finish_offline(&mut rt, 13);
    let state = snapshot(&rt);
    let row = &state["device"]["files"][2];
    let id = row["recordId"].as_str().unwrap();
    for path in [
        recording_assets::audio_path(&dir.0, id),
        recording_assets::opus_path(&dir.0, id),
    ] {
        fs::remove_file(path.unwrap()).unwrap();
    }
    let state = snapshot(&rt);
    assert_eq!(state["device"]["files"][2]["synced"], true);
    assert_eq!(state["device"]["files"][2]["recordId"], id);
}

#[test]
#[ignore = "run in release mode with --ignored --nocapture"]
fn snapshot_json_benchmark() {
    let dir = TempWorkspace::new("benchmark");
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            for index in 0..200 {
                let id = format!("bench-{index:03}");
                let mode = match index % 10 {
                    0 | 1 => RecordMode::AllDay,
                    2 | 3 => RecordMode::Meeting,
                    _ => RecordMode::QuickNote,
                };
                w.insert_record(
                    id.clone(),
                    format!("Fixture {index}"),
                    RecordOrigin::Bean,
                    index % 100 + 1,
                    NOW + u64::from(index),
                    60_000,
                )?;
                w.set_record_mode(&id, mode)?;
                if mode == RecordMode::AllDay {
                    w.group_all_day(
                        &id,
                        AllDaySegment {
                            run_id: "benchmark-day".into(),
                            ordinal: u64::from(index) + 1,
                        },
                    )?;
                }
                for segment in 0..50 {
                    let text = format!(
                        "Fixture {index} segment {segment} records a decision and the next step."
                    );
                    let segment_id = w.append_transcript(
                        &id,
                        &text,
                        segment * 1_000,
                        (segment + 1) * 1_000,
                        "fixture",
                    )?;
                    if segment < if index < 100 { 3 } else { 2 } {
                        w.propose_item(
                            if segment % 2 == 0 {
                                ItemKind::Task
                            } else {
                                ItemKind::Memory
                            },
                            &text,
                            vec![SourceRef {
                                record_id: id.clone(),
                                segment_id,
                            }],
                        )?;
                    }
                }
            }
            Ok(())
        })
        .unwrap();
    drop(store);
    let mut rt = runtime(&dir);
    catalog(&mut rt, (1..101).map(|id| (id, 0)));
    let state = snapshot(&rt);
    assert_eq!(state["device"]["files"].as_array().unwrap().len(), 100);
    assert_eq!(state["records"].as_array().unwrap().len(), 200);
    assert_eq!(rt.workspace().items().len(), 500);
    assert_eq!(
        rt.workspace()
            .records()
            .values()
            .map(|r| r.aggregate.spine.len())
            .sum::<usize>(),
        10_000
    );
    for _ in 0..5 {
        black_box(rt.snapshot_json(NOW));
    }
    let mut samples: Vec<_> = (0..50)
        .map(|_| {
            let start = Instant::now();
            let json = black_box(rt.snapshot_json(NOW));
            let elapsed = start.elapsed().as_secs_f64() * 1_000.0;
            drop(json);
            elapsed
        })
        .collect();
    samples.sort_by(f64::total_cmp);
    println!(
        "snapshot_json iterations=50 median_ms={:.3} p95_ms={:.3}",
        (samples[24] + samples[25]) / 2.0,
        samples[47]
    );
}
