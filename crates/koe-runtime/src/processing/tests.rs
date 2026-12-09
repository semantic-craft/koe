use super::*;
use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-processing-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn seed_cloud_audio_record(runtime: &mut KoeRuntime, root: &Path, id: &str, with_spine: bool) {
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(640, 16_000).to_vec();
    wav.extend(vec![0u8; 640]);
    recording_assets::save_audio(root, id, &wav).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                id.into(),
                id.into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                20,
            )?;
            w.bind_speech_engine(id, SpeechEngine::Cloud)?;
            if with_spine {
                let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                w.accept_transcript(&key, "partial-1", "existing text", 0, 20, "dashscope")?;
                w.interrupt_pending();
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn cloud_transcription_transient_store_error_is_retryable_and_stays_queued() {
    for (label, with_spine, skip_atomic_renames) in [
        ("submit-cloud", false, 0usize),
        ("retry-copy", true, 1usize),
    ] {
        let dir = TempDir::new(label);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let configured: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "apiKey": "transient-store-test-key",
                "model": "deepseek-chat",
                "asrEndpoint": "https://dashscope.aliyuncs.com/api-ws/v1/inference"
            })
            .to_string(),
            1_800_000_000,
        ))
        .unwrap();
        assert!(configured["error"].is_null(), "{configured}");
        runtime.configure_speech("cloud", None).unwrap();
        runtime.set_meeting_audio_policy("cloud_allowed").unwrap();

        let id = format!("rec-{label}");
        seed_cloud_audio_record(&mut runtime, &dir.0, &id, with_spine);
        runtime.processing.enqueue_auto_transcribe([id.clone()]);

        {
            let _fault = arm_fs_fault(
                FsFaultPoint::AtomicRename,
                skip_atomic_renames,
                "transient store rename fault",
            );
            let err = runtime.try_start_transcription(&id).unwrap_err();
            assert!(
                matches!(err, StartError::Storage(StoreError::Io(_))),
                "{label}: expected StartError::Storage(StoreError::Io), got {}",
                err.message()
            );
            assert!(err.retryable(), "{label}: expected retryable StartError");
        }

        {
            let _fault = arm_fs_fault(
                FsFaultPoint::AtomicRename,
                skip_atomic_renames,
                "transient store rename fault",
            );
            runtime.drive_analysis_queue();
        }
        assert!(
            runtime.processing.is_auto_transcribe_queued(&id),
            "{label}: transient StoreError must keep record in auto_transcribe"
        );
    }
}

#[test]
fn summary_completion_retains_cloud_result_on_transient_record_read_error() {
    let dir = TempDir::new("summary-read-err");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let target_id = "sum-target";
    let summary_key = runtime
        .commit(|w| {
            w.insert_record(
                target_id.into(),
                "Target Summary".into(),
                RecordOrigin::Note,
                0,
                1_800_000_000,
                1_000,
            )?;
            w.append_transcript(target_id, "Confirm launch timeline", 0, 1_000, "manual")?;
            let key = w.begin_analysis(target_id, AnalysisStage::Summarizing)?;
            for i in 0..64usize {
                let pad = format!("pad-{i:02}");
                w.insert_record(
                    pad.clone(),
                    pad.clone(),
                    RecordOrigin::Note,
                    0,
                    1_800_000_001 + i as u64,
                    1_000,
                )?;
                w.append_transcript(&pad, "padding", 0, 1_000, "manual")?;
            }
            Ok(key)
        })
        .unwrap();
    for i in 0..64usize {
        let _ = runtime.store.record(&format!("pad-{i:02}"));
    }

    let summary_json = json!({
        "schemaVersion": 2,
        "title": "Target Summary",
        "overview": "Confirm launch timeline",
        "topics": [{"text": "Launch", "summary": "Confirm launch timeline", "sources": ["S1"]}],
        "decisions": [{"text": "Confirm launch timeline", "sources": ["S1"]}],
        "actions": [],
        "questions": [],
        "terms": [],
        "reviewItems": []
    })
    .to_string();
    let op_id = 42u64;
    runtime
        .processing
        .pending
        .insert(op_id, PendingWork::Summary(summary_key));
    runtime.processing.completed.push_back(ProviderEvent {
        operation_id: op_id,
        record_id: target_id.to_owned(),
        result: Ok(ProviderOutput::Chat { text: summary_json }),
    });

    {
        let _fault = arm_fs_fault(
            FsFaultPoint::StoreRecordRead,
            0,
            "transient sqlite read error",
        );
        runtime.poll_timers(5, 1_800_000_100);
    }
    assert!(
        runtime
            .drain_error
            .as_deref()
            .is_some_and(|msg| msg.contains("结果等待保存")),
        "transient read failure must retain cloud summary with drain_error, got drain_error={:?} notice={:?}",
        runtime.drain_error,
        runtime.notice
    );
    assert!(
        !runtime.processing.test_pending_is_empty(),
        "pending summary must not be dropped as UnknownRecord"
    );
    assert!(
        !runtime.processing.test_completed_is_empty(),
        "completed cloud summary output must be preserved for retry"
    );

    runtime.poll_timers(5, 1_800_000_101);
    assert!(runtime.drain_error.is_none());
    assert!(runtime.processing.test_pending_is_empty());
    assert!(runtime.processing.test_completed_is_empty());
    assert!(runtime.store.record_header(target_id).unwrap().has_minutes());
}

#[test]
fn next_timer_delay_ms_backs_off_on_storage_failure_and_resets_on_recovery() {
    let dir = TempDir::new("poll-backoff");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let target_id = "backoff-sum";
    let summary_key = runtime
        .commit(|w| {
            w.insert_record(
                target_id.into(),
                "Backoff Summary".into(),
                RecordOrigin::Note,
                0,
                1_800_000_000,
                1_000,
            )?;
            w.append_transcript(target_id, "Confirm retry backoff", 0, 1_000, "manual")?;
            let key = w.begin_analysis(target_id, AnalysisStage::Summarizing)?;
            for i in 0..64usize {
                let pad = format!("pad-{i:02}");
                w.insert_record(
                    pad.clone(),
                    pad.clone(),
                    RecordOrigin::Note,
                    0,
                    1_800_000_001 + i as u64,
                    1_000,
                )?;
            }
            Ok(key)
        })
        .unwrap();
    let evict_target = |rt: &KoeRuntime| {
        for i in 0..64usize {
            let _ = rt.store.record(&format!("pad-{i:02}"));
        }
    };
    let summary_json = json!({
        "schemaVersion": 2,
        "title": "Backoff Summary",
        "overview": "Confirm retry backoff",
        "topics": [{"text": "Backoff", "summary": "Confirm retry backoff", "sources": ["S1"]}],
        "decisions": [{"text": "Confirm retry backoff", "sources": ["S1"]}],
        "actions": [],
        "questions": [],
        "terms": [],
        "reviewItems": []
    })
    .to_string();
    let op_id = 77u64;
    runtime
        .processing
        .pending
        .insert(op_id, PendingWork::Summary(summary_key));
    runtime.processing.completed.push_back(ProviderEvent {
        operation_id: op_id,
        record_id: target_id.to_owned(),
        result: Ok(ProviderOutput::Chat { text: summary_json }),
    });

    assert_eq!(runtime.next_timer_delay_ms(1_800_000_100), Some(0));

    let expected_delays = [500u64, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000];
    let mut prev_delay = 0u64;
    for (step, &expected) in expected_delays.iter().enumerate() {
        evict_target(&runtime);
        {
            let _fault = arm_fs_fault(
                FsFaultPoint::StoreRecordRead,
                0,
                "persistent sqlite read fault",
            );
            runtime.poll_timers(prev_delay, 1_800_000_100 + step as u64);
        }
        assert!(runtime.drain_error.is_some());
        assert_eq!(
            runtime.next_timer_delay_ms(1_800_000_100 + step as u64),
            Some(expected),
            "step {step} backoff mismatch"
        );
        prev_delay = expected;
    }

    let _ = runtime
        .create_quick_note("clear backoff".into(), "body", false, 1_800_000_200)
        .unwrap();
    assert_eq!(
        runtime.next_timer_delay_ms(1_800_000_200),
        Some(0),
        "successful non-poll store mutation must clear backoff for immediate retry"
    );

    runtime.poll_timers(0, 1_800_000_201);
    assert!(runtime.drain_error.is_none());
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_201), None);

    let configured: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({
            "type": "configure_provider",
            "apiKey": "backoff-test-key",
            "model": "deepseek-chat",
            "asrEndpoint": "https://dashscope.aliyuncs.com/api-ws/v1/inference"
        })
        .to_string(),
        1_800_000_210,
    ))
    .unwrap();
    assert!(configured["error"].is_null(), "{configured}");
    runtime.configure_speech("cloud", None).unwrap();
    runtime.set_meeting_audio_policy("cloud_allowed").unwrap();
    seed_cloud_audio_record(&mut runtime, &dir.0, "rec-backoff-auto", false);
    runtime
        .processing
        .enqueue_auto_transcribe(["rec-backoff-auto".to_owned()]);
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_211), Some(0));

    {
        let _fault = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "transient auto rename fault");
        runtime.poll_timers(0, 1_800_000_211);
    }
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_211), Some(500));
    {
        let _fault = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "transient auto rename fault");
        runtime.poll_timers(500, 1_800_000_212);
    }
    assert_eq!(runtime.next_timer_delay_ms(1_800_000_212), Some(1_000));
}

#[test]
fn file_speech_resume_and_markdown_export_surface_record_read_error() {
    let dir = TempDir::new("read-err-surfaces");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.configure_speech("apple_speech", None).unwrap();
    runtime
        .local_asr_readiness(crate::command::Readiness::Ready, "ready".into())
        .unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "allday-1".into(),
                "All Day One".into(),
                RecordOrigin::Note,
                0,
                1_800_000_000,
                2_000,
            )?;
            w.set_record_mode("allday-1", koe_engine::product::RecordMode::AllDay)?;
            w.append_transcript("allday-1", "already transcribed", 0, 1_500, "manual")?;
            for i in 0..64usize {
                let pad = format!("pad-{i:02}");
                w.insert_record(
                    pad.clone(),
                    pad.clone(),
                    RecordOrigin::Note,
                    0,
                    1_800_000_001 + i as u64,
                    1_000,
                )?;
            }
            Ok(())
        })
        .unwrap();
    let evict_target = |rt: &KoeRuntime| {
        for i in 0..64usize {
            let _ = rt.store.record(&format!("pad-{i:02}"));
        }
    };

    evict_target(&runtime);
    {
        let _fault = arm_fs_fault(FsFaultPoint::StoreRecordRead, 0, "speech read error");
        let err = runtime
            .start_file_speech("allday-1", vec![0u8; 64_000])
            .unwrap_err();
        assert!(
            err.contains("speech read error"),
            "start_file_speech must surface storage error instead of resetting offset to 0, got: {err}"
        );
    }

    evict_target(&runtime);
    let single_out = dir.0.join("single.md");
    {
        let _fault = arm_fs_fault(FsFaultPoint::StoreRecordRead, 0, "single export read error");
        let err = runtime
            .export_workspace_markdown(Some("allday-1"), None, &single_out, true, true)
            .unwrap_err();
        assert!(
            err.contains("single export read error"),
            "single-record export must surface storage error instead of 记录不存在, got: {err}"
        );
    }

    evict_target(&runtime);
    let day_out = dir.0.join("day.md");
    let day_str = runtime.local_date(1_800_000_000).unwrap().to_string();
    {
        let _fault = arm_fs_fault(FsFaultPoint::StoreRecordRead, 0, "day export read error");
        let err = runtime
            .export_workspace_markdown(None, Some(&day_str), &day_out, true, true)
            .unwrap_err();
        assert!(
            err.contains("day export read error"),
            "day export must surface storage error instead of dropping record, got: {err}"
        );
    }

    evict_target(&runtime);
    let batch_dir = dir.0.join("batch");
    std::fs::create_dir_all(&batch_dir).unwrap();
    {
        let _fault = arm_fs_fault(FsFaultPoint::StoreRecordRead, 0, "batch export read error");
        let err = runtime
            .export_records_markdown(&["allday-1".to_owned()], &batch_dir, true, true)
            .unwrap_err();
        assert!(
            err.contains("batch export read error"),
            "batch export must surface storage error instead of 记录不存在, got: {err}"
        );
    }
}
