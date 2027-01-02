use super::*;
use crate::KoeRuntime;
use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_engine::product::{AnalysisStage, SpeechEngine};
use koe_engine::{
    ogg_opus::OggOpus,
    session::{FinalizedRecording, RecordingEntry, TransportSession, REAL_OPUS_20MS_440HZ_PACKET},
    transport::OPUS_FRAME_BYTES,
    wav::OpusStreamDecoder,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "koe-custody-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ios_cloud_consent_scopes_exclusions_without_adding_catalog_entries() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.device
        .catalog_history
        .observe(Some("recorder-a"), Some(vec![]));
    rt.device
        .reconcile_catalog_history(&dir.0, &rt.store, 100)
        .unwrap();
    let history = &mut rt.device.catalog_history;
    let before = json!(history.dto(&rt.store, true, false));
    history.mark_skip_auto_transcribe(&dir.0, [7, 8]).unwrap();
    assert_eq!(json!(history.dto(&rt.store, true, false)), before);
    history.observe(Some("recorder-b"), None);
    assert!(!history.has_skip_auto_transcribe(7));
    assert!(!history.clear_skip_auto_transcribe(&dir.0, 7));
    history.mark_skip_auto_transcribe(&dir.0, [8]).unwrap();
    history.observe(Some("recorder-a"), None);
    assert!(history.clear_skip_auto_transcribe(&dir.0, 7));

    let mut reopened = CatalogHistory::open(&dir.0);
    reopened.observe(Some("recorder-a"), None);
    assert!(!reopened.has_skip_auto_transcribe(7));
    assert!(reopened.has_skip_auto_transcribe(8));
    rt.device.reset_library_custody(&dir.0).unwrap();
    let mut reset = CatalogHistory::open(&dir.0);
    for serial in ["recorder-a", "recorder-b"] {
        reset.observe(Some(serial), None);
        assert!(!reset.has_skip_auto_transcribe(8));
    }
}

fn recording(file_id: u32, raw_opus_frames: Vec<u8>, base_slice_offset: u32) -> FinalizedRecording {
    let ogg_opus_bytes = OggOpus::mux_raw_frames(&raw_opus_frames);
    FinalizedRecording {
        entry: RecordingEntry {
            id: file_id,
            bean_file_id: file_id,
            created_at_epoch_sec: 100,
            duration_ms: 400,
            byte_count: ogg_opus_bytes.len() as u32,
            marks_ms: Vec::new(),
        },
        ogg_opus_bytes,
        raw_opus_frames,
        is_realtime: base_slice_offset != 0,
        is_complete: true,
        base_slice_offset,
    }
}

fn rx(command: u8, payload: &[u8]) -> Vec<u8> {
    use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
    let mut bytes = RX_MAGIC.to_vec();
    bytes.extend_from_slice(&[1, 0x1a, command]);
    bytes.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes.push(ProtocolFrame::checksum(&bytes));
    bytes
}

fn catalog_rx(entries: &[(u32, u32, Option<u32>)]) -> Vec<u8> {
    use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
    let mut payload = Vec::with_capacity(2 + entries.len() * 12);
    payload.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for &(file_id, duration_ms, end_time) in entries {
        payload.extend_from_slice(&file_id.to_le_bytes());
        payload.extend_from_slice(&end_time.unwrap_or(0).to_le_bytes());
        payload.extend_from_slice(&duration_ms.to_le_bytes());
    }
    let mut bytes = RX_MAGIC.to_vec();
    bytes.extend_from_slice(&[1, 0x1b, 0x0e]);
    bytes.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    bytes.extend_from_slice(&payload);
    bytes.push(ProtocolFrame::checksum(&bytes));
    bytes
}

fn plain_slices_bulk(runtime: &mut KoeRuntime, start: u32, count: u32) {
    use koe_engine::transport::SLICE_RECORD_BYTES;
    let mut cursor = start;
    let end = start + count;
    let mut batch = Vec::with_capacity(100 * (10 + 390 * SLICE_RECORD_BYTES));
    let mut frames_in_batch = 0usize;
    while cursor < end {
        let chunk_count = (end - cursor).min(390);
        let mut payload = Vec::with_capacity(chunk_count as usize * SLICE_RECORD_BYTES);
        for seq in cursor..cursor + chunk_count {
            payload.extend_from_slice(&seq.to_le_bytes());
            payload.push(0);
            payload.resize(payload.len() + OPUS_FRAME_BYTES, 0);
            payload.push(0);
        }
        batch.extend_from_slice(&rx(8, &payload));
        cursor += chunk_count;
        frames_in_batch += 1;
        if frames_in_batch == 100 || cursor == end {
            runtime.ingest_ble_chunk(&batch, 100);
            batch.clear();
            frames_in_batch = 0;
        }
    }
}

fn file_head(runtime: &mut KoeRuntime, file_id: u32, size: u32) {
    let mut head = file_id.to_le_bytes().to_vec();
    head.extend_from_slice(&size.to_le_bytes());
    runtime.ingest_ble_chunk(&rx(7, &head), 100);
}

fn plain_slices(runtime: &mut KoeRuntime, start: u32, count: u32) {
    let mut raw = [0; OPUS_FRAME_BYTES];
    raw[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    let mut payload = Vec::new();
    for seq in start..start + count {
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(0);
        payload.extend_from_slice(&raw);
        payload.push(0);
    }
    runtime.ingest_ble_chunk(&rx(8, &payload), 100);
}

const SYNCED_PREFIX_FILE_ID: u32 = 1_800_000_090;

fn sealed_live(runtime: &mut KoeRuntime) -> String {
    runtime.device.test_session_mut().set_session_key([1; 32]);
    file_head(runtime, SYNCED_PREFIX_FILE_ID, u32::MAX);
    plain_slices(runtime, 0, 300);
    plain_slices(runtime, 300, 111);
    let id = runtime.query_records(RecordQuery::All)[0]
        .aggregate
        .recording_id
        .clone();
    runtime.ingest_ble_chunk(&rx(0x0a, &SYNCED_PREFIX_FILE_ID.to_le_bytes()), 101);
    assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 8_220);
    id
}

fn original(runtime: &mut KoeRuntime, count: u32) {
    use koe_engine::transport::SLICE_RECORD_BYTES;
    file_head(runtime, SYNCED_PREFIX_FILE_ID, count * SLICE_RECORD_BYTES as u32);
    plain_slices(runtime, 0, 300);
    plain_slices(runtime, 300, count - 300);
    runtime.ingest_ble_chunk(&rx(0x0a, &SYNCED_PREFIX_FILE_ID.to_le_bytes()), 102);
}

#[test]
fn sealed_live_waits_for_original_and_reuses_one_record() {
    use koe_engine::commands::DeviceCommands;
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = sealed_live(&mut runtime);
    assert!(!runtime.device.test_session().has_disk_custody(SYNCED_PREFIX_FILE_ID));
    runtime.ingest_ble_chunk(
        &catalog_rx(&[(SYNCED_PREFIX_FILE_ID, 9_420, Some(200))]),
        102,
    );
    assert!(!runtime.catalog_record_index()[&SYNCED_PREFIX_FILE_ID].synced);
    runtime.poll_timers(0, 102);
    assert!(runtime.drain_outbound_ble_frames().contains(
        &DeviceCommands::start_transport_audio_file(SYNCED_PREFIX_FILE_ID, 0, 0)
    ));
    original(&mut runtime, 471);
    assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 9_420);
    assert!(runtime.catalog_record_index()[&SYNCED_PREFIX_FILE_ID].synced);
    runtime.processing.dequeue_auto_transcribe(&id);
    original(&mut runtime, 471);
    assert!(!runtime.processing.is_auto_transcribe_queued(&id));
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    assert_eq!(fs::metadata(recording_assets::audio_path(&dir.0, &id).unwrap()).unwrap().len(), 44 + 471 * 1920);
}

#[test]
fn sealed_live_manual_pull_without_catalog_is_idempotent_after_restart() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = sealed_live(&mut runtime);
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    original(&mut runtime, 471);
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 9_420);
    original(&mut runtime, 471);
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
}

#[test]
fn sealed_live_only_refreshes_unedited_speech_when_the_original_is_longer() {
    for edited in [false, true] {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let id = sealed_live(&mut runtime);
        drop(runtime);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.store.transact_record(&id, |w| {
            let key = w.begin_analysis(&id, AnalysisStage::Transcribing)?;
            let segment_id = w.accept_transcript(&key, "one", "短录音", 0, 500, "dashscope")?;
            w.finish_transcription(&key)?;
            if edited {
                w.edit_segment_text(
                    &koe_engine::product::SourceRef { record_id: id.clone(), segment_id },
                    "手工校对",
                )?;
            }
            Ok(())
        }).unwrap();
        original(&mut runtime, 471);
        let record = runtime.record(&id).unwrap();
        assert_eq!(record.aggregate.duration_ms, 9_420);
        assert_eq!(record.aggregate.spine.first().map(|s| s.text.as_str()), edited.then_some("手工校对"));
        assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    }
}

#[test]
fn sealed_live_distinguishes_provider_speakers_from_manual_renames() {
    for renamed in [false, true] {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let id = sealed_live(&mut runtime);
        runtime.store.transact_record(&id, |w| {
            let key = w.begin_analysis(&id, AnalysisStage::Transcribing)?;
            w.accept_transcript_with_speaker(&key, koe_engine::product::TranscriptFinal {
                final_id: "one", text: "短录音", start_ms: 0, end_ms: 500,
                provider: "dashscope", speaker: Some("说话人 1"),
            })?;
            w.finish_transcription(&key)?;
            if renamed {
                w.rename_speaker(&id, "说话人 1", "老师")?;
            }
            Ok(())
        }).unwrap();
        drop(runtime);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        original(&mut runtime, 471);
        let record = runtime.record(&id).unwrap();
        assert_eq!(record.aggregate.spine.len(), usize::from(renamed));
        assert_eq!(record.aggregate.spine.first().and_then(|s| s.speaker.as_deref()),
            renamed.then_some("老师"));
    }
}

#[cfg(target_vendor = "apple")]
#[test]
fn d3200_stop_reports_pause_and_zero_end_but_short_preview_needs_original() {
    use koe_engine::{commands::DeviceCommands, frame::{ProtocolFrame, RX_MAGIC}};
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let fid = SYNCED_PREFIX_FILE_ID;
    let session = runtime.device.test_session_mut();
    session.set_session_key([1; 32]);
    session.connection_phase = koe_engine::session::ConnectionPhaseTag::Connected;
    runtime.ingest_ble_chunk(&rx(6, &fid.to_le_bytes()), 100);
    file_head(&mut runtime, fid, u32::MAX);
    plain_slices(&mut runtime, 0, 300);
    plain_slices(&mut runtime, 300, 114);
    let id = runtime.query_records(RecordQuery::All)[0].aggregate.recording_id.clone();
    let mut stop = RX_MAGIC.to_vec();
    stop.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 2]);
    stop.push(ProtocolFrame::checksum(&stop));
    runtime.ingest_ble_chunk(&stop, 110);
    runtime.poll_timers(2_100, 113);
    assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 8_280);
    assert!(runtime.device.awaiting_bean_original(&runtime.store, &id),
        "do not summarize a preview before the stop catalog arrives");
    runtime.store.transact_record(&id, |w| {
        let key = w.begin_analysis(&id, AnalysisStage::Transcribing)?;
        w.finish_transcription_no_speech(&key)
    }).unwrap();
    let detail = runtime.record_detail_json(&id).unwrap();
    assert_eq!(detail["status"], "核对原音中");
    assert_eq!(detail["canRetranscribe"], false);
    assert_eq!(detail["isProcessing"], true);
    assert!(runtime.start_transcription(&id).unwrap_err().contains("原音"));
    runtime.drain_outbound_ble_frames();
    runtime.ingest_ble_chunk(&catalog_rx(&[(fid, 9_480, Some(0)), (fid - 1, 9_000, Some(0))]), 114);
    assert!(!runtime.catalog_record_index()[&fid].synced);
    let request = DeviceCommands::start_transport_audio_file(fid, 0, 0);
    assert!(runtime.drain_outbound_ble_frames().contains(&request));
    runtime.poll_timers(5_694, 114);
    assert!(!runtime.drain_outbound_ble_frames().contains(&request));
    let mut head = fid.to_le_bytes().to_vec();
    head.extend_from_slice(&u32::MAX.to_le_bytes());
    head.push(4);
    for _ in 0..2 {
        runtime.ingest_ble_chunk(&rx(7, &head), 115);
        assert!(runtime.device.test_session().offline_reconnect_pending());
    }
    let session = runtime.device.test_session_mut();
    session.on_transport_interrupted();
    session.set_session_key([1; 32]);
    assert_eq!(session.resume_offline_pull(), Some(request));
    assert!(runtime.device.awaiting_bean_original(&runtime.store, &id));
    assert_eq!(runtime.record_detail_json(&id).unwrap()["status"], "核对原音中");
    original(&mut runtime, 474);
    assert!(!runtime.device.awaiting_bean_original(&runtime.store, &id));
    assert_ne!(runtime.record_detail_json(&id).unwrap()["status"], "核对原音中");
    assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 9_480);
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    assert!(runtime.catalog_record_index()[&fid].synced);
    assert!(!runtime.device.test_session().has_disk_custody(fid));
    assert!(!runtime.drain_outbound_ble_frames().contains(
        &DeviceCommands::start_transport_audio_file(fid - 1, 0, 0)
    ));
}

fn interrupted_prefix(runtime: &mut KoeRuntime) -> String {
    runtime.device.test_session_mut().set_session_key([1; 32]);
    file_head(runtime, SYNCED_PREFIX_FILE_ID, u32::MAX);
    plain_slices(runtime, 0, 25);
    let id = runtime.query_records(RecordQuery::All)[0]
        .aggregate
        .recording_id
        .clone();
    assert!(id.starts_with("live-"));
    runtime.device.test_session_mut().on_transport_interrupted();
    runtime.device.test_collect_finalized();
    runtime.save_captures(101).unwrap();
    assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 500);
    assert!(recording_assets::opus_path(&runtime.root, &id)
        .unwrap()
        .is_file());
    id
}

#[test]
fn a2_interrupted_prefix_cannot_authorize_hardware_reclaim() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    interrupted_prefix(&mut runtime);
    assert!(runtime
        .device
        .test_session()
        .request_reclaim_bean_file(SYNCED_PREFIX_FILE_ID)
        .is_err());
}

#[test]
fn a2_closed_catalog_repairs_saved_live_prefix_after_reopen() {
    use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = interrupted_prefix(&mut runtime);
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    runtime.ingest_ble_chunk(
        &catalog_rx(&[(SYNCED_PREFIX_FILE_ID, 2_000, Some(200))]),
        100,
    );
    assert!(!runtime.is_device_file_synced(SYNCED_PREFIX_FILE_ID));
    assert!(!runtime.catalog_record_index()[&SYNCED_PREFIX_FILE_ID].synced);

    runtime.poll_timers(0, 200);
    assert!(runtime.drain_outbound_ble_frames().contains(
        &DeviceCommands::start_transport_audio_file(SYNCED_PREFIX_FILE_ID, 0, 0)
    ));
    file_head(
        &mut runtime,
        SYNCED_PREFIX_FILE_ID,
        100 * SLICE_RECORD_BYTES as u32,
    );
    plain_slices(&mut runtime, 0, 100);
    let opus_path = recording_assets::opus_path(&dir.0, &id).unwrap();
    let wav_path = recording_assets::audio_path(&dir.0, &id).unwrap();
    let old_opus = fs::read(&opus_path).unwrap();
    let old_wav = fs::read(&wav_path).unwrap();
    let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 1, "fixture repair full");
    runtime.ingest_ble_chunk(&rx(0x0a, &SYNCED_PREFIX_FILE_ID.to_le_bytes()), 200);
    assert!(runtime
        .error_str()
        .is_some_and(|message| message.contains("fixture repair full")));
    assert_eq!(fs::read(&opus_path).unwrap(), old_opus);
    assert_eq!(fs::read(&wav_path).unwrap(), old_wav);
    assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 2);
    assert!(runtime
        .device
        .test_session()
        .request_reclaim_bean_file(SYNCED_PREFIX_FILE_ID)
        .is_err());
    drop(fault);
    runtime.poll_timers(0, 201);
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    assert_eq!(
        runtime.record(&id).unwrap().aggregate.duration_ms,
        2_000,
        "save error: {:?}",
        runtime.error_str(),
    );
    let mut raw = [0; OPUS_FRAME_BYTES];
    raw[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    assert_eq!(
        fs::read(opus_path).unwrap(),
        OggOpus::mux_raw_frames(&raw.repeat(100))
    );
    assert_eq!(fs::metadata(wav_path).unwrap().len(), 44 + 100 * 1920);
    assert!(runtime
        .device
        .test_session()
        .request_reclaim_bean_file(SYNCED_PREFIX_FILE_ID)
        .is_ok());
    assert!(runtime.catalog_record_index()[&SYNCED_PREFIX_FILE_ID].synced);
    drop(runtime);
    let mut reopened = KoeRuntime::open(&dir.0).unwrap();
    reopened.ingest_ble_chunk(
        &catalog_rx(&[(SYNCED_PREFIX_FILE_ID, 2_000, Some(200))]),
        100,
    );
    assert!(reopened.is_device_file_synced(SYNCED_PREFIX_FILE_ID));
    assert!(reopened.catalog_record_index()[&SYNCED_PREFIX_FILE_ID].synced);
}

#[test]
fn a2_catalog_duration_rounding_does_not_repull_saved_offline_audio() {
    use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    file_head(&mut runtime, 90, 97 * SLICE_RECORD_BYTES as u32);
    plain_slices(&mut runtime, 0, 97);
    runtime.ingest_ble_chunk(&rx(0x0a, &90u32.to_le_bytes()), 100);
    let id = runtime.query_records(RecordQuery::All)[0]
        .aggregate
        .recording_id
        .clone();
    assert!(id.starts_with("bean-"));
    assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 1_940);
    let path = recording_assets::opus_path(&dir.0, &id).unwrap();
    let old = fs::read(&path).unwrap();
    drop(runtime);

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 100);
    assert!(runtime.is_device_file_synced(90));
    assert!(runtime.catalog_record_index()[&90].synced);
    runtime.poll_timers(0, 200);
    assert!(!runtime
        .drain_outbound_ble_frames()
        .contains(&DeviceCommands::start_transport_audio_file(90, 0, 0)));
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    assert_eq!(fs::read(path).unwrap(), old);
}

#[test]
fn a2_oversized_auto_pull_does_not_block_next_file() {
    use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .device
        .audio_inventory_cache
        .disable_disk_staging_for_test();
    runtime.device.test_session().set_offline_staging(None);
    runtime.device.test_session_mut().set_session_key([1; 32]);
    runtime.ingest_ble_chunk(
        &catalog_rx(&[(90, 40_000_000, Some(200)), (91, 1_000_000, Some(200))]),
        100,
    );
    runtime.poll_timers(0, 100);
    assert!(runtime
        .drain_outbound_ble_frames()
        .contains(&DeviceCommands::start_transport_audio_file(90, 0, 0)));
    let slices = (256 * 1024 * 1024) / OPUS_FRAME_BYTES;
    file_head(
        &mut runtime,
        90,
        (slices as u32 + 1) * SLICE_RECORD_BYTES as u32,
    );
    plain_slices_bulk(&mut runtime, 0, slices as u32);
    plain_slices(&mut runtime, slices as u32, 1);
    assert!(runtime
        .drain_outbound_ble_frames()
        .contains(&DeviceCommands::start_transport_audio_file(91, 0, 0)));
    assert!(runtime
        .device
        .test_session()
        .request_reclaim_bean_file(90)
        .is_err());
    assert!(runtime
        .error_str()
        .is_some_and(|message| message.contains("90")));
    file_head(&mut runtime, 91, 20 * SLICE_RECORD_BYTES as u32);
    plain_slices(&mut runtime, 0, 20);
    runtime.ingest_ble_chunk(&rx(0x0a, &91u32.to_le_bytes()), 100);
    assert!(runtime
        .device
        .test_session()
        .request_reclaim_bean_file(91)
        .is_ok());
    assert!(!runtime.is_device_file_synced(90));
}

#[test]
fn a2_disk_write_failure_backpressures_next_offline_pull() {
    use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    runtime.ingest_ble_chunk(
        &catalog_rx(&[(90, 400, Some(200)), (91, 400, Some(200))]),
        100,
    );
    runtime.poll_timers(0, 100);
    assert!(runtime
        .drain_outbound_ble_frames()
        .contains(&DeviceCommands::start_transport_audio_file(90, 0, 0)));
    file_head(&mut runtime, 90, 20 * SLICE_RECORD_BYTES as u32);
    plain_slices(&mut runtime, 0, 20);
    let fault = arm_fs_fault(FsFaultPoint::AtomicWrite, 2, "fixture disk full");
    runtime.ingest_ble_chunk(&rx(0x0a, &90u32.to_le_bytes()), 100);
    assert!(runtime
        .error_str()
        .is_some_and(|message| message.contains("fixture disk full")));
    assert_eq!(runtime.device.test_finalized().len(), 1);
    let next = DeviceCommands::start_transport_audio_file(91, 0, 0);
    assert!(!runtime.drain_outbound_ble_frames().contains(&next));
    assert!(!runtime.device.test_session().status().has_active_file);
    drop(fault);

    runtime.poll_timers(0, 101);
    assert!(runtime.device.test_finalized().is_empty());
    assert!(runtime
        .device
        .test_session()
        .request_reclaim_bean_file(90)
        .is_ok());
    assert!(runtime.drain_outbound_ble_frames().contains(&next));
}

#[test]
fn resumed_capture_revalidates_assets_until_metadata_commits() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = "resumed-bean";
    runtime
        .commit(|w| w.insert_record(id.into(), "Bean".into(), RecordOrigin::Bean, 90, 100, 0))
        .unwrap();
    runtime.capture.test_push_target(90, id.into());
    let mut raw = vec![0; OPUS_FRAME_BYTES];
    raw[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    let queued = recording(90, raw, 7);
    let opus = queued.ogg_opus_bytes.clone();
    runtime.device.test_finalized_mut().push(queued);
    let path = recording_assets::opus_path(&dir.0, id).unwrap();
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&path, b"invalid Opus left by an interrupted save").unwrap();

    let fault = arm_fs_fault(FsFaultPoint::AtomicSync, 1, "Opus not synced yet");
    let error = runtime.save_device_recordings(100).unwrap_err();
    assert!(error.contains("Opus not synced yet"));
    assert_eq!(runtime.record(id).unwrap().aggregate.duration_ms, 0);
    drop(fault);

    runtime.save_device_recordings(101).unwrap();
    assert_eq!(runtime.record(id).unwrap().aggregate.duration_ms, 400);
    assert_eq!(fs::read(path).unwrap(), opus);
    assert!(recording_assets::audio_path(&dir.0, id).unwrap().exists());
}

#[test]
fn resumed_capture_replaces_an_opus_file_with_only_the_ogg_magic() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = "live-resumed";
    runtime
        .commit(|w| w.insert_record(id.into(), "Bean".into(), RecordOrigin::Bean, 91, 100, 400))
        .unwrap();
    runtime.capture.test_push_target(91, id.into());
    let queued = recording(91, vec![0; OPUS_FRAME_BYTES], 7);
    let opus = queued.ogg_opus_bytes.clone();
    runtime.device.test_finalized_mut().push(queued);
    let path = recording_assets::opus_path(&dir.0, id).unwrap();
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&path, b"OggS").unwrap();

    runtime.save_device_recordings(101).unwrap();
    assert_eq!(fs::read(path).unwrap(), opus);
}

struct LargePcmDecoder;

impl OpusStreamDecoder for LargePcmDecoder {
    fn sample_rate(&self) -> u32 {
        WAV_SAMPLE_RATE
    }

    fn decode_trimmed_packet(&mut self, packet: &[u8], pcm: &mut Vec<u8>) -> bool {
        let bytes = if packet[0] == 1 { 256 * 1024 } else { 1920 };
        pcm.resize(pcm.len() + bytes, 0);
        true
    }

    fn reset(&mut self) {}
}

#[test]
#[ignore = "writes about 4 GiB of temporary PCM to exercise the actual RIFF limit"]
fn riff_capacity_overflow_saves_opus_and_drains_the_next_recording() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    *runtime.device.test_session_mut() =
        TransportSession::with_decoder_factory(Some(|_| Some(Box::new(LargePcmDecoder))));
    runtime
        .device
        .test_finalized_mut()
        .push(recording(92, vec![1; 16_384 * OPUS_FRAME_BYTES], 0));
    runtime
        .device
        .test_finalized_mut()
        .push(recording(93, vec![2; OPUS_FRAME_BYTES], 0));

    runtime.save_device_recordings(100).unwrap();
    assert!(runtime.device.test_finalized().is_empty());
    let records = runtime.query_records(RecordQuery::All);
    assert_eq!(records.len(), 2);
    for record in records {
        let id = &record.aggregate.recording_id;
        assert!(recording_assets::opus_path(&dir.0, id).unwrap().is_file());
        assert_eq!(
            recording_assets::audio_path(&dir.0, id).unwrap().exists(),
            record.aggregate.file_id == 93,
        );
    }
    assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 3);
}

#[test]
fn audio_inventory_cache_reuses_snapshot_until_directory_changes() {
    let dir = Sandbox::new();
    let audio = dir.0.join("audio");
    let runtime = KoeRuntime::open(&dir.0).unwrap();
    fs::create_dir_all(&audio).unwrap();
    fs::write(audio.join("bean-1.opus"), b"fixture").unwrap();

    let first = runtime.device.test_audio_inventory(&runtime.root).unwrap();
    assert_eq!(first.get("bean-1"), Some(&HAS_OPUS));
    assert_eq!(runtime.device.test_audio_inventory_scan_count(), 1);

    let second = runtime.device.test_audio_inventory(&runtime.root).unwrap();
    assert_eq!(second.get("bean-1"), Some(&HAS_OPUS));
    assert_eq!(runtime.device.test_audio_inventory_scan_count(), 1);

    fs::write(audio.join("bean-2.wav"), b"fixture").unwrap();
    let third = runtime.device.test_audio_inventory(&runtime.root).unwrap();
    assert_eq!(third.get("bean-2"), Some(&HAS_WAV));
    assert_eq!(runtime.device.test_audio_inventory_scan_count(), 2);

    runtime.device.test_invalidate_audio_inventory();
    let _ = runtime.device.test_audio_inventory(&runtime.root).unwrap();
    assert_eq!(runtime.device.test_audio_inventory_scan_count(), 3);
}

#[test]
fn cold_opus_only_record_materializes_on_demand_for_playback_and_transcribes_without_wav() {
    use koe_engine::wav::{parse_pcm_wave, ASR_SAMPLE_RATE};

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = "bean-cold-e2e";
    let mut raw = vec![0u8; 5 * OPUS_FRAME_BYTES];
    for i in 0..5 {
        let start = i * OPUS_FRAME_BYTES;
        raw[start..start + REAL_OPUS_20MS_440HZ_PACKET.len()]
            .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    }
    let ogg = OggOpus::mux_raw_frames(&raw);
    recording_assets::save_opus(&dir.0, id, &ogg).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                id.into(),
                "Cold Opus".into(),
                RecordOrigin::Bean,
                70,
                1_800_000_000,
                100,
            )?;
            w.finish_capture(id, 100, &[40])?;
            let mut cfg = w.provider_configuration().clone();
            cfg.speech_engine = SpeechEngine::AppleSpeech;
            w.configure_provider(cfg)
        })
        .unwrap();
    let wav_path = recording_assets::audio_path(&dir.0, id).unwrap();
    let opus_path = recording_assets::opus_path(&dir.0, id).unwrap();
    assert!(!wav_path.exists());
    assert!(opus_path.is_file());

    runtime.dispatch_json(
        &json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}).to_string(),
        1_800_000_001,
    );
    runtime.start_transcription(id).unwrap();
    assert!(
        !wav_path.exists(),
        "transcription must not materialize .wav on disk"
    );
    assert!(
        !runtime.drain_local_asr_effects().is_empty(),
        "AppleSpeech file transcription must enqueue decoded PCM from .opus"
    );
    let direct_pcm = recording_assets::transcription_pcm_with_decoder(
        &dir.0,
        id,
        runtime.device.test_decoder_factory(),
    )
    .unwrap();
    assert_eq!(
        direct_pcm,
        OpusWave::decode_raw_frames_to_pcm16(
            &raw,
            ASR_SAMPLE_RATE,
            runtime.device.test_decoder_factory()
        )
        .unwrap()
    );

    let snap: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({"type": "select_record", "recordId": id}).to_string(),
        1_800_000_010,
    ))
    .unwrap();
    assert!(snap["error"].is_null(), "{}", snap["error"]);
    assert!(wav_path.is_file());
    let expected_wav = OpusWave::decode_raw_frames_to_wav(
        &raw,
        WAV_SAMPLE_RATE,
        &[40],
        runtime.device.test_decoder_factory(),
    )
    .unwrap();
    let materialized = fs::read(&wav_path).unwrap();
    assert_eq!(materialized, expected_wav);
    assert_eq!(parse_pcm_wave(&materialized).unwrap().duration_ms(), 100);
    assert_eq!(
        snap["detail"]["audioPath"],
        wav_path.to_string_lossy().as_ref()
    );
    assert_eq!(snap["playback"]["lanes"][0]["available"], true);
    assert_eq!(
        snap["playback"]["asset"]["audioPath"],
        wav_path.to_string_lossy().as_ref()
    );

    fs::remove_file(&wav_path).unwrap();
    let play_snap: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({"type": "playback", "isPlaying": true}).to_string(),
        1_800_000_011,
    ))
    .unwrap();
    assert!(play_snap["error"].is_null(), "{}", play_snap["error"]);
    assert_eq!(play_snap["playback"]["isPlaying"], true);
    assert!(wav_path.is_file());

    fs::remove_file(&wav_path).unwrap();
    let seek_snap: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({"type": "seek", "positionMs": 40}).to_string(),
        1_800_000_012,
    ))
    .unwrap();
    assert!(seek_snap["error"].is_null(), "{}", seek_snap["error"]);
    assert_eq!(seek_snap["playback"]["positionMs"], 40);
    assert!(wav_path.is_file());
}

#[test]
fn runtime_reclaim_protects_selected_pending_and_wav_only_while_evicting_cold_and_trashed() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let mut raw = vec![0u8; 3 * OPUS_FRAME_BYTES];
    for i in 0..3 {
        let start = i * OPUS_FRAME_BYTES;
        raw[start..start + REAL_OPUS_20MS_440HZ_PACKET.len()]
            .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    }
    let ogg = OggOpus::mux_raw_frames(&raw);
    let wav = OpusWave::decode_raw_frames_to_wav(
        &raw,
        WAV_SAMPLE_RATE,
        &[],
        runtime.device.test_decoder_factory(),
    )
    .unwrap();

    for (id, file_id) in [
        ("bean-selected", 101u32),
        ("bean-pending", 102),
        ("bean-trashed", 103),
        ("bean-cold", 104),
    ] {
        recording_assets::save_opus(&dir.0, id, &ogg).unwrap();
        recording_assets::save_audio(&dir.0, id, &wav).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::Bean,
                    file_id,
                    1_800_000_000,
                    60,
                )
            })
            .unwrap();
    }
    recording_assets::save_audio(&dir.0, "mic-only", &wav).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "mic-only".into(),
                "Mic".into(),
                RecordOrigin::Microphone,
                0,
                1_800_000_000,
                60,
            )?;
            w.begin_analysis("bean-pending", AnalysisStage::Transcribing)?;
            w.trash_record("bean-trashed", 1_800_000_000_000)?;
            Ok(())
        })
        .unwrap();
    runtime.open_record("bean-selected", None).unwrap();

    let summary = runtime.reclaim_cold_opus_wavs_with_budget(1, None);
    assert_eq!(summary.removed_files, 2);
    assert_eq!(summary.reclaimed_bytes, (wav.len() as u64) * 2);

    for evicted in ["bean-trashed", "bean-cold"] {
        assert!(!recording_assets::audio_path(&dir.0, evicted)
            .unwrap()
            .exists());
        assert!(recording_assets::opus_path(&dir.0, evicted)
            .unwrap()
            .is_file());
    }
    for kept in ["bean-selected", "bean-pending", "mic-only"] {
        assert!(recording_assets::audio_path(&dir.0, kept)
            .unwrap()
            .is_file());
    }

    let bad_ogg = OggOpus::mux_raw_frames(&vec![0u8; 2 * OPUS_FRAME_BYTES]);
    recording_assets::save_opus(&dir.0, "bean-undecodable", &bad_ogg).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "bean-undecodable".into(),
                "Bad".into(),
                RecordOrigin::Bean,
                105,
                1_800_000_000,
                40,
            )
        })
        .unwrap();
    let bad_snap: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({"type": "select_record", "recordId": "bean-undecodable"}).to_string(),
        1_800_000_020,
    ))
    .unwrap();
    assert!(bad_snap["error"].is_null(), "{}", bad_snap["error"]);
    assert_eq!(
        bad_snap["detail"]["audioPath"],
        recording_assets::opus_path(&dir.0, "bean-undecodable")
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
    assert!(bad_snap["playback"]["asset"].is_null());
    let bad_play: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({"type": "playback", "isPlaying": true}).to_string(),
        1_800_000_021,
    ))
    .unwrap();
    assert_eq!(bad_play["error"], "这条记录没有可播放的音频");

    runtime.open_record("bean-cold", None).unwrap();
    runtime.open_record("mic-only", None).unwrap();
    let cold_wav = recording_assets::audio_path(&dir.0, "bean-cold").unwrap();
    fs::remove_file(&cold_wav).unwrap();
    let after_trash: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({"type": "trash_record", "recordId": "mic-only"}).to_string(),
        1_800_000_030,
    ))
    .unwrap();
    assert_eq!(after_trash["detail"]["id"], "bean-cold");
    assert!(cold_wav.is_file());
    assert_eq!(
        after_trash["playback"]["asset"]["audioPath"],
        cold_wav.to_string_lossy().as_ref()
    );
}

#[test]
fn steady_state_auto_pull_cache_skips_redundant_stat_and_header_rescans() {
    use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

    let dir = Sandbox::new();
    let saved_id = {
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        file_head(&mut runtime, 90, 97 * SLICE_RECORD_BYTES as u32);
        plain_slices(&mut runtime, 0, 97);
        runtime.ingest_ble_chunk(&rx(0x0a, &90u32.to_le_bytes()), 100);
        runtime.query_records(RecordQuery::All)[0]
            .aggregate
            .recording_id
            .clone()
    };

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 200);
    assert!(runtime.drain_outbound_ble_frames().is_empty());

    let evals_after_warm = runtime.device.test_auto_pull_eval_count();
    let stats_after_warm = runtime.device.test_audio_inventory_stat_count();
    let scans_after_warm = runtime.device.test_audio_inventory_scan_count();
    assert_eq!(evals_after_warm, 1);
    assert_eq!(stats_after_warm, 1);
    assert_eq!(scans_after_warm, 1);

    for tick in 0..20u64 {
        runtime.poll_timers(250, 201 + tick);
    }
    assert_eq!(
        runtime.device.test_auto_pull_eval_count(),
        evals_after_warm,
        "steady-state synced catalog must not rescan store headers on idle ticks"
    );
    assert_eq!(
        runtime.device.test_audio_inventory_stat_count(),
        stats_after_warm,
        "steady-state synced catalog must perform zero stat() syscalls on idle ticks"
    );
    assert_eq!(
        runtime.device.test_audio_inventory_scan_count(),
        scans_after_warm
    );
    assert!(runtime.drain_outbound_ble_frames().is_empty());

    runtime.ingest_ble_chunk(
        &catalog_rx(&[(90, 2_000, Some(200)), (91, 400, Some(201))]),
        250,
    );
    assert!(
        runtime
            .drain_outbound_ble_frames()
            .contains(&DeviceCommands::start_transport_audio_file(91, 0, 0)),
        "new unsynced catalog file must start offline pull immediately"
    );

    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 260);
    for tick in 0..5u64 {
        runtime.poll_timers(250, 261 + tick);
    }
    assert_eq!(runtime.device.test_auto_pull_eval_count(), 1);
    let opus_path = recording_assets::opus_path(&dir.0, &saved_id).unwrap();
    let wav_path = recording_assets::audio_path(&dir.0, &saved_id).unwrap();
    let opus_backup = fs::read(&opus_path).unwrap();
    let wav_backup = fs::read(&wav_path).ok();
    fs::remove_file(&opus_path).unwrap();
    let _ = fs::remove_file(&wav_path);
    runtime.refresh_audio_storage_summary();
    runtime.poll_timers(0, 270);
    assert!(
        runtime
            .drain_outbound_ble_frames()
            .contains(&DeviceCommands::start_transport_audio_file(90, 0, 0)),
        "removing saved audio and refreshing inventory must immediately start offline pull"
    );

    fs::write(&opus_path, &opus_backup).unwrap();
    if let Some(wav) = wav_backup {
        fs::write(&wav_path, wav).unwrap();
    }
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_session_mut().set_session_key([1; 32]);
    runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 280);
    for tick in 0..5u64 {
        runtime.poll_timers(250, 281 + tick);
    }
    assert_eq!(runtime.device.test_auto_pull_eval_count(), 1);
    fs::remove_file(&opus_path).unwrap();
    let _ = fs::remove_file(&wav_path);
    let _ = runtime
        .create_quick_note("bump rev".into(), "text", false, 290)
        .unwrap();
    runtime.poll_timers(0, 291);
    assert!(
        runtime
            .drain_outbound_ble_frames()
            .contains(&DeviceCommands::start_transport_audio_file(90, 0, 0)),
        "removing saved audio when store revision advances must immediately start offline pull"
    );
}

#[test]
fn next_timer_delay_ms_tracks_ble_status_poll_and_idle() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_000), None);

    runtime.device.test_set_connection(Some("ble-1".into()));
    runtime.device.test_session_mut().set_session_key([1; 32]);
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_000), Some(5_000));

    runtime.poll_timers(1_500, 1_800_000_001);
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_001), Some(3_500));

    runtime.device.test_set_connection(None);
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_002), None);
}

#[test]
fn next_timer_delay_ms_keeps_ble_status_poll_when_outbound_frames_queued() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.device.test_set_connection(Some("ble-1".into()));
    runtime.device.test_session_mut().set_session_key([1; 32]);
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_000), Some(5_000));

    let _ = runtime.dispatch_json(r#"{"type":"device_open_guide"}"#, 1_800_000_000);
    assert!(
        matches!(runtime.next_timer_delay_ms(1_800_000_000), Some(d) if (1..=5_000).contains(&d)),
        "queued outbound BLE frame must not suppress 5s status poll deadline, got {:?}",
        runtime.next_timer_delay_ms(1_800_000_000)
    );
    assert!(!runtime.drain_outbound_ble_frames().is_empty());
}

#[test]
fn paused_recording_status_2_never_earns_disk_custody() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let sk = [0x33; 32];
    runtime.device.test_session_mut().set_session_key(sk);
    runtime.ingest_ble_chunk(&rx(0x06, &888u32.to_le_bytes()), 1_800_000_000);
    file_head(&mut runtime, 888, u32::MAX);
    plain_slices(&mut runtime, 0, 2);
    let _ = serde_json::from_str::<Value>(
        &runtime.dispatch_json(r#"{"type":"device_stop"}"#, 1_800_000_001),
    )
    .unwrap();
    runtime.ingest_ble_chunk(
        &{
            use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
            let mut f = RX_MAGIC.to_vec();
            f.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x02]);
            f.push(ProtocolFrame::checksum(&f));
            f
        },
        1_800_000_001,
    );
    runtime.poll_timers(2_000, 1_800_000_003);
    assert_eq!(runtime.query_headers(RecordQuery::All).len(), 1);
    assert!(
        !runtime.device.test_session().has_disk_custody(888),
        "paused 18/82 [02] realtime segment must never earn CustodyReceipt"
    );
    assert!(runtime
        .device
        .test_session()
        .request_reclaim_bean_file(888)
        .is_err());

    runtime
        .device
        .test_session_mut()
        .begin_offline_pull(888, 40);
    file_head(&mut runtime, 888, 2 * 166);
    plain_slices(&mut runtime, 0, 2);
    runtime.ingest_ble_chunk(&rx(0x0a, &888u32.to_le_bytes()), 1_800_000_004);
    assert!(
        !runtime.device.test_session().has_disk_custody(888),
        "offline pull of paused file 888 must not clear paused state or issue CustodyReceipt"
    );
    assert!(runtime.device.test_session().is_file_paused_on_device(888));

    let dir2 = Sandbox::new();
    let mut rt2 = KoeRuntime::open(&dir2.0).unwrap();
    rt2.device.test_session_mut().set_session_key([0x44; 32]);
    rt2.ingest_ble_chunk(&rx(0x06, &889u32.to_le_bytes()), 1_800_000_010);
    file_head(&mut rt2, 889, u32::MAX);
    plain_slices(&mut rt2, 0, 1);
    let _ = serde_json::from_str::<Value>(&rt2.dispatch_json(
        r#"{"type":"capture_action","action":"pause"}"#,
        1_800_000_011,
    ))
    .unwrap();
    rt2.ingest_ble_chunk(
        &{
            use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
            let mut f = RX_MAGIC.to_vec();
            f.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x02]);
            f.push(ProtocolFrame::checksum(&f));
            f
        },
        1_800_000_011,
    );
    rt2.ingest_ble_chunk(
        &{
            use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
            let mut pkt = RX_MAGIC.to_vec();
            pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00, 1, 8, 2]);
            pkt.extend_from_slice(b"04.92D3200CAT00000001");
            pkt.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
            pkt.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
            pkt.push(0);
            pkt.extend_from_slice(b"2.1.0");
            pkt.push(9);
            pkt.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D, 0, 0, 0, 0, 0, 0]);
            pkt.extend_from_slice(b"1.0.0");
            let total = u16::try_from(pkt.len() + 1).unwrap().to_le_bytes();
            pkt[7] = total[0];
            pkt[8] = total[1];
            pkt.push(ProtocolFrame::checksum(&pkt));
            pkt
        },
        1_800_000_011,
    );
    let _ = serde_json::from_str::<Value>(&rt2.dispatch_json(
        r#"{"type":"capture_action","action":"resume"}"#,
        1_800_000_012,
    ))
    .unwrap();
    rt2.ingest_ble_chunk(
        &{
            use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
            let mut f = RX_MAGIC.to_vec();
            f.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x01]);
            f.push(ProtocolFrame::checksum(&f));
            f
        },
        1_800_000_012,
    );
    plain_slices(&mut rt2, 1, 1);
    rt2.ingest_ble_chunk(
        &{
            use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
            let mut f = RX_MAGIC.to_vec();
            f.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x00]);
            f.push(ProtocolFrame::checksum(&f));
            f
        },
        1_800_000_013,
    );
    rt2.ingest_ble_chunk(&rx(0x0a, &889u32.to_le_bytes()), 1_800_000_013);
    assert!(
        rt2.device.test_session().has_disk_custody(889),
        "paused -> resumed -> sealed 18/82 [00] + 1A/0A full buffer must clear stale status=2 and earn custody"
    );
}

#[test]
fn sealed_resumed_suffix_via_direct_1a07_switch_refuses_custody() {
    use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.device.test_session_mut().set_session_key([0x45; 32]);
    file_head(&mut rt, 890, u32::MAX);
    plain_slices(&mut rt, 0, 2);
    let mut pause = RX_MAGIC.to_vec();
    pause.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x02]);
    pause.push(ProtocolFrame::checksum(&pause));
    rt.ingest_ble_chunk(&pause, 1_800_000_020);
    rt.poll_timers(2_000, 1_800_000_022);
    assert!(!rt.device.test_session().has_disk_custody(890));

    let _ = rt
        .device
        .test_session_mut()
        .enter_or_resume_realtime_stream_at(890, 2, 1_800_000_023);
    file_head(&mut rt, 890, u32::MAX);
    plain_slices(&mut rt, 2, 2);
    let mut seal = RX_MAGIC.to_vec();
    seal.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x00]);
    seal.push(ProtocolFrame::checksum(&seal));
    rt.ingest_ble_chunk(&seal, 1_800_000_024);
    file_head(&mut rt, 891, u32::MAX);
    assert!(
        !rt.device.test_session().has_disk_custody(890),
        "partial resumed suffix [2..4) finalized by direct 1A/07 switch must never earn CustodyReceipt"
    );
    assert!(rt
        .device
        .test_session()
        .request_reclaim_bean_file(890)
        .is_err());
}

#[test]
fn ensure_opus_preview_short_circuits_ogg_above_riff_wav_4gib_ceiling() {
    let dir = Sandbox::new();
    let rt = KoeRuntime::open(&dir.0).unwrap();
    let id = "bean-over-4gib";
    let opus_p = recording_assets::opus_path(&dir.0, id).unwrap();
    fs::create_dir_all(opus_p.parent().unwrap()).unwrap();
    let mut ogg = koe_engine::ogg_opus::OggOpus::mux_raw_frames(&[0x78u8; 160]);
    let mut last_oggs = None;
    for pos in (0..=ogg.len() - 27).rev() {
        if &ogg[pos..pos + 5] == b"OggS\x00" {
            last_oggs = Some(pos);
            break;
        }
    }
    let pos = last_oggs.unwrap();
    let granule_13h: u64 = 13 * 3600 * 48_000;
    ogg[pos + 6..pos + 14].copy_from_slice(&granule_13h.to_le_bytes());
    fs::write(&opus_p, &ogg).unwrap();

    assert!(!rt.device.ensure_opus_preview(&dir.0, id, &[]).unwrap());
    assert!(!recording_assets::audio_path(&dir.0, id).unwrap().exists());
}

#[test]
fn offline_priority_preview_preempts_history_and_restores_prefix_after_original() {
    use koe_engine::commands::DeviceCommands;
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let id = sealed_live(&mut rt);
    let preview = SYNCED_PREFIX_FILE_ID;
    let history = preview + 1;
    let now = u64::from(preview) + 40 * 86_400;
    rt.device.test_set_connection(Some("bean".into()));
    rt.device.test_session_mut().reconnect_on_busy = true;
    rt.ingest_ble_chunk(&catalog_rx(&[(history, 3_600_000, Some(200))]), 102);
    assert!(rt
        .drain_outbound_ble_frames()
        .contains(&DeviceCommands::start_transport_audio_file(history, 0, 0)));
    file_head(&mut rt, history, 100 * 166);
    plain_slices(&mut rt, 0, 25);
    rt.device.audio_inventory_cache.fast_lane_streak.set(3);
    let catalog = catalog_rx(&[
        (history, 3_600_000, Some(200)),
        (preview, 9_420, Some(0)),
        (now as u32, 1_000, Some(300)),
        (now as u32 + 1, 3_600_000, Some(300)),
    ]);
    rt.ingest_ble_chunk(&catalog, now);
    assert!(rt.device.test_session().offline_reconnect_pending());
    assert!(rt.drain_outbound_ble_frames().is_empty());
    let _ = rt.dispatch_json(
        r#"{"type":"device_event","event":"disconnected","connectionId":"bean"}"#,
        now,
    );
    assert_eq!(rt.snapshot(now)["device"]["transferPhase"], "reconnecting");
    rt.device.test_session_mut().set_session_key([1; 32]);
    rt.device.test_session_mut().request_full_catalog();
    rt.poll_timers(0, now);
    assert_eq!(
        rt.drain_outbound_ble_frames(),
        [DeviceCommands::start_transport_audio_file(preview, 0, 0)]
    );
    rt.ingest_ble_chunk(&catalog, now);
    assert!(!rt.device.test_session().offline_reconnect_pending());
    original(&mut rt, 471);
    assert_eq!(
        rt.drain_outbound_ble_frames(),
        [DeviceCommands::start_transport_audio_file(
            history,
            25 * 166,
            0
        )]
    );
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
    assert_eq!(rt.record(&id).unwrap().aggregate.duration_ms, 9_420);
    assert_eq!(
        fs::metadata(recording_assets::audio_path(&dir.0, &id).unwrap())
            .unwrap()
            .len(),
        44 + 471 * 1920
    );
    assert!(rt.catalog_record_index()[&preview].synced);
}

#[test]
fn offline_priority_idle_preview_beats_fast_lane_debt_and_checkpoint() {
    use koe_engine::commands::DeviceCommands;
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    // A checkpoint can only be resumed after recognizing the same recorder.
    let serial = Some("D3200COLLAR00001");
    rt.device.catalog_history.observe(serial, None);
    let id = sealed_live(&mut rt);
    let preview = SYNCED_PREFIX_FILE_ID;
    let history = preview + 1;
    rt.device
        .test_session_mut()
        .begin_offline_pull(history, 3_600_000);
    file_head(&mut rt, history, 100 * 166);
    plain_slices(&mut rt, 0, 20);
    rt.device.test_session_mut().on_disconnected();
    drop(rt);

    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.device.test_session_mut().set_session_key([1; 32]);
    rt.device.catalog_history.observe(serial, None);
    rt.device.audio_inventory_cache.fast_lane_streak.set(3);
    rt.ingest_ble_chunk(
        &catalog_rx(&[
            (history, 3_600_000, Some(200)),
            (preview + 2, 3_600_000, Some(200)),
            (preview, 9_420, Some(0)),
        ]),
        103,
    );
    assert_eq!(
        rt.drain_outbound_ble_frames(),
        [DeviceCommands::start_transport_audio_file(preview, 0, 0)]
    );
    original(&mut rt, 471);
    assert_eq!(rt.record(&id).unwrap().aggregate.duration_ms, 9_420);
    assert_eq!(
        rt.drain_outbound_ble_frames(),
        [DeviceCommands::start_transport_audio_file(
            history,
            20 * 166,
            0
        )]
    );
}

#[test]
fn preview_waits_while_manual_pull_takes_its_place_but_not_after_failure() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let id = sealed_live(&mut rt);
    let fid = SYNCED_PREFIX_FILE_ID;
    rt.device.test_set_connection(Some("bean".into()));
    rt.device.test_session_mut().reconnect_on_busy = true;
    let catalog = catalog_rx(&[(fid, 9_420, Some(0)), (fid + 1, 800, Some(200))]);
    rt.ingest_ble_chunk(&catalog, 102);
    assert_eq!(rt.device.session.active_offline_file_id(), Some(fid));
    rt.dispatch_json(&json!({"type":"device_download","fileId":fid+1}).to_string(), 103);
    assert!(rt.device.session.offline_reconnect_pending());
    rt.dispatch_json(r#"{"type":"device_event","event":"disconnected","connectionId":"bean"}"#, 104);
    rt.device.test_session_mut().set_session_key([1; 32]);
    rt.ingest_ble_chunk(&catalog, 105);
    assert_eq!(rt.device.session.active_offline_file_id(), Some(fid + 1));
    assert!(!rt.device.session.is_catalog_loading());
    assert!(rt.device.awaiting_bean_original(&rt.store, &id));
    assert!(rt.start_transcription(&id).unwrap_err().contains("原音"));

    file_head(&mut rt, fid + 1, 40 * 166);
    plain_slices(&mut rt, 0, 40);
    rt.ingest_ble_chunk(&rx(0x0a, &(fid + 1).to_le_bytes()), 106);
    assert_eq!(rt.device.session.active_offline_file_id(), Some(fid));
    let mut error = fid.to_le_bytes().to_vec();
    error.extend_from_slice(&[0, 0, 0, 0, 3]);
    rt.ingest_ble_chunk(&rx(7, &error), 107);
    assert_eq!(rt.device.session.transfer.phase, TransferPhaseTag::Failed);
    assert!(!rt.device.awaiting_bean_original(&rt.store, &id));
}

#[test]
fn host_without_reconnect_defers_preview_until_background_finishes() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let id = sealed_live(&mut rt);
    let fid = SYNCED_PREFIX_FILE_ID;
    rt.device.test_session_mut().reconnect_on_busy = false;
    rt.ingest_ble_chunk(&catalog_rx(&[(fid + 1, 800, Some(200))]), 102);
    rt.ingest_ble_chunk(&catalog_rx(&[(fid, 9_420, Some(0)), (fid + 1, 800, Some(200))]), 103);
    assert!(rt.device.session.is_pulling_offline());
    assert!(rt.device.awaiting_bean_original(&rt.store, &id));
    file_head(&mut rt, fid + 1, 40 * 166);
    plain_slices(&mut rt, 0, 40);
    rt.ingest_ble_chunk(&rx(0x0a, &(fid + 1).to_le_bytes()), 104);
    assert_eq!(rt.device.session.active_offline_file_id(), Some(fid));
    rt.dispatch_json(r#"{"type":"device_disconnect"}"#, 105);
    assert!(!rt.device.awaiting_bean_original(&rt.store, &id));
}

#[test]
fn idle_cache_changes_only_when_a_catalog_entry_crosses_retention_cutoff() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let now = u64::from(SYNCED_PREFIX_FILE_ID);
    let cutoff = SYNCED_PREFIX_FILE_ID - rt.effective_audio_retention_days() * 86_400;
    rt.device.test_session_mut().set_session_key([1; 32]);
    let mut entries: Vec<_> = (1..=77).map(|i| (cutoff - i, 800, Some(cutoff))).collect();
    entries.push((cutoff + 10, 800, Some(0)));
    for page in entries.chunks(10) {
        rt.ingest_ble_chunk(&catalog_rx(page), now);
    }
    assert_eq!(rt.device.session.iter_catalog().count(), 78);
    let staging = rt.device.ensure_offline_staging(&dir.0).unwrap();
    assert_eq!(staging.loads.load(Ordering::Relaxed), 0);
    let stats = rt.device.test_audio_inventory_stat_count();
    for tick in 1..=10 {
        rt.poll_timers(1_000, now + tick);
    }
    assert_eq!(rt.device.test_auto_pull_eval_count(), 1);
    assert_eq!(rt.device.test_audio_inventory_stat_count(), stats);
    rt.poll_timers(1_000, now + 11);
    rt.poll_timers(1_000, now + 12);
    assert_eq!(rt.device.test_auto_pull_eval_count(), 2);
    assert_eq!(staging.loads.load(Ordering::Relaxed), 0);
}

#[test]
fn offline_bean_voice_note_keeps_frame_offsets_marks_and_identity_across_reopen() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let mut frame = [0u8; OPUS_FRAME_BYTES];
    frame[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    let receive = |runtime: &mut KoeRuntime, fid, duration_ms, cut| {
        runtime.set_all_day_vad_config(koe_engine::VadSegmenterConfig {
            soft_min_ms: cut,
            hard_max_ms: cut,
            ..Default::default()
        });
        let mut item = recording(fid, frame.repeat((duration_ms / 20) as usize), 0);
        item.entry.created_at_epoch_sec = 86_399;
        item.entry.duration_ms = duration_ms;
        item.entry.marks_ms = vec![0, 90_019, 90_020, duration_ms];
        runtime.device.test_finalized_mut().push(item);
        runtime.save_device_recordings(100).unwrap();
    };
    receive(&mut runtime, 81, 179_000, 90_020);
    receive(&mut runtime, 82, 180_000, 90_020);
    receive(&mut runtime, 83, 181_000, 90_020);
    let first = |runtime: &KoeRuntime, fid| {
        runtime
            .store
            .query_headers(RecordQuery::All)
            .into_iter()
            .filter(|r| r.file_id() == fid)
            .min_by_key(|r| r.created_at_epoch_sec())
            .unwrap()
            .id()
            .to_owned()
    };
    assert!(runtime
        .store
        .voice_note_for_record(&first(&runtime, 81))
        .is_none());
    let mut notes = Vec::new();
    for (fid, duration) in [(82, 180_000), (83, 181_000)] {
        let id = first(&runtime, fid);
        let note = runtime
            .store
            .voice_note_for_record(&id)
            .expect("one transfer, one note");
        assert_eq!(note.note_id, id);
        assert_eq!(note.source_duration_ms, duration);
        assert_eq!(note.marks_ms, [0, 90_019, 90_020, duration]);
        assert_eq!(note.members.len(), 2);
        let a = &note.members[0];
        let b = &note.members[1];
        assert_eq!((a.start_ms, a.end_ms, a.file_offset_ms), (0, 90_020, 0));
        assert_eq!(
            (b.start_ms, b.end_ms, b.file_offset_ms),
            (90_020, duration, 0)
        );
        assert_eq!(note.member_at_ms(90_019), Some(a));
        assert_eq!(note.member_at_ms(90_020), Some(b));
        assert_eq!(note.member_at_ms(duration), Some(b));
        assert_eq!(note.gaps().next(), None);
        for m in &note.members {
            assert!(recording_assets::opus_path(&dir.0, &m.record_id)
                .unwrap()
                .is_file());
            assert_eq!(
                runtime.store.record_header(&m.record_id).unwrap().file_id(),
                fid
            );
        }
        notes.push(note.clone());
    }
    assert_ne!(notes[0].batch_id, notes[1].batch_id);
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    receive(&mut runtime, 83, 181_000, 80_000);
    assert_eq!(runtime.store.query_headers(RecordQuery::All).len(), 5);
    for note in &notes {
        assert_eq!(
            runtime.store.voice_note_for_batch(&note.batch_id),
            Some(note)
        );
    }

    // Same file number and length, but different bytes in the second slice.
    let mut raw = frame.repeat(9_050);
    raw[9_049 * OPUS_FRAME_BYTES + 8] ^= 1;
    let mut conflict = recording(83, raw, 0);
    conflict.entry.created_at_epoch_sec = 86_399;
    conflict.entry.duration_ms = 181_000;
    runtime.device.test_finalized_mut().push(conflict);
    assert!(runtime.save_device_recordings(101).is_err());
    assert_eq!(runtime.store.query_headers(RecordQuery::All).len(), 5);
    for m in &notes[1].members {
        assert!(recording_assets::opus_path(&dir.0, &m.record_id)
            .unwrap()
            .is_file());
        assert_eq!(
            runtime.store.voice_note_for_record(&m.record_id),
            Some(&notes[1])
        );
    }
}

#[test]
fn offline_bean_single_cut_stays_a_quick_note_across_the_threshold() {
    check_offline_bean_auto_note(179_000, 240_000, 1);
    check_offline_bean_auto_note(180_000, 240_000, 1);
    check_offline_bean_auto_note(181_000, 240_000, 1);
}

#[test]
fn offline_bean_multiple_cuts_wait_for_every_transcription() {
    check_offline_bean_auto_note(181_000, 90_020, 2);
}

fn check_offline_bean_auto_note(duration_ms: u64, cut: u64, count: usize) {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.set_all_day_vad_config(koe_engine::VadSegmenterConfig {
        soft_min_ms: cut,
        hard_max_ms: cut,
        ..Default::default()
    });
    let mut frame = [0u8; OPUS_FRAME_BYTES];
    frame[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    let mut audio = frame.repeat(178_000 / 20);
    audio.resize(duration_ms as usize / 20 * OPUS_FRAME_BYTES, 0);
    let mut item = recording(84, audio, 0);
    item.entry.created_at_epoch_sec = 86_399;
    item.entry.duration_ms = duration_ms;
    item.entry.marks_ms = vec![177_500];
    runtime.device.test_finalized_mut().push(item);
    runtime.save_device_recordings(100).unwrap();

    let headers = runtime.store.query_headers(RecordQuery::All);
    assert_eq!(headers.len(), count);
    for header in &headers {
        assert!(runtime.processing.is_auto_transcribe_queued(header.id()));
        if header.mode() == RecordMode::AllDay {
            assert!(runtime.store.voice_note_for_record(header.id()).is_some());
        }
    }
    if duration_ms < 180_000 {
        assert_eq!(headers[0].mode(), RecordMode::QuickNote);
        return;
    }
    let note = runtime
        .store
        .voice_note_for_batch("bean-offline-84")
        .unwrap()
        .clone();
    assert_eq!(note.members.len(), count);
    assert_eq!(note.source_duration_ms, duration_ms);
    assert_eq!(note.marks_ms, [177_500]);
    assert!(note.gaps().next().is_none());
    let ready = |rt: &KoeRuntime| {
        rt.processing
            .test_auto_note_ready(&rt.store, &rt.device, &note.note_id)
    };
    for member in &note.members {
        assert!(!ready(&runtime));
        let id = &member.record_id;
        runtime.processing.dequeue_auto_transcribe(id);
        runtime
            .commit(|w| {
                let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                w.accept_transcript(&key, "line", "改成明天走吗？", 0, 1_000, "test")?;
                w.finish_transcription(&key)?;
                Ok(())
            })
            .unwrap();
        runtime.processing.queue_auto_summarize(id.clone());
    }
    assert!(ready(&runtime));
}
