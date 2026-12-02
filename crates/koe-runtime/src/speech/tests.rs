use super::*;
use koe_client_providers::OfflineSpeechEvent;

    #[test]
    fn preparation_is_single_owner_and_cancelled_ready_never_reenables_a_model() {
        let root = std::env::temp_dir().join(format!("koe-model-lifecycle-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut runtime = KoeRuntime::open(&root).unwrap();
        runtime.speech.preparation = Some(ModelPreparation {
            id: "sensevoice-small".into(),
            cancelled: false,
        });
        runtime.speech.models.insert(
            "sensevoice-small".into(),
            ModelState {
                state: "preparing".into(),
                bytes: 1,
                message: None,
            },
        );
        let busy: Value = serde_json::from_str(&runtime.dispatch_json(
            r#"{"type":"prepare_speech_model","modelId":"qwen3-asr-0.6b"}"#,
            100,
        ))
        .unwrap();
        assert!(busy["error"].as_str().unwrap().contains("等待当前模型"));
        runtime.cancel_speech_model();
        let cancelled_busy: Value = serde_json::from_str(&runtime.dispatch_json(
            r#"{"type":"prepare_speech_model","modelId":"qwen3-asr-0.6b"}"#,
            100,
        ))
        .unwrap();
        assert!(cancelled_busy["error"].is_string());
        runtime.accept_offline_speech_event(OfflineSpeechEvent::Ready {
            model_id: "sensevoice-small".into(),
        });
        let snapshot = runtime.snapshot(100);
        assert!(!snapshot["speech"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["state"] == "ready"));
        assert!(!runtime.speech_ready(&SpeechEngine::Downloaded("sensevoice-small".into())));
        assert!(runtime.speech.preparation.is_none());
        runtime.accept_offline_speech_event(OfflineSpeechEvent::Ready {
            model_id: "qwen3-asr-0.6b".into(),
        });
        assert!(!runtime.speech_ready(&SpeechEngine::Downloaded("qwen3-asr-0.6b".into())));
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_deferred_cloud_session_stays_cancelled_after_finish_speech() {
        let root = std::env::temp_dir().join(format!("koe-speech-phase-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut runtime = KoeRuntime::open(&root).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    "rec-deferred".into(),
                    "Deferred".into(),
                    RecordOrigin::Microphone,
                    0,
                    1_800_000_000,
                    1_000,
                )
            })
            .unwrap();
        let wav = koe_engine::wav::OpusWave::wav_header_with_rate(320, 16_000)
            .into_iter()
            .chain(vec![0u8; 320])
            .collect::<Vec<_>>();
        recording_assets::save_audio(&root, "rec-deferred", &wav).unwrap();

        runtime.captures.sessions.insert(
            "rec-deferred".into(),
            SpeechSession {
                key: RequestKey {
                    record_id: "rec-deferred".into(),
                    attempt: 0,
                    input_revision: 0,
                },
                backend: SpeechBackend::CloudDeferredBatch,
                phase: SpeechPhase::Accepting,
                source: Some(CaptureOrigin::Microphone),
                file_audio: None,
                results: VecDeque::new(),
                minutes_schedule: Default::default(),
                saved: false,
                captured_pcm_bytes: 0,
            },
        );

        runtime.cancel_cloud_captures();
        assert_eq!(
            runtime.captures.sessions["rec-deferred"].phase,
            SpeechPhase::Cancelled
        );

        runtime.finish_speech("rec-deferred");
        runtime.capture_saved("rec-deferred");
        runtime.poll_captures();

        assert!(runtime.captures.sessions.is_empty());
        assert!(!runtime.auto_transcribe.contains("rec-deferred"));
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

const NOW: u64 = 1_800_000_000;

struct SpeechTestRoot(PathBuf);

impl SpeechTestRoot {
    fn open(name: &str) -> (Self, KoeRuntime) {
        let root =
            Self(std::env::temp_dir().join(format!("koe-speech-{name}-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&root.0);
        let runtime = KoeRuntime::open(&root.0).unwrap();
        (root, runtime)
    }
}

impl Drop for SpeechTestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const RECORD: &str = "speech-test-record";

fn seed_record(runtime: &mut KoeRuntime) {
    runtime
        .commit(|w| {
            w.insert_record(
                RECORD.into(),
                "Speech test".into(),
                RecordOrigin::Microphone,
                0,
                NOW,
                0,
            )
        })
        .unwrap();
}

#[test]
fn unsalvageable_bean_finish_releases_quit_edit_and_next_capture() {
    use koe_engine::session::CaptureEvent;

    let (_root, mut runtime) = SpeechTestRoot::open("bean-unsaved");
    let config = runtime.dispatch_json(
        r#"{"type":"configure_speech","engine":"apple_speech"}"#,
        NOW,
    );
    assert!(
        serde_json::from_str::<Value>(&config).unwrap()["error"].is_null(),
        "{config}"
    );
    runtime
        .local_asr_readiness(Readiness::Ready, String::new())
        .unwrap();
    let audio = CaptureEvent::Audio {
        file_id: 44,
        pcm16: vec![1; 3200],
    };
    runtime.device.captures.push_back(audio.clone());
    runtime.process_capture_events(NOW).unwrap();
    let job = runtime.active_local_speech_jobs().remove(0);
    runtime
        .local_asr_result(job.operation_id, "keep this caption".into(), 0, 100, true)
        .unwrap();

    runtime.device.captures.push_back(CaptureEvent::Finished {
        file_id: 44,
        saved: false,
    });
    runtime.process_capture_events(NOW).unwrap();
    runtime.request_quit();
    assert_eq!(runtime.lifecycle_json()["quitPhase"], "draining");
    runtime.local_asr_finished(job.operation_id);
    assert_eq!(runtime.quit_blocker_codes(), Vec::<&str>::new());
    assert_eq!(runtime.lifecycle_json()["quitPhase"], "ready");

    runtime.dispatch_json(r#"{"type":"cancel_quit"}"#, NOW);
    let segment = &runtime
        .workspace()
        .record(&job.record_id)
        .unwrap()
        .aggregate
        .spine
        .segments()[0];
    let segment_id = segment.id.to_string();
    runtime
        .edit_segment_text(&job.record_id, &segment_id, "edited caption")
        .unwrap();
    runtime.device.captures.push_back(audio);
    runtime.process_capture_events(NOW + 1).unwrap();
    let next = runtime.active_local_speech_jobs().remove(0);
    assert_ne!(next.record_id, job.record_id);
}

type TestSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;
use futures_util::{SinkExt, StreamExt};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "speech test condition timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn attach_cloud_stream<F, Fut>(runtime: &mut KoeRuntime, serve: F) -> std::thread::JoinHandle<()>
where
    F: FnOnce(TestSocket, String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    seed_record(runtime);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let stream = LiveTranscription::start(ProviderConfig::new(
        endpoint,
        DEFAULT_ASR_MODEL.into(),
        "fixture".into(),
    ))
    .unwrap();
    let key = runtime
        .commit(|w| w.begin_analysis(RECORD, AnalysisStage::Transcribing))
        .unwrap();
    runtime.captures.sessions.insert(
        RECORD.into(),
        SpeechSession {
            key,
            backend: SpeechBackend::CloudLive {
                stream: Some(stream),
                live_draft: String::new(),
            },
            phase: SpeechPhase::Accepting,
            source: Some(CaptureOrigin::Microphone),
            file_audio: None,
            results: VecDeque::new(),
            minutes_schedule: Default::default(),
            saved: false,
            captured_pcm_bytes: 0,
        },
    );
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    let (tcp, _) = listener.accept().await.unwrap();
                    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                    let run = ws.next().await.unwrap().unwrap();
                    let run: Value = serde_json::from_str(run.to_text().unwrap()).unwrap();
                    let id = run["header"]["task_id"].as_str().unwrap().to_owned();
                    ws.send(Message::Text(
                        json!({"header":{"task_id":id,"event":"task-started"}})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
                    serve(ws, id).await;
                })
                .await
                .unwrap();
            });
    })
}

async fn send_final(ws: &mut TestSocket, id: &str, sequence: u64, text: &str) {
    ws.send(Message::Text(json!({
        "header":{"task_id":id,"event":"result-generated"},
        "payload":{"output":{"sentence":{"sentence_id":sequence,
            "sentence_end":true,"begin_time":100 * sequence,"end_time":100 * sequence + 90,"text":text}}}
    }).to_string().into())).await.unwrap();
}

#[test]
fn finish_speech_keeps_websocket_tail_and_server_failure_after_disconnect() {
    let (_root, mut runtime) = SpeechTestRoot::open("cloud-tail");
    let server = attach_cloud_stream(&mut runtime, |mut ws, id| async move {
        send_final(&mut ws, &id, 1, "first tail").await;
        send_final(&mut ws, &id, 2, "second tail").await;
        ws.send(Message::Text(
            json!({"header":{"task_id":id,"event":"task-failed","error_code":"ServerTailFailure"}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    });
    server.join().unwrap();

    // A closed audio channel proves the socket task stopped receiving, without consuming any results.
    let SpeechBackend::CloudLive {
        stream: Some(stream),
        ..
    } = &runtime.captures.sessions[RECORD].backend
    else {
        panic!("expected cloud stream");
    };
    wait_for(|| {
        stream
            .push_audio(vec![0; 2])
            .is_err_and(|e| e.contains("连接已结束"))
    });
    runtime.finish_speech(RECORD);
    wait_for(|| {
        runtime.poll_captures();
        runtime.captures.sessions[RECORD].is_terminal()
    });
    let record = runtime.workspace().record(RECORD).unwrap();
    let texts: Vec<_> = record
        .aggregate
        .spine
        .segments()
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(texts, ["first tail", "second tail"]);
    assert!(
        matches!(&record.analysis, AnalysisState::Failed { message, .. } if message.contains("ServerTailFailure")),
        "{:?}",
        record.analysis
    );
}

async fn ping_barrier(ws: &mut TestSocket) {
    ws.send(Message::Ping(vec![1, 2, 3].into())).await.unwrap();
    loop {
        if let Message::Pong(payload) = ws.next().await.unwrap().unwrap() {
            if payload.as_ref() == [1, 2, 3] {
                break;
            }
        }
    }
}

#[test]
fn cloud_store_error_does_not_drain_more_results_until_front_persists() {
    let (root, mut runtime) = SpeechTestRoot::open("cloud-backpressure");
    let (ready, received) = std::sync::mpsc::channel();
    let (more, release) = tokio::sync::oneshot::channel();
    let (done, finished) = std::sync::mpsc::channel();
    let server = attach_cloud_stream(&mut runtime, |mut ws, id| async move {
        send_final(&mut ws, &id, 1, "blocked final").await;
        ping_barrier(&mut ws).await;
        ready.send(()).unwrap();
        release.await.unwrap();
        for seq in 2..=9 {
            send_final(&mut ws, &id, seq, "queued final").await;
        }
        ping_barrier(&mut ws).await;
        done.send(()).unwrap();
    });
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    let path = root.0.join("product-workspace.json");
    let backup = root.0.join("original.json");
    std::fs::rename(&path, &backup).unwrap();
    std::fs::create_dir(&path).unwrap();
    runtime.poll_captures();
    assert!(
        runtime.drain_error.is_some(),
        "first persistence attempt must fail"
    );
    assert_eq!(runtime.captures.sessions[RECORD].results.len(), 1);

    more.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(5)).unwrap();
    server.join().unwrap();
    runtime.poll_captures();
    assert_eq!(
        runtime.captures.sessions[RECORD].results.len(),
        1,
        "must leave newer events in the bounded provider channel"
    );

    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(backup, path).unwrap();
    wait_for(|| {
        runtime.poll_captures();
        let record = runtime.workspace().record(RECORD).unwrap();
        runtime.captures.sessions[RECORD].is_terminal() && record.aggregate.spine.len() == 9
    });
}

fn seed_downloaded_operation(runtime: &mut KoeRuntime, operation: u64) {
    seed_record(runtime);
    let key = runtime
        .commit(|w| w.begin_analysis(RECORD, AnalysisStage::Transcribing))
        .unwrap();
    runtime.captures.sessions.insert(
        RECORD.into(),
        SpeechSession {
            key,
            backend: SpeechBackend::DownloadedLocal {
                operations: BTreeMap::from([(
                    operation,
                    LocalSession {
                        operation_id: operation,
                        phase: LocalPhase::Finishing,
                        draft: String::new(),
                        elapsed_ms: 0,
                        offset_ms: 0,
                        duration_ms: 15000,
                    },
                )]),
                pcm: Vec::new(),
                consumed_samples: 0,
            },
            phase: SpeechPhase::Accepting,
            source: Some(CaptureOrigin::Microphone),
            file_audio: None,
            results: VecDeque::new(),
            minutes_schedule: Default::default(),
            saved: false,
            captured_pcm_bytes: 0,
        },
    );
}

#[test]
fn downloaded_failure_never_enqueues_apple_cancel_frame() {
    let (_root, mut runtime) = SpeechTestRoot::open("downloaded-cancel");
    seed_downloaded_operation(&mut runtime, 33);
    runtime.accept_offline_speech_event(OfflineSpeechEvent::TranscriptionFailed {
        operation_id: 33,
        error: "downloaded inference failed".into(),
    });
    assert!(matches!(
        &runtime.workspace().record(RECORD).unwrap().analysis,
        AnalysisState::Failed { .. }
    ));
    assert_eq!(runtime.drain_local_asr_binary(), Vec::<u8>::new());
}

#[cfg(feature = "offline-speech")]
fn fill_downloaded_windows(runtime: &mut KoeRuntime) -> Vec<u64> {
    seed_record(runtime);
    let config = runtime.dispatch_json(
        r#"{"type":"configure_speech","engine":"downloaded","modelId":"sensevoice-small"}"#,
        NOW,
    );
    assert!(
        serde_json::from_str::<Value>(&config).unwrap()["error"].is_null(),
        "{config}"
    );
    runtime.mark_downloaded_model_ready_for_test("sensevoice-small");
    for _ in 0..4 {
        runtime
            .feed_speech(
                RECORD,
                &vec![1; 15 * 32_000],
                Some(CaptureOrigin::Microphone),
            )
            .unwrap();
    }
    let jobs: Vec<_> = runtime.captures.sessions[RECORD]
        .local_operations()
        .unwrap()
        .keys()
        .copied()
        .collect();
    assert_eq!(jobs.len(), 4);
    jobs
}

#[cfg(feature = "offline-speech")]
#[test]
fn downloaded_finish_waits_for_slot_and_persists_every_window_and_tail() {
    let (_root, mut runtime) = SpeechTestRoot::open("downloaded-tail");
    let jobs = fill_downloaded_windows(&mut runtime);
    runtime
        .feed_speech(RECORD, &vec![2; 3200], Some(CaptureOrigin::Microphone))
        .unwrap();
    runtime.capture_saved(RECORD);
    runtime.finish_speech(RECORD);
    assert!(
        runtime
            .captures
            .sessions
            .get(RECORD)
            .is_some_and(|s| s.phase == SpeechPhase::Draining),
        "stop must not discard the four occupied windows: {:?}",
        runtime.error_str()
    );

    // Worker queue admission/slot release is real. Substitute inference outputs without a model download.
    let mut released = 0;
    wait_for(|| {
        released += runtime.drain_offline_worker_slots_for_test();
        released == 4
    });
    for (index, op) in jobs.into_iter().enumerate() {
        runtime.accept_offline_speech_event(OfflineSpeechEvent::Transcribed {
            operation_id: op,
            text: format!("window {index}"),
            segments: Vec::new(),
        });
    }
    let tail = runtime.active_local_speech_jobs().remove(0).operation_id;
    wait_for(|| runtime.drain_offline_worker_slots_for_test() == 1);
    runtime.accept_offline_speech_event(OfflineSpeechEvent::Transcribed {
        operation_id: tail,
        text: "tail".into(),
        segments: Vec::new(),
    });
    assert!(!runtime.captures.sessions.contains_key(RECORD));
    let record = runtime.workspace().record(RECORD).unwrap();
    assert_eq!(record.aggregate.spine.len(), 5);
    assert_eq!(record.aggregate.spine.segments()[4].text, "tail");
    assert_eq!(record.aggregate.spine.segments()[4].start_ms, 60_000);
    assert_eq!(record.aggregate.spine.segments()[4].end_ms, 60_100);
    assert!(matches!(record.analysis, AnalysisState::Idle));
}

#[cfg(feature = "offline-speech")]
#[test]
fn downloaded_live_backlog_accepts_four_windows_then_rejects_one_more_sample() {
    let (_root, mut runtime) = SpeechTestRoot::open("downloaded-overflow");
    fill_downloaded_windows(&mut runtime);
    for _ in 0..4 {
        runtime
            .feed_speech(
                RECORD,
                &vec![1; 15 * 32_000],
                Some(CaptureOrigin::Microphone),
            )
            .unwrap();
        assert!(
            runtime.error_str().is_none(),
            "a full worker is not a full PCM backlog: {:?}",
            runtime.error_str()
        );
    }
    runtime
        .feed_speech(RECORD, &[1, 0], Some(CaptureOrigin::Microphone))
        .unwrap();
    assert!(
        matches!(&runtime.workspace().record(RECORD).unwrap().analysis,
        AnalysisState::Failed { message, .. } if message.contains("本机识别队列已满"))
    );
}
