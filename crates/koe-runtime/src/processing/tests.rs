use super::asr_route::BatchAsrRoute;
use super::*;
use koe_client_providers::AsrTransportMode;
use koe_engine::product::{
    CloudAsrProvider, ProviderConfiguration, DEFAULT_ASR_MODEL, QWEN_FILETRANS_ASR_MODEL,
    QWEN_FLASH_ASR_MODEL, QWEN_MESSAGE_ASR_MODEL,
};
use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::recording_assets;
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
        .insert(op_id, PendingWork::Summary(summary_key, None));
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
        .insert(op_id, PendingWork::Summary(summary_key, None));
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

fn synthetic_five_minute_35_percent_speech_wav() -> (Vec<u8>, Vec<(u64, u64)>, usize) {
    use std::f64::consts::PI;

    let speech_ms = 10_500u64;
    let pause_ms = 19_500u64;
    let speech_samples = (speech_ms as usize) * 16;
    let mut speech = Vec::with_capacity(speech_samples * 2);
    for i in 0..speech_samples {
        let t = i as f64 / 16_000.0;
        let sample = (9_000.0 * (2.0 * PI * 440.0 * t).sin()).round() as i16;
        speech.extend_from_slice(&sample.to_le_bytes());
    }
    let silence = vec![0u8; (pause_ms as usize) * 32];
    let mut pcm = Vec::with_capacity(300_000 * 32);
    let mut spans = Vec::with_capacity(10);
    for i in 0..10u64 {
        let orig_start = i * (speech_ms + pause_ms);
        spans.push((orig_start, orig_start + speech_ms));
        pcm.extend_from_slice(&speech);
        pcm.extend_from_slice(&silence);
    }
    let pcm_len = pcm.len();
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(pcm_len as u32, 16_000).to_vec();
    wav.extend_from_slice(&pcm);
    (wav, spans, pcm_len)
}

fn read_test_http_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
    use std::io::Read;

    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let mut header_end = None;
    let mut content_length = 0usize;
    loop {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0);
        raw.extend_from_slice(&buf[..n]);
        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..pos]);
                content_length = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                header_end = Some(pos + 4);
            }
        }
        if let Some(start) = header_end {
            if raw.len() >= start + content_length {
                return raw[start..start + content_length].to_vec();
            }
        }
    }
}

#[test]
fn runtime_cloud_batch_and_live_asr_thread_minutes_vocabulary_and_squeeze_without_mutating_wav() {
    use futures_util::{SinkExt, StreamExt};
    use std::io::Write;
    use tokio_tungstenite::tungstenite::Message;

    let dir = TempDir::new("vocab-squeeze-cloud");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let (wav, expected_spans, orig_pcm_bytes) = synthetic_five_minute_35_percent_speech_wav();
    let orig_wav_sha256 = ring::digest::digest(&ring::digest::SHA256, &wav);
    let rec_id = "rec-cloud-5m";
    recording_assets::save_audio(&dir.0, rec_id, &wav).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                rec_id.into(),
                "Cloud 5m".into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                300_000,
            )?;
            Ok(())
        })
        .unwrap();

    let flash_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let flash_endpoint = format!(
        "http://{}/api/v1/services/aigc/multimodal-generation/generation",
        flash_listener.local_addr().unwrap()
    );
    let flash_srv = std::thread::spawn(move || {
        let (mut stream, _) = flash_listener.accept().unwrap();
        let body = read_test_http_request(&mut stream);
        let req: Value = serde_json::from_slice(&body).unwrap();
        let vocab = req["parameters"]["vocabulary"]
            .as_object()
            .expect("cloud batch ASR request must carry minutes_vocabulary");
        assert_eq!(vocab.get("Koe"), Some(&json!(4)));
        assert_eq!(vocab.get("Soundcore"), Some(&json!(4)));
        assert_eq!(vocab.get("Qwen3"), Some(&json!(4)));
        assert_eq!(vocab.len(), 3);

        let audio = req["input"]["messages"][0]["content"][0]["audio"]
            .as_str()
            .unwrap();
        let b64_len = audio.strip_prefix("data:audio/wav;base64,").unwrap().len();
        let sentences: Vec<Value> = (0..10u64)
            .map(|i| {
                let sq_start = i * 11_000;
                json!({
                    "begin_time": sq_start,
                    "end_time": sq_start + 10_500,
                    "text": format!("cloud-seg-{i}"),
                    "speaker_id": 0
                })
            })
            .collect();
        let resp = json!({ "output": { "sentences": sentences } }).to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp.len(),
            resp
        )
        .unwrap();
        b64_len
    });

    let configured: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({
            "type": "configure_provider",
            "apiKey": "runtime-vocab-key",
            "asrProvider": "qwen",
            "asrModel": "qwen-audio-3.1-asr-flash",
            "asrEndpoint": flash_endpoint,
            "model": "deepseek-flash",
            "minutesVocabulary": ["Koe", "Soundcore", "Qwen3"]
        })
        .to_string(),
        1_800_000_000,
    ))
    .unwrap();
    assert!(configured["error"].is_null(), "{configured}");
    runtime.configure_speech("cloud", None).unwrap();
    runtime.set_meeting_audio_policy("cloud_allowed").unwrap();
    runtime.start_transcription(rec_id).unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        runtime.poll_timers(10, 1_800_000_001);
        if runtime
            .store
            .record_header(rec_id)
            .is_some_and(|h| !h.is_analysis_pending() && h.segment_count() == 10)
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cloud batch transcription did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let sent_b64_len = flash_srv.join().unwrap();
    let orig_b64_len = (orig_pcm_bytes + 44).div_ceil(3) * 4;
    let reduction = 1.0 - (sent_b64_len as f64 / orig_b64_len as f64);
    assert!(
        reduction >= 0.55,
        "expected >= 55% cloud batch payload reduction, got {:.2}%",
        reduction * 100.0
    );

    let record = runtime.store.record(rec_id).unwrap();
    let segs: Vec<_> = record.aggregate.spine.iter().collect();
    assert_eq!(segs.len(), 10);
    for (idx, (seg, &(expected_start, expected_end))) in
        segs.iter().zip(expected_spans.iter()).enumerate()
    {
        assert_eq!(seg.start_ms, expected_start, "segment {idx} start drifted");
        assert_eq!(seg.end_ms, expected_end, "segment {idx} end drifted");
    }

    let disk_wav = std::fs::read(recording_assets::audio_path(&dir.0, rec_id).unwrap()).unwrap();
    assert_eq!(
        ring::digest::digest(&ring::digest::SHA256, &disk_wav).as_ref(),
        orig_wav_sha256.as_ref(),
        "on-disk WAV hash must remain unchanged after cloud squeeze"
    );

    let ws_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    ws_listener.set_nonblocking(true).unwrap();
    let ws_endpoint = format!("ws://{}", ws_listener.local_addr().unwrap());
    let ws_srv = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::from_std(ws_listener).unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let run_text = ws.next().await.unwrap().unwrap().into_text().unwrap();
            let run: Value = serde_json::from_str(&run_text).unwrap();
            let task_id = run["header"]["task_id"].as_str().unwrap().to_owned();
            let vocab = run["payload"]["parameters"]["vocabulary"]
                .as_object()
                .expect("live Qwen WSS run-task must carry minutes_vocabulary");
            assert_eq!(vocab.get("Koe"), Some(&json!(4)));
            assert_eq!(vocab.get("Soundcore"), Some(&json!(4)));
            assert_eq!(vocab.get("Qwen3"), Some(&json!(4)));
            ws.send(Message::Text(
                json!({"header":{"event":"task-started","task_id":task_id},"payload":{}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            loop {
                match ws.next().await.unwrap().unwrap() {
                    Message::Binary(_) => {}
                    Message::Text(txt) => {
                        let msg: Value = serde_json::from_str(&txt).unwrap();
                        if msg["header"]["action"] == "finish-task" {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            ws.send(Message::Text(
                json!({"header":{"event":"task-finished","task_id":task_id},"payload":{}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        });
    });

    let live_cfg: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({
            "type": "configure_provider",
            "asrProvider": "qwen",
            "asrModel": "qwen-audio-3.1-asr-flash-streaming",
            "asrEndpoint": ws_endpoint,
            "model": "deepseek-flash"
        })
        .to_string(),
        1_800_000_005,
    ))
    .unwrap();
    assert!(live_cfg["error"].is_null(), "{live_cfg}");
    let live_id = "rec-live-vocab";
    runtime
        .commit(|w| {
            w.insert_record(
                live_id.into(),
                "Live Vocab".into(),
                RecordOrigin::Note,
                0,
                1_800_000_006,
                0,
            )?;
            Ok(())
        })
        .unwrap();
    runtime.feed_speech(live_id, &vec![2u8; 3_200], None).unwrap();
    runtime.finish_speech(live_id);
    ws_srv.join().unwrap();
}

#[test]
fn single_file_local_transcription_squeezes_five_minute_wav_with_zero_drift_and_untouched_disk_file()
{
    use crate::speech::local_asr::LocalAsrEffect;

    let dir = TempDir::new("single-file-local-squeeze");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.configure_speech("apple_speech", None).unwrap();
    runtime
        .local_asr_readiness(crate::command::Readiness::Ready, "ready".into())
        .unwrap();

    let (wav, expected_spans, orig_pcm_bytes) = synthetic_five_minute_35_percent_speech_wav();
    let orig_wav_sha256 = ring::digest::digest(&ring::digest::SHA256, &wav);
    let rec_id = "rec-local-5m";
    recording_assets::save_audio(&dir.0, rec_id, &wav).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                rec_id.into(),
                "Local 5m".into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                300_000,
            )?;
            Ok(())
        })
        .unwrap();

    runtime.start_transcription(rec_id).unwrap();

    let mut total_fed_bytes = 0usize;
    let mut active_op: Option<u64> = None;
    let mut op_audio: Vec<u8> = Vec::new();
    let mut utterance_idx = 0usize;

    for _ in 0..512 {
        let effects = runtime.drain_local_asr_effects();
        if effects.is_empty() {
            runtime.poll_timers(10, 1_800_000_001);
            if runtime
                .store
                .record_header(rec_id)
                .is_some_and(|h| !h.is_analysis_pending())
            {
                break;
            }
            continue;
        }
        for effect in effects {
            match effect {
                LocalAsrEffect::Start { operation_id, .. } => {
                    active_op = Some(operation_id);
                    op_audio.clear();
                }
                LocalAsrEffect::Audio { pcm16_le, .. } => {
                    total_fed_bytes += pcm16_le.len();
                    op_audio.extend_from_slice(&pcm16_le);
                }
                LocalAsrEffect::Finish { operation_id } => {
                    assert_eq!(active_op, Some(operation_id));
                    let samples = op_audio.as_chunks::<2>().0;
                    let first_loud = samples
                        .iter()
                        .position(|b| i16::from_le_bytes(*b).abs() > 100);
                    let last_loud = samples
                        .iter()
                        .rposition(|b| i16::from_le_bytes(*b).abs() > 100);
                    if let (Some(first), Some(last)) = (first_loud, last_loud) {
                        let rel_start_ms = ((first as u64) + 8) / 16;
                        let rel_end_ms = (((last + 1) as u64) + 8) / 16;
                        runtime
                            .local_asr_result(
                                operation_id,
                                format!("local-seg-{utterance_idx}"),
                                rel_start_ms,
                                rel_end_ms,
                                true,
                            )
                            .unwrap();
                        utterance_idx += 1;
                    }
                    runtime.local_asr_finished(operation_id);
                    active_op = None;
                    op_audio.clear();
                }
                LocalAsrEffect::Cancel { .. } => panic!("unexpected local ASR cancel"),
            }
        }
        runtime.poll_timers(10, 1_800_000_002);
    }

    let reduction = 1.0 - (total_fed_bytes as f64 / orig_pcm_bytes as f64);
    assert!(
        reduction >= 0.55,
        "expected >= 55% single-file local PCM reduction, got {:.2}% (fed={total_fed_bytes}, orig={orig_pcm_bytes})",
        reduction * 100.0
    );

    let record = runtime.store.record(rec_id).unwrap();
    let segs: Vec<_> = record.aggregate.spine.iter().collect();
    assert_eq!(segs.len(), 10);
    for (idx, (seg, &(expected_start, expected_end))) in
        segs.iter().zip(expected_spans.iter()).enumerate()
    {
        assert_eq!(seg.start_ms, expected_start, "local segment {idx} start drifted");
        assert_eq!(seg.end_ms, expected_end, "local segment {idx} end drifted");
    }

    let disk_wav = std::fs::read(recording_assets::audio_path(&dir.0, rec_id).unwrap()).unwrap();
    assert_eq!(
        ring::digest::digest(&ring::digest::SHA256, &disk_wav).as_ref(),
        orig_wav_sha256.as_ref(),
        "on-disk WAV hash must remain unchanged after local squeeze"
    );
}

#[test]
fn resuming_interrupted_single_file_local_record_at_audio_end_finalizes_without_error() {
    let dir = TempDir::new("single-file-resume-at-end");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.configure_speech("apple_speech", None).unwrap();
    runtime
        .local_asr_readiness(crate::command::Readiness::Ready, "ready".into())
        .unwrap();

    let pcm = vec![0u8; 4_000 * 32];
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(&koe_engine::wav::OpusWave::wav_header_with_rate(
        pcm.len() as u32,
        16_000,
    ));
    wav.extend_from_slice(&pcm);

    let rec_id = "rec-resume-end";
    recording_assets::save_audio(&dir.0, rec_id, &wav).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                rec_id.into(),
                "Resume At End".into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                4_000,
            )?;
            let _ = w.begin_analysis(rec_id, AnalysisStage::Transcribing)?;
            w.append_transcript(rec_id, "already transcribed", 0, 4_500, "apple_speech")?;
            w.interrupt_pending();
            Ok(())
        })
        .unwrap();

    runtime
        .start_transcription(rec_id)
        .expect("resuming interrupted single-file record at audio end must finalize");

    for _ in 0..32 {
        let _ = runtime.drain_local_asr_effects();
        runtime.poll_timers(10, 1_800_000_010);
        if runtime
            .store
            .record_header(rec_id)
            .is_some_and(|h| !h.is_analysis_pending())
        {
            break;
        }
    }

    let header = runtime.store.record_header(rec_id).unwrap();
    assert!(
        !header.is_analysis_pending(),
        "record must finish transcription"
    );
    assert!(
        !header.is_transcription_interrupted_or_failed(),
        "record must finalize cleanly without failing: {:?}",
        header.latest_failure_message()
    );
    let record = runtime.store.record(rec_id).unwrap();
    let segs: Vec<_> = record.aggregate.spine.iter().collect();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].text, "already transcribed");
}

#[test]
fn local_empty_transcript_settles_to_no_speech_and_allows_retranscribe() {
    use crate::speech::local_asr::LocalAsrEffect;

    let dir = TempDir::new("local-empty-no-speech");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.configure_speech("apple_speech", None).unwrap();
    runtime
        .local_asr_readiness(crate::command::Readiness::Ready, "ready".into())
        .unwrap();

    let pcm = vec![0u8; 2_000 * 32];
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(&koe_engine::wav::OpusWave::wav_header_with_rate(
        pcm.len() as u32,
        16_000,
    ));
    wav.extend_from_slice(&pcm);
    let rec_id = "rec-local-silent";
    recording_assets::save_audio(&dir.0, rec_id, &wav).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                rec_id.into(),
                "Silent Clip".into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                2_000,
            )?;
            Ok(())
        })
        .unwrap();

    runtime.start_transcription(rec_id).unwrap();
    for _ in 0..32 {
        for effect in runtime.drain_local_asr_effects() {
            if let LocalAsrEffect::Finish { operation_id } = effect {
                runtime.local_asr_finished(operation_id);
            }
        }
        runtime.poll_timers(10, 1_800_000_010);
        if runtime
            .store
            .record_header(rec_id)
            .is_some_and(|h| !h.is_analysis_pending())
        {
            break;
        }
    }

    let header = runtime.store.record_header(rec_id).unwrap();
    assert!(header.is_analysis_no_speech());
    assert!(!header.is_analysis_failed());
    assert!(!header.is_transcription_interrupted_or_failed());
    assert!(!header.is_transcribing());
    assert!(!runtime.processing.is_auto_summarize_queued(rec_id));
    assert!(matches!(
        runtime.store.record(rec_id).unwrap().analysis,
        koe_engine::product::AnalysisState::NoSpeech { .. }
    ));

    let snap: serde_json::Value = serde_json::from_str(&runtime.dispatch_json(
        &serde_json::json!({"type": "select_record", "recordId": rec_id}).to_string(),
        1_800_000_011,
    ))
    .unwrap();
    assert!(snap["error"].is_null(), "{snap}");
    assert_eq!(snap["detail"]["status"], "无语音");
    assert_eq!(snap["detail"]["canRetranscribe"], serde_json::json!(true));

    runtime.start_transcription(rec_id).unwrap();
    for _ in 0..32 {
        for effect in runtime.drain_local_asr_effects() {
            if let LocalAsrEffect::Finish { operation_id } = effect {
                runtime
                    .local_asr_result(operation_id, "retranscribed words".into(), 100, 900, true)
                    .unwrap();
                runtime.local_asr_finished(operation_id);
            }
        }
        runtime.poll_timers(10, 1_800_000_020);
        if runtime
            .store
            .record_header(rec_id)
            .is_some_and(|h| !h.is_analysis_pending())
        {
            break;
        }
    }
    let rec = runtime.store.record(rec_id).unwrap();
    assert_eq!(rec.aggregate.spine.len(), 1);
    assert_eq!(rec.aggregate.spine.first().unwrap().text, "retranscribed words");
}

fn setup_two_window_opus_bean_runtime(name: &str, rec_id: &str) -> (TempDir, KoeRuntime) {
    use koe_engine::session::REAL_OPUS_20MS_440HZ_PACKET;
    use koe_engine::transport::OPUS_FRAME_BYTES;
    use koe_engine::wav::OpusWave;
    use std::io::Write;

    let dir = TempDir::new(name);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    const TEST_WINDOW_MS: u64 = 1_000;
    runtime.set_transcription_window_ms(TEST_WINDOW_MS);
    let total_frames = 60usize; // 1.2s => full 1.0s window + 0.2s tail window
    let total_ms = (total_frames as u64) * 20;
    let opus_path = recording_assets::opus_path(&dir.0, rec_id).unwrap();
    std::fs::create_dir_all(opus_path.parent().unwrap()).unwrap();
    {
        let mut frame = [0u8; OPUS_FRAME_BYTES];
        frame[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        let mut cursor = std::io::Cursor::new(frame.repeat(total_frames));
        let mut writer =
            std::io::BufWriter::with_capacity(64 * 1024, std::fs::File::create(&opus_path).unwrap());
        OpusWave::mux_raw_reader_to_ogg_writer(&mut cursor, &mut writer).unwrap();
        writer.flush().unwrap();
    }
    runtime.configure_speech("apple_speech", None).unwrap();
    runtime
        .local_asr_readiness(crate::command::Readiness::Ready, "ready".into())
        .unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                rec_id.into(),
                "Windowed Silent First".into(),
                RecordOrigin::Bean,
                77,
                1_800_000_000,
                total_ms,
            )?;
            w.finish_capture(rec_id, total_ms, &[])
        })
        .unwrap();
    (dir, runtime)
}

fn finish_first_window_empty(runtime: &mut KoeRuntime, rec_id: &str) {
    use crate::speech::local_asr::LocalAsrEffect;

    runtime.start_transcription(rec_id).unwrap();
    assert!(
        runtime.processing.has_pending_local_opus_window(rec_id),
        "16-minute Opus record must enter multi-window local transcription"
    );
    let _ = runtime.dispatch_json(
        &serde_json::json!({"type": "select_record", "recordId": rec_id}).to_string(),
        1_800_000_001,
    );
    for step in 0..256u64 {
        for effect in runtime.drain_local_asr_effects() {
            if let LocalAsrEffect::Finish { operation_id } = effect {
                runtime.local_asr_finished(operation_id);
                if runtime
                    .store
                    .record_header(rec_id)
                    .is_some_and(|h| !h.is_analysis_pending())
                {
                    return;
                }
            }
        }
        if runtime
            .store
            .record_header(rec_id)
            .is_some_and(|h| !h.is_analysis_pending())
        {
            return;
        }
        runtime.poll_timers(10, 1_800_000_002 + step);
    }
    panic!("first window did not finish within pump budget");
}

fn assert_mid_window_still_transcribing(runtime: &mut KoeRuntime, rec_id: &str) {
    assert_eq!(
        runtime.store.record(rec_id).unwrap().analysis,
        koe_engine::product::AnalysisState::Idle
    );
    let snap = runtime.snapshot(1_800_000_010);
    let row = snap["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == rec_id)
        .unwrap();
    assert_eq!(row["status"], "转写中");
    assert_eq!(row["isTranscribing"], serde_json::json!(true));
    assert_eq!(snap["detail"]["status"], "转写中");
    assert_eq!(snap["detail"]["isProcessing"], serde_json::json!(true));
    assert_eq!(snap["detail"]["canRetranscribe"], serde_json::json!(false));
}

#[test]
fn local_windowed_opus_advances_past_no_speech_first_window_to_second_window() {
    let rec_id = "bean-win-silent-first";
    let (_dir, mut runtime) = setup_two_window_opus_bean_runtime("local-windowed-no-speech", rec_id);
    finish_first_window_empty(&mut runtime, rec_id);
    assert_mid_window_still_transcribing(&mut runtime, rec_id);

    let mut emitted_second_window = false;
    for step in 0..80u64 {
        runtime.poll_timers(10, 1_800_000_011 + step);
        assert!(runtime.error_str().is_none(), "{:?}", runtime.error_str());
        let jobs = runtime.active_local_speech_jobs();
        if jobs.is_empty() {
            if emitted_second_window
                && runtime
                    .store
                    .record_header(rec_id)
                    .is_some_and(|h| !h.is_analysis_pending())
            {
                break;
            }
            continue;
        }
        for job in jobs {
            if !emitted_second_window {
                runtime
                    .local_asr_result(job.operation_id, "第二窗语音。".into(), 0, 1_000, true)
                    .unwrap();
                emitted_second_window = true;
            }
            runtime.local_asr_finished(job.operation_id);
        }
    }

    assert!(emitted_second_window);
    let rec = runtime.store.record(rec_id).unwrap();
    assert_eq!(rec.analysis, koe_engine::product::AnalysisState::Idle);
    assert!(rec
        .aggregate
        .spine
        .iter()
        .any(|s| s.text == "第二窗语音。" && s.start_ms >= 1_000));
    let done = runtime.snapshot(1_800_000_100);
    assert_eq!(done["detail"]["status"], "已有文字");
}

#[test]
fn local_windowed_opus_all_silent_windows_settle_to_no_speech() {
    let rec_id = "bean-win-all-silent";
    let (_dir, mut runtime) =
        setup_two_window_opus_bean_runtime("local-windowed-all-silent", rec_id);
    finish_first_window_empty(&mut runtime, rec_id);
    assert_mid_window_still_transcribing(&mut runtime, rec_id);

    let mut ran_second_window = false;
    for step in 0..80u64 {
        runtime.poll_timers(10, 1_800_000_011 + step);
        assert!(runtime.error_str().is_none(), "{:?}", runtime.error_str());
        let jobs = runtime.active_local_speech_jobs();
        if jobs.is_empty() {
            if ran_second_window
                && runtime
                    .store
                    .record_header(rec_id)
                    .is_some_and(|h| !h.is_analysis_pending())
            {
                break;
            }
            continue;
        }
        ran_second_window = true;
        for job in jobs {
            runtime.local_asr_finished(job.operation_id);
        }
    }

    assert!(ran_second_window);
    assert!(matches!(
        runtime.store.record(rec_id).unwrap().analysis,
        koe_engine::product::AnalysisState::NoSpeech { .. }
    ));
    let done = runtime.snapshot(1_800_000_100);
    assert!(done["error"].is_null(), "{done}");
    let row = done["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == rec_id)
        .unwrap();
    assert_eq!(row["status"], "无语音");
    assert_eq!(row["isTranscribing"], serde_json::json!(false));
    assert_eq!(done["detail"]["status"], "无语音");
    assert_eq!(done["detail"]["isProcessing"], serde_json::json!(false));
    assert_eq!(done["detail"]["canRetranscribe"], serde_json::json!(true));
}

#[test]
fn local_windowed_opus_reopen_after_silent_first_window_recovers_remaining_audio() {
    let rec_id = "bean-win-reopen";
    let (dir, mut runtime) = setup_two_window_opus_bean_runtime("local-windowed-reopen", rec_id);
    finish_first_window_empty(&mut runtime, rec_id);
    assert_mid_window_still_transcribing(&mut runtime, rec_id);
    drop(runtime);

    let mut reopened = KoeRuntime::open(&dir.0).unwrap();
    reopened.set_transcription_window_ms(1_000);
    assert_eq!(
        reopened.store.record(rec_id).unwrap().analysis,
        koe_engine::product::AnalysisState::Idle
    );
    reopened
        .local_asr_readiness(crate::command::Readiness::Ready, "ready".into())
        .unwrap();

    let mut emitted = false;
    for step in 0..80u64 {
        reopened.poll_timers(10, 1_800_000_200 + step);
        let jobs = reopened.active_local_speech_jobs();
        if jobs.is_empty() {
            if emitted
                && reopened
                    .store
                    .record_header(rec_id)
                    .is_some_and(|h| !h.is_analysis_pending())
            {
                break;
            }
            continue;
        }
        for job in jobs {
            if !emitted {
                reopened
                    .local_asr_result(job.operation_id, "重启后恢复识别。".into(), 0, 1_200, true)
                    .unwrap();
                emitted = true;
            }
            reopened.local_asr_finished(job.operation_id);
        }
    }

    assert!(emitted, "reopened Bean record must recover local transcription");
    let rec = reopened.store.record(rec_id).unwrap();
    assert_eq!(rec.analysis, koe_engine::product::AnalysisState::Idle);
    assert!(rec
        .aggregate
        .spine
        .iter()
        .any(|s| s.text == "重启后恢复识别。"));
}

#[test]
fn local_windowed_opus_readiness_drop_mid_window_transitions_directly_to_interrupted() {
    let rec_id = "bean-win-readiness-drop";
    let (_dir, mut runtime) =
        setup_two_window_opus_bean_runtime("local-windowed-readiness-drop", rec_id);
    finish_first_window_empty(&mut runtime, rec_id);
    assert_mid_window_still_transcribing(&mut runtime, rec_id);

    runtime
        .local_asr_readiness(crate::command::Readiness::Unavailable, "unavailable".into())
        .unwrap();
    runtime.poll_timers(10, 1_800_000_020);

    assert!(matches!(
        runtime.store.record(rec_id).unwrap().analysis,
        koe_engine::product::AnalysisState::Interrupted {
            stage: Some(AnalysisStage::Transcribing),
            ..
        }
    ));
    let snap = runtime.snapshot(1_800_000_021);
    let row = snap["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == rec_id)
        .unwrap();
    assert_eq!(row["status"], "处理已中断");
    assert_eq!(row["isTranscribing"], serde_json::json!(false));
    assert_eq!(snap["detail"]["status"], "处理已中断");
    assert_eq!(snap["detail"]["isProcessing"], serde_json::json!(false));
    assert_eq!(snap["detail"]["canRetranscribe"], serde_json::json!(true));
}

#[test]
fn resolve_batch_asr_route_decouples_canonical_qwen_streaming_while_preserving_realtime_and_overrides()
{
    let doubao = ProviderConfiguration {
        asr_provider: CloudAsrProvider::Doubao,
        asr_model: "volc.seedasr.sauc.duration".into(),
        asr_endpoint: koe_engine::product::DEFAULT_DOUBAO_ASR_URL.into(),
        ..Default::default()
    };
    assert!(!doubao.is_realtime_cloud_asr());
    let route = resolve_batch_asr_route(&doubao);
    assert_eq!(route.mode, AsrTransportMode::DoubaoSeedWebSocket);
    assert_eq!(route.model, "volc.seedasr.sauc.duration");
    assert_eq!(route.endpoint, doubao.asr_endpoint);
    let turbo = ProviderConfiguration {
        asr_model: "volc.bigasr.auc_turbo".into(),
        asr_endpoint: "https://openspeech.bytedance.com/api/v3/auc/bigmodel/recognize/flash".into(),
        ..doubao
    };
    assert_eq!(
        resolve_batch_asr_route(&turbo).mode,
        AsrTransportMode::DoubaoFlashHttp
    );
    let default_cfg = ProviderConfiguration::default();
    assert!(default_cfg.is_realtime_cloud_asr());
    assert_eq!(
        resolve_batch_asr_route(&default_cfg),
        BatchAsrRoute {
            endpoint: "https://dashscope.aliyuncs.com/api/v1/services/audio/asr/transcription"
                .into(),
            model: QWEN_FILETRANS_ASR_MODEL.into(),
            mode: AsrTransportMode::DashScopeFiletransHttp,
        }
    );

    let empty_model_cfg = ProviderConfiguration {
        asr_model: String::new(),
        ..Default::default()
    };
    assert!(empty_model_cfg.is_realtime_cloud_asr());
    assert_eq!(
        resolve_batch_asr_route(&empty_model_cfg),
        BatchAsrRoute {
            endpoint: "https://dashscope.aliyuncs.com/api/v1/services/audio/asr/transcription"
                .into(),
            model: QWEN_FILETRANS_ASR_MODEL.into(),
            mode: AsrTransportMode::DashScopeFiletransHttp,
        }
    );

    let workspace_cfg = ProviderConfiguration {
        qwen_workspace_id: "ws-abc".into(),
        asr_endpoint: "wss://ws-abc.cn-beijing.maas.aliyuncs.com/api-ws/v1/inference".into(),
        ..Default::default()
    };
    assert!(workspace_cfg.is_realtime_cloud_asr());
    assert_eq!(
        resolve_batch_asr_route(&workspace_cfg),
        BatchAsrRoute {
            endpoint:
                "https://ws-abc.cn-beijing.maas.aliyuncs.com/api/v1/services/audio/asr/transcription"
                    .into(),
            model: QWEN_FILETRANS_ASR_MODEL.into(),
            mode: AsrTransportMode::DashScopeFiletransHttp,
        }
    );

    let message_cfg = ProviderConfiguration {
        asr_model: QWEN_MESSAGE_ASR_MODEL.into(),
        ..Default::default()
    };
    assert!(message_cfg.is_realtime_cloud_asr());
    assert_eq!(
        resolve_batch_asr_route(&message_cfg),
        BatchAsrRoute {
            endpoint: "https://dashscope.aliyuncs.com/api/v1/services/audio/asr/transcription"
                .into(),
            model: QWEN_FILETRANS_ASR_MODEL.into(),
            mode: AsrTransportMode::DashScopeFiletransHttp,
        }
    );

    let message_ws_cfg = ProviderConfiguration {
        asr_model: QWEN_MESSAGE_ASR_MODEL.into(),
        ..workspace_cfg
    };
    assert!(message_ws_cfg.is_realtime_cloud_asr());
    assert_eq!(
        resolve_batch_asr_route(&message_ws_cfg),
        BatchAsrRoute {
            endpoint:
                "https://ws-abc.cn-beijing.maas.aliyuncs.com/api/v1/services/audio/asr/transcription"
                    .into(),
            model: QWEN_FILETRANS_ASR_MODEL.into(),
            mode: AsrTransportMode::DashScopeFiletransHttp,
        }
    );

    for custom_endpoint in [
        "ws://127.0.0.1:43210",
        "wss://proxy.example.com/api-ws/v1/inference",
    ] {
        let custom_cfg = ProviderConfiguration {
            asr_endpoint: custom_endpoint.into(),
            ..Default::default()
        };
        assert!(custom_cfg.is_realtime_cloud_asr());
        assert_eq!(
            resolve_batch_asr_route(&custom_cfg),
            BatchAsrRoute {
                endpoint: custom_endpoint.into(),
                model: DEFAULT_ASR_MODEL.into(),
                mode: AsrTransportMode::DashScopeWebSocket,
            }
        );
    }

    let flash_cfg = ProviderConfiguration {
        asr_model: QWEN_FLASH_ASR_MODEL.into(),
        asr_endpoint:
            "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
                .into(),
        ..Default::default()
    };
    assert!(!flash_cfg.is_realtime_cloud_asr());
    assert_eq!(
        resolve_batch_asr_route(&flash_cfg),
        BatchAsrRoute {
            endpoint: flash_cfg.asr_endpoint.clone(),
            model: QWEN_FLASH_ASR_MODEL.into(),
            mode: AsrTransportMode::DashScopeFlashHttp,
        }
    );

    let explicit_ft_cfg = ProviderConfiguration {
        asr_model: QWEN_FILETRANS_ASR_MODEL.into(),
        asr_endpoint: "http://127.0.0.1:18080/api/v1/services/audio/asr/transcription".into(),
        ..Default::default()
    };
    assert!(!explicit_ft_cfg.is_realtime_cloud_asr());
    assert_eq!(
        resolve_batch_asr_route(&explicit_ft_cfg),
        BatchAsrRoute {
            endpoint: explicit_ft_cfg.asr_endpoint.clone(),
            model: QWEN_FILETRANS_ASR_MODEL.into(),
            mode: AsrTransportMode::DashScopeFiletransHttp,
        }
    );

    let deepseek_cfg = ProviderConfiguration {
        asr_provider: CloudAsrProvider::DeepSeek,
        asr_endpoint: "https://api.deepseek.com/v1/tools/asr".into(),
        asr_model: "ignored".into(),
        ..Default::default()
    };
    assert!(!deepseek_cfg.is_realtime_cloud_asr());
    assert_eq!(
        resolve_batch_asr_route(&deepseek_cfg),
        BatchAsrRoute {
            endpoint: "https://api.deepseek.com/v1/tools/asr".into(),
            model: String::new(),
            mode: AsrTransportMode::DeepSeekHttp,
        }
    );
}

type TaggedGates =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<String>>>>;

struct TaggedHttpAsrServer {
    endpoint: String,
    gates: TaggedGates,
    arrived_rx: std::sync::mpsc::Receiver<String>,
    stop_tx: tokio::sync::oneshot::Sender<()>,
    handle: std::thread::JoinHandle<()>,
}

fn spawn_tagged_http_asr_server() -> TaggedHttpAsrServer {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/v1/tools/asr", listener.local_addr().unwrap());
    let gates: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<String>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel();
    let gates_srv = Arc::clone(&gates);

    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            loop {
                let accepted = tokio::select! {
                    _ = &mut stop_rx => break,
                    res = listener.accept() => res,
                };
                let Ok((mut stream, _)) = accepted else {
                    break;
                };
                let gates = Arc::clone(&gates_srv);
                let arrived_tx = arrived_tx.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 8192];
                    let mut header_end = None;
                    let mut content_length = 0usize;
                    loop {
                        let n = match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        raw.extend_from_slice(&buf[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                let head = String::from_utf8_lossy(&raw[..pos]);
                                content_length = head
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                header_end = Some(pos + 4);
                            }
                        }
                        if let Some(start) = header_end {
                            if raw.len() >= start + content_length {
                                break;
                            }
                        }
                    }
                    let start = header_end.unwrap();
                    let body = &raw[start..start + content_length];
                    let riff_pos = body.windows(4).position(|w| w == b"RIFF").unwrap();
                    let sample = i16::from_le_bytes([body[riff_pos + 44], body[riff_pos + 45]]);
                    let tag = format!("sample-{sample}");
                    let (tx, mut rx) = tokio::sync::oneshot::channel::<String>();
                    gates.lock().unwrap().insert(tag.clone(), tx);
                    let _ = arrived_tx.send(tag.clone());

                    let mut probe = [0u8; 16];
                    let reply = tokio::select! {
                        msg = &mut rx => msg.ok(),
                        _ = stream.read(&mut probe) => None,
                    };
                    gates.lock().unwrap().remove(&tag);
                    if let Some(text) = reply {
                        let json_body = json!({"text": text}).to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            json_body.len(),
                            json_body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.flush().await;
                    }
                });
            }
        });
    });

    TaggedHttpAsrServer {
        endpoint,
        gates,
        arrived_rx,
        stop_tx,
        handle,
    }
}

#[test]
fn doubao_saved_key_is_never_selected_for_loopback() {
    let dir = TempDir::new("doubao-key");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    for (endpoint, expected) in [
        ("", "db-test"),
        ("ws://127.0.0.1:8811/asr", ""),
        ("http://127.0.0.1:8811/flash", ""),
    ] {
        let response: Value = serde_json::from_str(
            &runtime.dispatch_json(
                &json!({
                    "type": "configure_provider", "model": "deepseek-flash",
                    "apiKey": "qwen-test", "deepseekApiKey": "ds-test", "doubaoApiKey": "db-test",
                    "asrProvider": "doubao", "asrEndpoint": endpoint
                })
                .to_string(),
                100,
            ),
        )
        .unwrap();
        assert!(response["error"].is_null());
        assert_eq!(runtime.active_asr_key(), expected);
        assert!(runtime.cloud_asr_configured());
    }
}

#[test]
fn long_wav_uses_bounded_windows_even_with_stale_record_duration() {
    use std::io::Write;
    let dir = TempDir::new("long-wav");
    let runtime = KoeRuntime::open(&dir.0).unwrap();
    let path = recording_assets::audio_path(&dir.0, "long").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::File::create(path).unwrap();
    let length = 2_000_000_000;
    file.write_all(&koe_engine::wav::OpusWave::wav_header_with_rate(
        length, 16000,
    ))
    .unwrap();
    file.set_len(u64::from(length) + 44).unwrap();
    assert!(runtime
        .device
        .needs_windowed_transcription(&dir.0, "long", 1));
    let (pcm, more) = runtime
        .device
        .decode_transcription_window(&dir.0, "long", 0, 1000)
        .unwrap();
    assert_eq!(pcm.len(), 32000);
    assert!(more);
    let (pcm, more) = runtime
        .device
        .decode_transcription_window(&dir.0, "long", 62_499_500, 1000)
        .unwrap();
    assert_eq!(pcm.len(), 16000);
    assert!(!more);
}

fn tagged_wav(sample: i16, samples: usize) -> Vec<u8> {
    let pcm: Vec<u8> = (0..samples)
        .flat_map(|_| sample.to_le_bytes())
        .collect();
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(pcm.len() as u32, 16_000).to_vec();
    wav.extend_from_slice(&pcm);
    wav
}

#[test]
fn dual_track_cloud_recording_advances_to_track_two_while_two_sibling_audio_slots_are_occupied() {
    use koe_engine::product::{CaptureLaneRecord, CaptureSpan};

    let dir = TempDir::new("dual-track-with-siblings");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let TaggedHttpAsrServer {
        endpoint: asr_endpoint,
        gates,
        arrived_rx,
        stop_tx: stop_srv,
        handle: srv_handle,
    } = spawn_tagged_http_asr_server();

    let configured: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({
            "type": "configure_provider",
            "apiKey": "dual-test-key",
            "deepseekApiKey": "dual-ds-key",
            "asrProvider": "deepseek",
            "asrEndpoint": asr_endpoint,
            "model": "deepseek-flash"
        })
        .to_string(),
        1_800_000_000,
    ))
    .unwrap();
    assert!(configured["error"].is_null(), "{configured}");
    runtime.configure_speech("cloud", None).unwrap();
    runtime.set_meeting_audio_policy("cloud_allowed").unwrap();

    let dual_id = "dual-rec";
    let sys_id = format!("{dual_id}-system");
    recording_assets::save_audio(&dir.0, dual_id, &tagged_wav(5_001, 16_000)).unwrap();
    recording_assets::save_audio(&dir.0, &sys_id, &tagged_wav(5_002, 16_000)).unwrap();
    recording_assets::save_audio(&dir.0, "sib-1", &tagged_wav(6_001, 16_000)).unwrap();
    recording_assets::save_audio(&dir.0, "sib-2", &tagged_wav(6_002, 16_000)).unwrap();

    runtime
        .commit(|w| {
            w.insert_record(
                dual_id.into(),
                "Dual Rec".into(),
                RecordOrigin::Microphone,
                0,
                1_800_000_000,
                1_000,
            )?;
            w.set_capture_lanes(
                dual_id,
                vec![
                    CaptureLaneRecord {
                        lane: "microphone".into(),
                        asset_id: Some(dual_id.into()),
                        sample_rate: Some(16_000),
                        duration_ms: 1_000,
                        interruption: None,
                        timeline: vec![CaptureSpan {
                            epoch: 0,
                            start_ns: 0,
                            sample_offset: 0,
                            sample_count: 16_000,
                        }],
                    },
                    CaptureLaneRecord {
                        lane: "system".into(),
                        asset_id: Some(sys_id.clone()),
                        sample_rate: Some(16_000),
                        duration_ms: 1_000,
                        interruption: None,
                        timeline: vec![CaptureSpan {
                            epoch: 0,
                            start_ns: 1_500_000_000,
                            sample_offset: 0,
                            sample_count: 16_000,
                        }],
                    },
                ],
            )?;
            for id in ["sib-1", "sib-2"] {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    1_800_000_001,
                    1_000,
                )?;
            }
            Ok(())
        })
        .unwrap();

    runtime.start_transcription(dual_id).unwrap();
    runtime.start_transcription("sib-1").unwrap();
    runtime.start_transcription("sib-2").unwrap();
    assert_eq!(runtime.processing.active_audio_count(), MAX_AUDIO_CONCURRENCY);

    let mut first_wave = Vec::new();
    for _ in 0..3 {
        first_wave.push(
            arrived_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
        );
    }
    first_wave.sort();
    assert_eq!(
        first_wave,
        vec!["sample-5001", "sample-6001", "sample-6002"]
    );

    let switched: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({
            "type": "configure_provider", "model": "deepseek-flash",
            "asrProvider": "doubao", "asrEndpoint": "http://127.0.0.1:1/flash"
        }).to_string(),
        1_800_000_001,
    )).unwrap();
    assert_eq!(switched["provider"]["asrProvider"], "doubao");
    gates
        .lock()
        .unwrap()
        .remove("sample-5001")
        .unwrap()
        .send("我方发言".into())
        .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let track2_tag = loop {
        runtime.poll_provider();
        assert!(runtime.error_str().is_none(), "{:?}", runtime.error_str());
        if let Ok(tag) = arrived_rx.try_recv() {
            break tag;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "dual-track Track 2 did not submit while 2 siblings occupied other audio slots"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(track2_tag, "sample-5002");
    assert_eq!(runtime.processing.active_audio_count(), MAX_AUDIO_CONCURRENCY);

    gates
        .lock()
        .unwrap()
        .remove("sample-5002")
        .unwrap()
        .send("对方发言".into())
        .unwrap();

    while runtime
        .store
        .record_header(dual_id)
        .is_some_and(RecordHeader::is_analysis_pending)
    {
        runtime.poll_provider();
        assert!(std::time::Instant::now() < deadline, "dual-rec did not finish");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let dual_rec = runtime.store.record(dual_id).unwrap();
    assert!(dual_rec
        .aggregate
        .spine
        .iter()
        .all(|s| s.provider == "deepseek"));
    let dual_texts: Vec<_> = dual_rec
        .aggregate
        .spine
        .iter()
        .map(|s| (s.speaker.as_deref().unwrap_or(""), s.text.as_str()))
        .collect();
    assert_eq!(dual_texts, vec![("我", "我方发言"), ("对方", "对方发言")]);
    assert!(runtime.processing.is_auto_summarize_queued(dual_id));
    assert_eq!(runtime.processing.active_audio_count(), 2);

    gates
        .lock()
        .unwrap()
        .remove("sample-6001")
        .unwrap()
        .send("兄弟一".into())
        .unwrap();
    gates
        .lock()
        .unwrap()
        .remove("sample-6002")
        .unwrap()
        .send("兄弟二".into())
        .unwrap();

    while runtime.processing.active_audio_count() > 0 {
        runtime.poll_provider();
        assert!(std::time::Instant::now() < deadline, "siblings did not finish");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        runtime.store.record("sib-1").unwrap().aggregate.spine.first().unwrap().text,
        "兄弟一"
    );
    assert_eq!(
        runtime.store.record("sib-2").unwrap().aggregate.spine.first().unwrap().text,
        "兄弟二"
    );

    let _ = stop_srv.send(());
    srv_handle.join().unwrap();
}

#[test]
fn cancel_all_transcriptions_for_record_only_cancels_target_record_without_disturbing_siblings() {
    let dir = TempDir::new("cancel-single-audio-record");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let TaggedHttpAsrServer {
        endpoint: asr_endpoint,
        gates,
        arrived_rx,
        stop_tx: stop_srv,
        handle: srv_handle,
    } = spawn_tagged_http_asr_server();

    let configured: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({
            "type": "configure_provider",
            "apiKey": "cancel-test-key",
            "deepseekApiKey": "cancel-ds-key",
            "asrProvider": "deepseek",
            "asrEndpoint": asr_endpoint,
            "model": "deepseek-flash"
        })
        .to_string(),
        1_800_000_000,
    ))
    .unwrap();
    assert!(configured["error"].is_null(), "{configured}");
    runtime.configure_speech("cloud", None).unwrap();
    runtime.set_meeting_audio_policy("cloud_allowed").unwrap();

    for (id, sample) in [("rec-a", 7_001i16), ("rec-b", 7_002), ("rec-c", 7_003)] {
        recording_assets::save_audio(&dir.0, id, &tagged_wav(sample, 16_000)).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    1_800_000_000,
                    1_000,
                )
            })
            .unwrap();
        runtime.start_transcription(id).unwrap();
    }
    assert_eq!(runtime.processing.active_audio_count(), 3);
    for _ in 0..3 {
        arrived_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
    }

    runtime
        .processing
        .cancel_all_transcriptions_for_record("rec-b");
    assert_eq!(runtime.processing.active_audio_count(), 2);
    assert!(!runtime.processing.has_pending_transcription("rec-b"));
    assert!(runtime.processing.has_pending_transcription("rec-a"));
    assert!(runtime.processing.has_pending_transcription("rec-c"));

    gates
        .lock()
        .unwrap()
        .remove("sample-7001")
        .unwrap()
        .send("甲完成".into())
        .unwrap();
    gates
        .lock()
        .unwrap()
        .remove("sample-7003")
        .unwrap()
        .send("丙完成".into())
        .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while runtime.processing.active_audio_count() > 0 {
        runtime.poll_provider();
        assert!(std::time::Instant::now() < deadline, "siblings did not settle after rec-b cancel");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        runtime.store.record("rec-a").unwrap().aggregate.spine.first().unwrap().text,
        "甲完成"
    );
    assert_eq!(
        runtime.store.record("rec-c").unwrap().aggregate.spine.first().unwrap().text,
        "丙完成"
    );
    assert!(runtime.store.record("rec-b").unwrap().aggregate.spine.is_empty());

    let _ = stop_srv.send(());
    srv_handle.join().unwrap();
}

fn long_voice_note(split: bool, auto: Option<&str>) -> (TempDir, KoeRuntime) {
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    let dir = TempDir::new("long-voice");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    configure_voice_test(&mut rt);
    let seed = |w: &mut koe_engine::product::ProductWorkspace| {
        for id in if split { &["a", "b"][..] } else { &["a"][..] } {
            let duration = if split { 600_000 } else { 1_200_000 };
            w.insert_record(
                (*id).into(),
                (*id).into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                duration,
            )?;
            w.set_record_mode(id, RecordMode::QuickNote)?;
            let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
            if *id == "a" {
                w.accept_transcript(&key, "one", "准备出发", 0, 1000, "test")?;
            }
            if !split || *id == "b" {
                let start = if split { 0 } else { 600_000 };
                w.accept_transcript(&key, "two", "改成明天走", start, start + 1000, "test")?;
            }
            if auto.is_some() {
                w.finish_transcription(&key)?;
            } else {
                w.interrupt_pending();
            }
        }
        Ok(())
    };
    if split {
        let members = ["a", "b"]
            .into_iter()
            .enumerate()
            .map(|(i, id)| VoiceNoteMember {
                record_id: id.into(),
                start_ms: i as u64 * 600_000,
                end_ms: (i as u64 + 1) * 600_000,
                file_offset_ms: 0,
            })
            .collect();
        rt.store
            .transact_voice_note(
                &["a", "b"],
                VoiceNoteMembers::new("batch".into(), 1_200_000, members, vec![]),
                seed,
            )
            .unwrap();
    } else {
        rt.commit(seed).unwrap();
    }
    (dir, rt)
}

fn card_can_summarize(rt: &mut KoeRuntime) -> bool {
    let now = 1_800_000_010;
    rt.dispatch_json(r#"{"type":"navigate","section":"notes"}"#, now);
    let snapshot = rt.snapshot(now);
    let card = &snapshot["workspaces"]["quickNote"]["cards"][0];
    assert_eq!(card["id"], "a");
    card["canSummarize"].as_bool().unwrap()
}

fn request_card_summary(rt: &mut KoeRuntime) -> bool {
    let reply = rt.dispatch_json(r#"{"type":"summarize","recordId":"a"}"#, 1_800_000_010);
    serde_json::from_str::<serde_json::Value>(&reply).unwrap()["error"].is_null()
}

#[test]
fn long_voice_note_card_waits_for_other_member() {
    let (_dir, mut rt) = long_voice_note(true, Some("a"));
    rt.commit(|w| w.begin_analysis("b", AnalysisStage::Transcribing)).unwrap();
    assert!(!card_can_summarize(&mut rt));
    assert!(!request_card_summary(&mut rt));
    assert!(rt.processing.pending.is_empty());
}

#[test]
fn long_voice_note_card_retries_whole_summary_after_auto_failure() {
    let (_dir, mut rt) = long_voice_note(true, Some("a"));
    assert!(card_can_summarize(&mut rt));
    for id in ["a", "b"] {
        rt.processing.queue_auto_summarize(id.into());
    }
    assert!(rt.drive_analysis_queue());
    assert!(!card_can_summarize(&mut rt));
    reply_note(&mut rt, Err("云端请求超时，结果未知；未自动重试"));
    assert!(card_can_summarize(&mut rt));
    assert!(request_card_summary(&mut rt));
    assert!(!card_can_summarize(&mut rt));
    for text in ["准备出发", "改成明天走", "改成明天走"] {
        reply_note_block(&mut rt, text);
    }
    assert!(rt.store.voice_note_edition("a").unwrap().is_some());
    assert!(card_can_summarize(&mut rt));
}

#[test]
fn long_voice_note_commits_one_edition_after_both_blocks() {
    for (split, auto) in [
        (true, Some("b")),
        (true, Some("a")),
        (false, Some("a")),
        (false, None),
        (true, None),
    ] {
        let (_dir, mut rt) = long_voice_note(split, auto);
        if let Some(id) = auto {
            rt.processing.queue_auto_summarize(id.into());
            if split {
                assert!(!rt.drive_analysis_queue());
                assert!(rt.processing.pending.is_empty());
                assert!(!rt
                    .processing
                    .has_queued_auto_work(&rt.store, |_| SpeechEngine::Cloud, true));
                let other = if id == "a" { "b" } else { "a" };
                rt.processing.queue_auto_summarize(other.into());
            }
            assert!(rt.drive_analysis_queue());
            assert!(rt.processing.auto_summarize.is_empty());
        } else {
            rt.start_summary("a").unwrap();
        }
        for text in ["准备出发", "改成明天走", "改成明天走"] {
            assert!(rt.store.voice_note_progress("a").unwrap().is_some());
            assert!(rt.store.voice_note_edition("a").unwrap().is_none());
            reply_note_block(&mut rt, text);
        }
        assert!(rt.processing.pending.is_empty());
        assert!(rt.store.voice_note_progress("a").unwrap().is_none());
        assert!(rt.store.voice_note_edition("a").unwrap().is_some());
        for id in if split { &["a", "b"][..] } else { &["a"][..] } {
            rt.processing.queue_auto_summarize((*id).into());
        }
        rt.drive_analysis_queue();
        assert!(rt.processing.pending.is_empty());
        assert!(rt.processing.auto_summarize.is_empty());
    }
}

#[test]
fn auto_notes_skip_silence_gaps_cancellation_and_interrupted_publication() {
    check_auto_bean_note(RecordMode::QuickNote);
}

#[test]
fn offline_bean_auto_note_organizes_all_slices_with_original_sources() {
    check_auto_bean_note(RecordMode::AllDay);
}

#[test]
fn all_day_bean_without_an_offline_note_keeps_its_outline() {
    let dir = TempDir::new("all-day-bean");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    configure_voice_test(&mut rt);
    rt.commit(|w| {
        w.insert_record("a".into(), "a".into(), RecordOrigin::Bean, 84, 1_800_000_000, 9_000)?;
        w.group_all_day(
            "a",
            AllDaySegment {
                run_id: "all-day".into(),
                ordinal: 1,
            },
        )?;
        let key = w.begin_analysis("a", AnalysisStage::Transcribing)?;
        w.accept_transcript(&key, "a", "准备出发", 0, 1000, "test")?;
        w.finish_transcription(&key)?;
        Ok(())
    })
    .unwrap();
    rt.processing.queue_auto_summarize("a".into());
    assert!(rt.drive_analysis_queue());
    let Some(ProviderTask::Chat { system, .. }) = rt.processing.captured_task.take() else {
        panic!("expected an all-day request");
    };
    assert_eq!(system, ProcessingHub::minutes_system_prompt(&rt.store, RecordMode::AllDay));
    assert!(rt.store.voice_note_for_record("a").is_none());
}

fn check_auto_bean_note(mode: RecordMode) {
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    for case in ["short", "silence", "gap", "cancel", "reopen"] {
        let dir = TempDir::new(case);
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        configure_voice_test(&mut rt);
        let second_start = if case == "gap" { 20_000 } else { 9_000 };
        let members = [("a", 0), ("b", second_start)]
            .into_iter()
            .map(|(id, start_ms)| VoiceNoteMember {
                record_id: id.into(),
                start_ms,
                end_ms: start_ms + 9_000,
                file_offset_ms: 0,
            })
            .collect();
        rt.store
            .transact_voice_note(
                &["a", "b"],
                VoiceNoteMembers::new("bean-offline-84".into(), second_start + 9_000, members, vec![]),
                |w| {
                    for (id, ordinal, text) in [("a", 1, "准备出发"), ("b", 2, "改成明天走")] {
                        w.insert_record(
                            id.into(),
                            id.into(),
                            RecordOrigin::Bean,
                            84,
                            1_800_000_000 + if id == "b" { second_start / 1000 } else { 0 },
                            9_000,
                        )?;
                        if mode == RecordMode::AllDay {
                            w.group_all_day(
                                id,
                                AllDaySegment {
                                    run_id: "bean-day-20270115".into(),
                                    ordinal,
                                },
                            )?;
                        }
                        w.set_record_mode(id, mode)?;
                        let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                        if id == "b" && case == "silence" {
                            w.finish_transcription_no_speech(&key)?;
                        } else {
                            w.accept_transcript(&key, id, text, 0, 1000, "test")?;
                            w.finish_transcription(&key)?;
                        }
                    }
                    Ok(())
                },
            )
            .unwrap();
        if mode == RecordMode::QuickNote && matches!(case, "gap" | "silence") {
            assert!(!card_can_summarize(&mut rt));
            assert!(!request_card_summary(&mut rt));
        }
        rt.processing.queue_auto_summarize("a".into());
        if case == "cancel" {
            rt.processing.cancel_all_transcriptions_for_record("a");
        }
        rt.processing.queue_auto_summarize("b".into());
        rt.drive_analysis_queue();
        match case {
            "reopen" => {
                assert_eq!(rt.processing.pending.len(), 1);
                drop(rt);
                rt = KoeRuntime::open(&dir.0).unwrap();
                configure_voice_test(&mut rt);
                assert!(rt.store.voice_note_progress("a").unwrap().is_some());
                for id in ["a", "b"] {
                    rt.processing.queue_auto_summarize(id.into());
                }
                rt.drive_analysis_queue();
                assert!(rt.processing.auto_summarize.is_empty());
            }
            "short" => {
                assert_eq!(rt.processing.pending.len(), 1);
                let Some(ProviderTask::Chat { system, user }) = rt.processing.captured_task.take() else {
                    panic!("expected a note request");
                };
                assert_eq!(system, ProcessingHub::minutes_system_prompt(&rt.store, RecordMode::QuickNote));
                assert!(user.contains("准备出发") && user.contains("改成明天走"));
                let reply = json!({"schemaVersion":2, "title":"出发时间", "overview":"改成明天走",
                    "topics":[{"text":"准备出发，改成明天走","sources":["S1","S2"]}]});
                reply_note(&mut rt, Ok(reply.to_string()));
                drop(rt);
                rt = KoeRuntime::open(&dir.0).unwrap();
                let edition = rt.store.voice_note_edition("a").unwrap().unwrap();
                assert_eq!(edition.overview, "改成明天走");
                let read = rt.store.voice_note_read("a").unwrap().unwrap();
                let sources = edition.topics[0].citations.iter()
                    .map(|&id| read.source(id).unwrap().source.record_id.as_str())
                    .collect::<Vec<_>>();
                assert_eq!(sources, ["a", "b"]);
                assert_eq!(rt.store.record_header("a").unwrap().mode(), mode);
            }
            _ => assert!(rt.store.voice_note_progress("a").unwrap().is_none()),
        }
        assert!(rt.processing.pending.is_empty());
        assert!(!rt.drive_analysis_queue());
        assert!(!rt
            .processing
            .has_queued_auto_work(&rt.store, |_| SpeechEngine::Cloud, true));
    }
}

fn configure_voice_test(rt: &mut KoeRuntime) {
    rt.processing.capture_requests = true;
    rt.dispatch_json(
        &json!({"type":"configure_provider","deepseekApiKey":"ds-test","doubaoApiKey":"db-test","apiKey":"long-voice-test-key","model":"deepseek-chat","asrEndpoint":"https://dashscope.aliyuncs.com/api-ws/v1/inference"}).to_string(),
        1_800_000_000,
    );
}

fn reply_note_block(rt: &mut KoeRuntime, text: &str) {
    let reply = json!({"schemaVersion":2, "title":text, "overview":text,
        "topics":[{"text":text,"sources":["S1"]}]});
    reply_note(rt, Ok(reply.to_string()));
}

fn reply_note(rt: &mut KoeRuntime, result: Result<String, &str>) {
    assert_eq!(rt.processing.pending.len(), 1);
    rt.processing.completed.push_back(ProviderEvent {
        operation_id: *rt.processing.pending.keys().next().unwrap(),
        record_id: "a".into(),
        result: result.map(|text| ProviderOutput::Chat { text }).map_err(str::to_owned),
    });
    rt.poll_timers(5, 1_800_000_000);
}

#[test]
fn long_voice_note_final_failure_keeps_only_sourced_sections() {
    let (_dir, mut rt) = long_voice_note(true, None);
    rt.start_summary("a").unwrap();
    reply_note_block(&mut rt, "准备出发");
    reply_note_block(&mut rt, "改成明天走");
    reply_note(&mut rt, Err("问答服务返回 HTTP 503；未自动重试"));
    let edition = rt.store.voice_note_edition("a").unwrap().unwrap();
    assert!(!edition.review_items.is_empty());
    assert!(!edition.topics.is_empty());
    assert!(edition.actions.is_empty());
    assert!(rt.store.voice_note_progress("a").unwrap().is_none());
    assert!(rt.processing.pending.is_empty());
}

#[test]
fn long_voice_note_invalid_extraction_retries_once_from_the_same_block() {
    let (_dir, mut rt) = long_voice_note(true, None);
    rt.start_summary("a").unwrap();
    reply_note_block(&mut rt, "准备出发");
    let before = rt.store.voice_note_progress("a").unwrap().unwrap();
    reply_note(&mut rt, Ok("{".into()));
    assert_eq!(rt.processing.pending.len(), 1);
    let after = rt.store.voice_note_progress("a").unwrap().unwrap();
    assert_eq!(before["drafts"], after["drafts"]);
    assert_ne!(before["attempt"], after["attempt"]);
    reply_note(&mut rt, Ok("{".into()));
    assert!(rt.processing.pending.is_empty());
    assert!(rt.store.voice_note_edition("a").unwrap().is_none());
    rt.start_summary("a").unwrap();
    reply_note_block(&mut rt, "改成明天走");
    reply_note_block(&mut rt, "改成明天走");
    assert!(rt.store.voice_note_edition("a").unwrap().is_some());
}

#[test]
fn long_voice_note_unknown_outcome_or_restart_needs_explicit_retry() {
    for interrupted in [true, false] {
        let (dir, mut rt) = long_voice_note(true, None);
        rt.start_summary("a").unwrap();
        reply_note_block(&mut rt, "准备出发");
        reply_note_block(&mut rt, "改成明天走");
        if !interrupted {
            reply_note(&mut rt, Err("云端请求超时，结果未知；未自动重试"));
            assert!(rt.processing.pending.is_empty());
        }
        drop(rt);
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        configure_voice_test(&mut rt);
        rt.drive_analysis_queue();
        assert!(rt.processing.pending.is_empty());
        assert!(rt.store.voice_note_edition("a").unwrap().is_none());
        assert!(rt.store.voice_note_progress("a").unwrap().is_some());
        rt.start_summary("a").unwrap();
        reply_note_block(&mut rt, "改成明天走");
        assert!(rt.store.voice_note_edition("a").unwrap().is_some());
    }
}

#[test]
fn long_voice_note_changed_member_releases_lane_without_clobbering_new_attempt() {
    for trash in [true, false] {
        let (_dir, mut rt) = long_voice_note(true, None);
        rt.start_summary("a").unwrap();
        let old = *rt.processing.pending.keys().next().unwrap();
        rt.store.transact_record("b", |w| {
            if trash {
                w.trash_record("b", 1_800_000_000_000)
            } else {
                w.append_transcript("b", "取消行程", 1000, 2000, "test")?;
                Ok(())
            }
        }).unwrap();
        rt.reclaim_stale_summaries().unwrap();
        assert!(rt.processing.pending.is_empty());
        assert!(!rt.store.record_header("a").unwrap().is_analysis_pending());
        rt.start_summary("a").unwrap();
        let new = *rt.processing.pending.keys().next().unwrap();
        rt.processing.completed.push_back(ProviderEvent {
            operation_id: old,
            record_id: "a".into(),
            result: Err("问答服务未返回回答".into()),
        });
        rt.poll_timers(5, 1_800_000_000);
        assert!(rt.processing.pending.contains_key(&new));
        assert!(rt.store.voice_note_edition("a").unwrap().is_none());
    }
}

#[test]
fn long_voice_note_changed_model_drops_late_success_and_failure() {
    for failed in [false, true] {
        let (_dir, mut rt) = long_voice_note(true, None);
        rt.start_summary("a").unwrap();
        reply_note_block(&mut rt, "准备出发");
        reply_note_block(&mut rt, "改成明天走");
        let mut config = rt.store.state().provider.clone();
        rt.commit(|w| {
            config.model = "deepseek-reasoner".into();
            w.configure_provider(config)
        }).unwrap();
        if failed {
            reply_note(&mut rt, Err("问答服务返回 HTTP 500；未自动重试"));
        } else {
            reply_note_block(&mut rt, "改成明天走");
        }
        assert!(rt.store.voice_note_edition("a").unwrap().is_none());
        assert!(rt.processing.pending.is_empty());
        assert!(!rt.store.record_header("a").unwrap().is_analysis_pending());
        rt.start_summary("a").unwrap();
        let progress = rt.store.voice_note_progress("a").unwrap().unwrap();
        assert_eq!(progress["drafts"], json!([]));
    }
}

#[test]
fn long_voice_note_cancelled_attempt_cannot_publish_or_trigger_retry() {
    for failed in [false, true] {
        let (_dir, mut rt) = long_voice_note(true, None);
        rt.start_summary("a").unwrap();
        reply_note_block(&mut rt, "准备出发");
        reply_note_block(&mut rt, "改成明天走");
        rt.commit(|w| {
            w.interrupt_pending();
            Ok(())
        }).unwrap();
        if failed {
            reply_note(&mut rt, Err("问答服务未返回回答"));
        } else {
            reply_note_block(&mut rt, "改成明天走");
        }
        assert!(rt.processing.pending.is_empty());
        assert!(rt.store.voice_note_edition("a").unwrap().is_none());
        assert!(rt.store.voice_note_progress("a").unwrap().is_some());
    }
}

mod hour;
