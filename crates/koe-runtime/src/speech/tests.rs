use super::*;
use crate::command::CaptureOrigin;
use crate::KoeRuntime;
use koe_client_providers::OfflineSpeechEvent;
use koe_client_services::recording_assets;
use koe_engine::product::{AnalysisStage, AnalysisState, RecordOrigin};
use serde_json::{json, Value};
use std::path::PathBuf;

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

        runtime.speech.test_sessions_mut().insert(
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
                active_speaker: None,
                track_base_offset_ms: 0,
                queued_file_tracks: VecDeque::new(),
                track_energy: Vec::new(),
                live_dual: None,
                collected_finals: Vec::new(),
                results: VecDeque::new(),
                saved: false,
                captured_pcm_bytes: 0,
            },
        );

        runtime.cancel_cloud_captures();
        assert_eq!(
            runtime.speech.test_sessions()["rec-deferred"].phase,
            SpeechPhase::Cancelled
        );

        runtime.finish_speech("rec-deferred");
        runtime.capture_saved("rec-deferred");
        runtime.poll_captures();

        assert!(runtime.speech.test_sessions().is_empty());
        assert!(!runtime.processing.is_auto_transcribe_queued("rec-deferred"));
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
    runtime.device.test_captures_mut().push_back(audio.clone());
    runtime.process_capture_events(NOW).unwrap();
    let job = runtime.active_local_speech_jobs().remove(0);
    runtime
        .local_asr_result(job.operation_id, "keep this caption".into(), 0, 100, true)
        .unwrap();

    runtime.device.test_captures_mut().push_back(CaptureEvent::Finished {
        file_id: 44,
        saved: false,
    });
    runtime.process_capture_events(NOW).unwrap();
    runtime.request_quit();
    assert_eq!(serde_json::to_value(runtime.lifecycle_dto()).unwrap()["quitPhase"], "draining");
    runtime.local_asr_finished(job.operation_id);
    assert_eq!(runtime.quit_blocker_codes(), Vec::<&str>::new());
    assert_eq!(serde_json::to_value(runtime.lifecycle_dto()).unwrap()["quitPhase"], "ready");

    runtime.dispatch_json(r#"{"type":"cancel_quit"}"#, NOW);
    let record = runtime.record(&job.record_id).unwrap();
    let segment = record.aggregate.spine.first().unwrap();
    let segment_id = segment.id.to_string();
    runtime
        .edit_segment_text(&job.record_id, &segment_id, "edited caption")
        .unwrap();
    runtime.device.test_captures_mut().push_back(audio);
    runtime.process_capture_events(NOW + 1).unwrap();
    let next = runtime.active_local_speech_jobs().remove(0);
    assert_ne!(next.record_id, job.record_id);
}

type TestSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;
use futures_util::{SinkExt, StreamExt};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

fn wait_for(ready: impl FnMut() -> bool) {
    wait_for_with_timeout(Duration::from_secs(5), ready);
}

fn wait_for_with_timeout(timeout: Duration, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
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
    runtime.speech.test_sessions_mut().insert(
        RECORD.into(),
        SpeechSession {
            key,
            backend: SpeechBackend::CloudLive {
                stream: Some(stream),
                live_draft: String::new(),
                peer_stream: None,
                peer_draft: String::new(),
                peer_started: false,
                primary_finished: false,
                peer_finished: true,
                primary_base_offset_ms: None,
                peer_base_offset_ms: None,
            },
            phase: SpeechPhase::Accepting,
            source: Some(CaptureOrigin::Microphone),
            file_audio: None,
            active_speaker: None,
            track_base_offset_ms: 0,
            queued_file_tracks: VecDeque::new(),
            track_energy: Vec::new(),
            live_dual: None,
            collected_finals: Vec::new(),
            results: VecDeque::new(),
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
    } = &runtime.speech.test_sessions()[RECORD].backend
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
        runtime.speech.test_sessions()[RECORD].is_terminal()
    });
    let record = runtime.record(RECORD).unwrap();
    let texts: Vec<_> = record
        .aggregate
        .spine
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

#[test]
fn cloud_live_dual_lane_peer_failure_degrades_cleanly_without_killing_primary_mic() {
    let (_root, mut runtime) = SpeechTestRoot::open("cloud-dual-peer-fail");
    seed_record(&mut runtime);

    let primary_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    primary_listener.set_nonblocking(true).unwrap();
    let primary_endpoint = format!("ws://{}", primary_listener.local_addr().unwrap());

    let peer_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    peer_listener.set_nonblocking(true).unwrap();
    let peer_endpoint = format!("ws://{}", peer_listener.local_addr().unwrap());

    let primary_stream = LiveTranscription::start(ProviderConfig::new(
        primary_endpoint,
        DEFAULT_ASR_MODEL.into(),
        "fixture".into(),
    ))
    .unwrap();
    let peer_stream = LiveTranscription::start(ProviderConfig::new(
        peer_endpoint,
        DEFAULT_ASR_MODEL.into(),
        "fixture".into(),
    ))
    .unwrap();

    let key = runtime
        .commit(|w| w.begin_analysis(RECORD, AnalysisStage::Transcribing))
        .unwrap();
    runtime.speech.test_sessions_mut().insert(
        RECORD.into(),
        SpeechSession {
            key,
            backend: SpeechBackend::CloudLive {
                stream: Some(primary_stream),
                live_draft: String::new(),
                peer_stream: Some(peer_stream),
                peer_draft: String::new(),
                peer_started: true,
                primary_finished: false,
                peer_finished: false,
                primary_base_offset_ms: Some(0),
                peer_base_offset_ms: Some(0),
            },
            phase: SpeechPhase::Accepting,
            source: Some(CaptureOrigin::Microphone),
            file_audio: None,
            active_speaker: Some(MIC_SPEAKER_LABEL.into()),
            track_base_offset_ms: 0,
            queued_file_tracks: VecDeque::new(),
            track_energy: Vec::new(),
            live_dual: Some(LiveDualLaneBleed::new()),
            collected_finals: Vec::new(),
            results: VecDeque::new(),
            saved: false,
            captured_pcm_bytes: 0,
        },
    );

    let (tx_continue, rx_continue) = std::sync::mpsc::channel::<()>();
    let primary_server = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let listener = tokio::net::TcpListener::from_std(primary_listener).unwrap();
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
                    send_final(&mut ws, &id, 1, "第一句麦克风发言").await;
                    let _ = rx_continue.recv();
                    send_final(&mut ws, &id, 2, "第二句麦克风发言").await;
                    while let Some(Ok(msg)) = ws.next().await {
                        if let Message::Text(text) = msg {
                            if text.contains("finish-task") {
                                break;
                            }
                        }
                    }
                    ws.send(Message::Text(
                        json!({"header":{"task_id":id,"event":"task-finished"}})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
                })
                .await
                .unwrap();
            });
    });

    let peer_server = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let listener = tokio::net::TcpListener::from_std(peer_listener).unwrap();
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
                    ws.send(Message::Text(
                        json!({"header":{"task_id":id,"event":"task-failed","error_code":"PeerSocketError"}})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
                })
                .await
                .unwrap();
            });
    });

    peer_server.join().unwrap();
    wait_for(|| {
        runtime.poll_captures();
        runtime
            .record(RECORD)
            .is_some_and(|r| !r.aggregate.spine.is_empty())
    });
    wait_for(|| {
        runtime.poll_captures();
        match &runtime.speech.test_sessions()[RECORD].backend {
            SpeechBackend::CloudLive {
                peer_stream,
                peer_finished,
                ..
            } => peer_stream.is_none() && *peer_finished,
            _ => false,
        }
    });
    assert!(
        !runtime.speech.test_sessions()[RECORD].is_terminal(),
        "peer system failure must NOT terminate healthy primary mic session"
    );
    let _ = tx_continue.send(());
    wait_for(|| {
        runtime.poll_captures();
        runtime
            .record(RECORD)
            .is_some_and(|r| r.aggregate.spine.len() >= 2)
    });
    runtime.finish_speech(RECORD);
    wait_for(|| {
        runtime.poll_captures();
        runtime.speech.test_sessions()[RECORD].is_terminal()
    });
    primary_server.join().unwrap();

    let record = runtime.record(RECORD).unwrap();
    let got: Vec<_> = record
        .aggregate
        .spine
        .iter()
        .map(|s| (s.speaker.as_deref().unwrap_or(""), s.text.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![("我", "第一句麦克风发言"), ("我", "第二句麦克风发言")]
    );
    assert!(
        matches!(record.analysis, AnalysisState::Idle),
        "expected Idle after healthy primary completion, got: {:?}",
        record.analysis
    );
}

#[test]
fn apple_local_dual_lane_peer_failure_degrades_cleanly_without_killing_primary_mic() {
    let (_root, mut runtime) = SpeechTestRoot::open("apple-dual-peer-fail");
    runtime.dispatch_json(
        r#"{"type":"configure_speech","engine":"apple_speech"}"#,
        NOW,
    );
    runtime
        .local_asr_readiness(Readiness::Ready, String::new())
        .unwrap();
    seed_record(&mut runtime);

    let mic_pcm: Vec<u8> = vec![3000i16; 4000]
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect();
    let sys_pcm: Vec<u8> = vec![2000i16; 4000]
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect();

    runtime
        .feed_dual_lane_speech(RECORD, "system", 0, &sys_pcm, Some(CaptureOrigin::Microphone))
        .unwrap();
    let sys_op = runtime.active_local_speech_jobs().remove(0).operation_id;
    runtime.local_asr_failed(sys_op, "peer failed".into());
    runtime.poll_captures();
    assert!(
        !runtime.speech.test_sessions()[RECORD].is_terminal(),
        "peer local ASR failure must not terminate dual-lane session"
    );

    runtime
        .feed_dual_lane_speech(
            RECORD,
            "microphone",
            250,
            &mic_pcm,
            Some(CaptureOrigin::Microphone),
        )
        .unwrap();
    let mic_op = runtime.active_local_speech_jobs().remove(0).operation_id;
    runtime
        .local_asr_result(mic_op, "主麦克风继续正常识别".into(), 50, 200, true)
        .unwrap();
    runtime.finish_speech(RECORD);
    runtime.local_asr_finished(mic_op);
    runtime.poll_captures();

    let rec = runtime.record(RECORD).unwrap();
    let seg = rec.aggregate.spine.first().expect("primary segment");
    assert_eq!(seg.speaker.as_deref(), Some("我"));
    assert_eq!(seg.text, "主麦克风继续正常识别");
    assert_eq!((seg.start_ms, seg.end_ms), (300, 450));
    assert!(matches!(rec.analysis, AnalysisState::Idle));
}

#[test]
fn finish_speech_cloud_live_drains_cleanly_when_primary_finished_and_peer_finish_errors() {
    let (_root, mut runtime) = SpeechTestRoot::open("cloud-dual-primary-done-peer-err");
    seed_record(&mut runtime);

    let primary_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    primary_listener.set_nonblocking(true).unwrap();
    let primary_endpoint = format!("ws://{}", primary_listener.local_addr().unwrap());

    let peer_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    peer_listener.set_nonblocking(true).unwrap();
    let peer_endpoint = format!("ws://{}", peer_listener.local_addr().unwrap());

    let primary_stream = LiveTranscription::start(ProviderConfig::new(
        primary_endpoint,
        DEFAULT_ASR_MODEL.into(),
        "fixture".into(),
    ))
    .unwrap();
    let peer_stream = LiveTranscription::start(ProviderConfig::new(
        peer_endpoint,
        DEFAULT_ASR_MODEL.into(),
        "fixture".into(),
    ))
    .unwrap();

    let key = runtime
        .commit(|w| w.begin_analysis(RECORD, AnalysisStage::Transcribing))
        .unwrap();
    runtime.speech.test_sessions_mut().insert(
        RECORD.into(),
        SpeechSession {
            key,
            backend: SpeechBackend::CloudLive {
                stream: Some(primary_stream),
                live_draft: String::new(),
                peer_stream: Some(peer_stream),
                peer_draft: String::new(),
                peer_started: true,
                primary_finished: false,
                peer_finished: false,
                primary_base_offset_ms: Some(0),
                peer_base_offset_ms: Some(0),
            },
            phase: SpeechPhase::Accepting,
            source: Some(CaptureOrigin::Microphone),
            file_audio: None,
            active_speaker: Some(MIC_SPEAKER_LABEL.into()),
            track_base_offset_ms: 0,
            queued_file_tracks: VecDeque::new(),
            track_energy: Vec::new(),
            live_dual: Some(LiveDualLaneBleed::new()),
            collected_finals: Vec::new(),
            results: VecDeque::new(),
            saved: false,
            captured_pcm_bytes: 0,
        },
    );

    let primary_server = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let listener = tokio::net::TcpListener::from_std(primary_listener).unwrap();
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
                    send_final(&mut ws, &id, 1, "主轨先完成").await;
                    while let Some(Ok(msg)) = ws.next().await {
                        if let Message::Text(text) = msg {
                            if text.contains("finish-task") {
                                break;
                            }
                        }
                    }
                    ws.send(Message::Text(
                        json!({"header":{"task_id":id,"event":"task-finished"}})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
                })
                .await
                .unwrap();
            });
    });

    let (tx_drop_peer, rx_drop_peer) = std::sync::mpsc::channel::<()>();
    let peer_server = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let listener = tokio::net::TcpListener::from_std(peer_listener).unwrap();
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
                    let _ = rx_drop_peer.recv();
                    let _ = ws.close(None).await;
                })
                .await
                .unwrap();
            });
    });

    wait_for(|| {
        runtime.poll_captures();
        runtime
            .record(RECORD)
            .is_some_and(|r| !r.aggregate.spine.is_empty())
    });
    if let SpeechBackend::CloudLive {
        stream: Some(primary),
        ..
    } = &runtime.speech.test_sessions()[RECORD].backend
    {
        primary.finish().unwrap();
    }
    primary_server.join().unwrap();
    wait_for(|| {
        runtime.poll_captures();
        matches!(
            &runtime.speech.test_sessions()[RECORD].backend,
            SpeechBackend::CloudLive {
                primary_finished: true,
                peer_finished: false,
                ..
            }
        )
    });
    let _ = tx_drop_peer.send(());
    peer_server.join().unwrap();
    if let SpeechBackend::CloudLive {
        peer_stream: Some(peer),
        ..
    } = &runtime.speech.test_sessions()[RECORD].backend
    {
        wait_for(|| peer.has_pending_events());
    }

    runtime.finish_speech(RECORD);
    assert!(
        !runtime.speech.test_sessions()[RECORD].has_inflight_work(),
        "session must have no inflight work once primary finished and peer finish errored"
    );
    wait_for(|| {
        runtime.poll_captures();
        runtime.speech.test_sessions()[RECORD].is_terminal()
    });

    let rec = runtime.record(RECORD).unwrap();
    let seg = rec.aggregate.spine.first().expect("primary segment preserved");
    assert_eq!(seg.speaker.as_deref(), Some("我"));
    assert_eq!(seg.text, "主轨先完成");
    assert!(
        matches!(rec.analysis, AnalysisState::Idle),
        "expected Idle after clean drain, got: {:?}",
        rec.analysis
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

fn block_speech_store(
    _root: &SpeechTestRoot,
) -> koe_client_base::fault_injection::FsFaultGuard {
    koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "simulated blocked speech store",
    )
}

#[test]
fn cloud_interim_flood_does_not_starve_finals_while_store_is_blocked() {
    let (root, mut runtime) = SpeechTestRoot::open("cloud-backpressure");
    let (ready, received) = std::sync::mpsc::channel();
    let (more, release) = tokio::sync::oneshot::channel();
    let (done, finished) = std::sync::mpsc::channel();
    let server = attach_cloud_stream(&mut runtime, |mut ws, id| async move {
        send_final(&mut ws, &id, 1, "blocked final").await;
        ping_barrier(&mut ws).await;
        ready.send(()).unwrap();
        release.await.unwrap();
        let interim = Message::Text(
            json!({
                "header":{"task_id":id,"event":"result-generated"},
                "payload":{"output":{"sentence":{"sentence_id":1000,"sentence_end":false,
                    "begin_time":0,"end_time":10,"text":"replaceable draft"}}}
            })
            .to_string()
            .into(),
        );
        for seq in 2..=100 {
            for _ in 0..8 {
                ws.send(interim.clone()).await.unwrap();
            }
            send_final(&mut ws, &id, seq, &format!("final {seq}")).await;
        }
        ping_barrier(&mut ws).await;
        done.send(()).unwrap();
    });
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    let block = block_speech_store(&root);
    runtime.poll_captures();
    assert!(
        runtime.drain_error.is_some(),
        "first persistence attempt must fail"
    );
    assert_eq!(runtime.speech.test_sessions()[RECORD].results.len(), 1);

    more.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        runtime.poll_captures();
        assert!(runtime.speech.test_sessions()[RECORD].results.len() <= 64);
        if finished.try_recv().is_ok() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "interim flood blocked the wire before all 100 finals arrived"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    server.join().unwrap();

    drop(block);
    // This recovery performs 100 real workspace commits, including fsyncs under suite load.
    wait_for_with_timeout(Duration::from_secs(25), || {
        runtime.poll_captures();
        runtime.speech.test_sessions()[RECORD].is_terminal()
    });
    let record = runtime.record(RECORD).unwrap();
    assert_eq!(record.aggregate.spine.len(), 100);
    for (index, segment) in record.aggregate.spine.iter().skip(1).enumerate() {
        assert_eq!(segment.text, format!("final {}", index + 2));
    }
}

fn seed_downloaded_operation(runtime: &mut KoeRuntime, operation: u64) {
    seed_record(runtime);
    let key = runtime
        .commit(|w| w.begin_analysis(RECORD, AnalysisStage::Transcribing))
        .unwrap();
    runtime.speech.test_sessions_mut().insert(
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
                        speaker: None,
                    },
                )]),
                pcm: Vec::new(),
                consumed_samples: 0,
                peer_pcm: Vec::new(),
                peer_consumed_samples: 0,
                primary_offset_initialized: false,
                peer_offset_initialized: false,
                peer_disabled: false,
            },
            phase: SpeechPhase::Accepting,
            source: Some(CaptureOrigin::Microphone),
            file_audio: None,
            active_speaker: None,
            track_base_offset_ms: 0,
            queued_file_tracks: VecDeque::new(),
            track_energy: Vec::new(),
            live_dual: None,
            collected_finals: Vec::new(),
            results: VecDeque::new(),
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
        &runtime.record(RECORD).unwrap().analysis,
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
    let jobs: Vec<_> = runtime.speech.test_sessions()[RECORD]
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
            .speech
            .test_sessions()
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
    assert!(!runtime.speech.test_sessions().contains_key(RECORD));
    let record = runtime.record(RECORD).unwrap();
    assert_eq!(record.aggregate.spine.len(), 5);
    assert_eq!(record.aggregate.spine.last().unwrap().text, "tail");
    assert_eq!(record.aggregate.spine.last().unwrap().start_ms, 60_000);
    assert_eq!(record.aggregate.spine.last().unwrap().end_ms, 60_100);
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
        matches!(&runtime.record(RECORD).unwrap().analysis,
        AnalysisState::Failed { message, .. } if message.contains("本机识别队列已满"))
    );
}

fn start_empty_bean_speech(
    runtime: &mut KoeRuntime,
    file_id: u32,
    pcm_bytes: usize,
) -> (String, u64) {
    use koe_engine::session::CaptureEvent;

    runtime.configure_speech("apple_speech", None).unwrap();
    runtime
        .local_asr_readiness(Readiness::Ready, String::new())
        .unwrap();
    runtime.device.test_captures_mut().push_back(CaptureEvent::Audio {
        file_id,
        pcm16: vec![1; pcm_bytes],
    });
    runtime.process_capture_events(NOW).unwrap();
    let id = runtime.capture.test_active_captures()[&file_id].clone();
    let operation = runtime.active_local_speech_jobs().remove(0).operation_id;
    (id, operation)
}

#[test]
fn local_stop_completes_after_persisting_a_previously_blocked_final() {
    let (root, mut runtime) = SpeechTestRoot::open("stop-stalled-final");
    runtime.configure_speech("apple_speech", None).unwrap();
    runtime
        .local_asr_readiness(Readiness::Ready, String::new())
        .unwrap();
    seed_record(&mut runtime);
    runtime
        .feed_speech(
            RECORD,
            &vec![1; 15 * 32_000],
            Some(CaptureOrigin::Microphone),
        )
        .unwrap();
    let op = runtime.active_local_speech_jobs().remove(0).operation_id;
    let block = block_speech_store(&root);
    runtime
        .local_asr_result(op, "final awaiting storage".into(), 0, 100, true)
        .unwrap();
    runtime.local_asr_finished(op);
    assert!(runtime.drain_error.is_some());
    runtime.finish_speech(RECORD);
    runtime.capture_saved(RECORD);
    runtime.request_quit();

    drop(block);
    runtime.poll_timers(0, NOW + 1);
    let record = runtime.record(RECORD).unwrap();
    assert_eq!(
        record.aggregate.spine.first().unwrap().text,
        "final awaiting storage"
    );
    assert_eq!(runtime.quit_blocker_codes(), Vec::<&str>::new());
    assert_eq!(serde_json::to_value(runtime.lifecycle_dto()).unwrap()["quitPhase"], "ready");
}

#[cfg(feature = "offline-speech")]
#[test]
fn exited_downloaded_worker_releases_inflight_and_waiting_drainers() {
    let (_root, mut runtime) = SpeechTestRoot::open("downloaded-worker-exit");
    fill_downloaded_windows(&mut runtime);
    runtime
        .feed_speech(RECORD, &[1, 0], Some(CaptureOrigin::Microphone))
        .unwrap();
    runtime.capture_saved(RECORD);
    runtime.finish_speech(RECORD);
    let waiting = "waiting-session";
    runtime
        .commit(|w| {
            w.insert_record(
                waiting.into(),
                "Waiting".into(),
                RecordOrigin::Microphone,
                0,
                NOW,
                100,
            )
        })
        .unwrap();
    runtime
        .feed_speech(waiting, &[1, 0], Some(CaptureOrigin::Microphone))
        .unwrap();
    runtime.capture_saved(waiting);
    runtime.finish_speech(waiting);
    // Keep four runtime operations outstanding while shutting down the actual worker thread.
    let mut discarded = 0;
    wait_for(|| {
        discarded += runtime.drain_offline_worker_slots_for_test();
        discarded == 4
    });
    runtime.request_quit();
    assert!(runtime.quit_blocker_codes().contains(&"pending_captures"));
    let worker = runtime.speech.worker.as_ref().unwrap();
    worker.request_stop();
    wait_for(|| !worker.is_alive());
    runtime.poll_timers(0, NOW);
    assert_eq!(runtime.quit_blocker_codes(), Vec::<&str>::new());
    for id in [RECORD, waiting] {
        assert!(matches!(&runtime.record(id).unwrap().analysis,
            AnalysisState::Failed { message, .. } if message.contains("工作线程已停止")));
    }
}

#[cfg(feature = "offline-speech")]
#[test]
fn downloaded_runtime_rejects_pcm_over_budget_across_two_recordings() {
    let (_root, mut runtime) = SpeechTestRoot::open("downloaded-global-limit");
    fill_downloaded_windows(&mut runtime);
    let window = vec![1; 15 * 32_000];
    for _ in 0..4 {
        runtime
            .feed_speech(RECORD, &window, Some(CaptureOrigin::Microphone))
            .unwrap();
    }
    let next = "second-recording";
    runtime
        .commit(|w| {
            w.insert_record(
                next.into(),
                "Second".into(),
                RecordOrigin::Microphone,
                0,
                NOW,
                100,
            )
        })
        .unwrap();
    runtime
        .feed_speech(next, &[1, 0], Some(CaptureOrigin::Microphone))
        .unwrap();
    assert!(
        matches!(&runtime.record(next).unwrap().analysis,
        AnalysisState::Failed { message, .. } if message.contains("本机识别队列已满"))
    );
    assert!(
        runtime.speech.test_sessions()[RECORD]
            .local_operations()
            .unwrap()
            .len()
            == 4
    );
}

#[test]
fn unsaved_bean_empty_record_is_removed_after_async_speech_completion() {
    use koe_engine::session::CaptureEvent;

    let (_root, mut runtime) = SpeechTestRoot::open("bean-empty-after-drain");
    let (id, op) = start_empty_bean_speech(&mut runtime, 45, 3200);
    runtime.device.test_captures_mut().push_back(CaptureEvent::Finished {
        file_id: 45,
        saved: false,
    });
    runtime.process_capture_events(NOW).unwrap();
    assert!(
        runtime.record(&id).is_some(),
        "speech is still draining"
    );
    runtime.local_asr_finished(op);
    runtime.poll_timers(0, NOW + 1);
    assert!(
        runtime.record(&id).is_none(),
        "assetless empty Bean record leaked after speech drained"
    );
    assert!(
        !runtime.store_state().is_bean_file_purged(45),
        "placeholder cleanup must not hide a future device file"
    );
}

#[test]
fn unsaved_bean_record_survives_while_its_catalog_response_is_pending() {
    use koe_engine::session::CaptureEvent;

    let (_root, mut runtime) = SpeechTestRoot::open("bean-pending-catalog");
    runtime.device.test_set_connection(Some("fixture".into()));
    runtime.device.test_session_mut().set_session_key([0x42; 32]);
    assert!(runtime.device.test_is_connected());
    let (id, op) = start_empty_bean_speech(&mut runtime, 46, 3200);
    runtime.device.test_session_mut().request_full_catalog();
    runtime.device.test_captures_mut().push_back(CaptureEvent::Finished {
        file_id: 46,
        saved: false,
    });
    runtime.process_capture_events(NOW).unwrap();
    runtime.local_asr_finished(op);
    runtime.poll_timers(0, NOW + 1);
    assert!(
        runtime.record(&id).is_some(),
        "catalog may still provide salvageable audio"
    );
    assert!(
        runtime.speech.test_sessions().contains_key(&id),
        "keep the existing speech binding while catalog is pending"
    );
}

#[cfg(feature = "offline-speech")]
#[test]
fn slow_live_downloaded_worker_keeps_its_model_and_finishes_after_twenty_seconds() {
    let (_root, mut runtime) = SpeechTestRoot::open("downloaded-slow-inference");
    let ops = fill_downloaded_windows(&mut runtime);
    runtime.capture_saved(RECORD);
    runtime.finish_speech(RECORD);

    // Hold the outcomes at the adapter boundary while the real worker thread stays alive.
    let mut released = 0;
    wait_for(|| {
        released += runtime.drain_offline_worker_slots_for_test();
        released == 4
    });
    assert!(runtime
        .speech
        .worker
        .as_ref()
        .is_some_and(OfflineSpeechWorker::is_alive));
    runtime.request_quit();
    runtime.poll_timers(20_000, NOW + 20);
    assert_eq!(
        serde_json::to_value(runtime.lifecycle_dto()).unwrap()["quitPhase"],
        "draining",
        "{:?}",
        runtime.error_str()
    );
    assert!(runtime.speech_ready(&SpeechEngine::Downloaded("sensevoice-small".into())));

    for (index, operation_id) in ops.into_iter().enumerate() {
        runtime.accept_offline_speech_event(OfflineSpeechEvent::Transcribed {
            operation_id,
            text: format!("slow result {index}"),
            segments: Vec::new(),
        });
    }
    assert_eq!(serde_json::to_value(runtime.lifecycle_dto()).unwrap()["quitPhase"], "ready");
    let record = runtime.record(RECORD).unwrap();
    assert_eq!(record.aggregate.spine.len(), 4);
    assert_eq!(record.aggregate.spine.last().unwrap().text, "slow result 3");
    assert!(matches!(record.analysis, AnalysisState::Idle));
}

#[test]
fn speech_store_uncertain_failure_marks_processing_reopen_required() {
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};

    for test_ensure_session in [false, true] {
        let (_root, mut runtime) = SpeechTestRoot::open(if test_ensure_session {
            "store-dir-sync-ensure-session"
        } else {
            "store-dir-sync-configure-speech"
        });
        let configured: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "apiKey": "test-qwen-key",
                "deepseekApiKey": "test-ds-key",
                "model": "deepseek-chat",
                "asrEndpoint": "https://dashscope.aliyuncs.com/api-ws/v1/inference",
                "chatEndpoint": "https://api.deepseek.com/chat/completions"
            })
            .to_string(),
            NOW,
        ))
        .unwrap();
        assert!(configured["error"].is_null(), "{configured}");
        assert_eq!(configured["provider"]["configured"], true);
        assert_eq!(configured["provider"]["asrConfigured"], true);
        assert_eq!(configured["provider"]["credentialState"], "ready");

        if test_ensure_session {
            runtime.configure_speech("apple_speech", None).unwrap();
            runtime
                .local_asr_readiness(Readiness::Ready, String::new())
                .unwrap();
            seed_record(&mut runtime);
            let _fault =
                arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "injected speech store dir sync");
            let err = runtime.start_file_speech(RECORD, vec![1; 320]).unwrap_err();
            assert!(err.contains("无法确认保存结果"), "{err}");
        } else {
            let _fault =
                arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "injected speech store dir sync");
            let failed: Value = serde_json::from_str(
                &runtime.dispatch_json(r#"{"type":"configure_speech","engine":"cloud"}"#, NOW),
            )
            .unwrap();
            assert!(
                failed["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("无法确认保存结果")),
                "{failed}"
            );
        }

        assert!(runtime.store.requires_reopen());
        let snap = runtime.snapshot(NOW);
        assert_eq!(snap["provider"]["configured"], false, "{snap}");
        assert_eq!(snap["provider"]["asrConfigured"], false, "{snap}");
        assert_eq!(snap["provider"]["qwenConfigured"], false, "{snap}");
        assert_eq!(snap["provider"]["deepseekConfigured"], false, "{snap}");
        assert_eq!(snap["provider"]["credentialState"], "reopen_required", "{snap}");
        assert_eq!(
            snap["provider"]["deepseekCredentialState"],
            "reopen_required",
            "{snap}"
        );
    }
}

#[cfg(feature = "offline-speech")]
#[test]
fn offline_residency_rollback_parity() {
    // Set the flag in an isolated test process, never in the parallel test runner.
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "speech::tests::offline_residency_engine_switch_preserves_download_and_admits_next_window",
        ])
        .env("KOE_NO_OFFLINE_ASR_IDLE_UNLOAD", "1")
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(feature = "offline-speech")]
#[test]
fn offline_residency_engine_switch_preserves_download_and_admits_next_window() {
    let rollback = std::env::var("KOE_NO_OFFLINE_ASR_IDLE_UNLOAD").as_deref() == Ok("1");
    for target in ["cloud", "apple_speech"] {
        let (_root, mut runtime) = SpeechTestRoot::open("offline-switch");
        let id = "sensevoice-small";
        runtime
            .configure_speech("downloaded", Some(id.into()))
            .unwrap();
        runtime.speech.ensure_worker().unwrap();
        runtime.mark_downloaded_model_ready_for_test(id);
        for _ in 0..2 {
            runtime.configure_speech(target, None).unwrap();
            let model = &runtime.speech.models[id];
            assert_eq!(model.state, if rollback { "ready" } else { "downloaded" });
            assert_eq!(model.bytes, 1);
            assert_eq!(runtime.speech.loaded_model_id.is_some(), rollback);

            runtime
                .configure_speech("downloaded", Some(id.into()))
                .unwrap();
            assert!(runtime.speech.preparation.is_none());
            assert!(runtime.can_admit_local_file_speech(&SpeechEngine::Downloaded(id.into())));
        }
        seed_record(&mut runtime);
        let window = vec![1; 15 * 32_000];
        for count in 1..=4 {
            runtime
                .feed_speech(RECORD, &window, Some(CaptureOrigin::Microphone))
                .unwrap();
            assert_eq!(runtime.speech.tracked_downloaded_operation_count(), count);
        }
    }
}

#[cfg(feature = "offline-speech")]
#[test]
fn offline_residency_switch_keeps_active_transcription() {
    let (_root, mut runtime) = SpeechTestRoot::open("offline-switch-busy");
    let id = "sensevoice-small";
    runtime
        .configure_speech("downloaded", Some(id.into()))
        .unwrap();
    runtime.speech.ensure_worker().unwrap();
    runtime.mark_downloaded_model_ready_for_test(id);
    seed_downloaded_operation(&mut runtime, 7);
    runtime.configure_speech("cloud", None).unwrap();
    assert_eq!(runtime.speech.loaded_model_id.as_deref(), Some(id));
    assert_eq!(runtime.speech.models[id].state, "ready");
}

#[cfg(feature = "offline-speech")]
#[test]
fn offline_residency_idle_and_reload_keep_disk_state_and_ignore_stale_events() {
    let (_root, mut runtime) = SpeechTestRoot::open("offline-idle");
    let id = "sensevoice-small";
    runtime.mark_downloaded_model_ready_for_test(id);
    runtime.speech.update_residency(id.into(), false);
    assert!(runtime.speech.loaded_model_id.is_none());
    assert_eq!(runtime.speech.models[id].state, "downloaded");
    assert_eq!(runtime.speech.models[id].bytes, 1);
    assert!(runtime.speech_ready(&SpeechEngine::Downloaded(id.into())));

    runtime.speech.update_residency(id.into(), true);
    runtime.speech.update_residency("qwen3-asr-0.6b".into(), false);
    assert_eq!(runtime.speech.loaded_model_id.as_deref(), Some(id));
    assert_eq!(runtime.speech.models[id].state, "ready");
    runtime.cancel_speech_model();
    runtime.speech.update_residency(id.into(), true);
    assert!(!runtime.speech_ready(&SpeechEngine::Downloaded(id.into())));
}
