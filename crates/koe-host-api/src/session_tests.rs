use super::*;
use koe_runtime::PcmIngestStatus;
use serde_json::{Value, json};
use std::{
    ffi::CStr,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "koe-ffi-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn parse_snapshot(session: &HostSessionGuard, now: u64) -> Value {
    serde_json::from_str(&session.snapshot_json(now).unwrap()).unwrap()
}

fn send_json(session: &HostSessionGuard, payload: Value, now: u64) -> Value {
    serde_json::from_str(&session.dispatch_json(&payload.to_string(), now).unwrap()).unwrap()
}

#[test]
fn session_lifecycle_has_no_seed_data_and_rejects_duplicate_writer() {
    let root = TempWorkspace::new("v2");
    let path = CString::new(root.0.to_str().unwrap()).unwrap();
    // SAFETY: path is a valid NUL-terminated CString; snapshot is verified non-null before CStr::from_ptr and every returned C string or byte buffer is freed once with its paired FFI free function.
    #[allow(unsafe_code)]
    unsafe {
        let handle = koe_host_session_create(path.as_ptr());
        assert_ne!(handle, 0);
        assert_eq!(koe_host_session_create(path.as_ptr()), 0);
        let snapshot = koe_host_session_snapshot_json(handle, 1000);
        assert!(!snapshot.is_null());
        let text = CStr::from_ptr(snapshot).to_str().unwrap();
        assert!(text.contains("\"records\":[]"));
        assert!(text.contains("\"version\":2"));
        koe_host_string_free(snapshot);
        let effects = koe_host_session_drain_local_asr(handle);
        assert_eq!(effects.len, 0);
        assert!(effects.ptr.is_null());
        koe_host_bytes_free(effects);
        let ble = koe_host_session_drain_ble_tx(handle);
        assert_eq!(ble.len, 0);
        assert!(ble.ptr.is_null());
        koe_host_bytes_free(ble);
        assert!(koe_host_session_destroy(handle));
        assert_eq!(koe_host_session_drain_local_asr(handle).len, 0);
        assert_eq!(koe_host_session_drain_ble_tx(handle).len, 0);
        assert_eq!(koe_host_session_generation(handle), 0);
        assert!(!koe_host_session_destroy(handle));
    }
}

#[test]
fn receipt_abi_layouts_and_invalid_pointer_boundaries_reject_without_accepting() {
    assert_eq!(std::mem::size_of::<KoeOwnedBytes>(), 24);
    assert_eq!(std::mem::align_of::<KoeOwnedBytes>(), 8);
    assert_eq!(std::mem::size_of::<KoePcmReceipt>(), 56);
    assert_eq!(std::mem::align_of::<KoePcmReceipt>(), 8);
    assert_eq!(std::mem::size_of::<KoePlaybackReceipt>(), 40);
    assert_eq!(std::mem::align_of::<KoePlaybackReceipt>(), 8);
    assert_eq!(
        KoePcmReceipt::default().status,
        PcmIngestStatus::Rejected as u32
    );
    assert!(KoePcmReceipt::default().needs_full_snapshot);
    assert!(!KoePlaybackReceipt::default().applied);

    let ws = TempWorkspace::new("bounds");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let now = 1_800_000_000;
    let started = send_json(
        &session,
        json!({"type": "start_microphone", "inputId": ""}),
        now,
    );
    let rec_id = started["microphone"]["recordId"].as_str().unwrap();
    let ses_id = started["microphone"]["sessionId"].as_str().unwrap();
    let ready = send_json(
        &session,
        json!({
            "type": "microphone_started",
            "recordId": rec_id,
            "sessionId": ses_id,
            "lane": "microphone",
            "sampleRate": 16_000
        }),
        now,
    );
    assert!(ready["error"].is_null());

    let c_rec = CString::new(rec_id).unwrap();
    let c_ses = CString::new(ses_id).unwrap();
    let c_lane = CString::new("microphone").unwrap();
    let valid_samples = [42i16; 16];

    // SAFETY: CString pointers and valid_samples remain live for every call; koe_host_session_ingest_pcm validates null pointers and sample_count <= 8192 before dereferencing samples, and koe_host_session_report_playback_progress rejects null record_id before reading.
    #[allow(unsafe_code)]
    unsafe {
        let bad_handle = koe_host_session_ingest_pcm(
            999_999,
            c_rec.as_ptr(),
            c_ses.as_ptr(),
            c_lane.as_ptr(),
            0,
            0,
            0,
            false,
            valid_samples.as_ptr(),
            valid_samples.len(),
            now,
            now,
        );
        assert_eq!(bad_handle.status, PcmIngestStatus::Rejected as u32);
        assert_eq!(bad_handle.generation, 0);

        let null_str = koe_host_session_ingest_pcm(
            session.handle(),
            std::ptr::null(),
            c_ses.as_ptr(),
            c_lane.as_ptr(),
            0,
            0,
            0,
            false,
            valid_samples.as_ptr(),
            valid_samples.len(),
            now,
            now,
        );
        assert_eq!(null_str.status, PcmIngestStatus::Rejected as u32);

        let null_samples_nonzero = koe_host_session_ingest_pcm(
            session.handle(),
            c_rec.as_ptr(),
            c_ses.as_ptr(),
            c_lane.as_ptr(),
            0,
            0,
            0,
            false,
            std::ptr::null(),
            16,
            now,
            now,
        );
        assert_eq!(
            null_samples_nonzero.status,
            PcmIngestStatus::Rejected as u32
        );
        assert_eq!(null_samples_nonzero.generation, 0);

        let empty_chunk = koe_host_session_ingest_pcm(
            session.handle(),
            c_rec.as_ptr(),
            c_ses.as_ptr(),
            c_lane.as_ptr(),
            0,
            0,
            0,
            false,
            std::ptr::null(),
            0,
            now,
            now,
        );
        assert_eq!(empty_chunk.status, PcmIngestStatus::Rejected as u32);
        assert_eq!(empty_chunk.next_sequence, 0);
        assert_eq!(empty_chunk.generation, 0);
        assert!(parse_snapshot(&session, now)["error"].is_null());

        let oversized_chunk = koe_host_session_ingest_pcm(
            session.handle(),
            c_rec.as_ptr(),
            c_ses.as_ptr(),
            c_lane.as_ptr(),
            0,
            0,
            0,
            false,
            valid_samples.as_ptr(),
            usize::MAX,
            now,
            now,
        );
        assert_eq!(oversized_chunk.status, PcmIngestStatus::Rejected as u32);
        assert_eq!(oversized_chunk.next_sequence, 0);
        assert_eq!(oversized_chunk.generation, 0);
        assert!(parse_snapshot(&session, now)["error"].is_null());

        let null_playback = koe_host_session_report_playback_progress(
            session.handle(),
            std::ptr::null(),
            1,
            100,
            true,
            now,
            now,
        );
        assert!(!null_playback.applied);
        assert_eq!(null_playback.generation, 0);
    }
}

#[test]
fn ingest_pcm_handles_chunk0_dual_lanes_rejection_and_stale_session() {
    let ws = TempWorkspace::new("pcm-fast");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let now = 1_800_000_000u64;
    let base_clock_ns = 1_000_000_000u64;

    let started = send_json(
        &session,
        json!({"type": "start_microphone", "inputId": "", "includeSystem": true, "clockNs": base_clock_ns}),
        now,
    );
    let rec = started["microphone"]["recordId"]
        .as_str()
        .unwrap()
        .to_string();
    let ses = started["microphone"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    for (lane, rate) in [("microphone", 16_000u32), ("system", 48_000u32)] {
        let snap = send_json(
            &session,
            json!({"type": "microphone_started", "recordId": rec, "sessionId": ses, "lane": lane, "sampleRate": rate}),
            now,
        );
        assert!(snap["error"].is_null());
    }

    let mic_chunk_0: Vec<i16> = (0..320).map(|i| (i * 37 - 2000) as i16).collect();
    let mic_chunk_1: Vec<i16> = (0..320).map(|i| (1500 - i * 19) as i16).collect();
    let sys_chunk_0: Vec<i16> = (0..960).map(|i| ((i % 97) * 113 - 4000) as i16).collect();
    let sys_chunk_1: Vec<i16> = (0..960).map(|i| ((i % 53) * 211 - 5000) as i16).collect();

    let gen_before_r0 = koe_host_session_generation(session.handle());
    let r0 = session.ingest_pcm(PcmIngestInput {
        record_id: &rec,
        session_id: &ses,
        lane: "microphone",
        sequence: 0,
        timing: Some((0, base_clock_ns)),
        samples: &mic_chunk_0,
        last_projected_now_sec: now,
        now: now + 1,
    });
    assert_eq!(r0.status, PcmIngestStatus::Accepted as u32);
    assert_eq!(r0.prev_generation, gen_before_r0);
    assert_eq!(r0.generation, gen_before_r0 + 1);
    assert_eq!(r0.next_sequence, 1);
    assert_eq!(r0.duration_ms, 20);
    assert_eq!(r0.now_epoch_sec, now + 1);
    assert!(r0.needs_full_snapshot);
    assert_eq!(
        parse_snapshot(&session, now + 1)["records"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let steps: &[(&str, u64, u64, &[i16], u64)] = &[
        ("system", 0, base_clock_ns + 5_000_000, &sys_chunk_0, 25),
        ("microphone", 1, base_clock_ns + 20_000_000, &mic_chunk_1, 40),
        ("system", 1, base_clock_ns + 25_000_000, &sys_chunk_1, 45),
    ];
    let mut expected_prev_gen = r0.generation;
    for &(lane, seq, ts_ns, samples, expected_duration_ms) in steps {
        let receipt = session.ingest_pcm(PcmIngestInput {
            record_id: &rec,
            session_id: &ses,
            lane,
            sequence: seq,
            timing: Some((0, ts_ns)),
            samples,
            last_projected_now_sec: now + 1,
            now: now + 2,
        });
        assert_eq!(receipt.status, PcmIngestStatus::Accepted as u32);
        assert_eq!(receipt.prev_generation, expected_prev_gen);
        assert_eq!(receipt.generation, expected_prev_gen + 1);
        assert_eq!(receipt.next_sequence, seq + 1);
        assert_eq!(receipt.duration_ms, expected_duration_ms);
        assert_eq!(receipt.now_epoch_sec, now + 2);
        assert!(!receipt.needs_full_snapshot);
        expected_prev_gen = receipt.generation;
    }

    let rejected = session.ingest_pcm(PcmIngestInput {
        record_id: &rec,
        session_id: &ses,
        lane: "microphone",
        sequence: 9,
        timing: Some((0, base_clock_ns + 40_000_000)),
        samples: &mic_chunk_0,
        last_projected_now_sec: now + 2,
        now: now + 3,
    });
    assert_eq!(rejected.status, PcmIngestStatus::Rejected as u32);
    assert_eq!(rejected.next_sequence, 2);
    assert!(rejected.needs_full_snapshot);
    assert!(parse_snapshot(&session, now + 3)["error"].is_string());

    for (stale_rec, stale_lane) in [("mic-stale", "microphone"), (rec.as_str(), "unknown")] {
        let stale = session.ingest_pcm(PcmIngestInput {
            record_id: stale_rec,
            session_id: &ses,
            lane: stale_lane,
            sequence: 0,
            timing: Some((0, base_clock_ns)),
            samples: &mic_chunk_0,
            last_projected_now_sec: now + 3,
            now: now + 4,
        });
        assert_eq!(stale.status, PcmIngestStatus::StaleSession as u32);
        assert_eq!(stale.next_sequence, 0);
        assert!(stale.needs_full_snapshot);
        assert!(parse_snapshot(&session, now + 4)["error"].is_null());
    }

    send_json(&session, json!({"type": "stop_microphone"}), now + 5);
    for lane in ["microphone", "system"] {
        let stop = send_json(
            &session,
            json!({"type": "microphone_stopped", "recordId": rec, "sessionId": ses, "lane": lane, "sequence": 2, "epoch": 0}),
            now + 5,
        );
        assert!(stop["error"].is_null(), "stop failed: {stop}");
    }

    let final_snap = parse_snapshot(&session, now + 5);
    assert_eq!(final_snap["records"].as_array().unwrap().len(), 1);
    let audio_dir = ws.0.join("audio");
    assert!(audio_dir.join(format!("{rec}.wav")).is_file());
    assert!(audio_dir.join(format!("{rec}-system.wav")).is_file());

    let post_stop = session.ingest_pcm(PcmIngestInput {
        record_id: &rec,
        session_id: &ses,
        lane: "microphone",
        sequence: 2,
        timing: Some((0, base_clock_ns + 60_000_000)),
        samples: &mic_chunk_0,
        last_projected_now_sec: now + 5,
        now: now + 6,
    });
    assert_eq!(post_stop.status, PcmIngestStatus::StaleSession as u32);
    assert_eq!(post_stop.next_sequence, 0);

    for legacy in [
        json!({"type": "microphone_chunk", "recordId": rec, "sessionId": ses, "lane": "microphone", "sequence": 0, "samples": [1, 2]}),
        json!({"type": "playback_progress", "recordId": rec, "requestId": 1, "positionMs": 10, "isPlaying": false}),
    ] {
        let rejected_legacy = send_json(&session, legacy, now + 7);
        assert!(rejected_legacy["error"].is_string());
    }
}

#[test]
fn report_playback_progress_clamps_elides_duplicates_and_tracks_day_and_trash_watermarks() {
    let ws = TempWorkspace::new("playback-fast");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let day1 = 1_800_000_000u64;

    let s = send_json(
        &session,
        json!({"type": "start_microphone", "inputId": "", "clockNs": 1_000_000_000u64}),
        day1,
    );
    let rec_id = s["microphone"]["recordId"].as_str().unwrap().to_string();
    let ses_id = s["microphone"]["sessionId"].as_str().unwrap().to_string();
    send_json(
        &session,
        json!({"type": "microphone_started", "recordId": rec_id, "sessionId": ses_id, "lane": "microphone", "sampleRate": 16_000}),
        day1,
    );
    let samples = vec![500i16; 1_600];
    let pcm = session.ingest_pcm(PcmIngestInput {
        record_id: &rec_id,
        session_id: &ses_id,
        lane: "microphone",
        sequence: 0,
        timing: Some((0, 1_000_000_000)),
        samples: &samples,
        last_projected_now_sec: day1,
        now: day1,
    });
    assert_eq!(pcm.status, PcmIngestStatus::Accepted as u32);
    send_json(&session, json!({"type": "stop_microphone"}), day1);
    let saved = send_json(
        &session,
        json!({"type": "microphone_stopped", "recordId": rec_id, "sessionId": ses_id, "lane": "microphone", "sequence": 1, "epoch": 0}),
        day1,
    );
    assert!(saved["error"].is_null());
    assert_eq!(saved["notice"].as_str(), Some("录音已保存到本机"));
    let duration_ms = saved["detail"]["durationMs"].as_u64().unwrap();
    assert_eq!(duration_ms, 100);

    let playing = send_json(&session, json!({"type": "playback", "isPlaying": true}), day1);
    let req_id = playing["playback"]["requestId"].as_u64().unwrap();
    let with_err = send_json(&session, json!({"type": "unknown_command"}), day1);
    assert!(with_err["error"].is_string());
    let base_gen = with_err["generation"].as_u64().unwrap();

    let clamped = session.report_playback_progress(&rec_id, req_id, 999, true, day1, day1);
    assert!(clamped.applied);
    assert!(!clamped.needs_full_snapshot);
    assert_eq!(clamped.prev_generation, base_gen);
    assert_eq!(clamped.generation, base_gen + 1);
    assert_eq!(clamped.position_ms, 100);
    assert_eq!(clamped.now_epoch_sec, day1);
    assert!(clamped.is_playing);

    let snap_after_clamp = parse_snapshot(&session, day1);
    assert_eq!(snap_after_clamp["generation"].as_u64(), Some(clamped.generation));
    assert_eq!(snap_after_clamp["playback"]["positionMs"].as_u64(), Some(100));
    assert_eq!(snap_after_clamp["playback"]["isPlaying"].as_bool(), Some(true));
    assert_eq!(snap_after_clamp["error"], with_err["error"]);

    let dup = session.report_playback_progress(&rec_id, req_id, 999, true, day1, day1 + 5);
    assert!(!dup.applied);
    assert!(!dup.needs_full_snapshot);
    assert_eq!(dup.prev_generation, clamped.generation);
    assert_eq!(dup.generation, clamped.generation);
    assert_eq!(dup.position_ms, 100);
    assert_eq!(dup.now_epoch_sec, day1 + 5);
    assert!(dup.is_playing);
    assert_eq!(koe_host_session_generation(session.handle()), clamped.generation);

    let stale_req = session.report_playback_progress(&rec_id, req_id + 77, 40, false, day1 + 5, day1 + 6);
    assert!(!stale_req.applied);
    assert!(!stale_req.needs_full_snapshot);
    assert_eq!(stale_req.generation, clamped.generation);
    assert_eq!(stale_req.position_ms, 0);
    assert_eq!(stale_req.now_epoch_sec, day1 + 6);
    assert!(!stale_req.is_playing);

    let unknown_rec = session.report_playback_progress("missing-rec", req_id, 40, false, day1 + 5, day1 + 6);
    assert!(!unknown_rec.applied);
    assert!(!unknown_rec.needs_full_snapshot);
    assert_eq!(unknown_rec.generation, clamped.generation);

    let uninitialized_caller = session.report_playback_progress(&rec_id, req_id, 30, true, 0, day1 + 6);
    assert!(uninitialized_caller.applied);
    assert!(uninitialized_caller.needs_full_snapshot);

    let day2 = day1 + 86_400;
    let day3 = day2 + 86_400;
    let _external_bridge_read_day2 = parse_snapshot(&session, day2);
    let _external_bridge_read_day3 = parse_snapshot(&session, day3);

    let stale_rollover = session.report_playback_progress(&rec_id, req_id + 77, 40, true, day1 + 6, day2);
    assert!(!stale_rollover.applied);
    assert!(stale_rollover.needs_full_snapshot);
    assert_eq!(stale_rollover.prev_generation, uninitialized_caller.generation);
    assert_eq!(stale_rollover.generation, uninitialized_caller.generation + 1);

    let active_rollover = session.report_playback_progress(&rec_id, req_id, 45, true, day1 + 6, day2);
    assert!(active_rollover.applied);
    assert!(active_rollover.needs_full_snapshot);
    assert_eq!(active_rollover.prev_generation, stale_rollover.generation);
    assert_eq!(active_rollover.generation, stale_rollover.generation + 1);
    assert_eq!(active_rollover.position_ms, 45);
    assert_eq!(active_rollover.now_epoch_sec, day2);

    let clean_day2 = session.report_playback_progress(&rec_id, req_id, 55, true, day2, day2 + 10);
    assert!(clean_day2.applied);
    assert!(!clean_day2.needs_full_snapshot);
    assert_eq!(clean_day2.position_ms, 55);

    let note_snap = send_json(
        &session,
        json!({"type": "create_note", "title": "To Trash", "text": "ephemeral", "stayOnPage": true}),
        day2 + 20,
    );
    let note_id = note_snap["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["title"] == "To Trash")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let trashed_snap = send_json(
        &session,
        json!({"type": "trash_record", "recordId": note_id}),
        day2 + 20,
    );
    assert_eq!(trashed_snap["trashRecords"].as_array().unwrap().len(), 1);
    assert_eq!(trashed_snap["trashRecords"][0]["remainingDays"].as_u64(), Some(30));

    let mut host_watermark = day2 + 20;
    for offset in 1..=60u64 {
        let tick_now = day2 + 20 + offset;
        let pos = 10 + offset;
        let tick = session.report_playback_progress(&rec_id, req_id, pos, true, host_watermark, tick_now);
        assert!(tick.applied);
        assert!(!tick.needs_full_snapshot);
        assert_eq!(tick.now_epoch_sec, tick_now);
        host_watermark = tick.now_epoch_sec;
    }

    let day3_early = day2 + 86_400 + 5;
    let day3_snap = parse_snapshot(&session, day3_early);
    assert_eq!(day3_snap["trashRecords"][0]["remainingDays"].as_u64(), Some(30));
    host_watermark = day3_early;

    let trash_step_sec = day2 + 20 + 86_400;
    let trash_step_tick = session.report_playback_progress(
        &rec_id,
        req_id,
        75,
        true,
        host_watermark,
        trash_step_sec,
    );
    assert!(trash_step_tick.applied);
    assert!(trash_step_tick.needs_full_snapshot);
    let after_step = parse_snapshot(&session, trash_step_sec);
    assert_eq!(after_step["trashRecords"][0]["remainingDays"].as_u64(), Some(29));
    host_watermark = trash_step_sec;

    let expired_sec = day2 + 31 * 86_400;
    let purged_tick = session.report_playback_progress(
        &rec_id,
        req_id,
        70,
        false,
        host_watermark,
        expired_sec,
    );
    assert!(purged_tick.applied);
    assert!(purged_tick.needs_full_snapshot);
    assert_eq!(purged_tick.position_ms, 70);
    assert!(!purged_tick.is_playing);
    let after_purge = parse_snapshot(&session, expired_sec);
    assert!(after_purge["trashRecords"].as_array().unwrap().is_empty());
}

#[test]
fn ingest_pcm_rejects_sample_count_8193_without_advancing_sequence_or_generation() {
    let ws = TempWorkspace::new("pcm-8193");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let now = 1_800_000_000u64;
    let started = send_json(&session, json!({"type": "start_microphone", "inputId": ""}), now);
    let rec_id = started["microphone"]["recordId"].as_str().unwrap().to_string();
    let ses_id = started["microphone"]["sessionId"].as_str().unwrap().to_string();
    let ready = send_json(
        &session,
        json!({
            "type": "microphone_started",
            "recordId": rec_id,
            "sessionId": ses_id,
            "lane": "microphone",
            "sampleRate": 16_000
        }),
        now,
    );
    assert!(ready["error"].is_null());

    let gen_before = koe_host_session_generation(session.handle());
    let oversized = vec![7i16; 8193];
    let receipt = session.ingest_pcm(PcmIngestInput {
        record_id: &rec_id,
        session_id: &ses_id,
        lane: "microphone",
        sequence: 0,
        timing: None,
        samples: &oversized,
        last_projected_now_sec: now,
        now,
    });
    assert_eq!(receipt.status, PcmIngestStatus::Rejected as u32);
    assert_eq!(receipt.next_sequence, 0);
    assert_eq!(receipt.generation, 0);
    assert_eq!(koe_host_session_generation(session.handle()), gen_before);
    assert!(parse_snapshot(&session, now)["error"].is_null());
}

#[test]
fn binary_drains_transfer_non_empty_ble_frames_and_local_asr_effects() {
    let ws = TempWorkspace::new("binary-drain");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let now = 1_800_000_000u64;

    for event in ["scanning", "connecting", "ready"] {
        let snap = send_json(
            &session,
            json!({"type": "device_event", "event": event, "connectionId": "c-bin", "deviceName": "D3200"}),
            now,
        );
        assert!(snap["error"].is_null());
    }
    let ble_frames = session.drain_ble_tx();
    assert!(!ble_frames.is_empty());
    assert!(ble_frames.iter().all(|frame| !frame.is_empty()));
    assert!(session.drain_ble_tx().is_empty());

    send_json(
        &session,
        json!({"type": "local_asr_readiness", "state": "ready", "message": "ok"}),
        now,
    );
    send_json(
        &session,
        json!({"type": "configure_speech", "engine": "apple_speech"}),
        now,
    );
    let started = send_json(
        &session,
        json!({"type": "start_capture_mode", "mode": "quick_note", "stayOnPage": true}),
        now,
    );
    let rec = started["microphone"]["recordId"].as_str().unwrap().to_string();
    let ses = started["microphone"]["sessionId"].as_str().unwrap().to_string();
    send_json(
        &session,
        json!({"type": "microphone_started", "recordId": rec, "sessionId": ses, "lane": "microphone", "sampleRate": 16_000}),
        now,
    );
    let receipt = session.ingest_pcm(PcmIngestInput {
        record_id: &rec,
        session_id: &ses,
        lane: "microphone",
        sequence: 0,
        timing: None,
        samples: &[11i16, -22, 33, -44],
        last_projected_now_sec: now,
        now,
    });
    assert_eq!(receipt.status, PcmIngestStatus::Accepted as u32);
    send_json(&session, json!({"type": "capture_action", "action": "end"}), now);
    send_json(
        &session,
        json!({"type": "microphone_stopped", "recordId": rec, "sessionId": ses, "lane": "microphone", "sequence": 1, "epoch": 0}),
        now,
    );

    let raw_asr = session.drain_local_asr_binary();
    assert!(!raw_asr.is_empty());
    assert_eq!(raw_asr[0], 1);
    assert!(session.drain_local_asr_binary().is_empty());
}

#[cfg(all(not(feature = "local-bridge"), not(feature = "offline-speech")))]
#[test]
fn no_default_features_session_dispatches_and_reports_offline_speech_unavailable() {
    let ws = TempWorkspace::new("no-default-features");
    let session = HostSessionGuard::open(&ws.0).expect("open no-default-features session");
    let now = 1_800_004_000u64;

    assert!(
        !ws.0.join("koe.sock").exists(),
        "local bridge socket must not be created when local-bridge feature is disabled"
    );

    let synced = send_json(
        &session,
        json!({
            "type": "sync_app_metadata",
            "version": "2.9.0",
            "build": "401",
            "platform": "android"
        }),
        now,
    );
    assert!(synced["error"].is_null());
    assert_eq!(synced["platform"]["id"], "android");
    assert_eq!(synced["capture"]["canIncludeSystemAudio"], false);
    assert_eq!(
        synced["workspaces"]["picker"]["beanControlState"],
        "this_device"
    );

    let note = send_json(
        &session,
        json!({
            "type": "create_note",
            "title": "Mobile Smoke",
            "text": "hello mobile",
            "stayOnPage": true
        }),
        now + 1,
    );
    assert!(note["error"].is_null());
    assert_eq!(note["records"].as_array().unwrap().len(), 1);

    let prepare = send_json(
        &session,
        json!({
            "type": "prepare_speech_model",
            "modelId": "sensevoice-small"
        }),
        now + 2,
    );
    assert_eq!(
        prepare["error"],
        "当前平台构建未启用端侧离线语音模型"
    );
}

#[test]
fn session_b_reads_succeed_while_session_a_blocks_in_credential_callback() {
    use std::ffi::c_void;
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    struct BlockingCredentialContext {
        entered: Mutex<Option<mpsc::Sender<()>>>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn blocking_credential_callback(
        context: *mut c_void,
        operation: u32,
        reference: *const c_char,
        _value: *const c_char,
        output: *mut c_char,
        output_cap: usize,
    ) -> i32 {
        // SAFETY: Test owns `BlockingCredentialContext` for the entire lifetime of Session A.
        let ctx = unsafe { &*context.cast::<BlockingCredentialContext>() };
        match operation {
            0 | 3 => 1,
            2 | 4 => 0,
            5 => {
                if let Some(tx) = ctx.entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = ctx.release.lock().unwrap().recv_timeout(Duration::from_secs(5));
                let prepared = b"cred-ref-1\0";
                if prepared.len() > output_cap {
                    return -1;
                }
                // SAFETY: `output` has capacity `output_cap >= prepared.len()`.
                unsafe {
                    std::ptr::copy_nonoverlapping(prepared.as_ptr(), output.cast::<u8>(), prepared.len());
                }
                0
            }
            1 => {
                // SAFETY: `reference` is a valid NUL-terminated C string passed by `PlatformCredentials`.
                let bytes = unsafe { CStr::from_ptr(reference) }.to_bytes_with_nul();
                if bytes.len() > output_cap {
                    return -1;
                }
                // SAFETY: `output` has capacity `output_cap >= bytes.len()`.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), output.cast::<u8>(), bytes.len());
                }
                0
            }
            _ => -1,
        }
    }

    let ws_a = TempWorkspace::new("concurrent-a");
    let ws_b = TempWorkspace::new("concurrent-b");
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let ctx = Box::new(BlockingCredentialContext {
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(release_rx),
    });
    let ctx_ptr = (&raw const *ctx).cast_mut().cast::<c_void>();

    let c_path_a = CString::new(ws_a.0.to_str().unwrap()).unwrap();
    // SAFETY: `c_path_a` is NUL-terminated UTF-8 and `ctx` outlives Session A.
    #[allow(unsafe_code)]
    let handle_a = unsafe {
        koe_host_session_create_with_credentials(
            c_path_a.as_ptr(),
            Some(blocking_credential_callback),
            ctx_ptr,
            true,
        )
    };
    assert_ne!(handle_a, 0);

    let session_b = HostSessionGuard::open(&ws_b.0).unwrap();
    let handle_b = session_b.handle();
    let now = 1_800_005_000u64;

    let worker_a = std::thread::spawn(move || {
        let cmd = CString::new(
            json!({
                "type": "configure_provider",
                "apiKey": "sk-concurrent-test",
                "model": "fixture"
            })
            .to_string(),
        )
        .unwrap();
        // SAFETY: `cmd` is a valid NUL-terminated UTF-8 command JSON.
        #[allow(unsafe_code)]
        let out = unsafe { koe_host_session_dispatch_json(handle_a, cmd.as_ptr(), now) };
        assert!(!out.is_null());
        // SAFETY: `out` was returned by `koe_host_session_dispatch_json`.
        #[allow(unsafe_code)]
        unsafe { koe_host_string_free(out) };
    });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Session A did not enter credential callback");

    let (b_tx, b_rx) = mpsc::channel();
    let worker_b = std::thread::spawn(move || {
        let gen_b = koe_host_session_generation(handle_b);
        let snap_ptr = koe_host_session_snapshot_json(handle_b, now);
        let snap_text = if snap_ptr.is_null() {
            None
        } else {
            // SAFETY: `snap_ptr` was returned by `koe_host_session_snapshot_json`.
            #[allow(unsafe_code)]
            let owned = unsafe { CString::from_raw(snap_ptr) };
            owned.into_string().ok()
        };
        let _ = b_tx.send((gen_b, snap_text));
    });

    let b_result = b_rx.recv_timeout(Duration::from_secs(1));
    let _ = release_tx.send(());
    worker_a.join().unwrap();
    worker_b.join().unwrap();
    assert!(koe_host_session_destroy(handle_a));
    drop(ctx);

    let (gen_b, snap_text) = b_result.expect(
        "Session B generation/snapshot blocked while Session A waited inside credential callback",
    );
    assert!(gen_b > 0);
    let snap: Value = serde_json::from_str(&snap_text.expect("valid snapshot JSON")).unwrap();
    assert_eq!(snap["version"], KOE_HOST_API_VERSION);
}

#[test]
fn koe_host_bytes_free_ignores_invalid_len_greater_than_cap() {
    let mut stack_buf = [0x5Au8; 8];
    let malformed = KoeOwnedBytes {
        ptr: stack_buf.as_mut_ptr(),
        len: 8,
        cap: 4,
    };
    // SAFETY: `koe_host_bytes_free` rejects `len > cap` before touching `ptr`.
    #[allow(unsafe_code)]
    unsafe { koe_host_bytes_free(malformed) };
    assert_eq!(stack_buf, [0x5Au8; 8]);
}

#[test]
fn reentrant_credential_callback_is_rejected_without_deadlock() {
    use koe_runtime::credentials::CredentialStore;
    use std::ffi::c_void;
    use std::sync::atomic::AtomicBool;

    struct ReentrantContext {
        handle: AtomicU64,
        observed_reentry: AtomicBool,
        snapshot_rejected: AtomicBool,
        generation_rejected: AtomicBool,
        destroy_rejected: AtomicBool,
        nested_credential_rejected: AtomicBool,
        nested_callback_invoked: AtomicBool,
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn inner_sentinel_callback(
        context: *mut c_void,
        _operation: u32,
        _reference: *const c_char,
        _value: *const c_char,
        _output: *mut c_char,
        _output_cap: usize,
    ) -> i32 {
        // SAFETY: Test owns `ReentrantContext` for the entire duration of the test.
        let ctx = unsafe { &*context.cast::<ReentrantContext>() };
        ctx.nested_callback_invoked.store(true, Ordering::SeqCst);
        0
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn reentrant_callback(
        context: *mut c_void,
        operation: u32,
        reference: *const c_char,
        _value: *const c_char,
        output: *mut c_char,
        output_cap: usize,
    ) -> i32 {
        // SAFETY: Test owns `ReentrantContext` for the entire lifetime of the session.
        let ctx = unsafe { &*context.cast::<ReentrantContext>() };
        let handle = ctx.handle.load(Ordering::SeqCst);
        if operation == 5 && handle != 0 {
            ctx.observed_reentry.store(true, Ordering::SeqCst);
            let snap = koe_host_session_snapshot_json(handle, 1_800_006_000);
            ctx.snapshot_rejected.store(snap.is_null(), Ordering::SeqCst);
            if !snap.is_null() {
                // SAFETY: `snap` would only be non-null if returned by `koe_host_session_snapshot_json`.
                unsafe { koe_host_string_free(snap) };
            }
            ctx.generation_rejected.store(
                koe_host_session_generation(handle) == 0,
                Ordering::SeqCst,
            );
            ctx.destroy_rejected
                .store(!koe_host_session_destroy(handle), Ordering::SeqCst);
            let mut nested = credentials::PlatformCredentials {
                callback: inner_sentinel_callback,
                context,
                isolated: true,
            };
            ctx.nested_credential_rejected
                .store(nested.read("ref-reentrant").is_err(), Ordering::SeqCst);
        }
        match operation {
            0 | 3 => 1,
            2 | 4 => 0,
            5 => {
                let prepared = b"cred-ref-reentry\0";
                if prepared.len() > output_cap {
                    return -1;
                }
                // SAFETY: `output` has capacity `output_cap >= prepared.len()`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        prepared.as_ptr(),
                        output.cast::<u8>(),
                        prepared.len(),
                    );
                }
                0
            }
            1 => {
                // SAFETY: `reference` is a valid NUL-terminated C string from `PlatformCredentials`.
                let bytes = unsafe { CStr::from_ptr(reference) }.to_bytes_with_nul();
                if bytes.len() > output_cap {
                    return -1;
                }
                // SAFETY: `output` has capacity `output_cap >= bytes.len()`.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), output.cast::<u8>(), bytes.len());
                }
                0
            }
            _ => -1,
        }
    }

    let ws = TempWorkspace::new("reentrant-cred");
    let ctx = Box::new(ReentrantContext {
        handle: AtomicU64::new(0),
        observed_reentry: AtomicBool::new(false),
        snapshot_rejected: AtomicBool::new(false),
        generation_rejected: AtomicBool::new(false),
        destroy_rejected: AtomicBool::new(false),
        nested_credential_rejected: AtomicBool::new(false),
        nested_callback_invoked: AtomicBool::new(false),
    });
    let ctx_ptr = (&raw const *ctx).cast_mut().cast::<c_void>();
    let c_path = CString::new(ws.0.to_str().unwrap()).unwrap();
    // SAFETY: `c_path` is valid NUL-terminated UTF-8 and `ctx` outlives the session.
    #[allow(unsafe_code)]
    let handle = unsafe {
        koe_host_session_create_with_credentials(
            c_path.as_ptr(),
            Some(reentrant_callback),
            ctx_ptr,
            true,
        )
    };
    assert_ne!(handle, 0);
    ctx.handle.store(handle, Ordering::SeqCst);

    let cmd = CString::new(
        json!({
            "type": "configure_provider",
            "apiKey": "sk-reentry-test",
            "model": "fixture"
        })
        .to_string(),
    )
    .unwrap();
    let now = 1_800_006_000u64;
    // SAFETY: `cmd` is valid NUL-terminated UTF-8.
    #[allow(unsafe_code)]
    let out = unsafe { koe_host_session_dispatch_json(handle, cmd.as_ptr(), now) };
    assert!(!out.is_null());
    // SAFETY: `out` was returned by `koe_host_session_dispatch_json`.
    #[allow(unsafe_code)]
    unsafe { koe_host_string_free(out) };

    assert!(ctx.observed_reentry.load(Ordering::SeqCst));
    assert!(ctx.snapshot_rejected.load(Ordering::SeqCst));
    assert!(ctx.generation_rejected.load(Ordering::SeqCst));
    assert!(ctx.destroy_rejected.load(Ordering::SeqCst));
    assert!(ctx.nested_credential_rejected.load(Ordering::SeqCst));
    assert!(!ctx.nested_callback_invoked.load(Ordering::SeqCst));

    let post_snap = koe_host_session_snapshot_json(handle, now);
    assert!(!post_snap.is_null());
    // SAFETY: `post_snap` was returned by `koe_host_session_snapshot_json`.
    #[allow(unsafe_code)]
    unsafe { koe_host_string_free(post_snap) };
    assert!(koe_host_session_generation(handle) > 0);
    assert!(koe_host_session_destroy(handle));
    drop(ctx);
}

#[test]
fn poisoned_session_returns_default_and_destroys_cleanly() {
    let ws = TempWorkspace::new("poisoned");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let handle = session.handle();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = with_session(handle, |_rt| -> () {
            panic!("simulated runtime panic");
        });
    }));
    assert!(panicked.is_err());
    assert_eq!(koe_host_session_generation(handle), 0);
    assert!(koe_host_session_snapshot_json(handle, 1_800_005_000).is_null());
    drop(session);
}

#[test]
fn c_abi_ingest_ble_rejects_null_invalid_handle_and_oversized_buffer() {
    let ws = TempWorkspace::new("ble-abi");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let handle = session.handle();
    let now = 1_800_007_000u64;
    let base_gen = koe_host_session_generation(handle);
    assert!(base_gen > 0);

    let valid_bytes = [0x09u8, 0xFF, 0x00, 0x00];
    let oversized = vec![0u8; 1024 * 1024 + 1];

    // SAFETY: `valid_bytes` and `oversized` address their full lengths for each call; `koe_host_session_ingest_ble` checks null pointers and `length > 1 MiB` before forming any slice.
    #[allow(unsafe_code)]
    unsafe {
        assert_eq!(
            koe_host_session_ingest_ble(handle, std::ptr::null(), 16, now),
            0
        );
        assert_eq!(koe_host_session_generation(handle), base_gen);

        assert_eq!(
            koe_host_session_ingest_ble(999_999, valid_bytes.as_ptr(), valid_bytes.len(), now),
            0
        );

        assert_eq!(
            koe_host_session_ingest_ble(handle, oversized.as_ptr(), oversized.len(), now),
            0
        );
        assert_eq!(koe_host_session_generation(handle), base_gen);

        assert_eq!(
            koe_host_session_ingest_ble(handle, std::ptr::null(), 0, now),
            base_gen
        );
    }
}

#[test]
fn c_abi_ingest_dji_usb_validates_bounds_elides_unchanged_and_applies_duml_state() {
    const RX_FRAME: [u8; 54] = [
        0x55, 0x36, 0x04, 0x3d, 0x5a, 0x02, 0xb4, 0xec, 0x00, 0x5b, 0x03, 0x03, 0x26, 0x00, 0x03,
        0x00, 0x00, 0x00, 0x00, 0x20, 0x80, 0x31, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x12, 0x00, 0x00, 0x00, 0xd2, 0x90,
    ];
    const TX_ONLINE_FRAME: [u8; 86] = [
        0x55, 0x56, 0x04, 0x67, 0x5a, 0x02, 0x01, 0x00, 0x00, 0x5b, 0x03, 0x03, 0x26, 0x00, 0x03,
        0x00, 0x00, 0x00, 0x00, 0x20, 0x80, 0x31, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x12, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0xaa,
    ];

    let ws = TempWorkspace::new("dji-usb-abi");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let handle = session.handle();
    let now = 1_800_007_500u64;
    let connected = send_json(
        &session,
        json!({"type": "dji_usb_connected", "productId": 0x4015}),
        now,
    );
    assert!(connected["error"].is_null());
    assert_eq!(connected["dji"]["connected"], true);
    let base_gen = connected["generation"].as_u64().unwrap();
    let oversized = vec![0u8; 1025];

    // SAFETY: `RX_FRAME` and `oversized` address their full lengths for each call; `koe_host_session_ingest_dji_usb` checks null pointers and `length > 1024` before forming any slice.
    #[allow(unsafe_code)]
    unsafe {
        assert_eq!(
            koe_host_session_ingest_dji_usb(999_999, RX_FRAME.as_ptr(), RX_FRAME.len(), now),
            0
        );
        assert_eq!(
            koe_host_session_ingest_dji_usb(handle, std::ptr::null(), 16, now),
            0
        );
        assert_eq!(koe_host_session_generation(handle), base_gen);

        assert_eq!(
            koe_host_session_ingest_dji_usb(handle, oversized.as_ptr(), oversized.len(), now),
            0
        );
        assert_eq!(koe_host_session_generation(handle), base_gen);

        assert_eq!(
            koe_host_session_ingest_dji_usb(handle, std::ptr::null(), 0, now),
            base_gen
        );
    }

    let rx_gen = session.ingest_dji_usb(&RX_FRAME, now);
    assert_eq!(rx_gen, base_gen + 1);
    let rx_snap = parse_snapshot(&session, now);
    assert_eq!(rx_snap["dji"]["connected"], true);
    assert_eq!(rx_snap["dji"]["audioReady"], false);
    assert!(rx_snap["dji"]["rxChannelMode"].is_string());
    let outbound = rx_snap["dji"]["pendingOutbound"].as_array().unwrap();
    assert_eq!(outbound.len(), 1);
    let seq = outbound[0]["seq"].as_u64().unwrap();
    let acked = send_json(
        &session,
        json!({"type": "dji_outbound_ack", "upToSeq": seq}),
        now,
    );
    assert!(acked["dji"]["pendingOutbound"].as_array().unwrap().is_empty());
    let steady_gen = acked["generation"].as_u64().unwrap();

    for _ in 0..4 {
        assert_eq!(session.ingest_dji_usb(&RX_FRAME, now), steady_gen);
    }
    assert_eq!(koe_host_session_generation(handle), steady_gen);

    let tx_gen = session.ingest_dji_usb(&TX_ONLINE_FRAME, now);
    assert_eq!(tx_gen, steady_gen + 1);
    let tx_snap = parse_snapshot(&session, now);
    assert_eq!(tx_snap["dji"]["audioReady"], true);
    assert_eq!(tx_snap["dji"]["transmitters"][0]["connected"], true);

    assert_eq!(session.ingest_dji_usb(&TX_ONLINE_FRAME, now), tx_gen);
    assert_eq!(koe_host_session_generation(handle), tx_gen);
}

#[test]
fn c_abi_dispatch_json_rejects_null_invalid_utf8_and_oversized_command() {
    let ws = TempWorkspace::new("dispatch-abi");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let handle = session.handle();
    let now = 1_800_008_000u64;
    let base_gen = koe_host_session_generation(handle);
    let valid_cmd = CString::new(r#"{"type":"navigate","section":"today"}"#).unwrap();
    let invalid_utf8: [u8; 4] = [0xFF, 0xFE, 0xFD, 0x00];
    let oversized_cmd = CString::new(format!(
        "{{\"type\":\"create_note\",\"title\":\"oversized\",\"text\":\"{}\"}}",
        "x".repeat(2 * 1024 * 1024 + 64)
    ))
    .unwrap();

    // SAFETY: Every non-null pointer is NUL-terminated for the duration of the call, and the non-null snapshot returned for the oversized command is read before being released with `koe_host_string_free`.
    #[allow(unsafe_code)]
    unsafe {
        assert!(koe_host_session_dispatch_json(handle, std::ptr::null(), now).is_null());
        assert_eq!(koe_host_session_generation(handle), base_gen);

        assert!(koe_host_session_dispatch_json(999_999, valid_cmd.as_ptr(), now).is_null());

        assert!(
            koe_host_session_dispatch_json(handle, invalid_utf8.as_ptr().cast::<c_char>(), now)
                .is_null()
        );
        assert_eq!(koe_host_session_generation(handle), base_gen);

        let oversized_ptr =
            koe_host_session_dispatch_json(handle, oversized_cmd.as_ptr(), now);
        assert!(!oversized_ptr.is_null());
        let oversized_text = CStr::from_ptr(oversized_ptr).to_str().unwrap().to_owned();
        koe_host_string_free(oversized_ptr);

        let oversized_snap: Value = serde_json::from_str(&oversized_text).unwrap();
        assert_eq!(oversized_snap["error"], "操作内容过大");
        assert!(oversized_snap["records"].as_array().unwrap().is_empty());
        assert_eq!(koe_host_session_generation(handle), base_gen + 1);
    }
}

#[test]
fn c_abi_non_isolated_credentials_persist_across_destroy_and_reopen() {
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::sync::Mutex;

    struct InMemoryKeychain {
        entries: Mutex<BTreeMap<String, String>>,
        next_id: AtomicU64,
    }

    struct RawSessionHandle(u64);

    impl RawSessionHandle {
        fn destroy(mut self) -> bool {
            let handle = std::mem::replace(&mut self.0, 0);
            handle != 0 && koe_host_session_destroy(handle)
        }
    }

    impl Drop for RawSessionHandle {
        fn drop(&mut self) {
            if self.0 != 0 {
                let _ = koe_host_session_destroy(self.0);
            }
        }
    }

    fn write_c_output(text: &str, out: &mut [u8]) -> i32 {
        let bytes = text.as_bytes();
        if bytes.contains(&0) || bytes.len() + 1 > out.len() {
            return -1;
        }
        out[..bytes.len()].copy_from_slice(bytes);
        out[bytes.len()] = 0;
        0
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn keychain_callback(
        context: *mut c_void,
        operation: u32,
        reference: *const c_char,
        value: *const c_char,
        output: *mut c_char,
        output_cap: usize,
    ) -> i32 {
        if context.is_null()
            || reference.is_null()
            || value.is_null()
            || output.is_null()
            || output_cap == 0
        {
            return -1;
        }
        // SAFETY: `ctx` is declared before every `RawSessionHandle` and outlives all active sessions even on unwind.
        let store = unsafe { &*context.cast::<InMemoryKeychain>() };
        // SAFETY: `PlatformCredentials` passes valid NUL-terminated UTF-8 strings for `reference` and `value`.
        let ref_str = unsafe { CStr::from_ptr(reference) }.to_str().unwrap_or("");
        // SAFETY: `PlatformCredentials` passes valid NUL-terminated UTF-8 strings for `reference` and `value`.
        let val_str = unsafe { CStr::from_ptr(value) }.to_str().unwrap_or("");
        // SAFETY: `output` was verified non-null above and `PlatformCredentials` provides `output_cap` writable bytes.
        let out_buf = unsafe { std::slice::from_raw_parts_mut(output.cast::<u8>(), output_cap) };
        match operation {
            0 => {
                let entries = store.entries.lock().unwrap();
                match entries.get(ref_str) {
                    Some(secret) => write_c_output(secret, out_buf),
                    None => 1,
                }
            }
            1 => {
                store
                    .entries
                    .lock()
                    .unwrap()
                    .insert(ref_str.to_owned(), val_str.to_owned());
                write_c_output(ref_str, out_buf)
            }
            2 => {
                store.entries.lock().unwrap().remove(ref_str);
                0
            }
            3 => 1,
            4 => 0,
            5 => {
                let id = store.next_id.fetch_add(1, Ordering::Relaxed);
                let generated = format!("kc-ref-{ref_str}-{id}");
                write_c_output(&generated, out_buf)
            }
            _ => -1,
        }
    }

    let ws = TempWorkspace::new("non-isolated-cred");
    let c_path = CString::new(ws.0.to_str().unwrap()).unwrap();
    let ctx = Box::new(InMemoryKeychain {
        entries: Mutex::new(BTreeMap::new()),
        next_id: AtomicU64::new(1),
    });
    let ctx_ptr = (&raw const *ctx).cast_mut().cast::<c_void>();
    let now = 1_800_009_000u64;
    let qwen_secret = "sk-c-abi-qwen-secret-918273645";
    let deepseek_secret = "sk-c-abi-deepseek-secret-546372819";

    // SAFETY: `c_path` is NUL-terminated UTF-8, `ctx` outlives `session1` via reverse drop order, and every returned C string is freed once via `koe_host_string_free`.
    #[allow(unsafe_code)]
    let (session1, snap1_text) = unsafe {
        let session = RawSessionHandle(koe_host_session_create_with_credentials(
            c_path.as_ptr(),
            Some(keychain_callback),
            ctx_ptr,
            false,
        ));
        assert_ne!(session.0, 0);
        let cmd = CString::new(
            json!({
                "type": "configure_provider",
                "apiKey": qwen_secret,
                "deepseekApiKey": deepseek_secret,
                "model": "deepseek-flash"
            })
            .to_string(),
        )
        .unwrap();
        let dispatch_ptr = koe_host_session_dispatch_json(session.0, cmd.as_ptr(), now);
        assert!(!dispatch_ptr.is_null());
        koe_host_string_free(dispatch_ptr);

        let snap_ptr = koe_host_session_snapshot_json(session.0, now);
        assert!(!snap_ptr.is_null());
        let text = CStr::from_ptr(snap_ptr).to_str().unwrap().to_owned();
        koe_host_string_free(snap_ptr);
        (session, text)
    };

    assert!(!snap1_text.contains(qwen_secret));
    assert!(!snap1_text.contains(deepseek_secret));
    let snap1: Value = serde_json::from_str(&snap1_text).unwrap();
    assert!(snap1["error"].is_null(), "{}", snap1["error"]);
    assert_eq!(snap1["provider"]["configured"], true);
    assert_eq!(snap1["provider"]["qwenConfigured"], true);
    assert_eq!(snap1["provider"]["deepseekConfigured"], true);
    assert_eq!(snap1["provider"]["isolated"], false);
    assert_eq!(snap1["provider"]["credentialState"], "ready");
    assert_eq!(snap1["provider"]["deepseekCredentialState"], "ready");
    assert_eq!(ctx.entries.lock().unwrap().len(), 2);

    let mut disk_bytes = std::fs::read(ws.0.join("workspace.db")).unwrap();
    if let Ok(wal) = std::fs::read(ws.0.join("workspace.db-wal")) {
        disk_bytes.extend_from_slice(&wal);
    }
    assert!(
        !disk_bytes
            .windows(qwen_secret.len())
            .any(|w| w == qwen_secret.as_bytes())
    );
    assert!(
        !disk_bytes
            .windows(deepseek_secret.len())
            .any(|w| w == deepseek_secret.as_bytes())
    );
    let saved_marker = b"\"state\":\"saved\"";
    assert!(
        disk_bytes
            .windows(saved_marker.len())
            .any(|w| w == saved_marker)
    );

    assert!(session1.destroy());

    // SAFETY: `c_path` is NUL-terminated UTF-8, `ctx` outlives `session2` via reverse drop order, and the returned snapshot string is freed once via `koe_host_string_free`.
    #[allow(unsafe_code)]
    let (session2, snap2_text) = unsafe {
        let session = RawSessionHandle(koe_host_session_create_with_credentials(
            c_path.as_ptr(),
            Some(keychain_callback),
            ctx_ptr,
            false,
        ));
        assert_ne!(session.0, 0);
        let snap_ptr = koe_host_session_snapshot_json(session.0, now + 10);
        assert!(!snap_ptr.is_null());
        let text = CStr::from_ptr(snap_ptr).to_str().unwrap().to_owned();
        koe_host_string_free(snap_ptr);
        (session, text)
    };

    assert!(!snap2_text.contains(qwen_secret));
    assert!(!snap2_text.contains(deepseek_secret));
    let snap2: Value = serde_json::from_str(&snap2_text).unwrap();
    assert!(snap2["error"].is_null(), "{}", snap2["error"]);
    assert_eq!(snap2["provider"]["configured"], true);
    assert_eq!(snap2["provider"]["qwenConfigured"], true);
    assert_eq!(snap2["provider"]["deepseekConfigured"], true);
    assert_eq!(snap2["provider"]["isolated"], false);
    assert_eq!(snap2["provider"]["credentialState"], "ready");
    assert_eq!(snap2["provider"]["deepseekCredentialState"], "ready");

    assert!(session2.destroy());
    drop(ctx);
}

#[test]
fn export_diagnostics_json_c_abi_returns_redacted_bundle_and_rejects_invalid_handle() {
    let ws = TempWorkspace::new("diag-cabi");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let now = 1_800_200_000;

    let _ = send_json(
        &session,
        json!({
            "type": "configure_provider",
            "apiKey": "sk-cabi-secret-999",
            "model": "deepseek-flash"
        }),
        now,
    );
    let _ = send_json(
        &session,
        json!({
            "type": "create_note",
            "title": "私密会议标题",
            "text": "私密会议正文内容"
        }),
        now + 1,
    );

    let bundle_text = session
        .export_diagnostics_json(now + 2)
        .expect("export_diagnostics_json must return JSON");
    assert!(!bundle_text.contains("sk-cabi-secret-999"));
    assert!(!bundle_text.contains("私密会议标题"));
    assert!(!bundle_text.contains("私密会议正文内容"));
    let bundle: Value = serde_json::from_str(&bundle_text).unwrap();
    assert_eq!(bundle["bundleVersion"], 1);
    assert!(bundle["doctor"]["runtimeState"].is_object());
    assert!(bundle["flightRecorder"]["entries"].as_array().unwrap().len() >= 2);

    let invalid = koe_host_session_export_diagnostics_json(999_999, now);
    assert!(invalid.is_null(), "invalid handle must return null");
}

#[test]
fn wakeup_callback_fires_from_background_provider_without_polling() {
    use std::ffi::c_void;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Condvar;
    use std::time::{Duration, Instant};

    struct WakeupState {
        fired: Mutex<usize>,
        cvar: Condvar,
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn on_wakeup(context: *mut c_void) {
        // SAFETY: `context` points to a live `WakeupState` kept alive until callback is cleared.
        let state = unsafe { &*(context.cast::<WakeupState>()) };
        if let Ok(mut guard) = state.fired.lock() {
            *guard += 1;
            state.cvar.notify_all();
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req = [0u8; 1024];
            let _ = stream.read(&mut req);
            let body = json!({
                "tag_name": "v9.9.9",
                "name": "Koe 9.9.9",
                "draft": false,
                "prerelease": false,
                "published_at": "2026-12-01T00:00:00Z",
                "html_url": "https://github.com/semantic-craft/koe/releases/tag/v9.9.9",
                "body": "notes",
                "assets": []
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let ws = TempWorkspace::new("wakeup-provider");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let handle = session.handle();
    let state = Box::new(WakeupState {
        fired: Mutex::new(0),
        cvar: Condvar::new(),
    });
    let ctx_ptr = (&raw const *state).cast_mut().cast::<c_void>();

    // SAFETY: `state` outlives registration and is cleared before drop.
    #[allow(unsafe_code)]
    let armed = unsafe { koe_host_session_set_wakeup_callback(handle, Some(on_wakeup), ctx_ptr) };
    assert!(armed);

    let now = 1_800_300_000u64;
    let endpoint = format!("http://{addr}/repos/semantic-craft/koe/releases/latest");
    let sync = send_json(
        &session,
        json!({
            "type": "sync_app_metadata",
            "version": "1.0.0",
            "build": "1",
            "updateEndpoint": endpoint,
            "supportsSelfUpdate": true
        }),
        now,
    );
    assert!(sync["error"].is_null(), "{sync}");

    let started = Instant::now();
    let check = send_json(&session, json!({"type": "check_app_update"}), now + 1);
    assert!(check["error"].is_null(), "{check}");

    let (guard, wait_res) = state
        .cvar
        .wait_timeout_while(
            state.fired.lock().unwrap(),
            Duration::from_secs(2),
            |&mut count| count == 0,
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        !wait_res.timed_out() && *guard >= 1,
        "ProviderPool completion must trigger KoeWakeupCallback without polling"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "loopback wakeup took unexpectedly long: {elapsed:?}"
    );
    drop(guard);

    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, now + 2),
        0,
        "pending ProviderPool event must report immediate timer delay 0"
    );
    let _ = session.poll_timers(0, now + 2);
    let after = parse_snapshot(&session, now + 2);
    assert_eq!(after["appUpdate"]["phase"], "available");
    assert_eq!(koe_host_session_next_timer_delay_ms(handle, now + 2), -1);

    // SAFETY: Clearing callback is safe.
    #[allow(unsafe_code)]
    let cleared = unsafe { koe_host_session_set_wakeup_callback(handle, None, std::ptr::null_mut()) };
    assert!(cleared);
    let _ = server.join();
    drop(session);
    drop(state);
}

#[test]
fn wakeup_callback_reentrancy_guard_blocks_all_c_abi_calls_without_deadlock() {
    use std::ffi::c_void;
    use std::sync::atomic::AtomicBool;

    struct ReentryProbe {
        handle: u64,
        ran: AtomicBool,
        gen_result: AtomicU64,
        destroy_result: AtomicBool,
        set_result: AtomicBool,
        delay_result: std::sync::atomic::AtomicI64,
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn reentrant_wakeup(context: *mut c_void) {
        // SAFETY: `context` points to `ReentryProbe` alive until after callback clears.
        let probe = unsafe { &*(context.cast::<ReentryProbe>()) };
        probe
            .gen_result
            .store(koe_host_session_generation(probe.handle), Ordering::SeqCst);
        probe
            .destroy_result
            .store(koe_host_session_destroy(probe.handle), Ordering::SeqCst);
        // SAFETY: Passing None/null inside callback tests reentrancy guard without dereferencing.
        probe.set_result.store(
            unsafe {
                koe_host_session_set_wakeup_callback(probe.handle, None, std::ptr::null_mut())
            },
            Ordering::SeqCst,
        );
        probe.delay_result.store(
            koe_host_session_next_timer_delay_ms(probe.handle, 1_800_310_000),
            Ordering::SeqCst,
        );
        probe.ran.store(true, Ordering::SeqCst);
    }

    let ws = TempWorkspace::new("wakeup-reentry");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let handle = session.handle();
    let probe = Box::new(ReentryProbe {
        handle,
        ran: AtomicBool::new(false),
        gen_result: AtomicU64::new(99),
        destroy_result: AtomicBool::new(true),
        set_result: AtomicBool::new(true),
        delay_result: std::sync::atomic::AtomicI64::new(99),
    });
    let ctx_ptr = (&raw const *probe).cast_mut().cast::<c_void>();

    // SAFETY: `probe` outlives the registered callback.
    #[allow(unsafe_code)]
    let armed = unsafe {
        koe_host_session_set_wakeup_callback(handle, Some(reentrant_wakeup), ctx_ptr)
    };
    assert!(armed);

    let signal = session_wakeup(handle).expect("session wakeup signal must exist");
    let t = std::thread::spawn(move || {
        signal.notify();
    });
    t.join().unwrap();

    assert!(probe.ran.load(Ordering::SeqCst));
    assert_eq!(probe.gen_result.load(Ordering::SeqCst), 0);
    assert!(!probe.destroy_result.load(Ordering::SeqCst));
    assert!(!probe.set_result.load(Ordering::SeqCst));
    assert_eq!(probe.delay_result.load(Ordering::SeqCst), -1);
    assert!(
        koe_host_session_generation(handle) > 0,
        "reentrant destroy must not have destroyed the session"
    );

    // SAFETY: Clear callback before dropping probe.
    #[allow(unsafe_code)]
    let cleared = unsafe { koe_host_session_set_wakeup_callback(handle, None, std::ptr::null_mut()) };
    assert!(cleared);
    drop(session);
    drop(probe);
}

#[test]
fn wakeup_callback_teardown_stress_50_iterations_no_uaf_or_panic() {
    use std::ffi::c_void;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    const SENTINEL_LIVE: u64 = 0xCAFE_BABE_1234_5678;
    const SENTINEL_FREED: u64 = 0xDEAD_DEAD_DEAD_DEAD;

    struct LiveProbe {
        sentinel: AtomicU64,
        calls: AtomicUsize,
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn stress_wakeup(context: *mut c_void) {
        // SAFETY: `koe_host_session_destroy` must close the wakeup signal and wait for every
        // in-flight callback before returning, so `context` MUST still hold `SENTINEL_LIVE`.
        let probe = unsafe { &*(context.cast::<LiveProbe>()) };
        assert_eq!(
            probe.sentinel.load(Ordering::Acquire),
            SENTINEL_LIVE,
            "use-after-free detected in KoeWakeupCallback"
        );
        probe.calls.fetch_add(1, Ordering::Relaxed);
        std::thread::yield_now();
    }

    for iter in 0..50usize {
        let ws = TempWorkspace::new(&format!("wakeup-stress-{iter}"));
        let c_path = CString::new(ws.0.to_str().unwrap()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated UTF-8 string.
        #[allow(unsafe_code)]
        let handle = unsafe { koe_host_session_create(c_path.as_ptr()) };
        assert_ne!(handle, 0);

        let probe = Box::new(LiveProbe {
            sentinel: AtomicU64::new(SENTINEL_LIVE),
            calls: AtomicUsize::new(0),
        });
        let ctx_ptr = (&raw const *probe).cast_mut().cast::<c_void>();

        // SAFETY: `probe` stays alive and unmodified until after `koe_host_session_destroy` returns.
        #[allow(unsafe_code)]
        let armed = unsafe {
            koe_host_session_set_wakeup_callback(handle, Some(stress_wakeup), ctx_ptr)
        };
        assert!(armed);

        let signal = session_wakeup(handle).expect("session wakeup signal must exist");
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for _ in 0..2 {
            let sig = signal.clone();
            let stop_flag = Arc::clone(&stop);
            threads.push(std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    sig.notify();
                }
            }));
        }

        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(koe_host_session_destroy(handle));
        probe.sentinel.store(SENTINEL_FREED, Ordering::Release);
        drop(probe);

        std::thread::sleep(std::time::Duration::from_millis(1));
        stop.store(true, Ordering::Release);
        for t in threads {
            t.join().expect("wakeup spammer thread must not panic");
        }
    }
}

#[test]
fn next_timer_delay_ms_tracks_idle_undo_trash_dji_cooldown_ble_poll_and_trashed_expiry() {
    let ws = TempWorkspace::new("next-timer-delay");
    let session = HostSessionGuard::open(&ws.0).unwrap();
    let handle = session.handle();
    let now = 1_800_400_000u64;

    assert_eq!(koe_host_session_next_timer_delay_ms(0, now), -1);
    assert_eq!(koe_host_session_next_timer_delay_ms(999_999, now), -1);
    assert_eq!(koe_host_session_next_timer_delay_ms(handle, now), -1);

    let created = send_json(
        &session,
        json!({"type": "create_note", "title": "Timer Note", "text": "hello"}),
        now,
    );
    let record_id = created["records"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(koe_host_session_next_timer_delay_ms(handle, now), -1);

    let trashed = send_json(
        &session,
        json!({"type": "trash_record", "recordId": record_id}),
        now,
    );
    assert!(trashed["error"].is_null(), "{trashed}");
    let undo_delay = koe_host_session_next_timer_delay_ms(handle, now);
    assert!(
        (1..=8_000).contains(&undo_delay),
        "expected undoTrash delay in 1..=8000, got {undo_delay}"
    );
    assert_eq!(undo_delay, 8_000);

    let _ = session.poll_timers(3_000, now + 3);
    assert_eq!(koe_host_session_next_timer_delay_ms(handle, now + 3), 5_000);

    let _ = session.poll_timers(5_000, now + 8);
    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, now + 8),
        86_400_000
    );

    let expiry_sec = now + 30 * 86_400;
    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, expiry_sec - 2),
        2_000
    );
    assert_eq!(koe_host_session_next_timer_delay_ms(handle, expiry_sec), 0);
    let _ = session.poll_timers(0, expiry_sec);
    assert_eq!(koe_host_session_next_timer_delay_ms(handle, expiry_sec), -1);

    let dji_conn = send_json(
        &session,
        json!({"type": "dji_usb_connected", "productId": 0x4015}),
        expiry_sec + 1,
    );
    assert!(dji_conn["error"].is_null(), "{dji_conn}");
    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, expiry_sec + 1),
        -1
    );
    let dji_cfg = send_json(
        &session,
        json!({
            "type": "configure_dji",
            "rxChannelMode": "stereo",
            "rxSafetyTrack": true
        }),
        expiry_sec + 2,
    );
    assert!(dji_cfg["error"].is_null(), "{dji_cfg}");
    let dji_delay = koe_host_session_next_timer_delay_ms(handle, expiry_sec + 2);
    assert_eq!(dji_delay, 250, "expected DJI 250ms cooldown, got {dji_delay}");
    let _ = session.poll_timers(100, expiry_sec + 2);
    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, expiry_sec + 2),
        150
    );
    let _ = session.poll_timers(150, expiry_sec + 2);
    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, expiry_sec + 2),
        -1
    );
    let _ = send_json(
        &session,
        json!({"type": "dji_usb_disconnected"}),
        expiry_sec + 3,
    );

    let _ = send_json(
        &session,
        json!({"type": "device_event", "event": "connecting", "connectionId": "ble-test"}),
        expiry_sec + 4,
    );
    let _ = send_json(
        &session,
        json!({"type": "device_event", "event": "ready", "connectionId": "ble-test"}),
        expiry_sec + 4,
    );
    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, expiry_sec + 4),
        2_000,
        "handshaking BLE session must report 2000ms handshake retry deadline"
    );
    let tx_frames = session.drain_ble_tx();
    assert!(!tx_frames.is_empty());
    let host_pub = &tx_frames[0][9..74];
    assert_eq!(host_pub[0], 0x04);
    // NIST P-256 generator G (peer private key = 1 => shared secret = host_pub.x).
    const P256_G: [u8; 65] = [
        0x04, 0x6b, 0x17, 0xd1, 0xf2, 0xe1, 0x2c, 0x42, 0x47, 0xf8, 0xbc, 0xe6, 0xe5, 0x63, 0xa4,
        0x40, 0xf2, 0x77, 0x03, 0x7d, 0x81, 0x2d, 0xeb, 0x33, 0xa0, 0xf4, 0xa1, 0x39, 0x45, 0xd8,
        0x98, 0xc2, 0x96, 0x4f, 0xe3, 0x42, 0xe2, 0xfe, 0x1a, 0x7f, 0x9b, 0x8e, 0xe7, 0xeb, 0x4a,
        0x7c, 0x0f, 0x9e, 0x16, 0x2b, 0xce, 0x33, 0x57, 0x6b, 0x31, 0x5e, 0xce, 0xcb, 0xb6, 0x40,
        0x68, 0x37, 0xbf, 0x51, 0xf5,
    ];
    let rx_frame = |cmd_type: u8, cmd_id: u8, payload: &[u8]| -> Vec<u8> {
        let mut frame = vec![0x09, 0xFF, 0x00, 0x00, 0x01, cmd_type, cmd_id];
        let total = u16::try_from(payload.len() + 10).unwrap();
        frame.extend_from_slice(&total.to_le_bytes());
        frame.extend_from_slice(payload);
        let checksum = frame.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        frame.push(checksum);
        frame
    };
    let mut auth_payload = Vec::with_capacity(97);
    auth_payload.extend_from_slice(&P256_G);
    auth_payload.extend_from_slice(&host_pub[1..33]);
    let _ = session.ingest_ble(&rx_frame(0x2E, 0x01, &auth_payload), expiry_sec + 5);
    let _ = session.ingest_ble(&rx_frame(0x01, 0x01, &[0u8; 8]), expiry_sec + 5);
    let _ = session.drain_ble_tx();
    let _ = session.ingest_ble(&rx_frame(0x1B, 0x0E, &[0, 0]), expiry_sec + 5);
    let _ = session.drain_ble_tx();
    let ble_delay = koe_host_session_next_timer_delay_ms(handle, expiry_sec + 5);
    assert!(
        (1..=5_000).contains(&ble_delay),
        "authenticated idle BLE session must report status poll delay <= 5000ms, got {ble_delay}"
    );
    assert_eq!(ble_delay, 5_000);
    let _ = session.poll_timers(1_200, expiry_sec + 6);
    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, expiry_sec + 6),
        3_800
    );
    let _ = send_json(
        &session,
        json!({"type": "device_event", "event": "disconnected", "connectionId": "ble-test"}),
        expiry_sec + 7,
    );
    assert_eq!(
        koe_host_session_next_timer_delay_ms(handle, expiry_sec + 7),
        -1
    );
}
