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
use koe_runtime::{credentials::IsolatedCredentials, KoeRuntime, LocalAsrEffect, RuntimeEnv, RecordQuery};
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

// Hash the canonical 83a8f11 snapshot after replacing its temporary audio path and verifying build metadata.
fn snapshot_digest(mut state: Value) -> String {
    assert!(state["capture"]["audioStorage"]["path"].is_string());
    state["capture"]["audioStorage"]["path"] = json!("<workspace>/audio");
    assert_eq!(
        state["appUpdate"]["currentVersion"],
        koe_engine::version::KOE_APP_VERSION
    );
    assert_eq!(
        state["appUpdate"]["currentBuild"],
        koe_engine::version::KOE_APP_BUILD
    );
    state["appUpdate"]["currentVersion"] = json!("2.7.1");
    state["appUpdate"]["currentBuild"] = json!("17");
    let dji = state.as_object_mut().unwrap().remove("dji").unwrap();
    let transmitters = (0..4).map(|slot| json!({
        "slot":slot,"connected":false,"batteryLevel":null,"charging":false,
        "internalRecording":false,"float32Recording":false,
        "micLedOff":false,"noiseCancellation":"off",
        "autoRecordMode":"off","lowBatteryAutoRecord":false,
        "recordingTimeRemainingTenths":null,"inputLevel":null
    })).collect::<Vec<_>>();
    assert_eq!(dji, json!({
        "connected":false,"productId":null,"deviceName":null,"firmwareVersion":null,
        "rxBatteryLevel":null,"rxCharging":false,
        "rxChannelMode":null,"rxSafetyTrack":false,
        "micLedOff":false,"noiseCancellation":"off",
        "audioReady":false,"statusHint":null,
        "autoImportEnabled":true,"autoStereoOnDualTx":true,"txQuickNoteSyncEnabled":true,"primaryTxSlot":1,
        "transmitters":transmitters,"volumes":[],"pendingOutbound":[]
    }));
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
    let opus = opus_packet();
    let cipher = encrypted.then(|| AesCtrStreamDecrypt::new(&FILE_KEY, &FILE_NONCE).unwrap());
    audio_frame(sub, sequence, [opus.as_slice()], cipher.as_ref(), mark)
}

fn audio_frame<'a>(
    sub: u8,
    start: u32,
    packets: impl IntoIterator<Item = &'a [u8]>,
    cipher: Option<&AesCtrStreamDecrypt>,
    mark: bool,
) -> Vec<u8> {
    let mut payload = Vec::new();
    for (offset, packet) in packets.into_iter().enumerate() {
        let sequence = start + offset as u32;
        payload.extend_from_slice(&sequence.to_le_bytes());
        payload.push(u8::from(mark));
        let mut opus = [0; OPUS_FRAME_BYTES];
        opus[..packet.len()].copy_from_slice(packet);
        if let Some(cipher) = cipher {
            cipher.decrypt_contiguous_in_place(&mut opus, sequence);
        }
        payload.extend_from_slice(&opus);
        payload.push(0);
    }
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
            rt.record(record_id).unwrap().aggregate.file_id,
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
        // A positive timer tick with no protocol change must also stay quiet.
        assert_eq!(positive_poll, second);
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
        state["recordWindow"],
        json!({
            "windowDays": 7,
            "loadedCount": 5,
            "totalLiveCount": 5,
            "hasMore": false,
            "oldestLoadedEpochSec": NOW - 86_400,
            "distinctProjects": ["交付"],
        })
    );
    assert_eq!(
        state["recordSearch"],
        json!({
            "query": "",
            "totalHits": 0,
            "hits": [],
        })
    );
    assert_eq!(
        state["inboxSync"],
        json!({
            "localAudioRetentionDays": 30,
            "enabled": false,
            "inboxDir": null,
            "pendingTransitCount": 0,
            "ingestedCount": 0,
            "exportedCount": 0,
            "outboxPendingFiles": [],
            "lastSyncedAtEpochSec": null,
            "lastError": null,
        })
    );
    assert_eq!(state["detail"]["structuredMinutes"]["overview"], "安排交付");
    let meeting = state["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "meeting")
        .unwrap();
    assert_eq!(meeting["summaryPreview"], "安排交付");
    let strip_post_v2_additions = |mut snap: Value, previous_digest: &str| -> Value {
        // Only the disconnected guidance changed. Preserve the historical snapshot comparison.
        assert_eq!(
            snap["device"]["statusDetail"],
            "未连接。请检查蓝牙，确认其他设备没有占用录音豆。"
        );
        snap["device"]["statusDetail"] = json!("将麦克风放入充电仓，短按下方按钮开启广播");
        let obj = snap.as_object_mut().unwrap();
        if let Some(detail) = obj.get_mut("detail").and_then(Value::as_object_mut) {
            detail.remove("structuredMinutes");
        }
        for row in obj["records"].as_array_mut().unwrap() {
            row.as_object_mut().unwrap().remove("summaryPreview");
        }
        let provider = obj["provider"].as_object_mut().unwrap();
        assert_eq!(provider.remove("doubaoConfigured"), Some(json!(false)));
        assert_eq!(
            provider.remove("doubaoCredentialState"),
            Some(json!("missing"))
        );
        let catalog = provider["catalog"].as_object_mut().unwrap();
        let models = catalog.remove("doubaoAsrModels").unwrap();
        assert_eq!(
            models[0]["id"],
            catalog.remove("defaultDoubaoAsrModel").unwrap()
        );
        assert_eq!(models[0]["id"], "volc.seedasr.sauc.duration");
        assert_eq!(models[0]["path"], "/api/v3/sauc/bigmodel_nostream");
        assert_eq!(models[0]["isRealtime"], false);
        assert_eq!(models[1]["id"], "volc.bigasr.auc_turbo");
        assert_eq!(models[1]["path"], "/api/v3/auc/bigmodel/recognize/flash");
        assert_eq!(
            catalog.remove("defaultDoubaoAsrEndpoint").unwrap(),
            koe_engine::product::DEFAULT_DOUBAO_ASR_URL
        );
        assert_eq!(snapshot_digest(snap.clone()), previous_digest);
        let obj = snap.as_object_mut().unwrap();
        obj.remove("recordWindow");
        obj.remove("recordSearch");
        obj.remove("inboxSync");
        if let Some(picker) = obj
            .get_mut("workspaces")
            .and_then(|w| w.get_mut("picker"))
            .and_then(Value::as_object_mut)
        {
            picker.remove("primaryHardwareKind");
            picker.remove("primaryHardwareTitle");
            picker.remove("primaryHardwareBadge");
            picker.remove("secondaryDjiReady");
            picker.insert("showBeanControls".into(), json!(false));
            picker.insert(
                "guidanceText".into(),
                json!("插入 DJI 接收器实时收音，或插入充电仓导入离线录音"),
            );
        }
        if let Some(all_day) = obj
            .get_mut("workspaces")
            .and_then(|w| w.get_mut("allDay"))
            .and_then(Value::as_object_mut)
        {
            all_day.remove("canGenerateDailyRollup");
            all_day.remove("dailyRollupGenerating");
            if let Some(spans) = all_day.get_mut("spans").and_then(Value::as_array_mut) {
                for span in spans {
                    if let Some(span_obj) = span.as_object_mut() {
                        span_obj.remove("slices");
                    }
                }
            }
            if let Some(review) = all_day
                .get_mut("dailyReview")
                .and_then(Value::as_object_mut)
            {
                review.remove("highlightItems");
                review.remove("mode");
                review.remove("isStale");
                review.remove("statusNote");
            }
        }
        if let Some(lifecycle) = obj.get_mut("lifecycle").and_then(Value::as_object_mut) {
            lifecycle.remove("windowRequestSeq");
            lifecycle.remove("windowRequestAction");
        }
        snap
    };
    assert_eq!(state["lifecycle"]["windowRequestSeq"], 0);
    assert!(state["lifecycle"]["windowRequestAction"].is_null());
    assert_eq!(state["workspaces"]["allDay"]["canGenerateDailyRollup"], true);
    assert_eq!(state["workspaces"]["allDay"]["dailyRollupGenerating"], false);
    assert_eq!(
        state["workspaces"]["allDay"]["spans"][0]["slices"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(state["workspaces"]["picker"]["primaryHardwareKind"], "system");
    assert_eq!(
        state["workspaces"]["picker"]["primaryHardwareTitle"],
        "系统默认麦克风"
    );
    assert_eq!(state["workspaces"]["picker"]["secondaryDjiReady"], false);
    assert_eq!(
        snapshot_digest(strip_post_v2_additions(
            state.clone(),
            "d568c8acca702ef03f2fd7d44b4ae6fbcf32db2d156c1b490f085c1d3f6b321a",
        )),
        "66d6c268cdafaff98a75a166769f416c6e90478438f8e1792d4adcf6c41e8c35"
    );
    let digest_initial = snapshot_digest(state);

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
        snapshot_digest(strip_post_v2_additions(
            state.clone(),
            "5c5d76b39acb7a183cd4e5933abe1f34b557da56221660d9bcc5d5ccd0988788",
        )),
        "36df42e0819bc75e395297318ea2a386ceb03bbee169cafb8ecdf761393a9208"
    );
    let digest_after_trash = snapshot_digest(state);
    let _ = dispatch(
        &mut rt,
        json!({"type":"select_record","recordId":"missing"}),
        NOW,
    );
    let error_state = snapshot(&rt);
    assert!(error_state["error"].is_string());
    assert_eq!(
        snapshot_digest(strip_post_v2_additions(
            error_state.clone(),
            "9cf132b22d2e2b7cc1d1598ef856b8a10b70af8463142e0b537b6fe19f43ff84",
        )),
        "4b57bd4dba26d41572e5c83b603c381100377c0c19f44c4493c9fe6fd588c8fa"
    );
    let digest_error = snapshot_digest(error_state);

    let digest_mismatches: Vec<String> = [
        (
            "initial",
            digest_initial.as_str(),
            "1302191b20e430bd1eae05b6c9afdf26e0f7a06f0ca5d87b0bd88d1bc735cbf6",
        ),
        (
            "after_trash",
            digest_after_trash.as_str(),
            "05a38098a3b232a7a717b035a472ab41ac1dbe90f341e55a9c8e18d9a3df90c3",
        ),
        (
            "error_state",
            digest_error.as_str(),
            "80e2908222f43fd52e705c43d4886a7b145a7acfd912ddfb5f85c8b2a6eb88f8",
        ),
    ]
    .into_iter()
    .filter(|(_, actual, expected)| actual != expected)
    .map(|(label, actual, expected)| format!("{label}: actual={actual} expected={expected}"))
    .collect();
    assert!(
        digest_mismatches.is_empty(),
        "snapshot digests drifted:\n{}",
        digest_mismatches.join("\n")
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
    catalog(&mut rt, [(11, NOW as u32), (12, NOW as u32), (13, NOW as u32)].into_iter());
    send(
        &mut rt,
        json!({"type":"select_record","recordId":"live-caption"}),
    );
    let state = snapshot(&rt);
    let files = state["device"]["files"].as_array().unwrap();
    assert_eq!(
        files[0],
        json!({"id":11,"title":"录音 11","durationMs":60000,"synced":true,"downloading":false,"queued":false,"recordId":"live-newest"})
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

#[cfg(unix)]
#[test]
fn catalog_audio_inventory_preserves_file_and_live_custody_semantics() {
    use std::os::unix::fs::symlink;

    let dir = TempWorkspace::new("catalog-inventory");
    let mut store = ProductStore::open(&dir.0).unwrap();
    let cases = [
        ("opus", 60_000, false, true),
        ("wav", 60_000, false, true),
        ("bad-id", 60_000, false, false),
        ("fake", 60_000, false, false),
        ("linked", 60_000, false, true),
        ("dangling", 60_000, false, false),
        ("live-caption", 60_000, true, false),
        ("live-empty", 60_000, false, true),
        ("live-short", 30_000, false, false),
        ("zero", 0, false, false),
        ("live-opus", 60_000, true, true),
        ("both", 60_000, false, true),
    ];
    store
        .transact(|w| {
            for (i, (id, duration, caption, _)) in cases.iter().enumerate() {
                w.insert_record(
                    (*id).into(),
                    (*id).into(),
                    RecordOrigin::Bean,
                    i as u32 + 1,
                    NOW,
                    *duration,
                )?;
                if *caption {
                    w.append_transcript(id, "caption", 0, 20, "fixture")?;
                }
            }
            Ok(())
        })
        .unwrap();
    drop(store);
    let audio = dir.0.join("audio");
    let mut rt = runtime(&dir);
    catalog(&mut rt, (1..cases.len() as u32 + 1).map(|id| (id, NOW as u32)));
    let synced = || {
        snapshot(&rt)["device"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["synced"].as_bool().unwrap())
            .collect::<Vec<_>>()
    };
    let empty = vec![false; cases.len()];
    if audio.is_dir() {
        fs::remove_dir(&audio).unwrap();
    }
    assert_eq!(synced(), empty);
    fs::create_dir(&audio).unwrap();
    assert_eq!(synced(), empty);

    for name in [
        "opus.opus",
        "wav.wav",
        "bad_id.opus",
        "live-caption.wav",
        "live-empty.wav",
        "live-short.opus",
        "zero.opus",
        "live-opus.opus",
        "live-opus.wav",
        "both.opus",
        "both.wav",
    ] {
        fs::write(audio.join(name), b"fixture").unwrap();
    }
    fs::create_dir(audio.join("fake.opus")).unwrap();
    symlink("opus.opus", audio.join("linked.opus")).unwrap();
    symlink("missing", audio.join("dangling.wav")).unwrap();
    let mut expected: Vec<_> = cases.iter().map(|(_, _, _, expected)| *expected).collect();
    assert_eq!(synced(), expected);

    // New arrivals and removals must be visible even without a workspace revision change.
    let revision = rt.store_state().revision;
    fs::remove_file(audio.join("opus.opus")).unwrap();
    fs::remove_file(audio.join("live-opus.opus")).unwrap();
    fs::remove_file(audio.join("both.opus")).unwrap();
    fs::write(audio.join("missing"), b"fixture").unwrap();
    expected[0] = false;
    expected[4] = false;
    expected[5] = true;
    expected[10] = false;
    assert_eq!(synced(), expected);
    assert_eq!(rt.store_state().revision, revision);

    // A searchable but unreadable directory still permits direct file checks.
    use std::os::unix::fs::PermissionsExt;
    let permissions = fs::metadata(&audio).unwrap().permissions();
    fs::set_permissions(&audio, fs::Permissions::from_mode(0o111)).unwrap();
    let fallback = synced();
    fs::set_permissions(&audio, permissions).unwrap();
    assert_eq!(fallback, expected);

    // read_dir's NotADirectory error must also preserve the old is_file behavior.
    fs::remove_dir_all(&audio).unwrap();
    fs::write(&audio, b"not a directory").unwrap();
    assert_eq!(synced(), empty);
}

#[test]
fn snapshot_fragments_follow_runtime_selection_and_trash_time_without_revision_change() {
    let dir = TempWorkspace::new("fragment-keys");
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            for id in ["note-a", "note-b", "trash"] {
                w.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, NOW, 20)?;
                w.set_record_mode(id, RecordMode::QuickNote)?;
                w.append_transcript(id, id, 0, 20, "fixture")?;
            }
            w.trash_record("trash", (NOW - 3_600) * 1_000)?;
            Ok(())
        })
        .unwrap();
    drop(store);
    let mut rt = runtime(&dir);
    let revision = rt.store_state().revision;
    let first = snapshot(&rt);
    assert_eq!(first["trashRecords"][0]["remainingDays"], 30);
    assert_eq!(first["workspaces"]["quickNote"]["selectedRecordId"], "note-b");
    let selected = send(
        &mut rt,
        json!({"type":"select_quick_note_record","recordId":"note-a"}),
    );
    assert_eq!(selected["workspaces"]["quickNote"]["selectedRecordId"], "note-a");
    assert_eq!(rt.store_state().revision, revision);
    let before_threshold = NOW + 82_799;
    let after_threshold = before_threshold + 1;
    let before: Value = serde_json::from_str(&rt.snapshot_json(before_threshold)).unwrap();
    let after: Value = serde_json::from_str(&rt.snapshot_json(after_threshold)).unwrap();
    assert_eq!(before["trashRecords"][0]["remainingDays"], 30);
    assert_eq!(after["trashRecords"][0]["remainingDays"], 29);
    assert_eq!(before["workspaces"], after["workspaces"]);
    assert_eq!(rt.store_state().revision, revision);
    let next_day: Value = serde_json::from_str(&rt.snapshot_json(NOW + 86_400)).unwrap();
    assert_ne!(
        next_day["workspaces"]["allDay"]["selectedDate"],
        after["workspaces"]["allDay"]["selectedDate"]
    );
}

#[test]
#[ignore = "run in release mode with --ignored --nocapture"]
fn snapshot_json_benchmark() {
    let dir = TempWorkspace::new("benchmark");
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            for index in 0..2_500 {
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
                    NOW.saturating_sub(u64::from(2_499 - index).saturating_mul(3_600)),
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
                for segment in 0..40 {
                    let text = if index == 0 && segment == 0 {
                        "Fixture 0 segment 0 季度预算复盘与架构规划 records a decision and the next step."
                            .to_owned()
                    } else {
                        format!(
                            "Fixture {index} segment {segment} records a decision and the next step."
                        )
                    };
                    let segment_id = w.append_transcript(
                        &id,
                        &text,
                        segment * 1_000,
                        (segment + 1) * 1_000,
                        "fixture",
                    )?;
                    if index < 500 && segment < 2 {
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
    assert_eq!(state["recordWindow"]["windowDays"], 7);
    assert_eq!(state["recordWindow"]["totalLiveCount"], 2_500);
    assert_eq!(state["recordWindow"]["hasMore"], true);
    let windowed_loaded = state["records"].as_array().unwrap().len();
    assert_eq!(state["recordWindow"]["loadedCount"], windowed_loaded);
    assert!(
        (20..2_500).contains(&windowed_loaded),
        "expected default 7-day window to shrink payload, got {windowed_loaded}"
    );
    let windowed_bytes = rt.snapshot_json(NOW).len();
    assert_eq!(rt.store_state().items.len(), 1_000);
    assert_eq!(
        rt.query_records(RecordQuery::All).into_iter()
            .map(|r| r.aggregate.spine.len())
            .sum::<usize>(),
        100_000
    );
    let audio = dir.0.join("audio");
    fs::create_dir_all(&audio).unwrap();
    let revision = rt.store_state().revision;
    for directory in ["empty", "partial"] {
        if directory == "partial" {
            for index in (0..2_500).filter(|index| index % 100 < 30) {
                fs::write(audio.join(format!("bench-{index:03}.opus")), b"fixture").unwrap();
            }
        }
        let state = snapshot(&rt);
        assert_eq!(
            state["device"]["files"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|file| file["synced"] == true)
                .count(),
            if directory == "empty" { 0 } else { 24 }
        );
        let mut samples = Vec::new();
        let mut navigation = Vec::new();
        let mut sizes = Vec::new();
        for round in 0..55 {
            let section = if round % 2 == 0 { "tasks" } else { "memory" };
            let cmd = json!({"type":"navigate","section":section}).to_string();
            let start = Instant::now();
            let response = black_box(rt.dispatch_json(&cmd, NOW));
            let navigation_ms = start.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(rt.store_state().revision, revision);
            let start = Instant::now();
            let snapshot = black_box(rt.snapshot_json(NOW));
            let snapshot_ms = start.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(response, snapshot);
            if round >= 5 {
                samples.push(snapshot_ms);
                navigation.push(navigation_ms);
                sizes.push(snapshot.len());
            }
        }
        for (label, samples) in [
            ("snapshot_json", &mut samples),
            ("navigate", &mut navigation),
        ] {
            samples.sort_by(f64::total_cmp);
            println!(
                "{label} audio={directory} window_days=7 loaded={windowed_loaded} total=2500 segments=100000 items=1000 iterations=50 median_ms={:.3} p95_ms={:.3} min_ms={:.3} max_ms={:.3} bytes={}..{}",
                (samples[24] + samples[25]) / 2.0,
                samples[47],
                samples[0],
                samples[49],
                sizes.iter().min().unwrap(),
                sizes.iter().max().unwrap()
            );
        }
    }

    let search_cmd = json!({"type":"search_records","query":"预算复盘","limit":40}).to_string();
    let clear_cmd = json!({"type":"search_records","query":""}).to_string();
    let mut search_samples = Vec::new();
    for round in 0..25 {
        let _ = rt.dispatch_json(&clear_cmd, NOW);
        let start = Instant::now();
        let search_raw = black_box(rt.dispatch_json(&search_cmd, NOW));
        let elapsed_ms = start.elapsed().as_secs_f64() * 1_000.0;
        let search_state: Value = serde_json::from_str(&search_raw).unwrap();
        assert!(search_state["error"].is_null());
        assert_eq!(search_state["recordSearch"]["totalHits"], 1);
        assert_eq!(search_state["recordSearch"]["hits"][0]["record"]["id"], "bench-000");
        assert_eq!(search_state["recordSearch"]["hits"][0]["matchedSegmentId"], "S1");
        if round >= 5 {
            search_samples.push(elapsed_ms);
        }
    }
    search_samples.sort_by(f64::total_cmp);
    let search_median_ms = (search_samples[9] + search_samples[10]) / 2.0;
    let search_p95_ms = search_samples[18];
    println!(
        "search_records_old_hit total=2500 segments=100000 iterations=20 median_ms={search_median_ms:.3} p95_ms={search_p95_ms:.3} min_ms={:.3} max_ms={:.3}",
        search_samples[0],
        search_samples[19]
    );
    assert!(
        search_median_ms < 5.0,
        "expected FTS5 SearchRecords median < 5 ms, got {search_median_ms:.3} ms"
    );

    let mixed_cmd =
        json!({"type":"search_records","query":"预算复盘 decision","limit":40}).to_string();
    let mut mixed_samples = Vec::new();
    for round in 0..25 {
        let _ = rt.dispatch_json(&clear_cmd, NOW);
        let start = Instant::now();
        let search_raw = black_box(rt.dispatch_json(&mixed_cmd, NOW));
        let elapsed_ms = start.elapsed().as_secs_f64() * 1_000.0;
        let search_state: Value = serde_json::from_str(&search_raw).unwrap();
        assert!(search_state["error"].is_null());
        assert_eq!(search_state["recordSearch"]["hits"][0]["record"]["id"], "bench-000");
        assert_eq!(search_state["recordSearch"]["hits"][0]["matchedSegmentId"], "S1");
        if round >= 5 {
            mixed_samples.push(elapsed_ms);
        }
    }
    mixed_samples.sort_by(f64::total_cmp);
    let mixed_median_ms = (mixed_samples[9] + mixed_samples[10]) / 2.0;
    let mixed_p95_ms = mixed_samples[18];
    println!(
        "search_records_mixed_broad total=2500 segments=100000 iterations=20 median_ms={mixed_median_ms:.3} p95_ms={mixed_p95_ms:.3} min_ms={:.3} max_ms={:.3}",
        mixed_samples[0],
        mixed_samples[19]
    );
    assert!(
        mixed_median_ms < 5.0,
        "expected mixed broad SearchRecords median < 5 ms, got {mixed_median_ms:.3} ms"
    );
    let _ = rt.dispatch_json(&clear_cmd, NOW);

    let expanded = send(&mut rt, json!({"type":"set_record_window","windowDays":null}));
    assert!(expanded["recordWindow"]["windowDays"].is_null());
    assert_eq!(expanded["recordWindow"]["loadedCount"], 2_500);
    assert_eq!(expanded["recordWindow"]["totalLiveCount"], 2_500);
    assert_eq!(expanded["recordWindow"]["hasMore"], false);
    assert_eq!(expanded["records"].as_array().unwrap().len(), 2_500);
    let expanded_bytes = rt.snapshot_json(NOW).len();
    println!(
        "record_window_payload windowed_loaded={windowed_loaded} windowed_bytes={windowed_bytes} expanded_loaded=2500 expanded_bytes={expanded_bytes} ratio={:.2}x",
        expanded_bytes as f64 / windowed_bytes as f64
    );
    assert!(expanded_bytes > windowed_bytes);
}

#[test]
fn host_timer_cadence_preserves_compact_realtime_replay() {
    const FILE: u32 = 910;
    let live = TempWorkspace::new("timer-cadence");
    let mut rt = runtime(&live);
    let key = connect_deterministic_bean(&mut rt, "timer-cadence", NOW);
    send(&mut rt, json!({"type":"device_start"}));
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(
        &build_file_head_rx(&key, FILE, 0, &FILE_KEY, &FILE_NONCE),
        NOW,
    );
    for tick in 0..1100 {
        let now = NOW + u64::from(tick / 4);
        for sequence in tick * 12..(tick + 1) * 12 {
            rt.ingest_ble_chunk(&audio(0x12, sequence, false, true), now);
        }
        rt.poll_timers(250, now);
    }
    let now = NOW + 275;
    rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x0a, &FILE.to_le_bytes()), now);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
    let bundle = rt.export_diagnostics_bundle(now);
    let replay = TempWorkspace::new("timer-cadence-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    println!("host cadence entries={} dropped={} live_generation={} replay_generation={} replay_records={}",
        bundle.flight_recorder.entries.len(), bundle.flight_recorder.dropped_count,
        rt.generation(), report.final_generation, report.snapshot_summary.record_count);
    assert_eq!(bundle.flight_recorder.dropped_count, 0);
    assert!(report.warnings.is_empty());
    assert_eq!(report.final_generation, rt.generation());
    assert_eq!(report.snapshot_summary.record_count, 1);
}

fn start_vad_bean(workspace: &TempWorkspace, file_id: u32) -> (KoeRuntime, AesCtrStreamDecrypt) {
    let mut rt = runtime(workspace);
    let key = connect_deterministic_bean(&mut rt, "vad-live", NOW);
    send(&mut rt, json!({"type":"start_all_day","source":"bean"}));
    rt.ingest_ble_chunk(&build_rx_frame(0x1a, 6, &file_id.to_le_bytes()), NOW);
    rt.ingest_ble_chunk(
        &build_file_head_rx(&key, file_id, u32::MAX, &FILE_KEY, &FILE_NONCE),
        NOW,
    );
    (
        rt,
        AesCtrStreamDecrypt::new(&FILE_KEY, &FILE_NONCE).unwrap(),
    )
}

#[test]
fn all_day_bean_silence_checkpoint_replays_in_single_and_coalesced_notifications() {
    const FILE: u32 = 911;
    let mut reports = Vec::new();
    for coalesced in [false, true] {
        let live = TempWorkspace::new("vad-live");
        let (mut rt, cipher) = start_vad_bean(&live, FILE);
        let voice = REAL_OPUS_20MS_440HZ_PACKET.as_slice();
        let silence = [0xf8, 0xff, 0xfe];
        let frame = |start, count, packet| {
            audio_frame(
                8,
                start,
                std::iter::repeat_n(packet, count),
                Some(&cipher),
                false,
            )
        };
        for sequence in (0..6500).step_by(50) {
            rt.ingest_ble_chunk(&frame(sequence, 50, voice), NOW);
        }
        if coalesced {
            // The cut falls inside the first frame. Replay must retain the second
            // frame in the same host notification and rebase its samples.
            let tail = [frame(6500, 125, &silence), frame(6625, 35, &silence)].concat();
            rt.ingest_ble_chunk(&tail, NOW);
        } else {
            for sequence in 6500..6660 {
                rt.ingest_ble_chunk(&frame(sequence, 1, &silence), NOW);
            }
        }
        send(&mut rt, json!({"type":"stop_all_day"}));
        finish_offline(&mut rt, FILE);
        assert_eq!(rt.query_records(RecordQuery::All).len(), 2);
        let durations = |rt: &KoeRuntime| {
            rt.query_records(RecordQuery::All).into_iter()
                .map(|record| {
                    (
                        record.all_day.as_ref().unwrap().ordinal,
                        record.aggregate.duration_ms,
                    )
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let bundle = rt.export_diagnostics_bundle(NOW);
        assert_eq!(bundle.flight_recorder.dropped_count, 0);
        let replay = TempWorkspace::new("vad-replay");
        let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
        println!(
            "VAD coalesced={coalesced} recorded={} replay={} records={}/{}",
            rt.generation(),
            report.final_generation,
            rt.query_records(RecordQuery::All).len(),
            report.snapshot_summary.record_count
        );
        let replayed = runtime(&replay);
        reports.push((
            coalesced,
            rt.generation(),
            report,
            durations(&rt),
            durations(&replayed),
            bundle,
        ));
    }
    for (coalesced, generation, report, expected, actual, bundle) in reports {
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.final_generation, generation);
        assert_eq!(report.snapshot_summary.record_count, 2);
        assert_eq!(actual, expected);
        let value = serde_json::to_value(&bundle).unwrap();
        assert_valid_redacted_checkpoint(&value);
        let mut malformed = value.clone();
        first_checkpoint(&mut malformed)["prefix_slices"] = json!(1);
        let invalid = serde_json::from_value(malformed).unwrap();
        let rejected = TempWorkspace::new("vad-preflight-rejected");
        assert!(KoeRuntime::replay_bundle(&rejected.0, &invalid)
            .unwrap_err()
            .contains("封段边界"));
        assert_eq!(fs::read_dir(&rejected.0).unwrap().count(), 0);
        if coalesced {
            // A valid segment length cannot cut back into a preceding audio frame.
            let mut wrong_frame = value;
            first_checkpoint(&mut wrong_frame)["prefix_slices"] = json!(6000);
            let invalid = serde_json::from_value(wrong_frame.clone()).unwrap();
            let rejected = TempWorkspace::new("vad-frame-rejected");
            assert!(KoeRuntime::replay_bundle(&rejected.0, &invalid)
                .unwrap_err()
                .contains("通知边界不一致"));

            wrong_frame["flightRecorder"]["droppedCount"] = json!(1);
            let invalid = serde_json::from_value(wrong_frame.clone()).unwrap();
            let rejected = TempWorkspace::new("vad-truncated-frame-rejected");
            assert!(KoeRuntime::replay_bundle(&rejected.0, &invalid)
                .unwrap_err()
                .contains("通知边界不一致"));

            // A genuinely missing start command leaves no All-Day stream to validate.
            wrong_frame["flightRecorder"]["entries"]
                .as_array_mut()
                .unwrap()
                .retain(|entry| entry["input"]["command"]["type"] != "start_all_day");
            let truncated = serde_json::from_value(wrong_frame).unwrap();
            let replay = TempWorkspace::new("vad-truncated-no-context");
            let report = KoeRuntime::replay_bundle(&replay.0, &truncated).unwrap();
            assert!(report.truncated);
        }
    }
}

fn first_checkpoint(bundle: &mut Value) -> &mut Value {
    &mut bundle["flightRecorder"]["entries"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .map(|entry| &mut entry["input"])
        .find(|input| input["all_day_checkpoints"].is_array())
        .unwrap()["all_day_checkpoints"][0]
}

fn assert_valid_redacted_checkpoint(bundle: &Value) {
    let mut checkpoint_count = 0;
    for entry in bundle["flightRecorder"]["entries"].as_array().unwrap() {
        let input = &entry["input"];
        assert_ne!(input["kind"], "ingest_ble_chunk");
        if let Some(checkpoints) = input["all_day_checkpoints"].as_array() {
            checkpoint_count += checkpoints.len();
            for cut in checkpoints {
                assert_eq!(cut.as_object().unwrap().len(), 3);
                assert_eq!(cut["file_id"], 911);
                assert!(
                    cut["wire_end"].as_u64().unwrap() >= cut["prefix_slices"].as_u64().unwrap()
                );
            }
        }
        for frame in input["frames"].as_array().into_iter().flatten() {
            if frame["payload"]["type"] == "audio" {
                assert!(frame["payload"]["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|slice| {
                        let pair = slice.as_array().unwrap();
                        pair.len() == 2 && pair[0].is_u64() && pair[1] == 0
                    }));
            }
        }
    }
    assert_eq!(checkpoint_count, 1, "one public segment boundary");
}

#[test]
fn legacy_v1_bundle_preserves_per_notification_generation() {
    let live = TempWorkspace::new("legacy-generation");
    let mut rt = runtime(&live);
    connect_deterministic_bean(&mut rt, "legacy-generation", NOW);
    catalog(&mut rt, [(901, NOW as u32)].into_iter());
    rt.ingest_ble_chunk(&plain_head(901, 3_000 * WIRE_BYTES), NOW);
    assert_eq!(rt.generation(), 8);
    for sequence in 0..2 {
        rt.ingest_ble_chunk(&audio(8, sequence, false, false), NOW);
    }
    let mut v1 = serde_json::to_value(rt.export_diagnostics_bundle(NOW)).unwrap();
    assert_eq!(v1["bundleVersion"], 1);
    v1.as_object_mut().unwrap().remove("bleGenerationPolicy");
    // The legacy per-notification policy charged both audio notifications,
    // and compaction retained their original [1] layout and final generation.
    v1["doctor"]["generation"] = json!(10);
    let run = v1["flightRecorder"]["entries"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap();
    assert_eq!(run["input"]["kind"], "ble_audio_run");
    assert_eq!(run["input"]["count"], 2);
    run["generationAfter"] = json!(10);
    let old = serde_json::from_str(&v1.to_string()).unwrap();
    let replay = TempWorkspace::new("legacy-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &old).unwrap();
    assert_eq!(report.final_generation, 10);
    assert!(report.warnings.is_empty());
}

#[test]
fn cloud_interim_publishes_on_a_same_bucket_ble_notification() {
    use std::{io::ErrorKind, net::TcpListener, sync::mpsc, thread, time::Duration};
    use tokio_tungstenite::tungstenite::{accept, Message};
    const TEXT: &str = "interim from websocket";
    const WAIT: Duration = Duration::from_secs(5);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let (ready, delivered) = mpsc::channel();
    let (finished, stop) = mpsc::channel();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + WAIT;
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(error) => panic!("fixture accept failed: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        let mut ws = accept(stream).unwrap();
        let run: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        let task_id = run["header"]["task_id"].as_str().unwrap();
        let msg = |v: Value| Message::Text(v.to_string().into());
        ws.send(msg(
            json!({"header":{"event":"task-started","task_id":task_id},"payload":{}}),
        ))
        .unwrap();
        assert!(matches!(ws.read().unwrap(), Message::Binary(_)));
        ws.send(msg(
            json!({"header":{"event":"result-generated","task_id":task_id},
            "payload":{"output":{"sentence":{"sentence_id":1,"sentence_end":false,
                "begin_time":0,"end_time":20,"text":TEXT}}}}),
        ))
        .unwrap();
        ws.send(Message::Ping(vec![42].into())).unwrap();
        // The receive loop queues Interim before reading the Ping and flushing this Pong.
        assert_eq!(ws.read().unwrap(), Message::Pong(vec![42].into()));
        ready.send(()).unwrap();
        let _ = stop.recv_timeout(WAIT);
    });
    let live = TempWorkspace::new("cloud-interim");
    let mut rt = runtime(&live);
    let key = connect_deterministic_bean(&mut rt, "cloud-interim", NOW);
    send(&mut rt, json!({"type":"configure_speech","engine":"cloud"}));
    send(
        &mut rt,
        json!({"type":"set_meeting_audio_policy","policy":"cloud_allowed"}),
    );
    send(
        &mut rt,
        json!({"type":"configure_provider","apiKey":"fixture","model":"fixture","asrEndpoint":endpoint}),
    );
    send(&mut rt, json!({"type":"device_start"}));
    rt.ingest_ble_chunk(
        &build_file_head_rx(&key, 912, 0, &FILE_KEY, &FILE_NONCE),
        NOW,
    );
    rt.ingest_ble_chunk(&audio(0x12, 0, false, true), NOW);
    delivered.recv_timeout(WAIT).unwrap();
    let before = rt.generation();
    let revision = rt.store_state().revision;
    rt.ingest_ble_chunk(&audio(0x12, 1, false, true), NOW);
    let state = snapshot(&rt);
    finished.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(state["liveCaption"]["text"], TEXT);
    assert_eq!(rt.store_state().revision, revision);
    assert_eq!(rt.generation(), before + 1);
}

#[test]
fn offline_size_underreport_reaches_one_hundred_percent_only_once() {
    let live = TempWorkspace::new("underreported");
    let mut rt = runtime(&live);
    rt.ingest_ble_chunk(&plain_head(913, WIRE_BYTES), NOW);
    let before = rt.generation();
    rt.ingest_ble_chunk(&audio(8, 0, false, false), NOW);
    assert_eq!(rt.generation(), before + 1);
    assert_eq!(snapshot(&rt)["device"]["progress"], 1.0);
    for sequence in 1..200 {
        rt.ingest_ble_chunk(&audio(8, sequence, false, false), NOW);
    }
    assert_eq!(snapshot(&rt)["device"]["liveBytes"], 200 * WIRE_BYTES);
    assert_eq!(
        rt.generation(),
        before + 1,
        "only the first arrival publishes 100%"
    );
    let before_done = rt.generation();
    finish_offline(&mut rt, 913);
    assert_eq!(rt.generation(), before_done + 1);
}

#[test]
fn playback_day_rollover_does_not_republish_sub_bucket_progress() {
    let live = TempWorkspace::new("playback-rollover");
    let mut rt = runtime(&live);
    let before_midnight = NOW - 1;
    rt.ingest_ble_chunk(&plain_head(914, 3_000 * WIRE_BYTES), before_midnight);
    rt.ingest_ble_chunk(&audio(8, 0, false, false), before_midnight);
    let first = rt.generation();
    rt.ingest_ble_chunk(&audio(8, 1, false, false), before_midnight);
    assert_eq!(rt.generation(), first);
    let receipt = rt.report_playback_progress("", 0, 0, false, before_midnight, NOW);
    assert!(receipt.needs_full_snapshot);
    assert_eq!(receipt.generation, first + 1);
    rt.poll_timers(1, NOW);
    assert_eq!(rt.generation(), receipt.generation);
}

#[test]
fn snapshot_preserves_item_multiplicity_independent_minutes_and_trashed_bean_custody() {
    let dir = TempWorkspace::new("schema-edges");
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            w.insert_record("note".into(), "Note".into(), RecordOrigin::Note, 0, NOW, 0)?;
            w.set_record_mode("note", RecordMode::QuickNote)?;
            let first = w.append_transcript("note", "first reference", 0, 20, "fixture")?;
            let second = w.append_transcript("note", "second reference", 20, 40, "fixture")?;
            w.propose_item(
                ItemKind::Task,
                "one item with two references",
                vec![
                    SourceRef {
                        record_id: "note".into(),
                        segment_id: first,
                    },
                    SourceRef {
                        record_id: "note".into(),
                        segment_id: second,
                    },
                ],
            )?;
            for (id, overview) in [
                ("detail-meeting", "detail overview"),
                ("selected-meeting", "meeting overview"),
            ] {
                w.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, NOW, 80)?;
                w.set_record_mode(id, RecordMode::Meeting)?;
                w.append_transcript(id, overview, 0, 80, "fixture")?;
                let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
                let minutes = parse_meeting_minutes_json(
                    &json!({"schemaVersion":2,"title":id,"overview":overview,
                    "topics":[{"text":"Review","summary":overview,"sources":["S1"]}],
                    "decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]})
                    .to_string(),
                    &w.record(id).unwrap().aggregate.spine,
                )
                .unwrap();
                w.complete_summary(&key, minutes)?;
            }
            w.insert_record(
                "trashed-bean".into(),
                "Trashed".into(),
                RecordOrigin::Bean,
                915,
                NOW,
                20,
            )?;
            w.trash_record("trashed-bean", NOW * 1_000)?;
            Ok(())
        })
        .unwrap();
    drop(store);
    fs::create_dir_all(dir.0.join("audio")).unwrap();
    fs::write(
        recording_assets::opus_path(&dir.0, "trashed-bean").unwrap(),
        OggOpus::mux_raw_frames(&opus_packet()),
    )
    .unwrap();

    let mut rt = runtime(&dir);
    catalog(&mut rt, [(915, 0)].into_iter());
    send(
        &mut rt,
        json!({"type":"select_record","recordId":"detail-meeting"}),
    );
    send(
        &mut rt,
        json!({"type":"select_live_minutes_record","recordId":"selected-meeting"}),
    );
    let state = snapshot(&rt);
    let steps = state["workspaces"]["quickNote"]["cards"][0]["nextSteps"]
        .as_array()
        .unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["sources"][0]["segmentId"], "S1");
    assert_eq!(steps[0]["sources"][1]["segmentId"], "S2");
    assert_eq!(steps[0]["sources"].as_array().unwrap().len(), 2);
    assert_eq!(state["detail"]["summary"][0]["text"], "detail overview");
    let meeting = &state["workspaces"]["liveMinutes"];
    assert_eq!(meeting["selectedRecordId"], "selected-meeting");
    assert_eq!(meeting["liveSections"][0]["text"], "meeting overview");
    assert_eq!(meeting["liveSections"], meeting["finalSections"]);
    assert_eq!(state["trashRecords"][0]["id"], "trashed-bean");
    assert_eq!(
        state["device"]["files"][0],
        json!({"id":915,"title":"录音 915",
        "durationMs":60_000,"synced":true,"downloading":false,"queued":false,"recordId":null})
    );
}

#[test]
fn all_day_bean_checkpoint_survives_initial_save_failure_and_replays() {
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};

    const FILE: u32 = 911;
    let live = TempWorkspace::new("vad-save-retry");
    let (mut rt, cipher) = start_vad_bean(&live, FILE);
    let frame = |start, count, packet| {
        audio_frame(
            8,
            start,
            std::iter::repeat_n(packet, count),
            Some(&cipher),
            false,
        )
    };
    for sequence in (0..6500).step_by(50) {
        rt.ingest_ble_chunk(&frame(sequence, 50, &REAL_OPUS_20MS_440HZ_PACKET), NOW);
    }
    let silence = [0xf8, 0xff, 0xfe];
    let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "VAD checkpoint save retry");
    rt.ingest_ble_chunk(&frame(6500, 125, &silence), NOW);
    assert!(snapshot(&rt)["error"]
        .as_str()
        .unwrap()
        .contains("VAD checkpoint save retry"));
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
    assert_eq!(
        rt.query_records(RecordQuery::All).into_iter()
            .next()
            .unwrap()
            .aggregate
            .duration_ms,
        0
    );
    drop(fault);

    rt.ingest_ble_chunk(&frame(6625, 35, &silence), NOW);
    assert!(snapshot(&rt)["error"].is_null());
    assert!(rt
        .query_records(RecordQuery::All).into_iter()
        .any(|record| record.aggregate.duration_ms >= 120_000));
    send(&mut rt, json!({"type":"stop_all_day"}));
    finish_offline(&mut rt, FILE);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 2);
    let bundle = rt.export_diagnostics_bundle(NOW);
    let replay = TempWorkspace::new("vad-save-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    assert!(report.warnings.is_empty());
    assert_eq!(report.snapshot_summary.record_count, 2);
    assert_eq!(report.final_generation, rt.generation());
    assert_valid_redacted_checkpoint(&serde_json::to_value(&bundle).unwrap());
}

#[test]
fn malformed_file_head_does_not_publish_mixed_same_bucket_audio() {
    const FILE: u32 = 916;
    let live = TempWorkspace::new("invalid-file-head");
    let mut rt = runtime(&live);
    rt.ingest_ble_chunk(&plain_head(FILE, 3_000 * WIRE_BYTES), NOW);
    rt.ingest_ble_chunk(&audio(8, 0, false, false), NOW);
    let before = rt.generation();
    let malformed = build_rx_frame(0x1a, 7, &[0; 10]);
    rt.ingest_ble_chunk(&[audio(8, 1, false, false), malformed].concat(), NOW);
    assert_eq!(snapshot(&rt)["device"]["liveBytes"], 2 * WIRE_BYTES);
    let after_malformed = rt.generation();

    let valid = plain_head(FILE, 3_000 * WIRE_BYTES);
    rt.ingest_ble_chunk(&[audio(8, 2, false, false), valid].concat(), NOW);
    assert_eq!(rt.generation(), after_malformed + 1);
    let short_error = [FILE.to_le_bytes().as_slice(), &[0; 4], &[2]].concat();
    let error_head = build_rx_frame(0x1a, 7, &short_error);
    rt.ingest_ble_chunk(&error_head, NOW);
    assert_eq!(snapshot(&rt)["device"]["transferErrorCode"], 2);
    assert_eq!(rt.generation(), after_malformed + 2);

    let bundle = rt.export_diagnostics_bundle(NOW);
    let replay = TempWorkspace::new("invalid-file-head-replay");
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    assert_eq!(report.final_generation, rt.generation());
    assert_eq!(after_malformed, before);
}

#[test]
fn quick_note_cards_trim_unselected_segments_and_restore_on_selection() {
    let dir = TempWorkspace::new("qn-trim");
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            for (index, (id, project)) in [
                ("qn-old-inbox", None),
                ("qn-new-inbox", None),
                ("qn-old-proj", Some("阅读")),
                ("qn-new-proj", Some("阅读")),
            ]
            .into_iter()
            .enumerate()
            {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::Note,
                    0,
                    NOW + index as u64 * 10,
                    60_000,
                )?;
                w.set_record_mode(id, RecordMode::QuickNote)?;
                if let Some(project) = project {
                    w.set_record_project(id, Some(project))?;
                }
                let mut first_seg = None;
                for s in 0..5 {
                    let seg_id = w.append_transcript(
                        id,
                        &format!("{id} 原文分段 {s}"),
                        s * 1_000,
                        (s + 1) * 1_000,
                        "manual",
                    )?;
                    first_seg.get_or_insert(seg_id);
                }
                let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
                let minutes = parse_meeting_minutes_json(
                    r#"{"schemaVersion":2,"title":"t","overview":"概览","topics":[{"text":"主题","summary":"摘要","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                    &w.record(id).unwrap().aggregate.spine,
                )
                .unwrap();
                w.complete_summary(&key, minutes)?;
                w.propose_item(
                    ItemKind::Task,
                    &format!("{id} 待办"),
                    vec![SourceRef {
                        record_id: id.into(),
                        segment_id: first_seg.unwrap(),
                    }],
                )?;
            }
            Ok(())
        })
        .unwrap();
    drop(store);

    let mut rt = runtime(&dir);
    let state = snapshot(&rt);
    let card = |state: &Value, id: &str| {
        state["workspaces"]["quickNote"]["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()
            .clone()
    };

    assert_eq!(card(&state, "qn-new-proj")["segments"].as_array().unwrap().len(), 5);
    assert_eq!(card(&state, "qn-new-inbox")["segments"].as_array().unwrap().len(), 5);
    let old_inbox = card(&state, "qn-old-inbox");
    assert_eq!(old_inbox["segments"].as_array().unwrap().len(), 1);
    assert_eq!(old_inbox["segments"][0]["text"], "qn-old-inbox 原文分段 0");
    assert!(old_inbox["topics"].as_array().unwrap().is_empty());
    assert!(old_inbox["nextSteps"].as_array().unwrap().is_empty());

    let old_proj = card(&state, "qn-old-proj");
    assert_eq!(old_proj["segments"].as_array().unwrap().len(), 1);
    assert!(old_proj["topics"].as_array().unwrap().is_empty());
    assert!(old_proj["nextSteps"].as_array().unwrap().is_empty());

    let after = send(
        &mut rt,
        json!({"type": "select_quick_note_record", "recordId": "qn-old-inbox"}),
    );
    let selected = card(&after, "qn-old-inbox");
    assert_eq!(selected["segments"].as_array().unwrap().len(), 5);
    assert_eq!(selected["topics"].as_array().unwrap().len(), 1);
    assert_eq!(selected["nextSteps"].as_array().unwrap().len(), 1);
    assert_eq!(card(&after, "qn-old-proj")["segments"].as_array().unwrap().len(), 1);
}
