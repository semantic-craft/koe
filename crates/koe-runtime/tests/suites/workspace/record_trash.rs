#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use koe_client_services::recording_assets;
use koe_engine::product::AnalysisState;
use serde_json::json;

use super::common::{
    catalog_1b0e_rx, connect_bean, create_note, create_note_stay, dispatch_ok, dispatch_raw,
    finish_mic_capture, gated_asr_server, gated_chat_server, gated_chat_status_server, rx_frame,
    slices_rx, start_and_ingest_mic, unencrypted_file_head_rx, write_wav, NOW,
};

const TEST_KEY: &str = "local-trash-test-key";

struct Sandbox(PathBuf, super::common::Sandbox);

impl Sandbox {
    fn new() -> Self {
        let inner = super::common::Sandbox::new("koe-record-trash");
        let root = inner.0.clone();
        Self(root, inner)
    }
    fn open(&self) -> koe_runtime::KoeRuntime {
        self.1.open()
    }
    fn external(&self, name: &str) -> PathBuf {
        self.1.external(name)
    }
}

#[test]
fn archive_lock_blocks_deletion_and_undo_banner_ticks_without_idle_generation_churn() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();
    let created = dispatch_ok(
        &mut runtime,
        json!({"type": "create_note", "title": "董事会决议", "text": "保留三年预算方案。"}),
        NOW,
    );
    let id = created["selectedRecordId"].as_str().unwrap().to_owned();
    assert_eq!(created["records"][0]["archived"], false);
    assert_eq!(created["detail"]["archived"], false);
    assert_eq!(created["trashRecords"], json!([]));
    assert!(created["undoTrash"].is_null());

    // Archive-lock rejection/idempotency covered by koe-engine::product_trash.
    let trashed = dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": id}),
        NOW,
    );
    assert_eq!(trashed["records"], json!([]));
    assert_eq!(trashed["trashRecords"].as_array().unwrap().len(), 1);
    assert_eq!(
        trashed["undoTrash"],
        json!({"recordId": id, "title": "董事会决议"})
    );
    assert!(trashed["undoTrash"].get("remainingMs").is_none());

    let dismissed = dispatch_ok(&mut runtime, json!({"type": "dismiss_undo_trash"}), NOW);
    assert!(dismissed["undoTrash"].is_null());

    dispatch_ok(
        &mut runtime,
        json!({"type": "restore_record", "recordId": id}),
        NOW,
    );
    let trashed_again = dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": id}),
        NOW,
    );
    assert_eq!(trashed_again["undoTrash"]["recordId"], id);

    let nav_trash = dispatch_ok(
        &mut runtime,
        json!({"type": "navigate", "section": "trash"}),
        NOW,
    );
    assert_eq!(nav_trash["section"], "trash");

    let gen_before = runtime.generation();
    for step in 0..31 {
        runtime.poll_timers(250, NOW + (step / 4));
        assert_eq!(
            runtime.generation(),
            gen_before,
            "idle 250ms tick {step} must not bump generation while undoTrash is visible"
        );
    }
    assert_eq!(runtime.snapshot(NOW + 7)["undoTrash"]["recordId"], id);

    runtime.poll_timers(250, NOW + 8);
    assert_eq!(runtime.generation(), gen_before + 1);
    assert!(runtime.snapshot(NOW + 8)["undoTrash"].is_null());
}

#[test]
fn soft_delete_stops_playback_hides_across_views_and_restores_tasks_and_audio_intact() {
    let dir = Sandbox::new();
    let wav_input = dir.external("meeting.wav");
    write_wav(&wav_input, 12);

    let mut runtime = dir.open();
    let note_created = dispatch_ok(
        &mut runtime,
        json!({"type": "create_note", "title": "季度复盘", "text": "周五提交原型方案。\n保留独立音频索引。"}),
        NOW,
    );
    let id = note_created["selectedRecordId"].as_str().unwrap().to_owned();
    let audio_bytes = fs::read(&wav_input).unwrap();
    let owned_wav = recording_assets::save_audio(&dir.0, &id, &audio_bytes).unwrap();

    dispatch_ok(
        &mut runtime,
        json!({"type": "navigate", "section": "records"}),
        NOW,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "select_record", "recordId": id}),
        NOW,
    );
    let playing = dispatch_ok(
        &mut runtime,
        json!({"type": "playback", "isPlaying": true}),
        NOW,
    );
    assert_eq!(playing["section"], "detail");
    assert_eq!(playing["playback"]["isPlaying"], true);
    let prev_request_id = playing["playback"]["requestId"].as_u64().unwrap();

    let trashed = dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": id}),
        NOW,
    );
    assert_eq!(trashed["section"], "records");
    assert!(trashed["detail"].is_null());
    assert!(trashed["selectedRecordId"].is_null());
    assert_eq!(trashed["playback"]["isPlaying"], false);
    assert!(trashed["playback"]["recordId"].is_null());
    assert!(trashed["playback"]["requestId"].as_u64().unwrap() > prev_request_id);
    assert_eq!(trashed["records"], json!([]));
    assert_eq!(trashed["trashRecords"].as_array().unwrap().len(), 1);
    assert_eq!(trashed["trashRecords"][0]["id"], id);
    assert_eq!(trashed["trashRecords"][0]["remainingDays"], 30);
    assert_eq!(trashed["trashRecords"][0]["trashedAtMs"], NOW * 1000);
    assert_eq!(
        trashed["trashRecords"][0]["expiresAtMs"],
        NOW * 1000 + 30 * 86_400_000
    );
    assert!(owned_wav.exists());

    assert!(
        dispatch_raw(&mut runtime, json!({"type": "select_record", "recordId": id}), NOW)["error"]
            .is_string()
    );
    assert!(
        dispatch_raw(&mut runtime, json!({"type": "playback", "isPlaying": true}), NOW)["error"]
            .is_string()
    );
    assert!(matches!(
        runtime.call_mcp_tool_step("search", &json!({"query": "原型方案"}), NOW),
        Ok(koe_runtime::McpToolCallState::Completed(Ok(ref v)))
            if v["sources"].as_array().is_some_and(Vec::is_empty)
    ));
    assert!(matches!(
        runtime.call_mcp_tool_step("search", &json!({"query": "原型方案", "record_id": id}), NOW),
        Ok(koe_runtime::McpToolCallState::Completed(Err(_)))
    ));

    // Task/memory/ask hide+restore covered by koe-engine::product_trash.
    let restored = dispatch_ok(
        &mut runtime,
        json!({"type": "restore_record", "recordId": id}),
        NOW + 5,
    );
    assert_eq!(restored["notice"], "已从回收站恢复记录");
    assert!(restored["undoTrash"].is_null());
    assert_eq!(restored["trashRecords"], json!([]));
    assert_eq!(restored["records"].as_array().unwrap().len(), 1);
    assert_eq!(restored["records"][0]["id"], id);

    dispatch_ok(
        &mut runtime,
        json!({"type": "select_record", "recordId": id}),
        NOW + 5,
    );
    let resumed_play = dispatch_ok(
        &mut runtime,
        json!({"type": "playback", "isPlaying": true}),
        NOW + 5,
    );
    assert_eq!(resumed_play["playback"]["isPlaying"], true);
    assert_eq!(resumed_play["playback"]["recordId"], id);
}

#[test]
fn active_microphone_ble_and_cloud_guards_block_trash_and_preserve_staging_assets() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();

    let other_id = dispatch_ok(
        &mut runtime,
        json!({"type": "create_note", "title": "旧草稿", "text": "待清理草稿"}),
        NOW,
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();
    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": other_id}),
        NOW,
    );

    let (mic_id, mic_session) = start_and_ingest_mic(&mut runtime, true, 42, NOW);
    let mic_staging = dir.0.join("audio").join(format!("{mic_id}.capture"));
    let sys_staging = dir.0.join("audio").join(format!("{mic_id}-system.capture"));
    assert!(mic_staging.exists() && sys_staging.exists());

    let reject_active_mic = dispatch_raw(
        &mut runtime,
        json!({"type": "trash_record", "recordId": mic_id}),
        NOW,
    );
    assert!(reject_active_mic["error"].is_string());

    dispatch_ok(
        &mut runtime,
        json!({"type": "purge_record", "recordId": other_id}),
        NOW,
    );
    assert!(mic_staging.exists() && sys_staging.exists());

    let block = koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "simulated blocked storage",
    );

    dispatch_ok(
        &mut runtime,
        json!({
            "type": "microphone_stopped",
            "recordId": mic_id,
            "sessionId": mic_session,
            "lane": "microphone",
            "sequence": 1
        }),
        NOW,
    );
    let save_err_snap = dispatch_raw(
        &mut runtime,
        json!({
            "type": "microphone_stopped",
            "recordId": mic_id,
            "sessionId": mic_session,
            "lane": "system",
            "sequence": 1
        }),
        NOW,
    );
    assert!(save_err_snap["microphone"]["error"].is_string());
    assert!(dir.0.join("audio").join(format!("{mic_id}.wav")).exists());
    assert!(dir
        .0
        .join("audio")
        .join(format!("{mic_id}-system.wav"))
        .exists());

    let reject_save_err_mic = dispatch_raw(
        &mut runtime,
        json!({"type": "trash_record", "recordId": mic_id}),
        NOW,
    );
    assert!(reject_save_err_mic["error"].is_string());

    drop(block);
    dispatch_ok(&mut runtime, json!({"type": "retry_microphone_save"}), NOW);
    assert!(runtime.snapshot(NOW)["microphone"].is_null());

    connect_bean(&mut runtime, "ble-guard", NOW);
    dispatch_ok(&mut runtime, json!({"type": "device_start"}), NOW);
    runtime.drain_outbound_ble_frames();
    // A synced epoch ID lets the device supply a longer original after live capture.
    let fid = NOW as u32;
    runtime.ingest_ble_chunk(&unencrypted_file_head_rx(fid, 0xFFFF_FFFF), NOW);
    runtime.ingest_ble_chunk(&slices_rx(0..1), NOW);
    let live_id = runtime.snapshot(NOW)["device"]["liveRecordId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        dispatch_raw(&mut runtime, json!({"type": "trash_record", "recordId": live_id}), NOW)["error"]
            .is_string()
    );

    runtime.ingest_ble_chunk(&rx_frame(0x18, 0x82, &[0]), NOW + 1);
    assert!(
        dispatch_raw(
            &mut runtime,
            json!({"type": "trash_record", "recordId": live_id}),
            NOW + 1
        )["error"]
            .is_string()
    );
    runtime.poll_timers(2_000, NOW + 3);
    assert!(recording_assets::audio_path(&dir.0, &live_id).unwrap().exists());

    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": live_id}),
        NOW + 3,
    );
    runtime.ingest_ble_chunk(&catalog_1b0e_rx(fid, 2_000, fid + 2), NOW + 3);
    let pulling = dispatch_ok(
        &mut runtime,
        json!({"type": "device_download", "fileId": fid}),
        NOW + 3,
    );
    assert_eq!(pulling["device"]["transferPhase"], "pulling_offline");
    assert!(
        dispatch_raw(
            &mut runtime,
            json!({"type": "purge_record", "recordId": live_id}),
            NOW + 3
        )["error"]
            .is_string()
    );
    dispatch_ok(&mut runtime, json!({"type": "device_disconnect"}), NOW + 3);

    let wav_file = dir.external("cloud.wav");
    write_wav(&wav_file, 5);
    let cloud_id = dispatch_ok(
        &mut runtime,
        json!({"type": "import_file", "path": wav_file}),
        NOW + 4,
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();

    let summary_body = json!({
        "schemaVersion": 2,
        "title": "云端测试",
        "overview": "云端转写完成的句子。",
        "topics":[{"text":"云端测试","summary":"云端转写完成的句子。","sources":["S1"]}],
        "decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]
    })
    .to_string();
    let (asr_url, wait_audio, release_finals, asr_handle) =
        gated_asr_server(TEST_KEY, "云端转写完成的句子。");
    let (chat_url, wait_chat, release_chat, chat_handle) = gated_chat_server(summary_body);
    dispatch_ok(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": TEST_KEY,
            "model": "qwen-plus",
            "asrEndpoint": asr_url,
            "chatEndpoint": chat_url
        }),
        NOW + 4,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "configure_speech", "engine": "cloud"}),
        NOW + 4,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "transcribe", "recordId": cloud_id}),
        NOW + 4,
    );
    wait_audio.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        dispatch_raw(
            &mut runtime,
            json!({"type": "trash_record", "recordId": cloud_id}),
            NOW + 4
        )["error"]
            .is_string()
    );
    release_finals.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        runtime.poll_timers(25, NOW + 5);
        if wait_chat.try_recv().is_ok() {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        dispatch_raw(
            &mut runtime,
            json!({"type": "trash_record", "recordId": cloud_id}),
            NOW + 5
        )["error"]
            .is_string()
    );
    release_chat.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(
        runtime.record(&cloud_id).unwrap().analysis,
        AnalysisState::Ready { .. }
    ) {
        assert!(Instant::now() < deadline);
        runtime.poll_timers(25, NOW + 5);
        thread::sleep(Duration::from_millis(5));
    }
    asr_handle.join().unwrap();
    chat_handle.join().unwrap();
    let trashed_after = dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": cloud_id}),
        NOW + 6,
    );
    assert!(trashed_after["trashRecords"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == cloud_id));
}

#[test]
fn permanent_purge_empty_trash_and_30_day_expiry_unlink_assets_and_survive_reopen() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();

    let (r1, s1) = start_and_ingest_mic(&mut runtime, true, 9, NOW);
    for lane in ["microphone", "system"] {
        dispatch_ok(
            &mut runtime,
            json!({"type": "microphone_stopped", "recordId": r1, "sessionId": s1, "lane": lane, "sequence": 1}),
            NOW,
        );
    }
    let r1_wav = dir.0.join("audio").join(format!("{r1}.wav"));
    let r1_sys_wav = dir.0.join("audio").join(format!("{r1}-system.wav"));
    let r1_opus = dir.0.join("audio").join(format!("{r1}.opus"));
    fs::write(&r1_opus, b"OggS-test-opus").unwrap();
    assert!(r1_wav.exists() && r1_sys_wav.exists() && r1_opus.exists());

    let r2 = create_note(&mut runtime, "保留记录", "周二发布桌面客户端。", NOW + 1);
    let r2_wav = recording_assets::save_audio(
        &dir.0,
        &r2,
        &write_wav(&dir.external("r2-src.wav"), 3),
    )
    .unwrap();

    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": r1}),
        NOW + 2,
    );
    assert!(r1_wav.exists() && r1_sys_wav.exists() && r1_opus.exists());

    dispatch_ok(
        &mut runtime,
        json!({"type": "purge_record", "recordId": r1}),
        NOW + 2,
    );
    assert!(!r1_wav.exists() && !r1_sys_wav.exists() && !r1_opus.exists());
    assert!(r2_wav.exists());

    drop(runtime);
    let mut runtime = dir.open();

    let r3 = dispatch_ok(
        &mut runtime,
        json!({"type": "create_note", "title": "即将过期", "text": "三十天后自动清理。"}),
        NOW + 3,
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();
    let r3_opus = dir.0.join("audio").join(format!("{r3}.opus"));
    fs::write(&r3_opus, b"OggS-r3").unwrap();

    let r_later = dispatch_ok(
        &mut runtime,
        json!({"type": "create_note", "title": "稍后过期", "text": "晚一百秒移入回收站。"}),
        NOW + 4,
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();
    let r_later_wav = recording_assets::save_audio(
        &dir.0,
        &r_later,
        &write_wav(&dir.external("rl-src.wav"), 7),
    )
    .unwrap();

    let past_sec = 1_700_000_010u64;
    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": r2}),
        past_sec,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": r3}),
        past_sec,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": r_later}),
        past_sec + 100,
    );

    let stray_orphan = dir.0.join("audio").join("stray-orphan.wav");
    fs::write(&stray_orphan, b"orphan").unwrap();
    drop(runtime);

    let mut runtime = dir.open();
    assert!(!stray_orphan.exists());
    assert_eq!(
        runtime.snapshot(past_sec + 100)["trashRecords"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    let before_expiry = past_sec + 30 * 86_400 - 1;
    runtime.poll_timers(250, before_expiry);
    let snap_before = runtime.snapshot(before_expiry);
    assert_eq!(snap_before["trashRecords"].as_array().unwrap().len(), 3);
    assert!(r2_wav.exists() && r3_opus.exists() && r_later_wav.exists());

    let at_expiry = past_sec + 30 * 86_400;
    let gen_pre_exp = runtime.generation();
    runtime.poll_timers(250, at_expiry);
    assert!(runtime.generation() > gen_pre_exp);
    let snap_after = runtime.snapshot(at_expiry);
    assert_eq!(snap_after["trashRecords"].as_array().unwrap().len(), 1);
    assert_eq!(snap_after["trashRecords"][0]["id"], r_later);
    assert!(!r2_wav.exists() && !r3_opus.exists());
    assert!(r_later_wav.exists());

    let emptied = dispatch_ok(&mut runtime, json!({"type": "empty_trash"}), at_expiry);
    assert_eq!(emptied["trashRecords"], json!([]));
    assert!(!r_later_wav.exists());

    drop(runtime);
    let reopened = dir.open();
    assert_eq!(reopened.snapshot(at_expiry)["records"], json!([]));
    assert_eq!(reopened.snapshot(at_expiry)["trashRecords"], json!([]));
}

#[test]
fn bean_tombstone_anti_resurrection_opus_custody_and_reimport_restore() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();

    connect_bean(&mut runtime, "c1", NOW);
    runtime.ingest_ble_chunk(&catalog_1b0e_rx(501, 40, NOW as u32), NOW);
    let pull_tx = runtime.drain_outbound_ble_frames();
    assert!(pull_tx.iter().any(|f| f.len() >= 7 && f[5] == 0x1a && f[6] == 0x07));

    runtime.ingest_ble_chunk(&unencrypted_file_head_rx(501, 332), NOW);
    runtime.ingest_ble_chunk(&slices_rx(0..2), NOW);
    runtime.ingest_ble_chunk(&rx_frame(0x1a, 0x0a, &501u32.to_le_bytes()), NOW);

    let bean_id = runtime.snapshot(NOW)["records"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bean_wav = recording_assets::audio_path(&dir.0, &bean_id).unwrap();
    let bean_opus = dir.0.join("audio").join(format!("{bean_id}.opus"));
    assert!(bean_wav.exists() && bean_opus.exists());

    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": bean_id}),
        NOW + 1,
    );
    fs::remove_file(&bean_wav).unwrap();
    assert!(bean_opus.exists());

    drop(runtime);
    let mut runtime = dir.open();
    connect_bean(&mut runtime, "c2", NOW + 2);
    runtime.ingest_ble_chunk(&catalog_1b0e_rx(501, 40, NOW as u32), NOW + 2);
    runtime.poll_timers(250, NOW + 2);
    assert!(
        !runtime
            .drain_outbound_ble_frames()
            .iter()
            .any(|f| f.len() >= 7 && f[5] == 0x1a && f[6] == 0x07),
        "soft-deleted Bean record with .opus on disk must not auto-pull"
    );

    dispatch_ok(
        &mut runtime,
        json!({"type": "purge_record", "recordId": bean_id}),
        NOW + 3,
    );
    assert!(!bean_opus.exists());
    assert!(runtime.store_state().is_bean_file_purged(501));

    drop(runtime);
    let mut runtime = dir.open();
    assert!(runtime.store_state().is_bean_file_purged(501));
    connect_bean(&mut runtime, "c3", NOW + 4);
    runtime.ingest_ble_chunk(&catalog_1b0e_rx(501, 40, NOW as u32), NOW + 4);
    runtime.poll_timers(250, NOW + 4);
    assert!(
        !runtime
            .drain_outbound_ble_frames()
            .iter()
            .any(|f| f.len() >= 7 && f[5] == 0x1a && f[6] == 0x07),
        "purged Bean file_id tombstone must block auto-pull across reconnect and reopen"
    );

    dispatch_ok(
        &mut runtime,
        json!({"type": "device_download", "fileId": 501}),
        NOW + 5,
    );
    assert!(!runtime.store_state().is_bean_file_purged(501));
    assert!(runtime
        .drain_outbound_ble_frames()
        .iter()
        .any(|f| f.len() >= 7 && f[5] == 0x1a && f[6] == 0x07));

    runtime.ingest_ble_chunk(&unencrypted_file_head_rx(501, 332), NOW + 5);
    runtime.ingest_ble_chunk(&slices_rx(0..2), NOW + 5);
    runtime.ingest_ble_chunk(&rx_frame(0x1a, 0x0a, &501u32.to_le_bytes()), NOW + 5);
    assert_eq!(runtime.snapshot(NOW + 5)["records"][0]["id"], bean_id);
    assert!(bean_wav.exists() && bean_opus.exists());

    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": bean_id}),
        NOW + 6,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "device_download", "fileId": 501}),
        NOW + 6,
    );
    runtime.drain_outbound_ble_frames();
    runtime.ingest_ble_chunk(&unencrypted_file_head_rx(501, 332), NOW + 6);
    runtime.ingest_ble_chunk(&slices_rx(0..2), NOW + 6);
    runtime.ingest_ble_chunk(&rx_frame(0x1a, 0x0a, &501u32.to_le_bytes()), NOW + 6);
    let redownloaded = runtime.snapshot(NOW + 6);
    assert_eq!(redownloaded["trashRecords"], json!([]));
    assert_eq!(redownloaded["records"][0]["id"], bean_id);
    assert!(redownloaded["undoTrash"].is_null());
}

#[test]
fn manual_wav_reimport_keeps_both_titles_and_audio_independently_restorable() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();
    let ext_wav = dir.external("external.wav");
    let audio = write_wav(&ext_wav, 21);
    let first = dispatch_ok(
        &mut runtime,
        json!({"type": "import_file", "path": ext_wav}),
        NOW,
    );
    let old_id = first["selectedRecordId"].as_str().unwrap();
    dispatch_ok(
        &mut runtime,
        json!({"type": "rename_record", "recordId": old_id, "title": "初稿"}),
        NOW + 1,
    );
    let trashed = dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": old_id}),
        NOW + 2,
    );
    assert_eq!(trashed["undoTrash"]["recordId"], old_id);

    let second = dispatch_ok(
        &mut runtime,
        json!({"type": "import_file", "path": ext_wav}),
        NOW + 3,
    );
    let new_id = second["selectedRecordId"].as_str().unwrap();
    assert_ne!(new_id, old_id);
    assert_eq!(second["section"], "detail");
    assert_eq!(second["detail"]["id"], new_id);
    assert_eq!(second["records"].as_array().unwrap().len(), 1);
    assert_eq!(second["records"][0]["id"], new_id);
    assert_ne!(second["records"][0]["title"], "初稿");
    assert_eq!(second["trashRecords"].as_array().unwrap().len(), 1);
    assert_eq!(second["trashRecords"][0]["id"], old_id);
    assert_eq!(second["trashRecords"][0]["title"], "初稿");
    assert_eq!(second["undoTrash"]["recordId"], old_id);

    dispatch_ok(
        &mut runtime,
        json!({"type": "rename_record", "recordId": new_id, "title": "复核稿"}),
        NOW + 4,
    );
    let both_trashed = dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": new_id}),
        NOW + 5,
    );
    assert_eq!(both_trashed["undoTrash"]["recordId"], new_id);
    assert_eq!(both_trashed["trashRecords"].as_array().unwrap().len(), 2);
    let undone = dispatch_ok(
        &mut runtime,
        json!({"type": "restore_record", "recordId": new_id}),
        NOW + 6,
    );
    assert!(undone["undoTrash"].is_null());
    assert_eq!(undone["records"][0]["id"], new_id);
    assert_eq!(undone["trashRecords"].as_array().unwrap().len(), 1);
    assert_eq!(undone["trashRecords"][0]["id"], old_id);

    fs::remove_file(&ext_wav).unwrap();
    drop(runtime);
    let mut runtime = dir.open();
    let restored = dispatch_ok(
        &mut runtime,
        json!({"type": "restore_record", "recordId": old_id}),
        NOW + 7,
    );
    assert_eq!(restored["trashRecords"], json!([]));
    assert!(restored["undoTrash"].is_null());
    drop(runtime);

    let reopened = dir.open().snapshot(NOW + 8);
    let records = reopened["records"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    for (id, title) in [(old_id, "初稿"), (new_id, "复核稿")] {
        let record = records.iter().find(|record| record["id"] == id).unwrap();
        assert_eq!(record["title"], title);
        let owned = recording_assets::audio_path(&dir.0, id).unwrap();
        assert_eq!(fs::read(owned).unwrap(), audio);
    }
}

#[test]
fn late_cloud_completion_after_policy_cancel_and_purge_converges_quit_to_ready() {
    let dir = Sandbox::new();
    let wav_file = dir.external("late.wav");
    write_wav(&wav_file, 15);

    let mut runtime = dir.open();
    let id = dispatch_ok(
        &mut runtime,
        json!({"type": "import_file", "path": wav_file}),
        NOW,
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();

    let (asr_url, wait_audio, release_finals, server) =
        gated_asr_server(TEST_KEY, "云端转写完成的句子。");
    dispatch_ok(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": TEST_KEY,
            "model": "qwen-plus",
            "asrEndpoint": asr_url
        }),
        NOW,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "configure_speech", "engine": "cloud"}),
        NOW,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "transcribe", "recordId": id}),
        NOW,
    );
    wait_audio.recv_timeout(Duration::from_secs(5)).unwrap();

    dispatch_ok(
        &mut runtime,
        json!({"type": "set_meeting_audio_policy", "policy": "local_only"}),
        NOW + 1,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": id}),
        NOW + 1,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "purge_record", "recordId": id}),
        NOW + 1,
    );
    let _ = release_finals.send(());
    server.join().unwrap();

    runtime.poll_timers(100, NOW + 2);
    let quit_snap = dispatch_ok(&mut runtime, json!({"type": "request_quit"}), NOW + 2);
    assert_eq!(quit_snap["lifecycle"]["quitPhase"], "ready");
    assert_eq!(quit_snap["lifecycle"]["keepAwake"], false);
}

#[test]
fn trashing_record_after_returning_to_today_leaves_no_noop_back_stack_entries() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();

    let rec_a = create_note(&mut runtime, "会议 A", "第一条讨论内容。", NOW);
    let at_today = dispatch_ok(&mut runtime, json!({"type": "back"}), NOW);
    assert_eq!(at_today["section"], "today");
    assert_eq!(at_today["canGoBack"], false);

    dispatch_ok(&mut runtime, json!({"type": "select_record", "recordId": rec_a}), NOW);
    let back_to_today = dispatch_ok(&mut runtime, json!({"type": "navigate", "section": "today"}), NOW);
    assert_eq!(back_to_today["section"], "today");
    assert_eq!(back_to_today["canGoBack"], true);

    let trashed = dispatch_ok(&mut runtime, json!({"type": "trash_record", "recordId": rec_a}), NOW);
    assert_eq!(trashed["section"], "today");
    assert!(trashed["selectedRecordId"].is_null());
    assert_eq!(trashed["canGoBack"], false);

    let mut recs = Vec::new();
    for (idx, (title, text)) in [("会议 B", "第二条讨论内容。"), ("会议 C", "第三条讨论内容。")].into_iter().enumerate() {
        let now = NOW + 1 + idx as u64;
        recs.push(create_note(&mut runtime, title, text, now));
        dispatch_ok(&mut runtime, json!({"type": "back"}), now);
    }
    assert_eq!(runtime.snapshot(NOW + 2)["canGoBack"], false);
    for id in &recs {
        dispatch_ok(&mut runtime, json!({"type": "select_record", "recordId": id}), NOW + 2);
        dispatch_ok(&mut runtime, json!({"type": "navigate", "section": "today"}), NOW + 2);
    }
    dispatch_ok(&mut runtime, json!({"type": "trash_record", "recordId": recs[0]}), NOW + 2);
    let after_both = dispatch_ok(&mut runtime, json!({"type": "trash_record", "recordId": recs[1]}), NOW + 2);
    assert_eq!(after_both["section"], "today");
    assert_eq!(after_both["canGoBack"], false);
}

#[cfg(unix)]
#[test]
fn purge_with_unwritable_audio_dir_commits_metadata_reports_deferred_cleanup_and_reopen_unlinks() {
    use std::os::unix::fs::PermissionsExt;

    struct DirPermGuard(PathBuf);
    impl Drop for DirPermGuard {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    let dir = Sandbox::new();
    let wav_file = dir.external("deferred-unlink.wav");
    write_wav(&wav_file, 19);

    let mut runtime = dir.open();
    let rec_id = dispatch_ok(
        &mut runtime,
        json!({"type": "import_file", "path": wav_file}),
        NOW,
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();
    let owned_wav = recording_assets::audio_path(&dir.0, &rec_id).unwrap();
    assert!(owned_wav.exists());

    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": rec_id}),
        NOW + 1,
    );

    let audio_dir = dir.0.join("audio");
    let _guard = DirPermGuard(audio_dir.clone());
    fs::set_permissions(&audio_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let probe = audio_dir.join(".root-probe");
    if fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok()
    {
        let _ = fs::remove_file(&probe);
        return;
    }

    let gen_before = runtime.generation();
    let purged = dispatch_raw(
        &mut runtime,
        json!({"type": "purge_record", "recordId": rec_id}),
        NOW + 2,
    );
    assert!(runtime.generation() > gen_before);
    assert_eq!(purged["records"], json!([]));
    assert_eq!(purged["trashRecords"], json!([]));
    assert!(owned_wav.exists());
    let err_msg = purged["error"]
        .as_str()
        .expect("post-commit unlink failure must surface in snapshot error");
    assert!(
        err_msg.contains("记录已移除，音频文件稍后自动重试清理"),
        "unexpected error message: {err_msg}"
    );

    fs::set_permissions(&audio_dir, fs::Permissions::from_mode(0o755)).unwrap();
    drop(runtime);

    let reopened = dir.open();
    assert_eq!(reopened.snapshot(NOW + 3)["records"], json!([]));
    assert_eq!(reopened.snapshot(NOW + 3)["trashRecords"], json!([]));
    assert!(!owned_wav.exists());
}

#[test]
fn trashing_ended_or_cancelled_capture_detaches_live_minutes_and_all_day_scope() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();

    let started = dispatch_ok(
        &mut runtime,
        json!({"type": "start_capture_mode", "mode": "meeting", "stayOnPage": true}),
        NOW,
    );
    let meeting_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let ended = finish_mic_capture(&mut runtime, &started, NOW);
    assert_eq!(ended["workspaces"]["liveMinutes"]["selectedRecordId"], meeting_id);
    assert_eq!(ended["workspaces"]["liveMinutes"]["phase"], "ended");
    let trashed = dispatch_ok(&mut runtime, json!({"type": "trash_record", "recordId": meeting_id}), NOW + 2);
    assert!(trashed["workspaces"]["liveMinutes"]["selectedRecordId"].is_null());
    assert_eq!(trashed["workspaces"]["liveMinutes"]["phase"], "idle");

    let ad_started = dispatch_ok(
        &mut runtime,
        json!({"type": "start_capture_mode", "mode": "all_day", "stayOnPage": true}),
        NOW + 3,
    );
    let ad_id = ad_started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let ad_ended = finish_mic_capture(&mut runtime, &ad_started, NOW + 3);
    assert_eq!(ad_ended["workspaces"]["allDay"]["isActive"], false);
    assert_eq!(ad_ended["workspaces"]["allDay"]["spans"].as_array().unwrap().len(), 1);
    let ad_trashed = dispatch_ok(&mut runtime, json!({"type": "trash_record", "recordId": ad_id}), NOW + 5);
    assert_eq!(ad_trashed["workspaces"]["allDay"]["spans"], json!([]));

    let cancel_started = dispatch_ok(
        &mut runtime,
        json!({"type": "start_capture_mode", "mode": "meeting", "stayOnPage": true}),
        NOW + 6,
    );
    let cancel_id = cancel_started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let cancel_session = cancel_started["microphone"]["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(cancel_started["workspaces"]["liveMinutes"]["activeRecordId"], json!(cancel_id));
    assert_eq!(cancel_started["workspaces"]["liveMinutes"]["selectedRecordId"], json!(cancel_id));
    dispatch_ok(&mut runtime, json!({"type": "capture_action", "action": "cancel"}), NOW + 7);
    let cancelled = dispatch_ok(
        &mut runtime,
        json!({"type": "microphone_stopped", "recordId": cancel_id, "sessionId": cancel_session, "lane": "microphone", "sequence": 0, "epoch": 0}),
        NOW + 7,
    );
    assert_eq!(cancelled["workspaces"]["liveMinutes"]["isActive"], false);
    assert!(cancelled["workspaces"]["liveMinutes"]["selectedRecordId"].is_null());
}

#[test]
fn batch_trash_skips_archived_records_and_batch_restore_undoes_entire_batch() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();

    let rec_a = create_note_stay(&mut runtime, "归档纪要", "受保护内容。", NOW);
    let rec_b = create_note_stay(&mut runtime, "试音甲", "第一条待清理。", NOW + 1);
    let rec_c = create_note_stay(&mut runtime, "试音乙", "第二条待清理。", NOW + 2);

    dispatch_ok(
        &mut runtime,
        json!({"type": "set_record_archived", "recordId": rec_a, "archived": true}),
        NOW + 3,
    );

    let trashed = dispatch_ok(
        &mut runtime,
        json!({"type": "batch_trash_records", "recordIds": [rec_a, rec_b, rec_c]}),
        NOW + 4,
    );
    let live_ids: Vec<&str> = trashed["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(live_ids, vec![rec_a.as_str()]);
    assert_eq!(trashed["trashRecords"].as_array().unwrap().len(), 2);
    assert_eq!(
        trashed["undoTrash"]["recordIds"],
        json!([rec_b, rec_c]),
        "batch undoTrash must carry all trashed ids"
    );
    assert!(
        trashed["notice"]
            .as_str()
            .unwrap_or("")
            .contains("跳过 1 条"),
        "expected skipped protected count in notice, got: {:?}",
        trashed["notice"]
    );

    let blocked = dispatch_raw(
        &mut runtime,
        json!({"type": "batch_trash_records", "recordIds": [rec_a]}),
        NOW + 5,
    );
    assert!(
        blocked["error"].is_string(),
        "batch trash with only protected records must return an error"
    );

    let restored = dispatch_ok(
        &mut runtime,
        json!({"type": "batch_restore_records", "recordIds": [rec_b, rec_c]}),
        NOW + 6,
    );
    assert_eq!(restored["records"].as_array().unwrap().len(), 3);
    assert!(restored["trashRecords"].as_array().unwrap().is_empty());
    assert!(restored["undoTrash"].is_null());
}

#[test]
fn batch_project_archive_and_directory_markdown_export_work_atomically() {
    let dir = Sandbox::new();
    let mut runtime = dir.open();

    dispatch_ok(
        &mut runtime,
        json!({"type": "create_note", "title": "评审记录", "text": "第一份评审原文。", "stayOnPage": true}),
        NOW,
    );
    let snap = dispatch_ok(
        &mut runtime,
        json!({"type": "create_note", "title": "评审记录", "text": "第二份评审原文。", "stayOnPage": true}),
        NOW + 1,
    );
    let ids: Vec<String> = snap["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2);

    let assigned = dispatch_ok(
        &mut runtime,
        json!({"type": "batch_set_record_project", "recordIds": ids, "project": "Q4 规划"}),
        NOW + 2,
    );
    assert!(assigned["records"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["project"] == "Q4 规划"));

    let cleared = dispatch_ok(
        &mut runtime,
        json!({"type": "batch_set_record_project", "recordIds": ids, "project": null}),
        NOW + 3,
    );
    assert!(cleared["records"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["project"].is_null()));

    let archived = dispatch_ok(
        &mut runtime,
        json!({"type": "batch_set_record_archived", "recordIds": ids, "archived": true}),
        NOW + 4,
    );
    assert!(archived["records"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["archived"] == true));

    let unarchived = dispatch_ok(
        &mut runtime,
        json!({"type": "batch_set_record_archived", "recordIds": ids, "archived": false}),
        NOW + 5,
    );
    assert!(unarchived["records"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["archived"] == false));

    let export_dir = dir.0.join("exported-batch");
    std::fs::create_dir_all(&export_dir).unwrap();
    let exported = dispatch_ok(
        &mut runtime,
        json!({
            "type": "export_records_markdown",
            "recordIds": ids,
            "directory": export_dir.to_string_lossy()
        }),
        NOW + 6,
    );
    assert!(
        exported["notice"].as_str().unwrap_or("").contains("2 条"),
        "expected export notice with count, got: {:?}",
        exported["notice"]
    );
    let md1 = export_dir.join("评审记录.md");
    let md2 = export_dir.join("评审记录-2.md");
    assert!(md1.exists(), "first exported markdown should exist");
    assert!(md2.exists(), "colliding title should be exported with -2 suffix");
    let combined = format!(
        "{}\n{}",
        std::fs::read_to_string(&md1).unwrap(),
        std::fs::read_to_string(&md2).unwrap()
    );
    assert!(combined.contains("第一份评审原文。"));
    assert!(combined.contains("第二份评审原文。"));
}

#[test]
fn late_cloud_summary_and_stale_ask_completions_on_trashed_or_purged_records_converge_quit_to_ready()
{
    let dir = Sandbox::new();
    let mut runtime = dir.open();

    let ok_minutes = json!({
        "choices": [{
            "message": {
                "content": json!({
                    "schemaVersion": 2,
                    "title": "迟到纪要",
                    "overview": "已删除或已修改记录不得复活或污染状态。",
                    "topics": [{
                        "text": "边界检查",
                        "summary": "忽略过期返回。",
                        "sources": ["S1"]
                    }],
                    "decisions": [],
                    "actions": [],
                    "questions": [],
                    "terms": [],
                    "reviewItems": []
                })
                .to_string()
            }
        }]
    })
    .to_string();
    let err_body = json!({"error": {"message": "upstream overloaded"}}).to_string();

    let summary_cases = [
        ("已删成功记录", "200 OK", ok_minutes.clone(), false),
        ("已删失败记录", "500 Internal Server Error", err_body.clone(), false),
        ("已清空成功记录", "200 OK", ok_minutes, true),
        ("已清空失败记录", "500 Internal Server Error", err_body, true),
    ];

    for (idx, (title, status, body, purge)) in summary_cases.into_iter().enumerate() {
        let now = NOW + (idx as u64) * 10;
        let id = dispatch_ok(
            &mut runtime,
            json!({"type": "create_note", "title": title, "text": "初始评审记录。"}),
            now,
        )["selectedRecordId"]
            .as_str()
            .unwrap()
            .to_owned();

        let (chat_url, arrived, release, server) = gated_chat_status_server(status, body);
        dispatch_ok(
            &mut runtime,
            json!({
                "type": "configure_provider",
                "apiKey": TEST_KEY,
                "model": "deepseek-chat",
                "chatEndpoint": chat_url
            }),
            now,
        );
        dispatch_ok(
            &mut runtime,
            json!({"type": "summarize", "recordId": id}),
            now,
        );
        arrived.recv_timeout(Duration::from_secs(5)).unwrap();

        let blocked = dispatch_raw(
            &mut runtime,
            json!({"type": "trash_record", "recordId": id}),
            now + 1,
        );
        assert!(blocked["error"].is_string(), "{blocked}");

        dispatch_ok(
            &mut runtime,
            json!({
                "type": "edit_segment_text",
                "recordId": id,
                "segmentId": "S1",
                "text": "修改后的原文使旧纪要请求过期。"
            }),
            now + 2,
        );
        dispatch_ok(
            &mut runtime,
            json!({"type": "trash_record", "recordId": id}),
            now + 3,
        );
        if purge {
            dispatch_ok(
                &mut runtime,
                json!({"type": "purge_record", "recordId": id}),
                now + 4,
            );
        }

        let _ = release.send(());
        assert!(server.join().unwrap());
        thread::sleep(Duration::from_millis(30));
        runtime.poll_timers(100, now + 5);

        let snap = runtime.snapshot(now + 5);
        assert!(snap["error"].is_null(), "{}", snap["error"]);
        assert!(!snap["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == id));
        if purge {
            assert!(runtime.record(&id).is_none());
            assert!(!snap["trashRecords"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == id));
        } else {
            let record = runtime.record(&id).unwrap();
            assert!(record.is_trashed());
            assert!(record.aggregate.minutes.is_none());
        }
    }

    let ask_now = NOW + 100;
    let ask_id = dispatch_ok(
        &mut runtime,
        json!({"type": "create_note", "title": "过期问答记录", "text": "周五发布稳定版本。"}),
        ask_now,
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();
    let ask_body = json!({
        "choices": [{
            "message": {
                "content": "周五发布稳定版本 [S1]。"
            }
        }]
    })
    .to_string();
    let (ask_url, ask_arrived, ask_release, ask_server) =
        gated_chat_status_server("200 OK", ask_body);
    dispatch_ok(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": TEST_KEY,
            "model": "deepseek-chat",
            "chatEndpoint": ask_url
        }),
        ask_now,
    );
    dispatch_ok(
        &mut runtime,
        json!({
            "type": "ask",
            "question": "什么时候发布？",
            "scope": "record",
            "recordId": ask_id
        }),
        ask_now,
    );
    ask_arrived.recv_timeout(Duration::from_secs(5)).unwrap();
    let ask_blocked = dispatch_raw(
        &mut runtime,
        json!({"type": "trash_record", "recordId": ask_id}),
        ask_now + 1,
    );
    assert!(ask_blocked["error"].is_string(), "{ask_blocked}");

    dispatch_ok(
        &mut runtime,
        json!({
            "type": "edit_segment_text",
            "recordId": ask_id,
            "segmentId": "S1",
            "text": "改为下周一发布稳定版本。"
        }),
        ask_now + 2,
    );
    let _ = ask_release.send(());
    assert!(ask_server.join().unwrap());

    let settle_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        runtime.poll_timers(50, ask_now + 3);
        if runtime.snapshot(ask_now + 3)["ask"]["phase"] != "pending" {
            break;
        }
        assert!(
            Instant::now() < settle_deadline,
            "stale ask did not settle cleanly"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let after_stale_ask = runtime.snapshot(ask_now + 3);
    assert!(after_stale_ask["error"].is_null(), "{}", after_stale_ask["error"]);
    assert_eq!(after_stale_ask["ask"]["phase"], "failed");

    dispatch_ok(
        &mut runtime,
        json!({"type": "trash_record", "recordId": ask_id}),
        ask_now + 4,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "purge_record", "recordId": ask_id}),
        ask_now + 5,
    );

    let quit_snap = dispatch_ok(&mut runtime, json!({"type": "request_quit"}), ask_now + 6);
    assert_eq!(quit_snap["lifecycle"]["quitPhase"], "ready");
    assert_eq!(quit_snap["lifecycle"]["keepAwake"], false);
}
