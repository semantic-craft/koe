use super::common;
use crate::KoeRuntime;
use koe_client_services::recording_assets;
use koe_engine::product::{AnalysisState, RecordMode, RecordOrigin};
use serde_json::{json, Value};
use std::path::PathBuf;

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let dir = common::Sandbox::new("koe-navigation");
        let path = dir.0.clone();
        std::mem::forget(dir);
        Self(path)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn command(runtime: &mut KoeRuntime, command: Value) -> Value {
    serde_json::from_str(&runtime.dispatch_json(&command.to_string(), common::NOW)).unwrap()
}

#[test]
fn pending_recording_start_blocks_conflicting_commands_and_times_out() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    let first = command(&mut runtime, json!({"type":"device_start"}));
    assert!(first["error"].is_null());
    assert_eq!(first["device"]["busy"], true);
    assert!(command(&mut runtime, json!({"type":"device_start"}))["error"].is_string());
    assert!(
        command(&mut runtime, json!({"type":"device_download","fileId":7}))["error"].is_string()
    );
    runtime.poll_timers(15_000, 1800000015);
    assert_eq!(runtime.snapshot(1800000015)["device"]["busy"], true);
    assert_eq!(runtime.snapshot(1800000015)["device"]["stopping"], true);
    assert!(runtime.snapshot(1800000015)["error"]
        .as_str()
        .unwrap()
        .contains("未确认"));
    let mut stopped = vec![0x09, 0xff, 0, 0, 1, 0x18, 0x82, 11, 0, 0];
    stopped.push(koe_engine::frame::ProtocolFrame::checksum(&stopped));
    runtime.ingest_ble_chunk(&stopped, 1800000015);
    assert_eq!(runtime.snapshot(1800000015)["device"]["busy"], false);
    assert_eq!(runtime.snapshot(1800000015)["device"]["stopping"], false);
}

#[test]
fn back_and_background_playback_keep_navigation_and_errors_consistent() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let mut ids = Vec::new();
    for title in ["First", "Second"] {
        let record = command(
            &mut runtime,
            json!({"type":"create_note","title":title,"text":title}),
        );
        let id = record["selectedRecordId"].as_str().unwrap().to_string();
        let mut audio = koe_engine::wav::OpusWave::wav_header_with_rate(3200, 16000).to_vec();
        audio.extend(vec![0; 3200]);
        recording_assets::save_audio(&dir.0, &id, &audio).unwrap();
        assert!(
            command(&mut runtime, json!({"type":"playback","isPlaying":true}))["error"].is_null()
        );
        ids.push(id);
    }
    let back = command(&mut runtime, json!({"type":"back"}));
    assert_eq!(back["detail"]["id"], ids[0]);
    assert_eq!(back["playback"]["recordId"], ids[0]);
    assert_eq!(back["playback"]["isPlaying"], false);
    let failed = command(&mut runtime, json!({"type":"summarize","recordId":ids[0]}));
    assert!(failed["error"].is_string());
    let req_id = back["playback"]["requestId"].as_u64().unwrap();
    let receipt = runtime.report_playback_progress(&ids[0], req_id, 40, true, 100, 100);
    assert!(receipt.applied);
    let tick = runtime.snapshot(100);
    assert_eq!(tick["error"], failed["error"]);
}

#[test]
fn opening_source_in_current_record_invalidates_old_playback_progress() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.commit(|w| {
        w.insert_record("timed".into(), "Timed".into(), RecordOrigin::Microphone, 0, 100, 100)?;
        w.append_transcript("timed", "target", 50, 75, "fixture")?;
        Ok(())
    }).unwrap();
    let selected = command(&mut runtime, json!({"type":"select_record","recordId":"timed"}));
    let before = command(&mut runtime, json!({"type":"seek","positionMs":90}));
    let opened = command(&mut runtime, json!({"type":"open_source","recordId":"timed","segmentId":selected["detail"]["segments"][0]["id"]}));
    assert!(opened["error"].is_null(), "{}", opened["error"]);
    assert_eq!(opened["playback"]["positionMs"], 50);
    assert_ne!(opened["playback"]["requestId"], before["playback"]["requestId"]);
    let old_req = before["playback"]["requestId"].as_u64().unwrap();
    let receipt = runtime.report_playback_progress("timed", old_req, 90, false, 100, 100);
    assert!(!receipt.applied);
    let late = runtime.snapshot(100);
    assert_eq!(late["playback"]["positionMs"], 50);
}

#[test]
fn analysis_queue_retains_storage_failure_but_consumes_permanent_rejection() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let note = command(
        &mut runtime,
        json!({"type":"create_note","title":"Queue","text":"Keep the original source."}),
    );
    let id = note["selectedRecordId"].as_str().unwrap().to_string();
    runtime
        .processing
        .test_set_deepseek_ready_secret("   ");
    let mut configuration = runtime.store_state().provider.clone();
    configuration.chat_endpoint = "https://remote.invalid/chat".into();
    runtime
        .commit(|w| w.configure_provider(configuration))
        .unwrap();
    runtime
        .processing
        .test_auto_summarize_insert(id.clone());
    let block = koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "simulated blocked storage",
    );
    runtime.poll_timers(250, 1800000000);
    assert!(runtime.processing.is_auto_summarize_queued(&id));
    drop(block);
    runtime.poll_timers(250, 1800000000);
    runtime.poll_timers(250, 1800000000);
    assert!(runtime.processing.test_auto_summarize_snapshot().is_empty());
    assert!(runtime.processing.test_pending_is_empty());
    assert!(matches!(
        runtime.record(&id).unwrap().analysis,
        AnalysisState::Failed { .. }
    ));
    let revision = runtime.store_state().revision;
    runtime.poll_timers(250, 1800000000);
    assert_eq!(revision, runtime.store_state().revision);
}

fn rx_frame(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = koe_engine::frame::RX_MAGIC.to_vec();
    frame.extend_from_slice(&[1, cmd_type, cmd_id]);
    frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(koe_engine::frame::ProtocolFrame::checksum(&frame));
    frame
}

#[test]
fn connect_guide_transitions_to_onboarding_when_both_ecdh_and_telemetry_complete() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();

    let opened = command(&mut runtime, json!({"type": "device_open_guide"}));
    assert_eq!(opened["device"]["guide"]["mode"], "connect_guide");
    assert_eq!(opened["device"]["phase"], "disconnected");

    let scanning = command(
        &mut runtime,
        json!({"type": "device_event", "event": "scanning", "connectionId": "c1"}),
    );
    assert_eq!(scanning["device"]["phase"], "scanning");
    assert_eq!(scanning["device"]["state"], "正在查找录音豆");

    let connecting = command(
        &mut runtime,
        json!({"type": "device_event", "event": "connecting", "connectionId": "c1", "deviceName": "soundcore Work (CC:A3)"}),
    );
    assert_eq!(connecting["device"]["phase"], "connecting");
    assert_eq!(connecting["device"]["deviceName"], "soundcore Work (CC:A3)");

    let ready = command(
        &mut runtime,
        json!({"type": "device_event", "event": "ready", "connectionId": "c1"}),
    );
    assert_eq!(ready["device"]["phase"], "handshaking");
    assert_eq!(ready["device"]["connected"], false);
    let outbound = runtime.drain_outbound_ble_frames();
    assert_eq!(outbound.len(), 2);

    let mut payload = vec![0u8; 40];
    payload[0] = 1;
    payload[1] = 8;
    payload[2] = 1;
    payload[3..8].copy_from_slice(b"4.92.");
    payload[8..24].copy_from_slice(b"007f1d04cca30000");
    payload[24..28].copy_from_slice(&65536u32.to_le_bytes());
    payload[28..32].copy_from_slice(&32768u32.to_le_bytes());
    payload[32] = 0;
    payload[33..38].copy_from_slice(b"1.0.0");
    payload[38] = 9;
    let telemetry_frame = rx_frame(0x01, 0x01, &payload);
    runtime.ingest_ble_chunk(&telemetry_frame, 1800000001);

    let after_telemetry = runtime.snapshot(1800000001);
    assert_eq!(
        after_telemetry["device"]["phase"], "handshaking",
        "01/01 telemetry before 2E/01 ECDH must remain in handshaking"
    );
    assert_eq!(after_telemetry["device"]["connected"], false);
    assert_eq!(after_telemetry["device"]["batteryPercent"], 90);
    assert_eq!(after_telemetry["device"]["boxBatteryPercent"], 100);
    assert_eq!(after_telemetry["device"]["guide"]["mode"], "connect_guide");

    let client_pub = &outbound[0][9..74];
    let bean_priv = [0x24u8; 32];
    let bean_pub = koe_engine::crypto::DeviceCrypto::p256_public_key(&bean_priv).unwrap();
    let shared =
        koe_engine::crypto::DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, client_pub).unwrap();
    let mut ecdh_payload = Vec::with_capacity(97);
    ecdh_payload.extend_from_slice(&bean_pub);
    ecdh_payload.extend_from_slice(&shared);
    let ecdh_frame = rx_frame(0x2E, 0x01, &ecdh_payload);
    runtime.ingest_ble_chunk(&ecdh_frame, 1800000002);

    let connected = runtime.snapshot(1800000002);
    assert_eq!(connected["device"]["phase"], "connected");
    assert_eq!(connected["device"]["connected"], true);
    assert_eq!(connected["device"]["guide"]["mode"], "onboarding");
    assert_eq!(connected["device"]["guide"]["step"], 0);
    assert_eq!(connected["device"]["guide"]["title"], "连接成功");

    for expected_step in 1..=4 {
        let next = command(&mut runtime, json!({"type": "device_onboarding_next"}));
        assert_eq!(next["device"]["guide"]["mode"], "onboarding");
        assert_eq!(next["device"]["guide"]["step"], expected_step);
    }
    let finished = command(&mut runtime, json!({"type": "device_onboarding_next"}));
    assert!(finished["device"]["guide"].is_null());
}

#[test]
fn scanning_resets_stale_connecting_and_handshake_watchdog_retries() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();

    command(
        &mut runtime,
        json!({"type": "device_event", "event": "connecting", "connectionId": "stale-conn"}),
    );
    assert_eq!(
        runtime.snapshot(1800000000)["device"]["phase"],
        "connecting"
    );

    let rescan = command(
        &mut runtime,
        json!({"type": "device_event", "event": "scanning", "connectionId": "new-scan"}),
    );
    assert_eq!(rescan["device"]["phase"], "scanning");

    command(
        &mut runtime,
        json!({"type": "device_event", "event": "connecting", "connectionId": "fresh-conn"}),
    );
    command(
        &mut runtime,
        json!({"type": "device_event", "event": "ready", "connectionId": "fresh-conn"}),
    );
    let _ = runtime.drain_outbound_ble_frames();

    runtime.poll_timers(2_500, 1800000003);
    let retry_frames = runtime.drain_outbound_ble_frames();
    assert!(
        !retry_frames.is_empty(),
        "expected handshake watchdog to re-queue outbound handshake frames"
    );
}

#[test]
fn bean_all_day_keeps_its_mode_until_stop_acknowledgement() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    let started = command(&mut runtime, json!({"type":"start_capture_mode","mode":"all_day"}));
    assert_eq!(started["activeCapture"]["mode"], "all_day");
    let stopped = command(&mut runtime, json!({"type":"capture_action","action":"end"}));
    assert_eq!(stopped["device"]["stopping"], true);
    assert_eq!(stopped["activeCapture"]["mode"], "all_day");
    assert_eq!(stopped["activeCapture"]["phase"], "stopping");
    let mut acknowledged = vec![0x09, 0xff, 0, 0, 1, 0x18, 0x82, 11, 0, 0];
    acknowledged.push(koe_engine::frame::ProtocolFrame::checksum(&acknowledged));
    runtime.ingest_ble_chunk(&acknowledged, 1800000001);
    assert!(runtime.snapshot(1800000001)["activeCapture"].is_null());
}

#[test]
fn bean_meeting_stamps_record_mode() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    let started = command(
        &mut runtime,
        json!({"type":"start_capture_mode","mode":"meeting","stayOnPage":true}),
    );
    assert_eq!(started["section"], "today");
    runtime
        .device
        .test_captures_mut()
        .push_back(koe_engine::session::CaptureEvent::Started { file_id: 91 });
    runtime.process_capture_events(1800000005).unwrap();
    let live_id = runtime.capture.test_active_captures().get(&91).cloned().unwrap();
    assert_eq!(
        runtime.record(&live_id).unwrap().mode,
        RecordMode::Meeting
    );
}

fn split_voice_note(head_title: &str, tail_title: &str) -> (Sandbox, KoeRuntime) {
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let members = VoiceNoteMembers::new(
        "batch".into(),
        110_000,
        vec![
            VoiceNoteMember {
                record_id: "head".into(),
                start_ms: 0,
                end_ms: 105_000,
                file_offset_ms: 0,
            },
            VoiceNoteMember {
                record_id: "tail".into(),
                start_ms: 105_000,
                end_ms: 110_000,
                file_offset_ms: 500,
            },
        ],
        vec![500, 107_000, 109_000],
    );
    runtime
        .store
        .transact_voice_note(&["head", "tail"], members, |w| {
            for (id, duration) in [("head", 105_000), ("tail", 5000)] {
                let title = if id == "head" { head_title } else { tail_title };
                w.insert_record(id.into(), title.into(), RecordOrigin::Bean, 7, common::NOW, duration)?;
                w.set_record_mode(id, RecordMode::QuickNote)?;
                w.append_transcript(id, id, 200, 4900, "manual")?;
            }
            w.set_record_project("tail", Some("roadmap"))?;
            Ok(())
        })
        .unwrap();
    (dir, runtime)
}

#[test]
fn search_groups_voice_note_hits_and_reopens_the_matching_physical_sentence() {
    let (_dir, mut runtime) = split_voice_note("tail planning", "second fragment");
    for limit in [1, 10] {
        let result = command(
            &mut runtime,
            json!({"type":"search_records","query":"tail","limit":limit}),
        );
        let search = &result["recordSearch"];
        assert_eq!(search["totalHits"], 1);
        assert_eq!(search["hits"].as_array().unwrap().len(), 1);
        let hit = &search["hits"][0];
        assert_eq!(hit["record"]["id"], "tail");
        assert_eq!(hit["record"]["title"], "tail planning");
        assert_eq!(hit["record"]["durationMs"], 110_000);
        assert_eq!(hit["record"]["segmentCount"], 2);
        assert_eq!(hit["snippet"], "tail");
        assert_eq!(hit["startMs"], 105_200);
        assert_eq!(hit["matchedSegmentId"], "S1");
        let opened = command(
            &mut runtime,
            json!({"type":"open_source","recordId":hit["record"]["id"],
                "segmentId":hit["matchedSegmentId"]}),
        );
        assert_eq!(opened["focusSegmentId"], "S2");
        assert_eq!(opened["playback"]["isPlaying"], false);
        let back = command(&mut runtime, json!({"type":"back"}));
        assert_eq!(back["recordSearch"], *search);
    }
}

#[test]
fn voice_note_metadata_matches_use_the_single_entry_even_when_only_the_tail_matches() {
    let (_dir, mut runtime) = split_voice_note("planning", "second fragment");
    for query in ["roadmap", "mode:quick_note"] {
        let result = command(&mut runtime, json!({"type":"search_records","query":query}));
        let search = &result["recordSearch"];
        assert_eq!(search["totalHits"], 1);
        let hit = &search["hits"][0];
        assert_eq!(hit["record"]["id"], "head");
        assert_eq!(hit["record"]["title"], "planning");
        assert!(hit["matchedSegmentId"].is_null());
    }
}

#[test]
fn voice_source_follows_the_physical_file_and_note_sentence_in_both_directions() {
    let (dir, mut runtime) = split_voice_note("head", "tail");
    let mut audio = koe_engine::wav::OpusWave::wav_header_with_rate(192_000, 16_000).to_vec();
    audio.extend(vec![0; 192_000]);
    recording_assets::save_audio(&dir.0, "tail", &audio).unwrap();
    let selected = command(&mut runtime, json!({"type":"select_record","recordId":"tail"}));
    let version = selected["detail"]["inputVersion"].as_u64().unwrap();
    let play = json!({"type":"playback","isPlaying":true});
    assert_eq!(command(&mut runtime, play.clone())["playback"]["isPlaying"], true);
    let legacy = json!({"type":"open_source","recordId":"tail","segmentId":"S1"});
    let source = command(&mut runtime, legacy);
    assert_eq!(source["focusSegmentId"], "S2");
    assert_eq!(source["playback"]["positionMs"], 700);
    assert_eq!(source["playback"]["isPlaying"], false);
    command(&mut runtime, json!({"type":"back"}));
    let mark = |ms, input| json!({
        "type":"open_voice_source","recordId":"tail","segmentId":"S1",
        "inputVersion":input,"markMs":ms
    });
    for invalid in [mark(107_000, version + 1), mark(500, version), mark(108_000, version)] {
        let result = command(&mut runtime, invalid);
        assert!(!result["error"].is_null());
        assert!(result["focusSegmentId"].is_null());
    }
    for (ms, position) in [(107_000, 2500), (109_000, 4500)] {
        let opened = command(&mut runtime, mark(ms, version));
        assert!(opened["error"].is_null(), "{}", opened["error"]);
        assert_eq!(opened["focusSegmentId"], "S2");
        assert_eq!(opened["playback"]["isPlaying"], false);
        let playing = command(&mut runtime, play.clone());
        assert_eq!(playing["playback"]["recordId"], "tail");
        assert_eq!(playing["playback"]["positionMs"], position);
        assert_eq!(playing["playback"]["isPlaying"], true);
        let back = command(&mut runtime, json!({"type":"back"}));
        assert_eq!(back["selectedRecordId"], "tail");
        assert!(back["focusSegmentId"].is_null());
        assert_eq!(back["playback"]["isPlaying"], false);
    }
    let missing = command(&mut runtime, json!({"type":"open_source","recordId":"head","segmentId":"S1"}));
    assert_eq!(missing["focusSegmentId"], "S1");
    let unavailable = command(&mut runtime, play);
    assert!(!unavailable["error"].is_null());
    assert_eq!(unavailable["playback"]["isPlaying"], false);
}

#[test]
fn voice_source_keeps_the_reading_entry_while_switching_files_and_marks() {
    let (dir, mut runtime) = split_voice_note("planning", "closing");
    let mut audio = koe_engine::wav::OpusWave::wav_header_with_rate(192_000, 16_000).to_vec();
    audio.extend(vec![0; 192_000]);
    for id in ["head", "tail"] {
        recording_assets::save_audio(&dir.0, id, &audio).unwrap();
    }
    let selected = command(&mut runtime, json!({"type":"select_record","recordId":"head"}));
    let version = &selected["detail"]["inputVersion"];
    let tail = |ms| json!({
        "type":"open_voice_source","recordId":"tail","segmentId":"S1",
        "inputVersion":version,"markMs":ms,"detailId":"head"
    });
    let head = json!({
        "type":"open_voice_source","recordId":"head","segmentId":"S1","inputVersion":version
    });
    let play = json!({"type":"playback","isPlaying":true});
    for (source, focus, file, position) in [
        (tail(107_000), "S2", "tail", 2500),
        (tail(109_000), "S2", "tail", 4500),
        (tail(109_000), "S2", "tail", 4500),
        (head.clone(), "S1", "head", 200),
        (tail(107_000), "S2", "tail", 2500),
    ] {
        let opened = command(&mut runtime, source);
        assert!(opened["error"].is_null(), "{}", opened["error"]);
        assert_eq!(opened["selectedRecordId"], "head");
        assert_eq!(opened["detail"]["id"], "head");
        assert_eq!(opened["detail"]["title"], "planning");
        assert_eq!(opened["focusSegmentId"], focus);
        assert_eq!(opened["playback"]["recordId"], file);
        assert_eq!(opened["playback"]["positionMs"], position);
        assert_eq!(opened["playback"]["isPlaying"], false);
        let playing = command(&mut runtime, play.clone());
        assert_eq!(playing["playback"]["recordId"], file);
        assert_eq!(playing["playback"]["isPlaying"], true);
    }
    let mut invalid = tail(109_000);
    invalid["detailId"] = json!("missing");
    let rejected = command(&mut runtime, invalid);
    assert!(!rejected["error"].is_null());
    assert_eq!(rejected["focusSegmentId"], "S2");
    assert_eq!(rejected["playback"]["isPlaying"], true);
    assert_eq!(rejected["playback"]["positionMs"], 2500);
    let seek = command(&mut runtime, json!({"type":"seek","positionMs":3500}));
    assert_eq!(seek["playback"]["recordId"], "tail");
    assert_eq!(seek["playback"]["positionMs"], 3500);
    let back = command(&mut runtime, json!({"type":"back"}));
    assert_eq!(back["detail"]["id"], "head");
    assert!(back["focusSegmentId"].is_null());
    assert_eq!(back["playback"]["recordId"], "head");
    assert_eq!(back["playback"]["isPlaying"], false);

    command(&mut runtime, tail(107_000));
    command(&mut runtime, head);
    let playing = command(&mut runtime, play);
    assert_eq!(playing["playback"]["recordId"], "head");
    assert_eq!(playing["playback"]["isPlaying"], true);
    let back = command(&mut runtime, json!({"type":"back"}));
    assert!(back["focusSegmentId"].is_null());
    assert_eq!(back["playback"]["isPlaying"], false);
}

#[test]
fn voice_source_rejects_unrelated_or_stale_reading_entries_before_navigation() {
    let (_dir, mut runtime) = split_voice_note("planning", "closing");
    let other = command(&mut runtime, json!({"type":"create_note","title":"other","text":"other"}));
    let other_id = other["selectedRecordId"].as_str().unwrap();
    let selected = command(&mut runtime, json!({"type":"select_record","recordId":"head"}));
    let version = selected["detail"]["inputVersion"].as_u64().unwrap();
    let source = |detail, input| json!({
        "type":"open_voice_source","recordId":"tail","segmentId":"S1",
        "inputVersion":input,"detailId":detail
    });
    let unrelated = json!({
        "type":"open_voice_source","recordId":other_id,"segmentId":"S1",
        "inputVersion":other["detail"]["inputVersion"],"detailId":"head"
    });
    for invalid in [
        source(other_id, version),
        source("missing", version),
        source("head", version + 1),
        unrelated,
    ] {
        let rejected = command(&mut runtime, invalid);
        assert!(!rejected["error"].is_null());
        assert_eq!(rejected["detail"]["id"], "head");
        assert!(rejected["focusSegmentId"].is_null());
        assert_eq!(rejected["playback"], selected["playback"]);
    }
    let old = command(&mut runtime, json!({
        "type":"open_voice_source","recordId":"tail","segmentId":"S1","inputVersion":version
    }));
    assert_eq!(old["detail"]["id"], "tail");
    assert_eq!(old["focusSegmentId"], "S2");
    let trashed = command(&mut runtime, json!({"type":"trash_record","recordId":"head"}));
    assert!(trashed["error"].is_null());
    let rejected = command(&mut runtime, source("head", version));
    assert!(!rejected["error"].is_null());
    assert_eq!(rejected["selectedRecordId"], trashed["selectedRecordId"]);
    assert_eq!(rejected["playback"], trashed["playback"]);
}

#[test]
fn untimed_source_can_be_read_but_never_plays_from_zero() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let note = command(&mut runtime, json!({"type":"create_note","title":"text","text":"untimed"}));
    let id = note["selectedRecordId"].as_str().unwrap();
    let mut audio = koe_engine::wav::OpusWave::wav_header_with_rate(3200, 16000).to_vec();
    audio.extend(vec![0; 3200]);
    recording_assets::save_audio(&dir.0, id, &audio).unwrap();
    let opened = command(&mut runtime, json!({"type":"open_source","recordId":id,"segmentId":"S1"}));
    assert_eq!(opened["focusSegmentId"], "S1");
    assert!(!opened["playback"]["isPlaying"].as_bool().unwrap());
    let play = command(&mut runtime, json!({"type":"playback","isPlaying":true}));
    assert!(!play["error"].is_null());
    assert_eq!(play["playback"]["isPlaying"], false);
}
