use crate::{drive_mcp_tool_blocking, KoeRuntime, RecordQuery};
use koe_engine::product::{AnalysisStage, AnalysisState, RecordOrigin, SpeechEngine};
use koe_engine::session::CaptureEvent;
use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

const NOW: u64 = 1_800_000_000;
struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-audio-policy-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn dispatch(runtime: &mut KoeRuntime, value: Value) -> Value {
    serde_json::from_str(&runtime.dispatch_json(&value.to_string(), NOW)).unwrap()
}
fn policy(runtime: &mut KoeRuntime, value: &str) -> Value {
    dispatch(
        runtime,
        json!({"type":"set_meeting_audio_policy", "policy":value}),
    )
}
fn setup() -> (Sandbox, KoeRuntime, TcpListener) {
    let dir = Sandbox::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let result = dispatch(
        &mut runtime,
        json!({"type":"configure_provider","apiKey":"policy-fixture","model":"fixture","asrEndpoint":format!("ws://{}", listener.local_addr().unwrap())}),
    );
    assert!(result["error"].is_null());
    dispatch(
        &mut runtime,
        json!({"type":"configure_speech","engine":"cloud"}),
    );
    policy(&mut runtime, "cloud_allowed");
    (dir, runtime, listener)
}
fn imported(runtime: &mut KoeRuntime, root: &Path) -> String {
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(640, 16000).to_vec();
    wav.extend(vec![0; 640]);
    let path = root.join("meeting.wav");
    fs::write(&path, wav).unwrap();
    dispatch(runtime, json!({"type":"import_file","path":path}))["selectedRecordId"]
        .as_str()
        .unwrap()
        .into()
}
fn assert_no_connection(listener: &TcpListener) {
    assert_eq!(
        listener
            .accept()
            .expect_err("meeting audio request escaped local-only")
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn file_upload_is_blocked(automatic: bool) {
    let (dir, mut runtime, listener) = setup();
    policy(&mut runtime, "local_only");
    let id = imported(&mut runtime, &dir.0);
    if automatic {
        runtime.processing.test_auto_transcribe_insert(id.clone());
        runtime.drive_analysis_queue();
    } else {
        dispatch(&mut runtime, json!({"type":"transcribe","recordId":id}));
    }
    thread::sleep(Duration::from_millis(80));
    let state = runtime.snapshot(NOW);
    drop(runtime);
    assert_no_connection(&listener);
    assert!(state["error"].as_str().unwrap().contains("音频只留本机"));
}

#[test]
fn android_local_only_explains_cloud_consent_without_offering_apple() {
    let (dir, mut runtime, listener) = setup();
    let metadata = dispatch(
        &mut runtime,
        json!({"type":"sync_app_metadata","version":"2.9.0","build":"101","platform":"android"}),
    );
    assert_eq!(metadata["platform"]["id"], "android");
    policy(&mut runtime, "local_only");
    let id = imported(&mut runtime, &dir.0);
    runtime.processing.test_auto_transcribe_insert(id);
    runtime.drive_analysis_queue();
    let state = runtime.snapshot(NOW);
    let error = state["error"].as_str().unwrap();
    assert!(!error.contains("Apple"), "{error}");
    assert!(error.contains("音频只留本机"));
    assert!(error.contains("语音识别"));
    assert!(error.contains("允许将录音音频上传到云端"));
    assert_no_connection(&listener);
}

#[test]
fn local_only_blocks_manual_file_upload() {
    file_upload_is_blocked(false);
}

#[test]
fn local_only_blocks_automatic_file_upload() {
    file_upload_is_blocked(true);
}

#[test]
fn local_only_blocks_live_audio_and_keeps_capture() {
    let (_dir, mut runtime, listener) = setup();
    policy(&mut runtime, "local_only");
    runtime.device.test_captures_mut().extend([
        CaptureEvent::Started { file_id: 90 },
        CaptureEvent::Audio {
            file_id: 90,
            pcm16: vec![0; 640],
        },
    ]);
    runtime.process_capture_events(NOW).unwrap();
    thread::sleep(Duration::from_millis(80));
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    drop(runtime);
    assert_no_connection(&listener);
}

#[test]
fn policy_survives_restart_and_provider_edits() {
    let (dir, mut runtime, _listener) = setup();
    policy(&mut runtime, "local_only");
    dispatch(
        &mut runtime,
        json!({"type":"configure_provider","model":"different"}),
    );
    drop(runtime);
    let runtime = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(
        runtime.snapshot(NOW)["provider"]["meetingAudioPolicy"],
        "local_only"
    );
    assert_eq!(runtime.snapshot(NOW)["provider"]["model"], "different");
}

#[test]
fn switching_policy_discards_queued_uploads_without_resuming_them() {
    let (dir, mut runtime, listener) = setup();
    let id = imported(&mut runtime, &dir.0);
    runtime.processing.test_auto_transcribe_insert(id);
    policy(&mut runtime, "local_only");
    policy(&mut runtime, "cloud_allowed");
    runtime.drive_analysis_queue();
    thread::sleep(Duration::from_millis(80));
    drop(runtime);
    assert_no_connection(&listener);
}

#[test]
fn revoked_attempt_cannot_write_late_results_after_policy_is_restored() {
    let (dir, mut runtime, _listener) = setup();
    let id = imported(&mut runtime, &dir.0);
    let key = runtime
        .store
        .transact(|w| w.begin_analysis(&id, AnalysisStage::Transcribing))
        .unwrap();
    runtime
        .processing
        .test_queue_pending_transcription(1, key.clone());
    policy(&mut runtime, "local_only");
    policy(&mut runtime, "cloud_allowed");
    runtime
        .processing
        .test_push_completed(koe_client_providers::ProviderEvent {
            operation_id: 1,
            record_id: id.clone(),
            result: Ok(koe_client_providers::ProviderOutput::Transcript {
                segments: vec![koe_client_providers::TranscriptSegment {
                    start_ms: 0,
                    end_ms: 20,
                    text: "late old words".into(),
                    speaker: None,
                }],
            }),
        });
    runtime.poll_provider();
    assert!(
        runtime
            .record(&id)
            .unwrap()
            .aggregate
            .spine
            .is_empty()
    );
    assert!(
        runtime
            .store
            .transact(|w| w.accept_transcript(&key, "late", "late old words", 0, 20, "fixture"))
            .is_err()
    );
}

#[test]
fn missing_policy_defaults_to_local_only_without_uploading() {
    use koe_client_services::product_store::{
        ProductStore, LEGACY_WORKSPACE_BACKUP_FILE, PRODUCT_WORKSPACE_FILE, WORKSPACE_DB_FILE,
    };
    let (dir, runtime, listener) = setup();
    drop(runtime);
    let raw = ProductStore::open(&dir.0).unwrap().export_json().unwrap();
    let mut saved: Value = serde_json::from_str(&raw).unwrap();
    saved["provider"]
        .as_object_mut()
        .unwrap()
        .remove("meeting_audio_policy");
    for name in [
        WORKSPACE_DB_FILE,
        "workspace.db-wal",
        "workspace.db-shm",
        LEGACY_WORKSPACE_BACKUP_FILE,
    ] {
        let _ = fs::remove_file(dir.0.join(name));
    }
    fs::write(
        dir.0.join(PRODUCT_WORKSPACE_FILE),
        serde_json::to_vec(&saved).unwrap(),
    )
    .unwrap();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = imported(&mut runtime, &dir.0);
    dispatch(
        &mut runtime,
        json!({"type":"configure_provider","apiKey":"fixture","model":"fixture"}),
    );
    dispatch(&mut runtime, json!({"type":"transcribe","recordId":id}));
    thread::sleep(Duration::from_millis(80));
    let snapshot = runtime.snapshot(NOW);
    drop(runtime);
    assert_no_connection(&listener);
    assert_eq!(snapshot["provider"]["meetingAudioPolicy"], "local_only");
}

fn waiting_asr() -> (
    String,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
    thread::JoinHandle<usize>,
) {
    use tokio_tungstenite::tungstenite::{Message, accept};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let (ready, ready_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline, "ASR never connected");
                    thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("{error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut ws = accept(stream).unwrap();
        let run: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        let id = run["header"]["task_id"].as_str().unwrap();
        ready.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if ws
            .send(Message::Text(
                json!({"header":{"event":"task-started","task_id":id}})
                    .to_string()
                    .into(),
            ))
            .is_err()
        {
            return 0;
        }
        let mut bytes = 0;
        while let Ok(message) = ws.read() {
            match message {
                Message::Binary(chunk) => bytes += chunk.len(),
                Message::Text(_) => {
                    ws.send(Message::Text(json!({"header":{"event":"result-generated","task_id":id},"payload":{"output":{"sentence":{"sentence_id":0,"sentence_end":true,"begin_time":0,"end_time":20,"text":"fixture words"}}}}).to_string().into())).unwrap();
                    let _ = ws.send(Message::Text(
                        json!({"header":{"event":"task-finished","task_id":id}})
                            .to_string()
                            .into(),
                    ));
                    break;
                }
                _ => {}
            }
        }
        bytes
    });
    (endpoint, ready_rx, release, server)
}

fn start_waiting_audio(
    runtime: &mut KoeRuntime,
    root: &Path,
    live: bool,
    endpoint: &str,
) -> String {
    dispatch(
        runtime,
        json!({"type":"configure_provider","apiKey":"fixture","model":"fixture","asrEndpoint":endpoint}),
    );
    dispatch(runtime, json!({"type":"configure_speech","engine":"cloud"}));
    if live {
        runtime.device.test_captures_mut().extend([
            CaptureEvent::Started { file_id: 999 },
            CaptureEvent::Audio {
                file_id: 999,
                pcm16: vec![0; 640],
            },
        ]);
        runtime.process_capture_events(NOW).unwrap();
        runtime.capture.test_active_captures()[&999].clone()
    } else {
        let id = imported(runtime, root);
        let result = dispatch(runtime, json!({"type":"transcribe","recordId":id}));
        assert!(result["error"].is_null(), "{result}");
        id
    }
}

fn switch_before_audio_upload(live: bool) {
    let (dir, mut runtime, _listener) = setup();
    let (endpoint, ready, release, server) = waiting_asr();
    let id = start_waiting_audio(&mut runtime, &dir.0, live, &endpoint);
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let switched = policy(&mut runtime, "local_only");
    release.send(()).unwrap();
    assert_eq!(
        server.join().unwrap(),
        0,
        "queued PCM was sent after policy changed"
    );
    assert!(switched["error"].is_null(), "{switched}");
    policy(&mut runtime, "cloud_allowed");
    runtime.poll_timers(0, NOW);
    assert!(
        runtime
            .record(&id)
            .unwrap()
            .aggregate
            .spine
            .is_empty()
    );
    assert!(matches!(
        runtime.record(&id).unwrap().analysis,
        AnalysisState::Failed { .. }
    ));
}

#[test]
fn switch_stops_file_pcm_before_task_started() {
    switch_before_audio_upload(false);
}
#[test]
fn switch_stops_live_pcm_before_task_started() {
    switch_before_audio_upload(true);
}

#[test]
fn cloud_allowed_positive_control_sends_real_pcm() {
    for live in [false, true] {
        let (dir, mut runtime, _listener) = setup();
        let (endpoint, ready, release, server) = waiting_asr();
        let _id = start_waiting_audio(&mut runtime, &dir.0, live, &endpoint);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        if live {
            runtime.device.test_captures_mut().push_back(CaptureEvent::Finished {
                file_id: 999,
                saved: false,
            });
            runtime.process_capture_events(NOW).unwrap();
        }
        release.send(()).unwrap();
        assert_eq!(server.join().unwrap(), 640);
    }
}

#[test]
fn failed_policy_save_suspends_audio_until_explicit_policy_retry() {
    let (dir, mut runtime, _listener) = setup();
    let (endpoint, ready, release, server) = waiting_asr();
    let _id = start_waiting_audio(&mut runtime, &dir.0, true, &endpoint);
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let block = koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "simulated blocked storage",
    );
    let result = policy(&mut runtime, "local_only");
    assert!(result["error"].is_string());
    release.send(()).unwrap();
    assert_eq!(server.join().unwrap(), 0);
    drop(block);
    assert!(runtime.snapshot(NOW)["provider"]["meetingAudioStatus"].is_string());
    assert_eq!(
        runtime.snapshot(NOW)["provider"]["meetingAudioPolicy"],
        "cloud_allowed"
    );
    assert!(runtime.snapshot(NOW)["provider"]["meetingAudioPolicyError"].is_string());
    policy(&mut runtime, "local_only");
    assert_eq!(
        runtime.snapshot(NOW)["provider"]["meetingAudioPolicy"],
        "local_only"
    );
}

fn held_chat(
    answer: String,
) -> (
    String,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
    thread::JoinHandle<Value>,
) {
    use std::io::{Read, Write};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let (ready, ready_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("{e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bytes = Vec::new();
        let request = loop {
            let mut chunk = [0; 4096];
            let count = stream.read(&mut chunk).unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&chunk[..count]);
            if let Some(boundary) = bytes.windows(4).position(|p| p == b"\r\n\r\n") {
                let headers = std::str::from_utf8(&bytes[..boundary]).unwrap();
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().unwrap())
                    })
                    .unwrap();
                if bytes.len() >= boundary + 4 + length {
                    break serde_json::from_slice::<Value>(
                        &bytes[boundary + 4..boundary + 4 + length],
                    )
                    .unwrap();
                }
            }
        };
        ready.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let body = json!({"choices":[{"message":{"content":answer}}]}).to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        request
    });
    (endpoint, ready_rx, release, server)
}
fn wait_result(runtime: &mut KoeRuntime, done: impl Fn(&KoeRuntime) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done(runtime) {
        runtime.poll_timers(0, NOW);
        assert!(
            std::time::Instant::now() < deadline,
            "{}",
            runtime.snapshot(NOW)
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn local_only_keeps_text_summary_and_ask_available() {
    for summary in [false, true] {
        let (_dir, mut runtime, listener) = setup();
        policy(&mut runtime, "local_only");
        let id=dispatch(&mut runtime,json!({"type":"create_note","title":"Planning","text":"Mina sends prototype tomorrow."}))["selectedRecordId"].as_str().unwrap().to_owned();
        let answer = if summary {
            json!({"schemaVersion":2,"title":"Planning","overview":"Mina sends prototype tomorrow.","topics":[],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}).to_string()
        } else {
            "Mina sends prototype tomorrow. [S1]".into()
        };
        let (endpoint, ready, release, server) = held_chat(answer);
        dispatch(
            &mut runtime,
            json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint}),
        );
        let result = if summary {
            dispatch(&mut runtime, json!({"type":"summarize","recordId":id}))
        } else {
            dispatch(
                &mut runtime,
                json!({"type":"ask","question":"Mina","scope":"record","recordId":id}),
            )
        };
        assert!(result["error"].is_null(), "{result}");
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        release.send(()).unwrap();
        let request = server.join().unwrap();
        assert!(
            request["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains("Mina")
        );
        wait_result(&mut runtime, |r| r.processing.view(&r.store).pending_count == 0);
        assert!(
            runtime.snapshot(NOW)["error"].is_null(),
            "{}",
            runtime.snapshot(NOW)
        );
        if summary {
            assert!(
                runtime
                    .record(&id)
                    .unwrap()
                    .aggregate
                    .minutes
                    .is_some()
            );
        } else {
            assert_eq!(runtime.snapshot(NOW)["ask"]["phase"], "ready");
        }
        drop(runtime);
        assert_no_connection(&listener);
    }
}

#[test]
fn refused_audio_submission_does_not_cancel_the_active_text_request() {
    use koe_client_providers::MAX_AUDIO_CONCURRENCY;
    use tokio_tungstenite::tungstenite::{accept, Message};

    let (dir, mut runtime, _listener) = setup();
    let mut audio_ids = Vec::with_capacity(MAX_AUDIO_CONCURRENCY + 1);
    for idx in 0..=MAX_AUDIO_CONCURRENCY {
        let path = dir.0.join(format!("meeting-{idx}.wav"));
        let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(640, 16000).to_vec();
        wav.extend(vec![(idx + 1) as u8; 640]);
        fs::write(&path, wav).unwrap();
        let id = dispatch(&mut runtime, json!({"type":"import_file","path":path}))
            ["selectedRecordId"]
            .as_str()
            .unwrap()
            .to_owned();
        audio_ids.push(id);
    }
    let note = dispatch(
        &mut runtime,
        json!({"type":"create_note","title":"Planning","text":"Mina sends prototype tomorrow."}),
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();

    let asr_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let asr_endpoint = format!("ws://{}", asr_listener.local_addr().unwrap());
    let (asr_ready_tx, asr_ready_rx) = std::sync::mpsc::channel();
    let (asr_release_tx, asr_release_rx) = std::sync::mpsc::channel::<()>();
    let asr_server = thread::spawn(move || {
        let mut workers = Vec::new();
        let mut release_rxs = Vec::new();
        for _ in 0..MAX_AUDIO_CONCURRENCY {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            release_rxs.push(tx);
            let (stream, _) = asr_listener.accept().unwrap();
            let ready = asr_ready_tx.clone();
            workers.push(thread::spawn(move || {
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut ws = accept(stream).unwrap();
                let run: Value =
                    serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                let id = run["header"]["task_id"].as_str().unwrap().to_owned();
                ready.send(()).unwrap();
                let _ = rx.recv_timeout(Duration::from_secs(5));
                let _ = ws.send(Message::Text(
                    json!({"header":{"event":"task-started","task_id":id}})
                        .to_string()
                        .into(),
                ));
            }));
        }
        let _ = asr_release_rx.recv_timeout(Duration::from_secs(5));
        for tx in release_rxs {
            let _ = tx.send(());
        }
        for w in workers {
            let _ = w.join();
        }
    });

    let (chat_endpoint, chat_ready, chat_release, chat_server) =
        held_chat("Mina sends prototype tomorrow. [S1]".into());
    dispatch(
        &mut runtime,
        json!({
            "type":"configure_provider",
            "apiKey":"policy-fixture",
            "model":"fixture",
            "asrEndpoint":asr_endpoint,
            "chatEndpoint":chat_endpoint
        }),
    );
    dispatch(
        &mut runtime,
        json!({"type":"ask","question":"Mina","scope":"record","recordId":note}),
    );
    chat_ready.recv_timeout(Duration::from_secs(5)).unwrap();

    for id in &audio_ids[..MAX_AUDIO_CONCURRENCY] {
        let accepted = dispatch(&mut runtime, json!({"type":"transcribe","recordId":id}));
        assert!(accepted["error"].is_null(), "{accepted}");
        asr_ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    let refused = dispatch(
        &mut runtime,
        json!({"type":"transcribe","recordId":&audio_ids[MAX_AUDIO_CONCURRENCY]}),
    );
    assert!(refused["error"].is_string(), "{refused}");

    policy(&mut runtime, "local_only");
    let _ = asr_release_tx.send(());
    let _ = asr_server.join();
    chat_release.send(()).unwrap();
    chat_server.join().unwrap();
    wait_result(&mut runtime, |r| r.processing.view(&r.store).pending_count == 0);
    assert_eq!(runtime.snapshot(NOW)["ask"]["phase"], "ready");
}

#[test]
fn uncertain_policy_save_stops_audio_and_requires_reopen() {
    let (dir, mut runtime, _listener) = setup();
    let (endpoint, ready, release, server) = waiting_asr();
    start_waiting_audio(&mut runtime, &dir.0, true, &endpoint);
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let fault = koe_client_base::fault_injection::arm_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::StoreDirSync,
        0,
        "simulated dir sync failure",
    );
    let result = policy(&mut runtime, "local_only");
    drop(fault);
    release.send(()).unwrap();
    assert_eq!(server.join().unwrap(), 0);
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("无法确认保存结果")
    );
    let retry = dispatch(&mut runtime, json!({"type":"retry_provider_credentials"}));
    assert_eq!(retry["provider"]["credentialState"], "reopen_required");
    assert!(policy(&mut runtime, "cloud_allowed")["error"].is_string());
    drop(runtime);
    let runtime = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(
        runtime.snapshot(NOW)["provider"]["meetingAudioPolicy"],
        "local_only"
    );
}

#[test]
fn wave_a3_local_only_keeps_effective_local_asr_queue() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    dispatch(&mut runtime, json!({"type":"configure_speech","engine":"cloud"}));
    policy(&mut runtime, "cloud_allowed");
    // Recovered interrupted jobs keep their original bound engine even if Cloud is selected.
    let engines = [
        ("apple-pending", SpeechEngine::AppleSpeech),
        (
            "downloaded-pending",
            SpeechEngine::Downloaded("fixture-model".into()),
        ),
        ("cloud-pending", SpeechEngine::Cloud),
    ];
    for (id, engine) in &engines {
        runtime
            .commit(|w| {
                w.insert_record(
                    (*id).into(),
                    (*id).into(),
                    RecordOrigin::Microphone,
                    0,
                    NOW,
                    20,
                )?;
                w.bind_speech_engine(id, engine.clone())?;
                w.begin_analysis(id, AnalysisStage::Transcribing)?;
                Ok(())
            })
            .unwrap();
        let wav = koe_engine::wav::OpusWave::wav_header_with_rate(640, 16000);
        fs::create_dir_all(dir.0.join("audio")).unwrap();
        fs::write(
            dir.0.join("audio").join(format!("{id}.wav")),
            [wav.as_slice(), &[0; 640]].concat(),
        )
        .unwrap();
    }
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    // Cloud interrupted work is deliberately not recovered; enqueue it as ordinary waiting work.
    runtime
        .processing
        .test_auto_transcribe_insert("cloud-pending".into());
    assert_eq!(runtime.processing.test_auto_transcribe_len(), 3);
    // Apply policy without driving the scheduler until Apple becomes ready.
    runtime.set_meeting_audio_policy("local_only").unwrap();
    assert_eq!(
        runtime
            .processing
            .test_auto_transcribe_snapshot()
            .into_iter()
            .collect::<Vec<_>>(),
        vec!["apple-pending", "downloaded-pending"]
    );
    dispatch(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    runtime.poll_timers(0, NOW);
    assert!(runtime
        .active_local_speech_jobs()
        .iter()
        .any(|job| job.record_id == "apple-pending"));
}

#[test]
fn wave_a3_mcp_ask_returns_its_own_settlement_after_next_ask() {
    use crate::McpToolCallState;
    for failed in [false, true] {
        let (_dir, mut runtime, _listener) = setup();
        let note = dispatch(
            &mut runtime,
            json!({"type":"create_note","title":"Planning","text":"Mina sends prototype tomorrow."}),
        );
        let id = note["selectedRecordId"].as_str().unwrap().to_owned();
        let answer = if failed {
            "missing citation"
        } else {
            "first answer [S1]"
        };
        let (endpoint_a, ready_a, release_a, server_a) = held_chat(answer.into());
        let (endpoint_b, ready_b, release_b, server_b) = held_chat("second answer [S1]".into());
        dispatch(
            &mut runtime,
            json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint_a}),
        );
        let mut release_b = Some(release_b);
        let result = drive_mcp_tool_blocking(
            &mut runtime,
            |rt| {
                let a = rt.call_mcp_tool_step("ask", &json!({"question":"Mina first","record_id":id}), NOW)?;
                assert!(!matches!(&a, McpToolCallState::Completed(_)));
                ready_a.recv_timeout(Duration::from_secs(5)).unwrap();
                release_a.send(()).unwrap();
                server_a.join().unwrap();
                wait_result(rt, |r| !r.store_state().ask_session.in_flight);
                assert_eq!(rt.ask_phase(), if failed { "failed" } else { "ready" });
                dispatch(rt, json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint_b}));
                let b = rt.call_mcp_tool_step("ask", &json!({"question":"Mina second"}), NOW + 1)?;
                assert!(!matches!(b, McpToolCallState::Completed(_)));
                ready_b.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(a)
            },
            |rt, elapsed, message_id, scope| {
                let polled = rt.poll_mcp_ask_for(message_id, scope, elapsed, NOW + 1);
                if let Some(release) = release_b.take() {
                    release.send(()).unwrap();
                    assert!(polled.is_some(), "A already settled, but poll is waiting on B");
                }
                Ok(polled)
            },
        ).unwrap();
        server_b.join().unwrap();
        if failed {
            assert!(result.unwrap_err().contains("回答包含缺失、无效或已变化的来源"));
        } else {
            let payload = result.unwrap();
            assert_eq!(payload["phase"], "ready");
            assert_eq!(payload["recordId"], id);
            assert_eq!(payload["scope"], "record");
            assert_eq!(
                payload["messages"].as_array().unwrap().last().unwrap()["text"],
                "first answer [S1]"
            );
            assert_eq!(
                payload["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .rev()
                    .nth(1)
                    .unwrap()["text"],
                "Mina first"
            );
        }
    }
}

// Compatibility for existing single-request runtime unit fixtures, not a production polling API.
impl KoeRuntime {
    pub(crate) fn poll_mcp_ask(&mut self, elapsed_ms: u64, now: u64) -> Option<Result<Value, String>> {
        let id = self.store_state().ask_session.messages.last()?.id.clone();
        let scope = self.store_state().ask_scope.clone();
        self.poll_mcp_ask_for(&id, &scope, elapsed_ms, now)
    }
}

#[test]
fn ios_blockers_prepare_and_retry_bound_audio() {
    for prepare in [false, true] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
        dispatch(&mut rt, json!({"type":"configure_speech","engine":"cloud"}));
        let id = imported(&mut rt, &dir.0);
        let msg = rt.ensure_meeting_audio_upload().unwrap_err();
        assert!(msg.starts_with("音频只留本机") && !msg.contains("已下载"));
        assert_eq!(rt.snapshot(NOW)["speech"]["blocker"], "apple_unavailable");
        rt.commit(|w| w.bind_speech_engine(&id, SpeechEngine::Downloaded("legacy".into())))
            .unwrap();
        let before = dispatch(
            &mut rt,
            json!({"type":"local_asr_readiness","state":"preparing","message":"wait"}),
        );
        assert_eq!(before["speech"]["blocker"], "cloud_selected_local_only");
        assert_eq!(before["speech"]["supportsDownloadedModels"], false);
        let cmd = if prepare {
            json!({"type":"request_local_speech_prepare","recordId":id})
        } else {
            json!({"type":"resolve_speech_and_transcribe","engine":"apple_speech","recordId":id})
        };
        let snap = dispatch(&mut rt, cmd);
        assert!(snap["error"].is_null(), "{}", snap["error"]);
        assert_eq!(snap["speech"]["prepareRequestSeq"], 1);
        assert!(snap["generation"].as_u64() > before["generation"].as_u64());
        assert_eq!(snap["speech"]["blocker"], "apple_preparing");
        assert_eq!(snap["speech"]["pendingRetryRecordId"], id);
        assert_eq!(snap["provider"]["meetingAudioPolicy"], "local_only");
        rt.drive_analysis_queue();
        assert!(rt.processing.is_auto_transcribe_queued(&id));
        dispatch(
            &mut rt,
            json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
        );
        rt.poll_timers(0, NOW);
        assert!(rt
            .active_local_speech_jobs()
            .iter()
            .any(|job| job.record_id == id));
        assert!(rt.snapshot(NOW)["speech"]["pendingRetryRecordId"].is_null());
    }
}

#[test]
fn ios_cloud_resolution_requires_confirmation_and_one_commit() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    dispatch(
        &mut rt,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    let id = imported(&mut rt, &dir.0);
    let mut cmd = json!({"type":"resolve_speech_and_transcribe","engine":"cloud","recordId":id});
    assert!(dispatch(&mut rt, cmd.clone())["error"].is_string());
    assert_eq!(
        rt.snapshot(NOW)["provider"]["meetingAudioPolicy"],
        "local_only"
    );
    cmd["allowCloudAudio"] = json!(true);
    let fault = koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "blocked",
    );
    let failed = dispatch(&mut rt, cmd.clone());
    drop(fault);
    assert!(failed["error"].is_string());
    assert_eq!(failed["speech"]["engine"], "apple_speech");
    assert_eq!(failed["provider"]["meetingAudioPolicy"], "local_only");
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    assert_eq!(rt.snapshot(NOW)["speech"]["engine"], "apple_speech");
    assert_eq!(
        rt.snapshot(NOW)["provider"]["meetingAudioPolicy"],
        "local_only"
    );
    let revision = rt.store.state().revision;
    let snap = dispatch(&mut rt, cmd);
    assert_eq!(snap["speech"]["blocker"], "cloud_unconfigured");
    assert_eq!(rt.store.state().revision, revision + 1);
    assert_eq!(snap["provider"]["meetingAudioPolicy"], "cloud_allowed");
    assert_eq!(snap["speech"]["engine"], "cloud");
    rt.drive_analysis_queue();
    assert!(rt.processing.is_auto_transcribe_queued(&id));
}

#[test]
fn ios_rechecking_ready_apple_waits_for_new_readiness_and_falls_back_after_delete() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    let id = imported(&mut rt, &dir.0);
    dispatch(
        &mut rt,
        json!({"type":"local_asr_readiness","state":"ready","message":"ok"}),
    );
    let s = dispatch(
        &mut rt,
        json!({"type":"request_local_speech_prepare","recordId":id}),
    );
    assert_eq!(s["speech"]["pendingRetryRecordId"], id);
    assert!(rt.active_local_speech_jobs().is_empty());
    assert_eq!(s["speech"]["blocker"], "apple_preparing");
    let next = imported(&mut rt, &dir.0);
    assert_ne!(next, id);
    rt.processing.test_auto_transcribe_insert(next.clone());
    let s = dispatch(&mut rt, json!({"type":"trash_record","recordId":id}));
    assert!(s["error"].is_null(), "{}", s["error"]);
    assert_eq!(s["speech"]["pendingRetryRecordId"], next);
    dispatch(
        &mut rt,
        json!({"type":"local_asr_readiness","state":"ready","message":"ok"}),
    );
    assert!(rt
        .active_local_speech_jobs()
        .iter()
        .any(|job| job.record_id == next));
}

#[test]
fn ios_blocked_queue_survives_reaffirming_local_only() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    dispatch(&mut rt, json!({"type":"configure_speech","engine":"cloud"}));
    let id = imported(&mut rt, &dir.0);
    rt.processing.test_auto_transcribe_insert(id.clone());
    rt.drive_analysis_queue();
    assert!(rt.processing.is_auto_transcribe_queued(&id));
    policy(&mut rt, "local_only");
    assert!(rt.processing.is_auto_transcribe_queued(&id));
}
