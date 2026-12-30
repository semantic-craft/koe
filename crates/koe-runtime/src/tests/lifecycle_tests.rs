use super::common;
use crate::{credentials, KoeRuntime, MicrophonePcmChunk, PcmIngestStatus, RecordQuery, RuntimeEnv};
use koe_client_providers::{ProviderEvent, ProviderOutput, TranscriptSegment};
use koe_client_services::recording_assets;
use koe_engine::{
    crypto::{AesCtrStreamDecrypt, DeviceCrypto},
    product::{AnalysisStage, RecordOrigin},
    session::REAL_OPUS_20MS_440HZ_PACKET,
    transport::OPUS_FRAME_BYTES,
};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

const NOW: u64 = common::NOW;
const SESSION_KEY: [u8; 32] = [0x55; 32];
const FILE_KEY: [u8; 32] = [0x22; 32];
const FILE_NONCE: [u8; 16] = [0x23; 16];
struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let dir = common::Sandbox::new("koe-lifecycle");
        let path = dir.0.clone();
        std::mem::forget(dir);
        Self(path)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn dispatch(runtime: &mut KoeRuntime, command: Value) -> Value {
    serde_json::from_str(&runtime.dispatch_json(&command.to_string(), NOW)).unwrap()
}
fn rx(group: u8, command: u8, payload: &[u8]) -> Vec<u8> {
    common::build_rx_frame(group, command, payload)
}
fn audio(sequence: u32) -> Vec<u8> {
    let mut payload = sequence.to_le_bytes().to_vec();
    payload.push(0);
    let mut opus = [0; OPUS_FRAME_BYTES];
    opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    payload.extend_from_slice(&opus);
    payload.push(0);
    rx(0x1a, 0x08, &payload)
}
fn live(runtime: &mut KoeRuntime) -> String {
    runtime.ingest_ble_chunk(&rx(0x1a, 0x06, &912u32.to_le_bytes()), NOW);
    runtime.drain_outbound_ble_frames();
    runtime.ingest_ble_chunk(&audio(0), NOW);
    runtime.query_headers(RecordQuery::All).into_iter().map(|r| r.id().to_owned()).next().unwrap()
}
fn keep_awake(runtime: &KoeRuntime) -> bool {
    runtime.snapshot(NOW)["lifecycle"]["keepAwake"]
        .as_bool()
        .unwrap_or(false)
}
fn quit_phase(runtime: &KoeRuntime) -> String {
    runtime.snapshot(NOW)["lifecycle"]["quitPhase"]
        .as_str()
        .unwrap_or("ready")
        .into()
}
fn queue_transcript(runtime: &mut KoeRuntime, id: &str, operation: u64, text: &str) {
    let key = runtime
        .store
        .transact(|w| w.begin_analysis(id, AnalysisStage::Transcribing))
        .unwrap();
    runtime
        .processing
        .test_queue_pending_transcription(operation, key);
    runtime.processing.test_push_completed(ProviderEvent {
        operation_id: operation,
        record_id: id.into(),
        result: Ok(ProviderOutput::Transcript {
            segments: vec![TranscriptSegment {
                text: text.into(),
                start_ms: 0,
                end_ms: 20,
                speaker: None,
            }],
        }),
    });
}

#[test]
fn overlapping_capture_and_provider_hold_activity_until_both_are_durable() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = live(&mut runtime);
    queue_transcript(&mut runtime, &id, 10, "Persist this result");
    assert!(
        keep_awake(&runtime),
        "owned audio and result must hold system activity"
    );
    runtime.poll_timers(0, NOW);
    assert!(
        keep_awake(&runtime),
        "finishing provider cannot release active recording"
    );
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW);
    runtime.poll_timers(2_000, NOW + 2);
    assert_eq!(quit_phase(&runtime), "ready");
    assert!(!keep_awake(&runtime));
    assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
    drop(runtime);
    let reopened = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(
        reopened
            .record(&id)
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .text,
        "Persist this result"
    );
}

#[test]
fn quit_waits_for_late_audio_and_durable_asset() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = live(&mut runtime);
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    assert_ne!(
        quit_phase(&runtime),
        "ready",
        "quit must not drop an in-memory recording"
    );
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW);
    runtime.poll_timers(1_900, NOW + 1);
    runtime.ingest_ble_chunk(&audio(1), NOW + 1);
    runtime.poll_timers(1_900, NOW + 2);
    assert_ne!(quit_phase(&runtime), "ready");
    runtime.poll_timers(100, NOW + 3);
    assert_eq!(quit_phase(&runtime), "ready");
    assert!(runtime.device.test_session().has_disk_custody(912));
    assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
}

#[test]
fn failed_asset_save_blocks_quit_until_retry_even_after_error_is_cleared() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = live(&mut runtime);
    fs::write(dir.0.join("audio"), b"storage fault").unwrap();
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW);
    runtime.poll_timers(2_000, NOW + 2);
    assert_eq!(
        quit_phase(&runtime),
        "blocked",
        "failed audio persistence must veto exit"
    );
    dispatch(&mut runtime, json!({"type":"clear_error"}));
    assert_eq!(quit_phase(&runtime), "blocked");
    assert!(keep_awake(&runtime));
    fs::remove_file(dir.0.join("audio")).unwrap();
    runtime.poll_timers(0, NOW + 3);
    assert_eq!(quit_phase(&runtime), "ready");
    assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
}

#[test]
fn quit_preserves_completed_result_until_metadata_save_succeeds() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "r".into(),
                "Record".into(),
                RecordOrigin::ImportedAudio,
                0,
                NOW,
                20,
            )
        })
        .unwrap();
    queue_transcript(&mut runtime, "r", 11, "Late durable result");
    let block = koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "simulated blocked storage",
    );
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    runtime.poll_timers(0, NOW);
    assert_eq!(quit_phase(&runtime), "blocked");
    assert!(keep_awake(&runtime));
    assert!(runtime
        .record("r")
        .unwrap()
        .aggregate
        .spine
        .is_empty());
    drop(block);
    runtime.poll_timers(0, NOW);
    assert_eq!(quit_phase(&runtime), "ready");
    drop(runtime);
    let reopened = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(
        reopened
            .record("r")
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .text,
        "Late durable result"
    );
}

#[test]
fn cancelling_quit_allows_work_and_keeps_late_results_on_original_record() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "r".into(),
                "Record".into(),
                RecordOrigin::ImportedAudio,
                0,
                NOW,
                20,
            )
        })
        .unwrap();
    queue_transcript(&mut runtime, "r", 12, "Original record only");
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    let denied = dispatch(
        &mut runtime,
        json!({"type":"create_note","title":"No", "text":"not started"}),
    );
    assert!(
        denied["error"].is_string(),
        "new work must not race the exit drain"
    );
    dispatch(&mut runtime, json!({"type":"cancel_quit"}));
    let allowed = dispatch(
        &mut runtime,
        json!({"type":"create_note","title":"New", "text":"new record"}),
    );
    assert!(allowed["error"].is_null());
    runtime.poll_timers(0, NOW);
    assert_eq!(quit_phase(&runtime), "running");
    assert_eq!(
        runtime
            .record("r")
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .text,
        "Original record only"
    );
    assert_eq!(
        runtime
            .record(allowed["selectedRecordId"].as_str().unwrap())
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .text,
        "new record"
    );
}

#[test]
fn quit_and_stop_always_wait_for_device_stop_confirmation() {
    enum Case {
        UnconfirmedStart,
        ManualStop,
        RetryUnconfirmedStop,
    }
    for case in [
        Case::UnconfirmedStart,
        Case::ManualStop,
        Case::RetryUnconfirmedStop,
    ] {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        match case {
            Case::UnconfirmedStart => {
                runtime.device.test_session_mut().set_session_key([0x55; 32]);
                dispatch(&mut runtime, json!({"type":"device_start"}));
                dispatch(&mut runtime, json!({"type":"request_quit"}));
                runtime.drain_outbound_ble_frames();
                runtime.poll_timers(5_000, NOW + 5);
                assert_ne!(
                    quit_phase(&runtime),
                    "ready",
                    "sending stop is not confirmation that pending recording stopped"
                );
                runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW + 5);
                assert_eq!(quit_phase(&runtime), "ready");
            }
            Case::ManualStop => {
                live(&mut runtime);
                dispatch(&mut runtime, json!({"type":"device_stop"}));
                dispatch(&mut runtime, json!({"type":"request_quit"}));
                runtime.poll_timers(2_000, NOW + 2);
                assert_ne!(
                    quit_phase(&runtime),
                    "ready",
                    "manual stop must not bypass stop confirmation"
                );
                runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW + 2);
                assert_eq!(quit_phase(&runtime), "ready");
            }
            Case::RetryUnconfirmedStop => {
                live(&mut runtime);
                dispatch(&mut runtime, json!({"type":"device_stop"}));
                runtime.drain_outbound_ble_frames();
                runtime.poll_timers(1_500, NOW + 1);
                dispatch(&mut runtime, json!({"type":"device_stop"}));
                let frames = runtime.drain_outbound_ble_frames();
                assert!(frames.iter().any(|f| f.get(5..7) == Some(&[0x18, 0x82])));
                runtime.poll_timers(500, NOW + 2);
                assert!(
                    !runtime.device.test_session().has_disk_custody(912),
                    "18/82 [02] device pause without state == 0 seal must not earn disk custody"
                );
                dispatch(&mut runtime, json!({"type":"request_quit"}));
                assert_ne!(quit_phase(&runtime), "ready");
                runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW + 2);
                assert_eq!(quit_phase(&runtime), "ready");
            }
        }
    }
}

fn encrypted_audio(sequence: u32) -> Vec<u8> {
    let mut payload = sequence.to_le_bytes().to_vec();
    payload.push(0);
    let mut opus = [0; OPUS_FRAME_BYTES];
    opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    AesCtrStreamDecrypt::new(&FILE_KEY, &FILE_NONCE)
        .unwrap()
        .decrypt_contiguous_in_place(&mut opus, sequence);
    payload.extend_from_slice(&opus);
    payload.push(0);
    rx(0x1a, 0x08, &payload)
}

fn file_head(file_id: u32, size: u32) -> Vec<u8> {
    let session_nonce = [0x33; 16];
    let mut key_material = b"soundcored3200".to_vec();
    key_material.extend_from_slice(&FILE_KEY);
    let wrapped_key =
        DeviceCrypto::aes_ctr_decrypt(&key_material, &SESSION_KEY, &session_nonce).unwrap();
    let mut payload = file_id.to_le_bytes().to_vec();
    payload.extend_from_slice(&size.to_le_bytes());
    payload.extend_from_slice(&FILE_NONCE);
    payload.extend_from_slice(&wrapped_key);
    payload.extend_from_slice(&session_nonce);
    payload.push(0);
    rx(0x1a, 0x07, &payload)
}
fn catalog(file_id: u32) -> Vec<u8> {
    let mut payload = 1u16.to_le_bytes().to_vec();
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&40u32.to_le_bytes());
    payload.extend_from_slice(&(NOW as u32 + 1).to_le_bytes());
    rx(0x1b, 0x0e, &payload)
}

#[test]
fn quit_salvages_zero_live_audio_without_starting_unrelated_catalog_work() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key(SESSION_KEY);
    dispatch(&mut runtime, json!({"type":"device_start"}));
    runtime.ingest_ble_chunk(&file_head(913, 0), NOW);
    let id = runtime.query_headers(RecordQuery::All).into_iter().map(|r| r.id().to_owned()).next().unwrap();
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW);
    runtime.ingest_ble_chunk(&catalog(913), NOW + 1);
    runtime.poll_timers(2_000, NOW + 2);
    assert_ne!(quit_phase(&runtime), "ready");
    runtime.ingest_ble_chunk(&file_head(913, 166), NOW + 2);
    runtime.ingest_ble_chunk(&encrypted_audio(0), NOW + 2);
    runtime.ingest_ble_chunk(&rx(0x1a, 0x0a, &913u32.to_le_bytes()), NOW + 2);
    runtime.poll_timers(0, NOW + 2);
    assert_eq!(quit_phase(&runtime), "ready");
    assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
    runtime.ingest_ble_chunk(&catalog(999), NOW + 3);
    assert_eq!(
        quit_phase(&runtime),
        "ready",
        "unrelated next file must wait for next launch"
    );
    assert!(!runtime.device.test_session().status().has_active_file);
}

fn stop_empty_live_before_catalog(runtime: &mut KoeRuntime, file_id: u32) -> String {
    runtime.device.test_session_mut().set_session_key(SESSION_KEY);
    dispatch(runtime, json!({"type":"device_start"}));
    runtime.ingest_ble_chunk(&file_head(file_id, 0), NOW);
    let id = runtime.query_headers(RecordQuery::All).into_iter().map(|r| r.id().to_owned()).next().unwrap();
    dispatch(runtime, json!({"type":"request_quit"}));
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW);
    id
}

fn reply_to_pending_catalog(runtime: &mut KoeRuntime, response: &[u8]) {
    // Stop notifications may coalesce one follow-up catalog refresh.
    for _ in 0..2 {
        if runtime.device.test_session().is_catalog_loading() {
            runtime.ingest_ble_chunk(response, NOW + 2);
        }
    }
    assert!(!runtime.device.test_session().is_catalog_loading());
}

#[test]
fn quiet_drain_before_catalog_reply_waits_for_salvage_and_preserves_record_identity() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = stop_empty_live_before_catalog(&mut runtime, 913);
    runtime.poll_timers(2_000, NOW + 2);
    assert!(!runtime.device.test_session().status().has_active_file);
    assert!(
        runtime.speech.test_sessions().is_empty(),
        "fixture must rely on catalog custody, not an ASR session"
    );
    assert_eq!(
        quit_phase(&runtime),
        "draining",
        "the OS must not quit while the matching catalog is still pending"
    );
    assert!(runtime.quit_blocker_codes().contains(&"pending_captures"));
    assert!(runtime.device.test_session().is_catalog_loading());

    reply_to_pending_catalog(&mut runtime, &catalog(913));
    assert!(runtime.device.test_session().is_file_in_flight(913));
    assert_eq!(quit_phase(&runtime), "draining");
    runtime.ingest_ble_chunk(&file_head(913, 166), NOW + 2);
    runtime.ingest_ble_chunk(&encrypted_audio(0), NOW + 2);
    runtime.ingest_ble_chunk(&rx(0x1a, 0x0a, &913u32.to_le_bytes()), NOW + 2);
    assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
    assert_eq!(quit_phase(&runtime), "ready");
}

#[test]
fn fresh_catalog_without_match_reaps_empty_record_despite_stale_matching_entry() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = stop_empty_live_before_catalog(&mut runtime, 913);
    runtime.ingest_ble_chunk(&catalog(913), NOW);
    runtime.device.test_refresh();
    assert!(runtime.device.test_session().is_catalog_loading());
    runtime.poll_timers(2_000, NOW + 2);
    assert!(runtime.device.test_session().is_catalog_loading());
    assert!(runtime.record(&id).is_some());

    reply_to_pending_catalog(&mut runtime, &rx(0x1b, 0x0e, &[0, 0]));
    assert!(!runtime.device.test_session().status().has_active_file);
    assert!(
        runtime.record(&id).is_none(),
        "fresh catalog excludes the old placeholder"
    );
    assert!(!runtime.store_state().is_bean_file_purged(913));
    assert_eq!(quit_phase(&runtime), "ready");
}

#[test]
fn disconnected_offline_pull_blocks_quit_until_reconnected_and_saved() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_set_connection(Some("fixture".into()));
    runtime.device.test_session_mut().set_session_key(SESSION_KEY);
    runtime.ingest_ble_chunk(&catalog(914), NOW);
    runtime.ingest_ble_chunk(&file_head(914, 332), NOW);
    runtime.ingest_ble_chunk(&encrypted_audio(0), NOW);
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    dispatch(
        &mut runtime,
        json!({"type":"device_event","event":"disconnected","connectionId":"fixture"}),
    );
    assert_eq!(quit_phase(&runtime), "blocked");
    dispatch(&mut runtime, json!({"type":"cancel_quit"}));
    assert_eq!(quit_phase(&runtime), "running");
    runtime.device.test_session_mut().set_session_key(SESSION_KEY);
    assert!(runtime.device.test_session_mut().resume_offline_pull().is_some());
    runtime.ingest_ble_chunk(&file_head(914, 332), NOW);
    runtime.ingest_ble_chunk(&encrypted_audio(1), NOW);
    runtime.ingest_ble_chunk(&rx(0x1a, 0x0a, &914u32.to_le_bytes()), NOW);
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    assert_eq!(quit_phase(&runtime), "ready");
    assert!(runtime.device.test_session().has_disk_custody(914));
    let id = runtime.query_headers(RecordQuery::All).into_iter().map(|r| r.id()).next().unwrap();
    let mut packet = [0; OPUS_FRAME_BYTES];
    packet[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    assert_eq!(
        fs::read(recording_assets::opus_path(&dir.0, id).unwrap()).unwrap(),
        koe_engine::ogg_opus::OggOpus::mux_raw_frames(&packet.repeat(2))
    );
}

#[test]
fn repeated_quit_does_not_restart_the_audio_quiet_window() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    live(&mut runtime);
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW);
    runtime.poll_timers(1_500, NOW + 1);
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    runtime.poll_timers(500, NOW + 2);
    assert_eq!(quit_phase(&runtime), "ready");
    assert!(!keep_awake(&runtime));
    assert!(runtime.device.test_session().has_disk_custody(912));
}

#[test]
fn cancel_then_new_request_rejects_late_old_success_and_failure() {
    for late_failure in [false, true] {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    "r".into(),
                    "Record".into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    NOW,
                    20,
                )
            })
            .unwrap();
        queue_transcript(&mut runtime, "r", 20, "Must be ignored");
        if late_failure {
            runtime
                .processing
                .test_fail_front_completed("Old request failed");
        }
        dispatch(&mut runtime, json!({"type":"request_quit"}));
        dispatch(&mut runtime, json!({"type":"cancel_quit"}));
        let old_key = runtime
            .processing
            .test_pending_transcription_key(20)
            .unwrap();
        runtime
            .commit(|w| w.fail_analysis(&old_key, "Cancelled for retry"))
            .unwrap();
        queue_transcript(&mut runtime, "r", 21, "Only current result");
        dispatch(&mut runtime, json!({"type":"request_quit"}));
        runtime.poll_timers(0, NOW);
        assert_eq!(
            quit_phase(&runtime),
            "ready",
            "stale failure must not strand quit"
        );
        assert_eq!(
            runtime
                .record("r")
                .unwrap()
                .aggregate
                .spine
                .first()
                .unwrap()
                .text,
            "Only current result"
        );
    }
}

#[test]
fn idle_quit_does_not_start_unconfigured_automatic_work() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .processing
        .test_auto_summarize_insert("absent".into());
    assert!(!keep_awake(&runtime));
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    assert_eq!(quit_phase(&runtime), "ready");
    runtime.poll_timers(0, NOW);
    assert_eq!(quit_phase(&runtime), "ready");
}

#[cfg(unix)]
#[test]
fn uncertain_commit_never_grants_quit_even_after_cancel_and_error_clear() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let original = fs::metadata(&dir.0).unwrap().permissions();
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o300)).unwrap();
    let saved = dispatch(
        &mut runtime,
        json!({"type":"create_note","title":"Uncertain", "text":"Retain evidence"}),
    );
    fs::set_permissions(&dir.0, original).unwrap();
    assert!(saved["error"]
        .as_str()
        .unwrap()
        .contains("无法确认保存结果"));
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    assert_eq!(quit_phase(&runtime), "blocked");
    dispatch(&mut runtime, json!({"type":"cancel_quit"}));
    dispatch(&mut runtime, json!({"type":"clear_error"}));
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    runtime.poll_timers(0, NOW);
    assert_eq!(quit_phase(&runtime), "blocked");
    assert!(keep_awake(&runtime));
}

#[test]
fn lost_stop_reply_is_retried_after_reconnect_and_cancel_remains_usable() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_set_connection(Some("fixture".into()));
    runtime.device.test_session_mut().set_session_key([0x55; 32]);
    live(&mut runtime);
    dispatch(&mut runtime, json!({"type":"request_quit"}));
    runtime.drain_outbound_ble_frames();
    dispatch(
        &mut runtime,
        json!({"type":"device_event","event":"disconnected","connectionId":"fixture"}),
    );
    runtime.poll_timers(0, NOW);
    assert_eq!(quit_phase(&runtime), "blocked");
    dispatch(&mut runtime, json!({"type":"cancel_quit"}));
    runtime.device.test_set_connection(Some("reconnected".into()));
    runtime.device.test_session_mut().set_session_key([0x55; 32]);
    runtime
        .device
        .test_accept(koe_engine::session::SessionIngestOutcome {
            session_key_established: true,
            ..Default::default()
        });
    let retried = runtime.drain_outbound_ble_frames();
    assert!(
        retried.iter().any(|f| f.get(5..7) == Some(&[0x18, 0x82])),
        "reconnect must resend unconfirmed stop"
    );
    assert_eq!(
        runtime.snapshot(NOW)["device"]["stopping"],
        true,
        "native host must expose the stop/retry action until confirmation"
    );
    runtime.ingest_ble_chunk(&catalog(999), NOW);
    assert!(
        !runtime.device.test_session().status().has_active_file,
        "automatic pull must also wait for stop confirmation"
    );
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW);
    assert!(runtime.device.test_session().is_file_in_flight(999));
    runtime.ingest_ble_chunk(&file_head(999, 166), NOW);
    runtime.ingest_ble_chunk(&encrypted_audio(0), NOW);
    runtime.ingest_ble_chunk(&rx(0x1a, 0x0a, &999u32.to_le_bytes()), NOW);
    let started = dispatch(&mut runtime, json!({"type":"device_start"}));
    assert!(started["error"].is_null(), "{started}");
}

#[test]
fn failed_bean_save_keeps_the_active_mode_until_audio_is_durable() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    let started = dispatch(&mut runtime, json!({"type":"start_capture_mode","mode":"quick_note"}));
    assert_eq!(started["activeCapture"]["mode"], "quick_note");
    let id = live(&mut runtime);
    fs::write(dir.0.join("audio"), b"storage fault").unwrap();
    dispatch(&mut runtime, json!({"type":"capture_action","action":"end"}));
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[0]), NOW);
    runtime.poll_timers(2_000, NOW + 2);
    let blocked = runtime.snapshot(NOW + 2);
    assert_eq!(blocked["activeCapture"]["mode"], "quick_note");
    assert_eq!(blocked["activeCapture"]["phase"], "stopping");
    assert!(blocked["activeCapture"]["error"].is_string());
    fs::remove_file(dir.0.join("audio")).unwrap();
    runtime.poll_timers(0, NOW + 3);
    assert!(runtime.snapshot(NOW + 3)["activeCapture"].is_null());
    assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
}

#[test]
fn idle_poll_timers_does_not_bump_generation_while_lifecycle_transitions_do() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let base_gen = runtime.generation();
    let initial_lifecycle = runtime.snapshot(NOW)["lifecycle"].clone();
    assert_eq!(
        json!({
            "keepAwake": false,
            "quitPhase": "running",
            "message": Value::Null,
            "windowRequestSeq": 0,
            "windowRequestAction": Value::Null
        }),
        initial_lifecycle
    );

    runtime.poll_timers(250, NOW);
    assert_eq!(runtime.generation(), base_gen);
    assert_eq!(runtime.snapshot(NOW)["lifecycle"], initial_lifecycle);

    let after_quit = dispatch(&mut runtime, json!({"type": "request_quit"}));
    assert!(runtime.generation() > base_gen);
    assert_ne!(after_quit["lifecycle"], initial_lifecycle);
    assert_eq!(after_quit["lifecycle"]["quitPhase"], "ready");
    assert_eq!(runtime.snapshot(NOW)["lifecycle"]["quitPhase"], "ready");
}

#[test]
fn ingest_microphone_pcm_preserves_active_error_and_notice() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    dispatch(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    let started = dispatch(
        &mut runtime,
        json!({"type":"start_microphone","inputId":"","includeSystem":false}),
    );
    let record_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let session_id = started["microphone"]["sessionId"].as_str().unwrap().to_owned();
    dispatch(
        &mut runtime,
        json!({"type":"microphone_started","recordId":record_id,"sessionId":session_id,"lane":"microphone","sampleRate":16000}),
    );

    let failed = dispatch(
        &mut runtime,
        json!({"type":"select_record","recordId":"missing-record-id"}),
    );
    assert!(failed["error"].is_string());
    let expected_error = failed["error"].as_str().unwrap().to_owned();

    let samples = vec![200i16; 320];
    let r0 = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 0,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: NOW,
    });
    assert_eq!(r0.status, PcmIngestStatus::Accepted);
    assert_eq!(
        runtime.snapshot(NOW)["error"].as_str(),
        Some(expected_error.as_str())
    );

    let noted = dispatch(
        &mut runtime,
        json!({"type":"create_note","title":"Live Note","text":"Keep notice","stayOnPage":true}),
    );
    assert!(noted["notice"].is_string());
    let expected_notice = noted["notice"].as_str().unwrap().to_owned();

    let r1 = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 1,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: NOW + 1,
    });
    assert_eq!(r1.status, PcmIngestStatus::Accepted);
    assert_eq!(
        runtime.snapshot(NOW + 1)["notice"].as_str(),
        Some(expected_notice.as_str())
    );
}

#[test]
fn poll_timers_during_quit_does_not_purge_expired_trash() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let created = dispatch(
        &mut runtime,
        json!({"type":"create_note","title":"Expiring","text":"Hold during quit"}),
    );
    let record_id = created["selectedRecordId"].as_str().unwrap().to_owned();
    dispatch(&mut runtime, json!({"type":"trash_record","recordId":record_id}));
    assert!(runtime.record(&record_id).unwrap().is_trashed());

    dispatch(&mut runtime, json!({"type":"request_quit"}));
    assert!(runtime.is_quitting());

    let after_retention = NOW + (31 * 86_400);
    runtime.poll_timers(250, after_retention);
    assert!(
        runtime.record(&record_id).is_some(),
        "poll_timers must not purge expired trash records while quitting"
    );
}

#[cfg(target_vendor = "apple")]
#[test]
fn offline_busy_requests_one_link_reset_then_waits_for_reconnect() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    dispatch(
        &mut runtime,
        json!({"type":"device_event","event":"connecting","connectionId":"c-1"}),
    );
    let session = runtime.device.test_session_mut();
    session.set_session_key(SESSION_KEY);
    session.connection_phase = koe_engine::session::ConnectionPhaseTag::Connected;
    session.begin_offline_pull(501, 4_000);
    runtime.ingest_ble_chunk(&rx(0x1A, 7, &[0, 0, 0, 0, 0, 0, 0, 0, 4]), NOW);
    let snap = runtime.snapshot(NOW);
    assert_eq!(snap["device"]["transferPhase"], "reconnecting");
    assert_eq!(snap["device"]["busy"], true);
    dispatch(
        &mut runtime,
        json!({"type":"device_event","event":"disconnected","connectionId":"c-1"}),
    );
    let after = runtime.snapshot(NOW);
    assert_eq!(after["device"]["connected"], false);
    assert_eq!(after["device"]["transferPhase"], "reconnecting");
    assert_eq!(after["device"]["transferErrorCode"], 0);
    assert!(runtime.ensure_device_idle().is_err());
}

#[test]
fn suspended_offline_pull_reports_device_busy_consistently() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    dispatch(
        &mut runtime,
        json!({"type":"device_event","event":"connecting","connectionId":"c-1","deviceName":"Bean"}),
    );
    runtime.device.test_session_mut().set_session_key(SESSION_KEY);
    runtime.device.test_session_mut().connection_phase = koe_engine::session::ConnectionPhaseTag::Connected;
    let _ = runtime.device.test_session_mut().begin_offline_pull(501, 4_000);
    runtime.ingest_ble_chunk(&file_head(501, 332), NOW);
    runtime.ingest_ble_chunk(&encrypted_audio(0), NOW);
    dispatch(
        &mut runtime,
        json!({"type":"device_event","event":"disconnected","connectionId":"c-1"}),
    );
    assert!(runtime.device.test_session().is_offline_pull_suspended());

    let snap = runtime.snapshot(NOW);
    assert_eq!(snap["device"]["transferPhase"], "suspended");
    assert_eq!(snap["device"]["busy"], true);
    assert!(runtime.ensure_device_idle().is_err());
    assert_eq!(snap["workspaces"]["picker"]["canSwitchToBean"], false);

    runtime.device.test_session_mut().set_session_key(SESSION_KEY);
    runtime.device.test_session_mut().connection_phase = koe_engine::session::ConnectionPhaseTag::Connected;
    runtime.device.test_session_mut().transfer.phase = koe_engine::session::TransferPhaseTag::Idle;
    let reconnected_suspended = runtime.snapshot(NOW + 1);
    assert_eq!(reconnected_suspended["device"]["transferPhase"], "suspended");
    assert_eq!(
        reconnected_suspended["device"]["busy"], true,
        "device.busy must agree with ensure_device_idle when an offline pull is suspended"
    );
    assert_eq!(
        reconnected_suspended["workspaces"]["picker"]["canSwitchToBean"], false,
        "picker must not offer switching to bean while an offline pull is suspended"
    );
    assert!(runtime.ensure_device_idle().is_err());
}

#[test]
fn snapshot_json_caches_audio_storage_summary_without_rescanning_when_unchanged() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let wav_bytes = koe_engine::wav::OpusWave::build_audible_preview_wav(400, &[]);
    let import_src = dir.0.join("sample-import.wav");
    fs::write(&import_src, &wav_bytes).unwrap();

    let imported = dispatch(
        &mut runtime,
        json!({"type":"import_file","path":import_src.to_string_lossy()}),
    );
    assert!(imported["error"].is_null(), "{imported}");
    assert_eq!(imported["capture"]["audioStorage"]["fileCount"], 1);
    assert_eq!(
        imported["capture"]["audioStorage"]["totalBytes"],
        wav_bytes.len() as u64
    );

    let external_probe = dir.0.join("audio").join("external-probe.wav");
    fs::write(&external_probe, &wav_bytes).unwrap();
    let repeated: Value = serde_json::from_str(&runtime.snapshot_json(NOW)).unwrap();
    assert_eq!(
        repeated["capture"]["audioStorage"]["fileCount"], 1,
        "snapshot_json must serve cached audio storage stats without calling fs::read_dir"
    );
    assert_eq!(
        repeated["capture"]["audioStorage"]["totalBytes"],
        wav_bytes.len() as u64
    );
    fs::remove_file(&external_probe).unwrap();

    let record_id = imported["selectedRecordId"].as_str().unwrap().to_owned();
    dispatch(&mut runtime, json!({"type":"trash_record","recordId":record_id}));
    let purged = dispatch(&mut runtime, json!({"type":"purge_record","recordId":record_id}));
    assert!(purged["error"].is_null(), "{purged}");
    assert_eq!(purged["capture"]["audioStorage"]["fileCount"], 0);
    assert_eq!(purged["capture"]["audioStorage"]["totalBytes"], 0);
}

#[test]
fn ingest_microphone_pcm_clears_ingest_owned_error_on_recovery_while_preserving_external_error() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    dispatch(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    let started = dispatch(
        &mut runtime,
        json!({"type":"start_microphone","inputId":"fixture"}),
    );
    let record_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let session_id = started["microphone"]["sessionId"].as_str().unwrap().to_owned();
    dispatch(
        &mut runtime,
        json!({"type":"microphone_started","recordId":record_id,"sessionId":session_id,"lane":"microphone","sampleRate":16000}),
    );

    let samples = vec![200i16; 320];
    let bad = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 9,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: NOW,
    });
    assert_eq!(bad.status, PcmIngestStatus::Rejected);
    assert!(runtime.snapshot(NOW)["error"].is_string());

    let recovered = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 0,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: NOW + 1,
    });
    assert_eq!(recovered.status, PcmIngestStatus::Accepted);
    assert!(
        runtime.snapshot(NOW + 1)["error"].is_null(),
        "ingest-owned error must clear once subsequent chunk is accepted: {}",
        runtime.snapshot(NOW + 1)["error"]
    );

    let external_fail = dispatch(
        &mut runtime,
        json!({"type":"select_record","recordId":"missing-record-id"}),
    );
    let external_error = external_fail["error"].as_str().unwrap().to_owned();
    let next = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 1,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: NOW + 2,
    });
    assert_eq!(next.status, PcmIngestStatus::Accepted);
    assert_eq!(
        runtime.snapshot(NOW + 2)["error"].as_str(),
        Some(external_error.as_str())
    );
}

#[test]
fn ending_all_day_microphone_run_stays_on_all_day_page() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    dispatch(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    let nav = dispatch(&mut runtime, json!({"type":"navigate","section":"all_day"}));
    assert_eq!(nav["section"], "all_day");

    let started = dispatch(
        &mut runtime,
        json!({"type":"start_capture_mode","mode":"all_day"}),
    );
    assert!(started["error"].is_null(), "{started}");
    let record_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let session_id = started["microphone"]["sessionId"].as_str().unwrap().to_owned();
    dispatch(
        &mut runtime,
        json!({"type":"microphone_started","recordId":record_id,"sessionId":session_id,"lane":"microphone","sampleRate":16000}),
    );
    let samples = vec![300i16; 320];
    let receipt = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 0,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: NOW,
    });
    assert_eq!(receipt.status, PcmIngestStatus::Accepted);

    let stopping = dispatch(&mut runtime, json!({"type":"stop_all_day"}));
    assert!(stopping["error"].is_null(), "{stopping}");
    let ended = dispatch(
        &mut runtime,
        json!({"type":"microphone_stopped","recordId":record_id,"sessionId":session_id,"lane":"microphone","sequence":1}),
    );
    assert!(ended["error"].is_null(), "{ended}");
    assert_eq!(
        ended["section"], "all_day",
        "ending an all-day microphone run must stay on all_day instead of navigating to detail"
    );
}

#[test]
fn ingest_microphone_pcm_fast_path_receipt_tracks_clean_and_dirty_transitions() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open_with_env(
        &dir.0,
        Box::new(credentials::IsolatedCredentials::deterministic(7)),
        RuntimeEnv::deterministic(NOW, 7, Some(0)),
    )
    .unwrap();
    dispatch(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    let note = dispatch(
        &mut runtime,
        json!({"type":"create_note","title":"Trash Note","text":"ephemeral","stayOnPage":true}),
    );
    let note_id = note["records"][0]["id"].as_str().unwrap().to_owned();
    let trashed = dispatch(&mut runtime, json!({"type":"trash_record","recordId":note_id}));
    assert_eq!(trashed["trashRecords"][0]["remainingDays"], 30);

    let started = dispatch(
        &mut runtime,
        json!({"type":"start_microphone","inputId":"","clockNs":1_000_000_000u64}),
    );
    let record_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let session_id = started["microphone"]["sessionId"].as_str().unwrap().to_owned();
    let ready = dispatch(
        &mut runtime,
        json!({"type":"microphone_started","recordId":record_id,"sessionId":session_id,"lane":"microphone","sampleRate":16_000}),
    );
    let gen0 = ready["generation"].as_u64().unwrap();

    let chunk = vec![4096i16; 4_000];
    let r0 = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 0,
        samples: &chunk,
        timing: Some((0, 1_000_000_000)),
        last_projected_now_sec: NOW,
        now: NOW,
    });
    assert_eq!(r0.status, PcmIngestStatus::Accepted);
    assert_eq!(r0.prev_generation, gen0);
    assert_eq!(r0.generation, gen0 + 1);
    assert_eq!(r0.next_sequence, 1);
    assert_eq!(r0.duration_ms, 250);
    assert_eq!(r0.now_epoch_sec, NOW);
    assert_eq!(r0.level_milli, 500);
    assert!(r0.needs_full_snapshot, "chunk 0 inserts workspace record");

    let r1 = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 1,
        samples: &chunk,
        timing: Some((0, 1_250_000_000)),
        last_projected_now_sec: NOW,
        now: NOW + 1,
    });
    assert_eq!(r1.status, PcmIngestStatus::Accepted);
    assert_eq!(r1.prev_generation, r0.generation);
    assert_eq!(r1.generation, r0.generation + 1);
    assert_eq!(r1.next_sequence, 2);
    assert_eq!(r1.duration_ms, 500);
    assert_eq!(r1.now_epoch_sec, NOW + 1);
    assert_eq!(r1.level_milli, 500);
    assert!(!r1.needs_full_snapshot, "steady-state chunk must skip full snapshot");

    let snap = runtime.snapshot(NOW + 1);
    assert_eq!(snap["microphone"]["durationMs"], 500);
    assert_eq!(snap["activeCapture"]["durationMs"], 500);
    assert_eq!(snap["microphone"]["level"], 0.5);
    assert_eq!(snap["activeCapture"]["level"], 0.5);

    let uninitialized = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 2,
        samples: &chunk,
        timing: Some((0, 1_500_000_000)),
        last_projected_now_sec: 0,
        now: NOW + 2,
    });
    assert_eq!(uninitialized.status, PcmIngestStatus::Accepted);
    assert!(uninitialized.needs_full_snapshot, "missing watermark must force full snapshot");

    let rejected = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 9,
        samples: &chunk,
        timing: Some((0, 1_750_000_000)),
        last_projected_now_sec: NOW + 2,
        now: NOW + 2,
    });
    assert_eq!(rejected.status, PcmIngestStatus::Rejected);
    assert!(rejected.needs_full_snapshot, "rejected chunk must force full snapshot");

    let cleared_err = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 3,
        samples: &chunk,
        timing: Some((0, 1_750_000_000)),
        last_projected_now_sec: NOW + 2,
        now: NOW + 3,
    });
    assert_eq!(cleared_err.status, PcmIngestStatus::Accepted);
    assert!(cleared_err.needs_full_snapshot, "clearing ingest error must force full snapshot");

    let steady_again = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 4,
        samples: &chunk,
        timing: Some((0, 2_000_000_000)),
        last_projected_now_sec: NOW + 3,
        now: NOW + 4,
    });
    assert_eq!(steady_again.status, PcmIngestStatus::Accepted);
    assert!(!steady_again.needs_full_snapshot);

    let next_day = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 5,
        samples: &chunk,
        timing: Some((0, 2_250_000_000)),
        last_projected_now_sec: NOW + 4,
        now: NOW + 86_400,
    });
    assert_eq!(next_day.status, PcmIngestStatus::Accepted);
    assert!(next_day.needs_full_snapshot, "day rollover must force full snapshot");

    let pause_req = dispatch(&mut runtime, json!({"type":"pause_microphone"}));
    assert!(pause_req["error"].is_null(), "{pause_req}");
    let paused = dispatch(
        &mut runtime,
        json!({"type":"microphone_paused","recordId":record_id,"sessionId":session_id,"lane":"microphone","sequence":6,"epoch":0}),
    );
    assert!(paused["error"].is_null(), "{paused}");
    assert_eq!(paused["microphone"]["phase"], "paused");
}

#[test]
fn cancelling_nonempty_microphone_recording_clears_speech_selection_and_quit_blockers() {
    for cloud_deferred in [false, true] {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        if cloud_deferred {
            let configured = dispatch(
                &mut runtime,
                json!({
                    "type": "configure_provider",
                    "apiKey": "deferred-cancel-test-key",
                    "asrModel": "qwen-audio-3.1-asr-flash",
                    "model": "deepseek-flash"
                }),
            );
            assert!(configured["error"].is_null(), "{configured}");
            let speech = dispatch(
                &mut runtime,
                json!({"type":"configure_speech","engine":"cloud"}),
            );
            assert!(speech["error"].is_null(), "{speech}");
            let policy = dispatch(
                &mut runtime,
                json!({"type":"set_meeting_audio_policy","policy":"cloud_allowed"}),
            );
            assert!(policy["error"].is_null(), "{policy}");
        } else {
            dispatch(
                &mut runtime,
                json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
            );
        }
        let started = dispatch(
            &mut runtime,
            json!({"type":"start_capture_mode","mode":"meeting"}),
        );
        assert!(started["error"].is_null(), "{started}");
        let record_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
        let session_id = started["microphone"]["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(
            started["workspaces"]["liveMinutes"]["selectedRecordId"],
            record_id
        );
        let ready = dispatch(
            &mut runtime,
            json!({"type":"microphone_started","recordId":record_id,"sessionId":session_id,"lane":"microphone","sampleRate":16_000}),
        );
        assert!(ready["error"].is_null(), "{ready}");

        let chunk = vec![256i16; 320];
        let receipt = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane: "microphone",
            sequence: 0,
            samples: &chunk,
            timing: None,
            last_projected_now_sec: 0,
            now: NOW,
        });
        assert_eq!(receipt.status, PcmIngestStatus::Accepted);
        assert!(runtime.record(&record_id).is_some());
        assert!(runtime.speech.test_sessions().contains_key(&record_id));

        let opened = dispatch(&mut runtime, json!({"type":"select_record","recordId":record_id}));
        assert_eq!(opened["section"], "detail");
        assert_eq!(opened["selectedRecordId"], record_id);

        let cancelling = dispatch(&mut runtime, json!({"type":"cancel_microphone"}));
        assert!(cancelling["error"].is_null(), "{cancelling}");
        let stopped = dispatch(
            &mut runtime,
            json!({"type":"microphone_stopped","recordId":record_id,"sessionId":session_id,"lane":"microphone","sequence":1}),
        );
        assert!(stopped["error"].is_null(), "{stopped}");
        assert!(stopped["microphone"].is_null());
        assert!(stopped["activeCapture"].is_null());
        assert!(runtime.record(&record_id).is_none());
        assert!(
            runtime.speech.test_sessions().is_empty(),
            "cloud_deferred={cloud_deferred}: cancelling a non-empty mic capture must remove its speech session"
        );
        assert!(
            !runtime.quit_blocker_codes().contains(&"pending_captures"),
            "cloud_deferred={cloud_deferred}: cancelled non-empty mic capture must not leave pending_captures quit blocker: {:?}",
            runtime.quit_blocker_codes()
        );
        assert!(stopped["workspaces"]["liveMinutes"]["selectedRecordId"].is_null());
        assert_ne!(stopped["section"], "detail");
        assert!(stopped["selectedRecordId"].is_null());
        assert!(runtime.selection.playback.record.is_none());

        let quit = dispatch(&mut runtime, json!({"type":"request_quit"}));
        assert_eq!(quit["lifecycle"]["quitPhase"], "ready");
    }
}

#[test]
fn retry_microphone_save_while_producer_active_sets_waiting_error_and_blocker() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let started = dispatch(
        &mut runtime,
        json!({"type":"start_microphone","inputId":"","includeSystem":false}),
    );
    assert!(started["error"].is_null(), "{started}");
    let record_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let session_id = started["microphone"]["sessionId"].as_str().unwrap().to_owned();
    dispatch(
        &mut runtime,
        json!({"type":"microphone_started","recordId":record_id,"sessionId":session_id,"lane":"microphone","sampleRate":16_000}),
    );
    dispatch(&mut runtime, json!({"type":"stop_microphone"}));

    for attempt in 0..2 {
        let retry = dispatch(&mut runtime, json!({"type":"retry_microphone_save"}));
        assert_eq!(
            retry["error"], "正在等待音源停止并排空音频",
            "attempt {attempt}: {retry}"
        );
        assert_eq!(
            retry["microphone"]["error"], "正在等待音源停止并排空音频",
            "attempt {attempt}: {retry}"
        );
        assert_eq!(
            retry["activeCapture"]["error"], "正在等待音源停止并排空音频",
            "attempt {attempt}: {retry}"
        );
        let actions = retry["activeCapture"]["actions"].as_array().unwrap();
        assert!(
            actions.contains(&json!("retry_save")),
            "attempt {attempt} missing retry_save in actions: {actions:?}"
        );
        assert!(
            runtime
                .quit_blocker_codes()
                .contains(&"microphone_save_error"),
            "attempt {attempt} missing microphone_save_error in {:?}",
            runtime.quit_blocker_codes()
        );
    }

    let stopped = dispatch(
        &mut runtime,
        json!({"type":"microphone_stopped","recordId":record_id,"sessionId":session_id,"lane":"microphone","sequence":0}),
    );
    assert!(stopped["error"].is_null(), "{stopped}");
    assert!(stopped["microphone"].is_null());
    assert!(stopped["activeCapture"].is_null());
    assert_eq!(runtime.quit_blocker_codes(), Vec::<&str>::new());
}

#[test]
fn newest_import_starts_before_older_hash_sorted_recordings() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.configure_speech("apple_speech", None).unwrap();
    runtime.local_asr_readiness(crate::command::Readiness::Ready, "ready".into()).unwrap();
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(32_000, 16_000).to_vec();
    wav.resize(wav.len() + 32_000, 0);
    for (id, created) in [("dji-a", NOW - 100), ("dji-z", NOW)] {
        recording_assets::save_audio(&dir.0, id, &wav).unwrap();
        runtime.store.transact_record(id, |w| {
            w.insert_record(id.into(), id.into(), RecordOrigin::ImportedAudio, 0, created, 1_000)
        }).unwrap();
        runtime.processing.enqueue_auto_transcribe([id.into()]);
    }
    runtime.drive_analysis_queue();
    assert_eq!(runtime.active_local_speech_jobs()[0].record_id, "dji-z");
    assert!(runtime.processing.is_auto_transcribe_queued("dji-a"));
}

#[test]
fn auto_download_off_allows_quit_to_salvage_only_the_current_empty_live_capture() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    dispatch(
        &mut runtime,
        json!({"type":"set_bean_auto_download","enabled":false}),
    );
    let id = stop_empty_live_before_catalog(&mut runtime, 913);
    runtime.poll_timers(2_000, NOW + 2);
    assert_eq!(quit_phase(&runtime), "draining");

    // An older unsaved record is not part of this shutdown.
    runtime
        .commit(|w| {
            w.insert_record(
                "live-old".into(),
                "Earlier".into(),
                RecordOrigin::Bean,
                999,
                NOW - 1,
                0,
            )
        })
        .unwrap();
    let mut page = 2u16.to_le_bytes().to_vec();
    for fid in [999u32, 913] {
        page.extend_from_slice(&fid.to_le_bytes());
        page.extend_from_slice(&(NOW as u32 + 1).to_le_bytes());
        page.extend_from_slice(&40u32.to_le_bytes());
    }
    reply_to_pending_catalog(&mut runtime, &rx(0x1b, 0x0e, &page));
    assert!(runtime.device.test_session().is_file_in_flight(913));
    runtime.ingest_ble_chunk(&file_head(913, 166), NOW + 2);
    runtime.ingest_ble_chunk(&encrypted_audio(0), NOW + 2);
    runtime.ingest_ble_chunk(&rx(0x1a, 0x0a, &913u32.to_le_bytes()), NOW + 2);
    assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
    assert!(!runtime.device.test_session().is_file_in_flight(999));
    assert_eq!(quit_phase(&runtime), "ready");
}
