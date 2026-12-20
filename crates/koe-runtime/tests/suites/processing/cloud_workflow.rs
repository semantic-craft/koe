#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use koe_engine::product::AnalysisState;
use koe_runtime::{KoeRuntime, RecordQuery};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

const NOW: u64 = 1_800_000_000;
const TEST_KEY: &str = "local-wire-fixture-key";
const DECISION: &str = "We decided to keep the daily memory homepage.";
const ACTION: &str = "Mina will send the prototype tomorrow.";

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-cloud-workflow-{}-{}",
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

fn command(runtime: &mut KoeRuntime, command: Value) -> Value {
    if command["type"] == "configure_provider" {
        runtime.dispatch_json(r#"{"type":"configure_speech","engine":"cloud"}"#, NOW);
        runtime.dispatch_json(
            r#"{"type":"set_meeting_audio_policy","policy":"cloud_allowed"}"#,
            NOW,
        );
    }
    let result: Value =
        serde_json::from_str(&runtime.dispatch_json(&command.to_string(), NOW)).unwrap();
    assert!(result["error"].is_null(), "{}", result["error"]);
    result
}

fn poll_until(runtime: &mut KoeRuntime, completed: impl Fn(&KoeRuntime) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        runtime.poll_timers(5, NOW);
        if completed(runtime) {
            return runtime.snapshot(NOW);
        }
        let snapshot = runtime.snapshot(NOW);
        assert!(snapshot["error"].is_null(), "{}", snapshot["error"]);
        assert!(
            Instant::now() < deadline,
            "runtime did not reach the final result: {snapshot}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn read_http_request(stream: &mut TcpStream) -> Value {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let count = stream.read(&mut chunk).unwrap();
        assert!(count > 0, "HTTP request ended before its body");
        bytes.extend_from_slice(&chunk[..count]);
        assert!(
            bytes.len() < 512 * 1024,
            "unexpectedly large fixture request"
        );
        let Some(boundary) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let headers = std::str::from_utf8(&bytes[..boundary]).unwrap();
        assert!(headers.starts_with("POST /chat/completions HTTP/1.1"));
        let expected_auth = format!("authorization: bearer {TEST_KEY}");
        assert!(headers.to_lowercase().contains(&expected_auth));
        let length: usize = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().unwrap())
            })
            .expect("client did not send content length");
        if bytes.len() >= boundary + 4 + length {
            return serde_json::from_slice(&bytes[boundary + 4..boundary + 4 + length]).unwrap();
        }
    }
}

fn chat_server(
    answer: String,
    verify: impl FnOnce(&Value) + Send + 'static,
) -> (String, thread::JoinHandle<()>, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let observer = listener.try_clone().unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "runtime never submitted chat request"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture accept failed: {error}"),
            }
        };
        let request = read_http_request(&mut stream);
        verify(&request);
        let body = json!({"choices":[{"message":{"content":answer}}]}).to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
    });
    (endpoint, handle, observer)
}

#[allow(clippy::result_large_err)] // Tungstenite defines the handshake callback error type.
fn asr_server(
    expected_pcm: Vec<u8>,
) -> (
    String,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
    thread::JoinHandle<()>,
    TcpListener,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let observer = listener.try_clone().unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let (audio_received, wait_audio) = mpsc::channel();
    let (release_finals, wait_release) = mpsc::channel();
    let handle = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_hdr_async(stream, |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                    assert_eq!(request.headers()["authorization"], format!("Bearer {TEST_KEY}"));
                    Ok(response)
                }).await.unwrap();
                let run: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(run["header"]["action"], "run-task");
                assert_eq!(run["payload"]["model"], "qwen-audio-3.1-asr-flash-streaming");
                assert_eq!(run["payload"]["parameters"]["sample_rate"], 16000);
                let id = run["header"]["task_id"].as_str().unwrap();
                ws.send(Message::Text(json!({"header":{"event":"task-started","task_id":id},"payload":{}}).to_string().into())).await.unwrap();
                let mut pcm = Vec::new();
                loop {
                    match ws.next().await.unwrap().unwrap() {
                        Message::Binary(bytes) => pcm.extend_from_slice(&bytes),
                        Message::Text(text) => {
                            let finish: Value = serde_json::from_str(&text).unwrap();
                            assert_eq!(finish["header"]["action"], "finish-task");
                            assert_eq!(finish["header"]["task_id"], id);
                            break;
                        }
                        other => panic!("unexpected ASR frame {other:?}"),
                    }
                }
                assert_eq!(pcm, expected_pcm, "WAV import did not deliver the original 16 kHz PCM");
                audio_received.send(()).unwrap();
                wait_release.recv_timeout(Duration::from_secs(5)).unwrap();
                for (index, text) in [DECISION, ACTION].iter().enumerate() {
                    ws.send(Message::Text(json!({
                        "header":{"event":"result-generated","task_id":id},
                        "payload":{"output":{"sentence":{"sentence_id":index,"sentence_end":true,"begin_time":index * 160,"end_time":(index + 1) * 160,"text":text}}}
                    }).to_string().into())).await.unwrap();
                }
                ws.send(Message::Text(json!({"header":{"event":"task-finished","task_id":id},"payload":{}}).to_string().into())).await.unwrap();
                let _ = ws.close(None).await;
            }).await.expect("ASR fixture deadline");
        });
    });
    (endpoint, wait_audio, release_finals, handle, observer)
}

#[test]
fn real_wire_transcription_and_auto_summary_remain_on_the_imported_record() {
    check_import_summary(false);
}

#[test]
fn dji_first_mount_runs_authorized_cloud_transcription_and_summary() {
    check_import_summary(true);
}

fn check_import_summary(case: bool) {
    let dir = Sandbox::new();
    let pcm: Vec<_> = (0..5120).flat_map(|_| [16_u8, 0]).collect();
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(pcm.len() as u32, 16000).to_vec();
    wav.extend_from_slice(&pcm);
    let volume = Sandbox::new();
    let name = "TX01_MIC001_20261207_072209_orig.wav";
    let input = volume.0.join(name);
    fs::write(&input, wav).unwrap();

    let (asr_endpoint, wait_audio, release_finals, asr, _asr_observer) = asr_server(pcm);
    let summary = json!({
        "schemaVersion":2,"title":"Daily memory homepage","overview":DECISION,
        "topics":[{"text":"Daily memory homepage","summary":DECISION,"sources":["S1"]}],
        "decisions":[{"text":DECISION,"sources":["S1"]}],
        "actions":[{"text":ACTION,"owner":"Mina","due":"tomorrow","sources":["S2"]}],
        "questions":[],"terms":[],"reviewItems":[]
    })
    .to_string();
    let (chat_endpoint, chat, _chat_observer) = chat_server(summary, |request| {
        assert_eq!(request["model"], "wire-fixture-model");
        let user = request["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains(DECISION) && user.contains(ACTION));
        assert!(user.contains("S1") && user.contains("S2"));
        assert!(!user.contains("Violet calendar"));
    });
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let configured = command(
        &mut runtime,
        json!({"type":"configure_provider","apiKey":TEST_KEY,"model":"wire-fixture-model","asrEndpoint":asr_endpoint,"chatEndpoint":chat_endpoint}),
    );
    assert_eq!(configured["provider"]["configured"], true);
    assert!(!configured.to_string().contains(TEST_KEY));
    let recording = if case {
        command(&mut runtime, json!({"type":"dji_volumes_changed","volumes":[{
            "volumeId":"case","label":"NO NAME","mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name]
        }]}));
        poll_until(&mut runtime, |rt| rt.query_records(RecordQuery::All).into_iter().any(|r| r.has_pending_analysis()));
        runtime
            .query_headers(RecordQuery::All)
            .into_iter()
            .map(|r| r.id().to_owned())
            .next()
            .unwrap()
    } else {
        let imported = command(&mut runtime, json!({"type":"import_file","path":input}));
        let id = imported["selectedRecordId"].as_str().unwrap().to_string();
        let started = command(&mut runtime, json!({"type":"transcribe","recordId":id}));
        assert_eq!(started["detail"]["status"], "转写中");
        id
    };
    wait_audio.recv_timeout(Duration::from_secs(5)).unwrap();
    let other = command(
        &mut runtime,
        json!({"type":"create_note","title":"Other note","text":"Violet calendar reminder."}),
    );
    let other_id = other["selectedRecordId"].as_str().unwrap().to_string();
    assert_ne!(other_id, recording);
    release_finals.send(()).unwrap();
    let completed = poll_until(&mut runtime, |runtime| {
        matches!(
            runtime.record(&recording).unwrap().analysis,
            AnalysisState::Ready { .. }
        )
    });
    assert_eq!(completed["selectedRecordId"], other_id);
    assert_eq!(
        completed["detail"]["segments"][0]["text"],
        "Violet calendar reminder."
    );
    assert_eq!(completed["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(completed["tasks"][0]["text"], ACTION);
    assert_eq!(completed["tasks"][0]["due"], "tomorrow");
    assert_eq!(completed["tasks"][0]["state"], "proposed");
    assert_eq!(completed["tasks"][0]["sources"][0]["recordId"], recording);
    assert_eq!(completed["tasks"][0]["sources"][0]["segmentId"], "S2");
    assert_eq!(completed["memories"][0]["text"], DECISION);
    assert_eq!(
        completed["memories"][0]["sources"][0]["recordId"],
        recording
    );
    assert_eq!(completed["memories"][0]["sources"][0]["segmentId"], "S1");
    let detail = command(
        &mut runtime,
        json!({"type":"select_record","recordId":recording}),
    );
    assert_eq!(detail["detail"]["segments"][0]["text"], DECISION);
    assert_eq!(detail["detail"]["segments"][1]["text"], ACTION);
    assert_eq!(detail["detail"]["status"], "已整理");
    assert!(detail["detail"]["summary"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|source| source["recordId"] == recording && source["segmentId"] == "S1")));
    asr.join().unwrap();
    chat.join().unwrap();
    drop(runtime);

    let key_present = ["workspace.db", "workspace.db-wal"].iter().any(|name| {
        fs::read(dir.0.join(name))
            .map(|bytes| bytes.windows(TEST_KEY.len()).any(|w| w == TEST_KEY.as_bytes()))
            .unwrap_or(false)
    });
    assert!(!key_present, "test credential was persisted");
    let mut reopened = KoeRuntime::open(&dir.0).unwrap();
    let reopened_detail = command(
        &mut reopened,
        json!({"type":"select_record","recordId":recording}),
    );
    assert_eq!(reopened_detail["provider"]["configured"], true);
    assert_eq!(
        reopened_detail["provider"]["credentialState"],
        "missing_saved"
    );
    assert_eq!(reopened_detail["detail"], detail["detail"]);
    assert_eq!(reopened_detail["tasks"], detail["tasks"]);
    assert_eq!(reopened_detail["memories"], detail["memories"]);
    assert_eq!(reopened_detail["records"].as_array().unwrap().len(), 2);
}

#[test]
fn invalid_cloud_citations_fail_without_mutating_recording_evidence() {
    let dir = Sandbox::new();
    let (chat_endpoint, chat, _chat_observer) =
        chat_server("The source was fabricated [S999].".into(), |request| {
            let user = request["messages"][1]["content"].as_str().unwrap();
            assert!(user.contains(ACTION));
            assert!(!user.contains("unrelated second record"));
        });
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let first = command(
        &mut runtime,
        json!({"type":"create_note","title":"Planning","text":ACTION}),
    );
    let recording = first["selectedRecordId"].as_str().unwrap().to_string();
    command(
        &mut runtime,
        json!({"type":"create_note","title":"Other","text":"unrelated second record"}),
    );
    command(
        &mut runtime,
        json!({"type":"configure_provider","apiKey":TEST_KEY,"model":"wire-fixture-model","chatEndpoint":chat_endpoint}),
    );
    let before = runtime.record(&recording).unwrap().clone();
    command(
        &mut runtime,
        json!({"type":"ask","question":"Mina","scope":"record","recordId":recording}),
    );
    let failed = poll_until(&mut runtime, |runtime| {
        runtime.snapshot(NOW)["ask"]["phase"] == "failed"
    });
    assert!(failed["error"].is_string());
    let last = failed["ask"]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert!(last["sources"].as_array().unwrap().is_empty());
    assert!(!last["text"].as_str().unwrap().contains("S999"));
    assert_eq!(runtime.record(&recording).unwrap(), before);
    assert!(runtime.store_state().items.is_empty());
    chat.join().unwrap();
    drop(runtime);
    let reopened = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(reopened.snapshot(NOW)["ask"]["phase"], "failed");
    assert_eq!(reopened.record(&recording).unwrap(), before);
}

#[test]
fn successful_paid_result_survives_local_save_failure_without_resending() {
    let dir = Sandbox::new();
    let pcm: Vec<_> = (0..5120).flat_map(|_| [16_u8, 0]).collect();
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(pcm.len() as u32, 16000).to_vec();
    wav.extend_from_slice(&pcm);
    let input = dir.0.join("pending-save.wav");
    fs::write(&input, wav).unwrap();

    let (asr_endpoint, wait_audio, release_finals, asr, asr_observer) = asr_server(pcm);
    let summary = json!({
        "schemaVersion":2,"title":"Daily memory homepage","overview":DECISION,
        "topics":[{"text":"Daily memory homepage","summary":DECISION,"sources":["S1"]}],
        "decisions":[{"text":DECISION,"sources":["S1"]}],
        "actions":[{"text":ACTION,"sources":["S2"]}],
        "questions":[],"terms":[],"reviewItems":[]
    })
    .to_string();
    let (chat_endpoint, chat, chat_observer) = chat_server(summary, |request| {
        let user = request["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains(DECISION) && user.contains(ACTION));
    });
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    command(
        &mut runtime,
        json!({"type":"configure_provider","apiKey":TEST_KEY,"model":"wire-fixture-model","asrEndpoint":asr_endpoint,"chatEndpoint":chat_endpoint}),
    );
    let imported = command(&mut runtime, json!({"type":"import_file","path":input}));
    let recording = imported["selectedRecordId"].as_str().unwrap().to_string();
    command(
        &mut runtime,
        json!({"type":"transcribe","recordId":recording}),
    );
    wait_audio.recv_timeout(Duration::from_secs(5)).unwrap();

    let block = koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "simulated blocked storage",
    );
    release_finals.send(()).unwrap();
    let blocked = poll_until(&mut runtime, |runtime| {
        runtime.snapshot(NOW)["error"].is_string()
    });
    assert!(blocked["error"].as_str().unwrap().contains("等待保存"));
    let record = runtime.record(&recording).unwrap();
    assert!(
        record.aggregate.spine.is_empty(),
        "uncommitted provider text became visible"
    );
    assert!(record.aggregate.minutes.is_none());
    assert!(runtime.store_state().items.is_empty());
    assert!(
        matches!(record.analysis, AnalysisState::Pending { .. }),
        "a successful cloud result was converted to a failed provider job"
    );

    drop(block);
    // Only pump the runtime after restoring storage: no new transcribe command,
    // process restart, or network retry can supply the lost result.
    let completed = poll_until(&mut runtime, |runtime| {
        matches!(
            runtime.record(&recording).unwrap().analysis,
            AnalysisState::Ready { .. }
        )
    });
    assert!(completed["error"].is_null());
    assert_eq!(completed["detail"]["segments"][0]["text"], DECISION);
    assert_eq!(completed["detail"]["segments"][1]["text"], ACTION);
    assert_eq!(completed["tasks"][0]["sources"][0]["recordId"], recording);
    assert_eq!(
        completed["memories"][0]["sources"][0]["recordId"],
        recording
    );
    asr.join().unwrap();
    chat.join().unwrap();
    drop(runtime);

    // Both listener clones stayed open throughout recovery. After the worker has
    // stopped, their accept queues prove that neither paid task was resent.
    for listener in [&asr_observer, &chat_observer] {
        let error = listener
            .accept()
            .expect_err("server received a duplicate paid-task connection");
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    }
    let mut reopened = KoeRuntime::open(&dir.0).unwrap();
    let persisted = command(
        &mut reopened,
        json!({"type":"select_record","recordId":recording}),
    );
    assert_eq!(persisted["detail"], completed["detail"]);
    assert_eq!(persisted["tasks"], completed["tasks"]);
    assert_eq!(persisted["memories"], completed["memories"]);
}

fn multi_chat_server(
    answers: Vec<String>,
) -> (
    String,
    std::sync::Arc<AtomicU64>,
    thread::JoinHandle<()>,
    TcpListener,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let observer = listener.try_clone().unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let seen = std::sync::Arc::new(AtomicU64::new(0));
    let seen_thread = seen.clone();
    let handle = thread::spawn(move || {
        for answer in answers {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "runtime never sent expected chat request");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fixture accept failed: {error}"),
                }
            };
            let _ = read_http_request(&mut stream);
            seen_thread.fetch_add(1, Ordering::Relaxed);
            let body = json!({"choices":[{"message":{"content":answer}}]}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
            let _ = stream.flush();
        }
    });
    (endpoint, seen, handle, observer)
}

#[test]
fn summary_validation_failure_retries_once_and_stops_after_second_invalid_response() {
    let valid_summary = json!({
        "schemaVersion": 2,
        "title": "Reading note",
        "overview": DECISION,
        "topics": [{"text": "Reading note", "summary": DECISION, "sources": ["S1"]}],
        "decisions": [{"text": DECISION, "sources": ["S1"]}],
        "actions": [],
        "questions": [],
        "terms": [],
        "reviewItems": []
    })
    .to_string();

    // Case 1: First response is invalid JSON, second succeeds automatically with 0 extra clicks.
    {
        let dir = Sandbox::new();
        let note = dir.0.join("reading.txt");
        fs::write(&note, format!("{DECISION}\n")).unwrap();
        let (chat_endpoint, seen, chat, observer) =
            multi_chat_server(vec!["not valid json at all".into(), valid_summary]);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        command(
            &mut runtime,
            json!({"type":"configure_provider","apiKey":TEST_KEY,"model":"wire-fixture-model","chatEndpoint":chat_endpoint}),
        );
        let imported = command(&mut runtime, json!({"type":"import_file","path":note}));
        let id = imported["selectedRecordId"].as_str().unwrap().to_string();
        command(&mut runtime, json!({"type":"summarize","recordId":id}));
        let completed = poll_until(&mut runtime, |rt| {
            matches!(
                rt.record(&id).unwrap().analysis,
                AnalysisState::Ready { .. }
            )
        });
        assert!(completed["error"].is_null());
        assert_eq!(seen.load(Ordering::Relaxed), 2);
        chat.join().unwrap();
        assert_eq!(observer.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    // Case 2: Both responses are invalid JSON -> retries strictly once (total 2 requests), then fails cleanly.
    {
        let dir = Sandbox::new();
        let note = dir.0.join("reading-bad.txt");
        fs::write(&note, format!("{DECISION}\n")).unwrap();
        let (chat_endpoint, seen, chat, observer) =
            multi_chat_server(vec!["broken-1".into(), "broken-2".into()]);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        command(
            &mut runtime,
            json!({"type":"configure_provider","apiKey":TEST_KEY,"model":"wire-fixture-model","chatEndpoint":chat_endpoint}),
        );
        let imported = command(&mut runtime, json!({"type":"import_file","path":note}));
        let id = imported["selectedRecordId"].as_str().unwrap().to_string();
        command(&mut runtime, json!({"type":"summarize","recordId":id}));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            runtime.poll_timers(5, NOW);
            if matches!(
                runtime.record(&id).unwrap().analysis,
                AnalysisState::Failed { .. }
            ) && seen.load(Ordering::Relaxed) >= 2
            {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for bounded retry failure");
            thread::sleep(Duration::from_millis(5));
        }
        // Extra polls must never trigger a 3rd request.
        for _ in 0..10 {
            runtime.poll_timers(5, NOW);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(seen.load(Ordering::Relaxed), 2);
        chat.join().unwrap();
        assert_eq!(observer.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
}

#[allow(clippy::result_large_err)]
fn sequential_asr_server(
    responses: Vec<Vec<&'static str>>,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(10), async {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    for sentences in responses {
                        let (stream, _) = listener.accept().await.unwrap();
                        let mut ws = tokio_tungstenite::accept_hdr_async(
                            stream,
                            |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             response| {
                                assert_eq!(
                                    request.headers()["authorization"],
                                    format!("Bearer {TEST_KEY}")
                                );
                                Ok(response)
                            },
                        )
                        .await
                        .unwrap();
                        let run: Value = serde_json::from_str(
                            ws.next().await.unwrap().unwrap().to_text().unwrap(),
                        )
                        .unwrap();
                        let id = run["header"]["task_id"].as_str().unwrap();
                        ws.send(Message::Text(
                            json!({"header":{"event":"task-started","task_id":id},"payload":{}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        loop {
                            match ws.next().await.unwrap().unwrap() {
                                Message::Binary(_) => {}
                                Message::Text(_) => break,
                                other => panic!("unexpected ASR frame {other:?}"),
                            }
                        }
                        for (index, text) in sentences.iter().enumerate() {
                            ws.send(Message::Text(
                                json!({
                                    "header":{"event":"result-generated","task_id":id},
                                    "payload":{"output":{"sentence":{"sentence_id":index,"sentence_end":true,"begin_time":index * 160,"end_time":(index + 1) * 160,"text":text}}}
                                })
                                .to_string()
                                .into(),
                            ))
                            .await
                            .unwrap();
                        }
                        ws.send(Message::Text(
                            json!({"header":{"event":"task-finished","task_id":id},"payload":{}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        let _ = ws.close(None).await;
                    }
                })
                .await
                .expect("sequential ASR fixture deadline");
            });
    });
    (endpoint, handle)
}

#[test]
fn cloud_empty_transcript_settles_to_no_speech_without_error_or_summary_and_allows_retranscribe() {
    let dir = Sandbox::new();
    let pcm: Vec<_> = (0..5120).flat_map(|_| [16_u8, 0]).collect();
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(pcm.len() as u32, 16000).to_vec();
    wav.extend_from_slice(&pcm);
    let input = dir.0.join("silent-reading.wav");
    fs::write(&input, wav).unwrap();

    let (asr_endpoint, asr_handle) = sequential_asr_server(vec![vec![], vec![DECISION, ACTION]]);
    let summary = json!({
        "schemaVersion":2,"title":"Daily memory homepage","overview":DECISION,
        "topics":[{"text":"Daily memory homepage","summary":DECISION,"sources":["S1"]}],
        "decisions":[{"text":DECISION,"sources":["S1"]}],
        "actions":[{"text":ACTION,"owner":"Mina","due":"tomorrow","sources":["S2"]}],
        "questions":[],"terms":[],"reviewItems":[]
    })
    .to_string();
    let (chat_endpoint, chat_seen, chat_handle, chat_observer) =
        multi_chat_server(vec![summary]);

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    command(
        &mut runtime,
        json!({"type":"configure_provider","apiKey":TEST_KEY,"model":"wire-fixture-model","asrEndpoint":asr_endpoint,"chatEndpoint":chat_endpoint}),
    );
    let imported = command(&mut runtime, json!({"type":"import_file","path":input}));
    let id = imported["selectedRecordId"].as_str().unwrap().to_string();
    command(&mut runtime, json!({"type":"transcribe","recordId":id}));

    let settled = poll_until(&mut runtime, |rt| !rt.record(&id).unwrap().has_pending_analysis());
    assert!(settled["error"].is_null(), "{settled}");
    assert!(matches!(
        runtime.record(&id).unwrap().analysis,
        AnalysisState::NoSpeech { .. }
    ));
    assert_eq!(settled["detail"]["status"], "无语音");
    assert_eq!(settled["detail"]["canRetranscribe"], json!(true));
    let row = settled["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap();
    assert_eq!(row["status"], "无语音");
    assert_eq!(row["isTranscribing"], json!(false));
    for _ in 0..10 {
        runtime.poll_timers(5, NOW);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        chat_seen.load(Ordering::Relaxed),
        0,
        "no-speech record must never be enqueued for LLM summarization"
    );
    assert!(
        runtime.record(&id).unwrap().is_exempt_from_audio_retention(),
        "no-speech record must remain exempt from automatic audio eviction"
    );

    let retried = command(&mut runtime, json!({"type":"transcribe","recordId":id}));
    assert_eq!(retried["detail"]["status"], "转写中");
    let organized = poll_until(&mut runtime, |rt| {
        matches!(rt.record(&id).unwrap().analysis, AnalysisState::Ready { .. })
    });
    assert!(organized["error"].is_null(), "{organized}");
    assert_eq!(organized["detail"]["status"], "已整理");
    assert_eq!(organized["detail"]["segments"].as_array().unwrap().len(), 2);
    assert_eq!(chat_seen.load(Ordering::Relaxed), 1);
    asr_handle.join().unwrap();
    chat_handle.join().unwrap();
    assert_eq!(
        chat_observer.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

struct MockFiletransState {
    uploads: std::collections::HashMap<String, bool>,
    task_silent: std::collections::HashMap<String, bool>,
    held_tasks: std::collections::HashSet<String>,
    next_id: usize,
}

struct MockFiletransServer {
    endpoint: String,
    in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    peak_in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    state: std::sync::Arc<std::sync::Mutex<MockFiletransState>>,
    submitted_rx: mpsc::Receiver<(String, bool)>,
    stop_tx: tokio::sync::oneshot::Sender<()>,
    handle: thread::JoinHandle<()>,
}

fn concurrent_filetrans_server() -> MockFiletransServer {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let endpoint = format!("{origin}/api/v1/services/audio/asr/transcription");
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak_in_flight = Arc::new(AtomicUsize::new(0));
    let state = Arc::new(Mutex::new(MockFiletransState {
        uploads: HashMap::new(),
        task_silent: HashMap::new(),
        held_tasks: HashSet::new(),
        next_id: 0,
    }));
    let (submitted_tx, submitted_rx) = mpsc::channel();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel();

    let in_flight_srv = Arc::clone(&in_flight);
    let peak_srv = Arc::clone(&peak_in_flight);
    let state_srv = Arc::clone(&state);
    let origin_srv = origin.clone();

    let handle = thread::spawn(move || {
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
                let in_flight = Arc::clone(&in_flight_srv);
                let peak = Arc::clone(&peak_srv);
                let state = Arc::clone(&state_srv);
                let origin = origin_srv.clone();
                let submitted_tx = submitted_tx.clone();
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
                    let head = String::from_utf8_lossy(&raw[..start - 4]).into_owned();
                    let body = &raw[start..start + content_length];
                    let first_line = head.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("/");

                    let reply = if method == "GET" && path.starts_with("/api/v1/uploads?") {
                        json!({
                            "data": {
                                "upload_host": format!("{origin}/oss"),
                                "oss_access_key_id": "ak",
                                "signature": "sig",
                                "policy": "pol",
                                "upload_dir": "dashscope-instant/test"
                            }
                        })
                        .to_string()
                    } else if method == "POST" && path == "/oss" {
                        let marker = b"name=\"key\"\r\n\r\n";
                        let key_pos = body
                            .windows(marker.len())
                            .position(|w| w == marker)
                            .expect("multipart key field")
                            + marker.len();
                        let key_end = body[key_pos..]
                            .windows(2)
                            .position(|w| w == b"\r\n")
                            .expect("multipart key end")
                            + key_pos;
                        let obj_key = String::from_utf8(body[key_pos..key_end].to_vec()).unwrap();
                        let riff_pos = body
                            .windows(4)
                            .position(|w| w == b"RIFF")
                            .expect("RIFF wav payload");
                        let data_len = u32::from_le_bytes(
                            body[riff_pos + 40..riff_pos + 44].try_into().unwrap(),
                        ) as usize;
                        let pcm = &body[riff_pos + 44..riff_pos + 44 + data_len];
                        let is_silent = pcm.iter().all(|&b| b == 0);
                        state.lock().unwrap().uploads.insert(obj_key, is_silent);
                        let resp =
                            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.flush().await;
                        return;
                    } else if method == "POST" && path == "/api/v1/services/audio/asr/transcription"
                    {
                        let req: Value = serde_json::from_slice(body).unwrap();
                        let file_url = req["input"]["file_url"].as_str().unwrap();
                        let obj_key = file_url.strip_prefix("oss://").unwrap();
                        let (task_id, is_silent) = {
                            let mut guard = state.lock().unwrap();
                            let is_silent = *guard.uploads.get(obj_key).unwrap_or(&false);
                            guard.next_id += 1;
                            let id = format!("ft-task-{}", guard.next_id);
                            guard.task_silent.insert(id.clone(), is_silent);
                            guard.held_tasks.insert(id.clone());
                            (id, is_silent)
                        };
                        let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(active, Ordering::SeqCst);
                        let _ = submitted_tx.send((task_id.clone(), is_silent));
                        json!({"output": {"task_id": task_id, "task_status": "PENDING"}})
                            .to_string()
                    } else if let Some(task_id) = path.strip_prefix("/api/v1/tasks/") {
                        let poll_status = {
                            let guard = state.lock().unwrap();
                            if guard.held_tasks.contains(task_id) {
                                None
                            } else {
                                Some(*guard.task_silent.get(task_id).unwrap_or(&false))
                            }
                        };
                        match poll_status {
                            None => json!({"output": {"task_status": "RUNNING"}}).to_string(),
                            Some(true) => {
                                in_flight.fetch_sub(1, Ordering::SeqCst);
                                json!({
                                    "output": {
                                        "task_status": "FAILED",
                                        "code": "SUCCESS_WITH_NO_VALID_FRAGMENT",
                                        "message": "SUCCESS_WITH_NO_VALID_FRAGMENT"
                                    }
                                })
                                .to_string()
                            }
                            Some(false) => {
                                in_flight.fetch_sub(1, Ordering::SeqCst);
                                json!({
                                    "output": {
                                        "task_status": "SUCCEEDED",
                                        "results": [{
                                            "transcription_url": format!("{origin}/result/{task_id}.json")
                                        }]
                                    }
                                })
                                .to_string()
                            }
                        }
                    } else if path.starts_with("/result/") {
                        json!({
                            "transcripts": [{
                                "channel_id": 0,
                                "sentences": [
                                    {"begin_time": 0, "end_time": 160, "text": DECISION, "speaker_id": 0},
                                    {"begin_time": 160, "end_time": 320, "text": ACTION, "speaker_id": 1}
                                ]
                            }]
                        })
                        .to_string()
                    } else {
                        panic!("unexpected mock filetrans path: {method} {path}");
                    };

                    let http = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.len(),
                        reply
                    );
                    let _ = stream.write_all(http.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
    });

    MockFiletransServer {
        endpoint,
        in_flight,
        peak_in_flight,
        state,
        submitted_rx,
        stop_tx,
        handle,
    }
}

#[test]
fn queued_filetrans_batch_runs_three_in_parallel_starts_fourth_on_completion_and_settles_no_valid_fragment_to_no_speech()
{
    let dir = Sandbox::new();
    let volume = Sandbox::new();

    let make_wav = |sample: i16| -> Vec<u8> {
        let pcm: Vec<u8> = (0..5120).flat_map(|_| sample.to_le_bytes()).collect();
        let mut wav =
            koe_engine::wav::OpusWave::wav_header_with_rate(pcm.len() as u32, 16_000).to_vec();
        wav.extend_from_slice(&pcm);
        wav
    };
    let wav_speech_1 = make_wav(4_001);
    let wav_silent = make_wav(0);
    let wav_speech_3 = make_wav(4_003);
    let wav_speech_4 = make_wav(4_004);

    let files = [
        ("TX01_MIC001_20261207_070100_orig.wav", &wav_speech_1),
        ("TX01_MIC002_20261207_071000_orig.wav", &wav_silent),
        ("TX01_MIC003_20261207_072000_orig.wav", &wav_speech_3),
        ("TX01_MIC004_20261207_073000_orig.wav", &wav_speech_4),
    ];
    for (name, bytes) in files {
        fs::write(volume.0.join(name), bytes).unwrap();
    }

    let MockFiletransServer {
        endpoint: ft_endpoint,
        in_flight,
        peak_in_flight,
        state: ft_state,
        submitted_rx,
        stop_tx: stop_ft,
        handle: ft_handle,
    } = concurrent_filetrans_server();
    let summary = json!({
        "schemaVersion":2,"title":"Daily memory homepage","overview":DECISION,
        "topics":[{"text":"Daily memory homepage","summary":DECISION,"sources":["S1"]}],
        "decisions":[{"text":DECISION,"sources":["S1"]}],
        "actions":[{"text":ACTION,"owner":"Mina","due":"tomorrow","sources":["S2"]}],
        "questions":[],"terms":[],"reviewItems":[]
    })
    .to_string();
    let (chat_endpoint, chat_seen, chat_handle, chat_observer) =
        multi_chat_server(vec![summary.clone(), summary.clone(), summary]);

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    command(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": TEST_KEY,
            "asrProvider": "qwen",
            "asrModel": "qwen-audio-3.1-asr-flash-filetrans",
            "asrEndpoint": ft_endpoint,
            "model": "wire-fixture-model",
            "chatEndpoint": chat_endpoint
        }),
    );

    let relative_paths: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    command(
        &mut runtime,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-batch-4",
                "label": "NO NAME",
                "mountPath": volume.0,
                "isRemovable": true,
                "relativeWavPaths": relative_paths
            }]
        }),
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut first_wave = Vec::new();
    while first_wave.len() < 3 {
        runtime.poll_timers(10, NOW);
        while let Ok(item) = submitted_rx.try_recv() {
            first_wave.push(item);
        }
        assert!(
            Instant::now() < deadline,
            "expected 3 concurrent filetrans jobs in flight, only observed {first_wave:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(in_flight.load(Ordering::SeqCst), 3);
    assert_eq!(peak_in_flight.load(Ordering::SeqCst), 3);
    assert!(
        submitted_rx.try_recv().is_err(),
        "4th recording must wait while all 3 audio slots are occupied"
    );

    let (first_task_id, _) = first_wave[0].clone();
    ft_state.lock().unwrap().held_tasks.remove(&first_task_id);

    let fourth = loop {
        runtime.poll_timers(10, NOW);
        if let Ok(item) = submitted_rx.try_recv() {
            break item;
        }
        assert!(
            Instant::now() < deadline,
            "4th recording did not start immediately after 1st slot freed"
        );
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(in_flight.load(Ordering::SeqCst), 3);

    {
        let mut guard = ft_state.lock().unwrap();
        guard.held_tasks.remove(&first_wave[1].0);
        guard.held_tasks.remove(&first_wave[2].0);
        guard.held_tasks.remove(&fourth.0);
    }

    let final_snap = poll_until(&mut runtime, |rt| {
        let records = rt.query_records(RecordQuery::All);
        records.len() == 4
            && records.iter().all(|r| !r.has_pending_analysis())
            && records
                .iter()
                .filter(|r| matches!(r.analysis, AnalysisState::Ready { .. }))
                .count()
                == 3
    });
    assert!(final_snap["error"].is_null(), "{final_snap}");

    let all_records = runtime.query_records(RecordQuery::All);
    let no_speech_ids: Vec<String> = all_records
        .iter()
        .filter(|r| matches!(r.analysis, AnalysisState::NoSpeech { .. }))
        .map(|r| r.aggregate.recording_id.clone())
        .collect();
    assert_eq!(
        no_speech_ids.len(),
        1,
        "expected exactly one NoSpeech record from SUCCESS_WITH_NO_VALID_FRAGMENT"
    );
    let silent_id = &no_speech_ids[0];
    let silent_detail = command(
        &mut runtime,
        json!({"type": "select_record", "recordId": silent_id}),
    );
    assert!(silent_detail["error"].is_null(), "{silent_detail}");
    assert_eq!(silent_detail["detail"]["status"], "无语音");
    assert_eq!(silent_detail["detail"]["canRetranscribe"], json!(true));

    for _ in 0..10 {
        runtime.poll_timers(10, NOW);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        chat_seen.load(Ordering::Relaxed),
        3,
        "only the 3 speech recordings must be summarized; NoSpeech clip must never hit LLM"
    );
    assert_eq!(
        chat_observer.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let _ = stop_ft.send(());
    ft_handle.join().unwrap();
    chat_handle.join().unwrap();
}

#[test]
fn cloud_analysis_real_code_trace_replay() {
    use std::sync::{atomic::AtomicUsize, Arc};

    use koe_client_base::fault_injection::{arm_persistent_fs_fault, FsFaultPoint};
    use koe_client_services::product_store::ProductStore;
    use koe_engine::{
        minutes::parse_meeting_minutes_json,
        product::{AnalysisStage, ProductError, ProductWorkspace, RecordOrigin, SourceRef},
    };

    let send_raw = |r: &mut KoeRuntime, v: Value| -> Value {
        serde_json::from_str(&r.dispatch_json(&v.to_string(), NOW)).unwrap()
    };
    let read_raw_http_request = |stream: &mut TcpStream| -> String {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdrs = std::str::from_utf8(&buf[..pos]).unwrap();
                let len: usize = hdrs
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                if buf.len() >= pos + 4 + len {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    };

    let mut w = ProductWorkspace::new();
    w.insert_record(
        "rec-1".into(),
        "Design sync".into(),
        RecordOrigin::Note,
        0,
        NOW,
        0,
    )
    .unwrap();
    let seg1 = w
        .append_transcript("rec-1", "We decided to ship v2.7.", 0, 1_000, "note")
        .unwrap();

    let key1 = w.begin_analysis("rec-1", AnalysisStage::Summarizing).unwrap();
    let spine1 = w.record("rec-1").unwrap().aggregate.spine.clone();
    let minutes_json = json!({
        "schemaVersion": 2,
        "title": "Design sync",
        "overview": "We decided to ship v2.7.",
        "topics": [{"text": "Release", "summary": "We decided to ship v2.7.", "sources": ["S1"]}],
        "decisions": [{"text": "Ship v2.7", "sources": ["S1"]}],
        "actions": [],
        "questions": [],
        "terms": [],
        "reviewItems": []
    })
    .to_string();
    let minutes1 = parse_meeting_minutes_json(&minutes_json, &spine1).unwrap();

    w.edit_segment_text(
        &SourceRef {
            record_id: "rec-1".into(),
            segment_id: seg1,
        },
        "We decided to ship v2.8.",
    )
    .unwrap();
    assert_eq!(
        w.complete_summary(&key1, minutes1),
        Err(ProductError::StaleRequest),
        "PR #638: complete_summary must fence on content_revision"
    );

    let live_key1 = w.begin_live_summary("rec-1").unwrap();
    let snap_prefix = w.record("rec-1").unwrap().aggregate.spine.clone();
    assert_eq!(
        w.trash_record("rec-1", NOW * 1000),
        Err(ProductError::Busy),
        "PR #809: trash_record must reject when live_summary is pending"
    );
    w.append_transcript("rec-1", "Follow-up owner is Mina.", 1_000, 2_000, "note")
        .unwrap();
    let live_minutes = parse_meeting_minutes_json(
        &json!({
            "schemaVersion": 2,
            "title": "Design sync",
            "overview": "We decided to ship v2.8.",
            "topics": [{"text": "Release", "summary": "We decided to ship v2.8.", "sources": ["S1"]}],
            "decisions": [],
            "actions": [],
            "questions": [],
            "terms": [],
            "reviewItems": []
        })
        .to_string(),
        &snap_prefix,
    )
    .unwrap();
    w.complete_live_summary(&live_key1, &snap_prefix, live_minutes)
        .unwrap();

    let live_key2 = w.begin_live_summary("rec-1").unwrap();
    let snap2 = w.record("rec-1").unwrap().aggregate.spine.clone();
    w.edit_segment_text(
        &SourceRef {
            record_id: "rec-1".into(),
            segment_id: seg1,
        },
        "We decided to ship v2.9.",
    )
    .unwrap();
    let live_minutes2 = parse_meeting_minutes_json(
        &json!({
            "schemaVersion": 2,
            "title": "Design sync",
            "overview": "We decided to ship v2.8.",
            "topics": [{"text": "Release", "summary": "We decided to ship v2.8.", "sources": ["S1"]}],
            "decisions": [],
            "actions": [],
            "questions": [],
            "terms": [],
            "reviewItems": []
        })
        .to_string(),
        &snap2,
    )
    .unwrap();
    assert_eq!(
        w.complete_live_summary(&live_key2, &snap2, live_minutes2),
        Err(ProductError::StaleRequest),
        "prefix fence must reject live summary after earlier segment edit"
    );

    let crash_dir = Sandbox::new();
    {
        let mut store = ProductStore::open(&crash_dir.0).unwrap();
        store
            .transact(|ws| {
                ws.insert_record("r1".into(), "Crash".into(), RecordOrigin::Note, 0, 100, 0)?;
                ws.append_transcript("r1", "line one", 0, 100, "note")?;
                ws.begin_analysis("r1", AnalysisStage::Summarizing)?;
                ws.begin_live_summary("r1")?;
                Ok(())
            })
            .unwrap();
    }
    let reopened = ProductStore::open(&crash_dir.0).unwrap();
    let rec = reopened.record("r1").unwrap();
    assert!(matches!(rec.analysis, AnalysisState::Interrupted { .. }));
    assert!(matches!(rec.live_summary, AnalysisState::Interrupted { .. }));
    drop(reopened);

    let rt_dir = Sandbox::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let (first_seen_tx, first_seen_rx) = mpsc::channel();
    let (release_first_tx, release_first_rx) = mpsc::channel();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = req_count.clone();

    let server = thread::spawn(move || {
        for idx in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let body = read_raw_http_request(&mut stream);
            req_count_srv.fetch_add(1, Ordering::SeqCst);
            if idx == 0 {
                first_seen_tx.send(body).unwrap();
                let _ = release_first_rx.recv_timeout(Duration::from_secs(5));
                let resp = json!({"choices":[{"message":{"content":json!({
                    "schemaVersion":2,"title":"Old","overview":"First text.",
                    "topics":[{"text":"Old","summary":"First text.","sources":["S1"]}],
                    "decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]
                }).to_string()}}]})
                .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.len(),
                    resp
                );
            } else {
                let resp = json!({"choices":[{"message":{"content":json!({
                    "schemaVersion":2,"title":"Fresh","overview":"Edited text.",
                    "topics":[{"text":"Fresh","summary":"Edited text.","sources":["S1"]}],
                    "decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]
                }).to_string()}}]})
                .to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.len(),
                    resp
                )
                .unwrap();
            }
        }
    });

    let mut rt = KoeRuntime::open(&rt_dir.0).unwrap();
    send_raw(
        &mut rt,
        json!({"type":"configure_provider","apiKey":"test-k","model":"test-m","chatEndpoint":endpoint}),
    );
    let created = send_raw(
        &mut rt,
        json!({"type":"create_note","title":"Live edit","text":"First text."}),
    );
    let rid = created["selectedRecordId"].as_str().unwrap().to_string();
    let seg_id = created["detail"]["segments"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let s1 = send_raw(&mut rt, json!({"type":"summarize","recordId":rid}));
    assert!(s1["error"].is_null(), "{s1}");
    let _ = first_seen_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let trash_busy = send_raw(&mut rt, json!({"type":"trash_record","recordId":rid}));
    assert!(
        trash_busy["error"].is_string(),
        "trash must be rejected while summary is pending in-flight: {trash_busy}"
    );

    let edited = send_raw(
        &mut rt,
        json!({"type":"edit_segment_text","recordId":rid,"segmentId":seg_id,"text":"Edited text."}),
    );
    assert!(edited["error"].is_null(), "{edited}");

    let s2 = send_raw(&mut rt, json!({"type":"summarize","recordId":rid}));
    assert!(
        s2["error"].is_null(),
        "PR #681: stale summary must be reclaimed instead of deadlocking Summary lane: {s2}"
    );
    let _ = release_first_tx.send(());

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.poll_timers(10, NOW + 5);
        let rec = rt.record(&rid).unwrap();
        if matches!(rec.analysis, AnalysisState::Ready { input_revision } if input_revision == rec.content_revision)
        {
            assert_eq!(
                rec.aggregate.minutes.as_ref().unwrap().overview,
                "Edited text."
            );
            break;
        }
        assert!(Instant::now() < deadline, "fresh summary did not complete");
        thread::sleep(Duration::from_millis(5));
    }
    server.join().unwrap();
    assert_eq!(req_count.load(Ordering::SeqCst), 2);

    {
        let retain_dir = Sandbox::new();
        let retain_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let retain_endpoint = format!(
            "http://{}/chat/completions",
            retain_listener.local_addr().unwrap()
        );
        let retain_requests = Arc::new(AtomicUsize::new(0));
        let retain_requests_srv = retain_requests.clone();
        let (resp_sent_tx, resp_sent_rx) = mpsc::channel();
        let retain_server = thread::spawn(move || {
            let (mut stream, _) = retain_listener.accept().unwrap();
            let _ = read_raw_http_request(&mut stream);
            retain_requests_srv.fetch_add(1, Ordering::SeqCst);
            let resp = json!({"choices":[{"message":{"content":json!({
                "schemaVersion":2,"title":"Retained","overview":"Retained across disk failure.",
                "topics":[{"text":"Retained","summary":"Retained across disk failure.","sources":["S1"]}],
                "decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]
            }).to_string()}}]})
            .to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp.len(),
                resp
            )
            .unwrap();
            resp_sent_tx.send(()).unwrap();
        });

        let mut rt_retain = KoeRuntime::open(&retain_dir.0).unwrap();
        send_raw(
            &mut rt_retain,
            json!({"type":"configure_provider","apiKey":"test-k","model":"test-m","chatEndpoint":retain_endpoint}),
        );
        let note = send_raw(
            &mut rt_retain,
            json!({"type":"create_note","title":"Retained","text":"Retained across disk failure."}),
        );
        let retain_id = note["selectedRecordId"].as_str().unwrap().to_string();
        let started = send_raw(&mut rt_retain, json!({"type":"summarize","recordId":retain_id}));
        assert!(started["error"].is_null(), "{started}");
        resp_sent_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let block = arm_persistent_fs_fault(
            FsFaultPoint::AtomicRename,
            "simulated disk commit failure",
        );
        let fail_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            rt_retain.poll_timers(10, NOW + 10);
            let snap = rt_retain.snapshot(NOW + 10);
            if snap["error"]
                .as_str()
                .is_some_and(|e| e.contains("保留本次云端返回"))
            {
                break;
            }
            assert!(
                Instant::now() < fail_deadline,
                "expected retained store-error state, got: {snap}"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            rt_retain.record(&retain_id).unwrap().analysis,
            AnalysisState::Pending { .. }
        ));

        drop(block);
        let commit_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            rt_retain.poll_timers(10, NOW + 15);
            let rec = rt_retain.record(&retain_id).unwrap();
            if matches!(rec.analysis, AnalysisState::Ready { .. }) {
                assert_eq!(
                    rec.aggregate.minutes.as_ref().unwrap().overview,
                    "Retained across disk failure."
                );
                break;
            }
            assert!(
                Instant::now() < commit_deadline,
                "retained cloud response did not commit after directory recovered"
            );
            thread::sleep(Duration::from_millis(5));
        }
        retain_server.join().unwrap();
        assert_eq!(
            retain_requests.load(Ordering::SeqCst),
            1,
            "PR #587: server must receive exactly 1 paid HTTP request across disk commit recovery"
        );
    }

    let mut w_idem = ProductWorkspace::new();
    w_idem
        .insert_record("i1".into(), "Idem".into(), RecordOrigin::Note, 0, 100, 0)
        .unwrap();
    w_idem
        .append_transcript("i1", "Commit before consume.", 0, 100, "note")
        .unwrap();
    let ikey = w_idem.begin_analysis("i1", AnalysisStage::Summarizing).unwrap();
    let ispine = w_idem.record("i1").unwrap().aggregate.spine.clone();
    let imin = parse_meeting_minutes_json(
        &json!({
            "schemaVersion": 2,
            "title": "Idem",
            "overview": "Commit before consume.",
            "topics": [{"text": "Idem", "summary": "Commit before consume.", "sources": ["S1"]}],
            "decisions": [],
            "actions": [],
            "questions": [],
            "terms": [],
            "reviewItems": []
        })
        .to_string(),
        &ispine,
    )
    .unwrap();
    w_idem.complete_summary(&ikey, imin.clone()).unwrap();
    w_idem.complete_summary(&ikey, imin).unwrap();
}
