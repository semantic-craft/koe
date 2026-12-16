#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use koe_client_providers::{
    AsrTransportMode, ProviderConfig, ProviderEvent, ProviderLane, ProviderOutput, ProviderPool,
    ProviderRequest, ProviderTask, MAX_AUDIO_CONCURRENCY,
};
use serde_json::json;

fn read_http_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let mut header_end = None;
    let mut content_length = 0usize;
    loop {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "unexpected EOF while reading HTTP request");
        raw.extend_from_slice(&buf[..n]);
        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..pos]).into_owned();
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
                let head = String::from_utf8_lossy(&raw[..start - 4]).into_owned();
                let body = raw[start..start + content_length].to_vec();
                return (head, body);
            }
        }
    }
}

fn write_json_response(stream: &mut TcpStream, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.flush();
}

fn wait_event(pool: &mut ProviderPool) -> ProviderEvent {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(event) = pool.poll().pop() {
            return event;
        }
        assert!(Instant::now() < deadline, "timed out waiting for provider event");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn qwen_filetrans_maps_no_valid_fragment_to_empty_transcript_and_keeps_real_failures_as_err() {
    let cases = [
        (
            "top-level-no-valid-fragment",
            json!({
                "output": {
                    "task_status": "FAILED",
                    "code": "SUCCESS_WITH_NO_VALID_FRAGMENT",
                    "message": "SUCCESS_WITH_NO_VALID_FRAGMENT"
                }
            }),
            None,
        ),
        (
            "subtask-no-valid-fragment",
            json!({
                "output": {
                    "task_status": "SUCCEEDED",
                    "results": [{
                        "subtask_status": "FAILED",
                        "code": "SUCCESS_WITH_NO_VALID_FRAGMENT"
                    }]
                }
            }),
            None,
        ),
        (
            "real-download-failure",
            json!({
                "output": {
                    "task_status": "FAILED",
                    "code": "FILE_DOWNLOAD_FAILED",
                    "message": "failed to download audio"
                }
            }),
            Some("FILE_DOWNLOAD_FAILED"),
        ),
        (
            "canceled-status",
            json!({
                "output": {
                    "task_status": "CANCELED"
                }
            }),
            Some("CANCELED"),
        ),
    ];

    for (idx, (label, poll_payload, expected_err)) in cases.into_iter().enumerate() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let endpoint = format!("{origin}/api/v1/services/audio/asr/transcription");
        let origin_srv = origin.clone();
        let poll_body = poll_payload.to_string();

        let server = std::thread::spawn(move || {
            let (mut s1, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s1);
            let policy = json!({
                "data": {
                    "upload_host": format!("{origin_srv}/oss"),
                    "oss_access_key_id": "ak",
                    "signature": "sig",
                    "policy": "pol",
                    "upload_dir": "dashscope-instant/test"
                }
            })
            .to_string();
            write_json_response(&mut s1, &policy);

            let (mut s2, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s2);
            let _ = write!(
                s2,
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );

            let (mut s3, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s3);
            let submit = json!({"output": {"task_id": format!("task-{idx}")}}).to_string();
            write_json_response(&mut s3, &submit);

            let (mut s4, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s4);
            write_json_response(&mut s4, &poll_body);

            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock,
                "{label}: no extra download request expected after terminal poll"
            );
        });

        let mut pool = ProviderPool::new().unwrap();
        pool.submit(
            ProviderLane::Audio,
            ProviderRequest {
                operation_id: 700 + idx as u64,
                record_id: format!("rec-{label}"),
                config: ProviderConfig::new(
                    endpoint,
                    "qwen-audio-3.1-asr-flash-filetrans".into(),
                    "test-key".into(),
                )
                .with_asr_mode(AsrTransportMode::DashScopeFiletransHttp),
                task: ProviderTask::TranscribePcm16 {
                    pcm16: vec![0u8; 32_000],
                },
                timeout: Duration::from_secs(5),
            },
        )
        .unwrap();

        let event = wait_event(&mut pool);
        server.join().unwrap();

        match expected_err {
            None => {
                assert_eq!(
                    event.result,
                    Ok(ProviderOutput::Transcript {
                        segments: Vec::new()
                    }),
                    "{label}: expected empty transcript"
                );
            }
            Some(expected_code) => {
                let err = event
                    .result
                    .expect_err(&format!("{label}: expected error containing {expected_code}"));
                assert!(
                    err.contains(expected_code),
                    "{label}: expected error containing {expected_code}, got: {err}"
                );
            }
        }
    }
}

struct HeldServerState {
    in_flight: AtomicUsize,
    peak_in_flight: AtomicUsize,
    gates: Mutex<HashMap<String, tokio::sync::oneshot::Sender<String>>>,
    arrived_tx: std::sync::mpsc::Sender<String>,
    closed_tx: std::sync::mpsc::Sender<String>,
}

struct HeldHttpServer {
    origin: String,
    state: Arc<HeldServerState>,
    arrived_rx: std::sync::mpsc::Receiver<String>,
    closed_rx: std::sync::mpsc::Receiver<String>,
    stop_tx: tokio::sync::oneshot::Sender<()>,
    handle: std::thread::JoinHandle<()>,
}

fn spawn_held_http_server() -> HeldHttpServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel();
    let state = Arc::new(HeldServerState {
        in_flight: AtomicUsize::new(0),
        peak_in_flight: AtomicUsize::new(0),
        gates: Mutex::new(HashMap::new()),
        arrived_tx,
        closed_tx,
    });
    let state_srv = Arc::clone(&state);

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
                let state_conn = Arc::clone(&state_srv);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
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
                    let path = head
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_owned();
                    let is_audio = path.starts_with("/audio/");
                    let tag = path.clone();

                    if is_audio {
                        let now = state_conn.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        state_conn
                            .peak_in_flight
                            .fetch_max(now, Ordering::SeqCst);
                    }

                    let (release_tx, mut release_rx) = tokio::sync::oneshot::channel::<String>();
                    state_conn
                        .gates
                        .lock()
                        .unwrap()
                        .insert(tag.clone(), release_tx);
                    let _ = state_conn.arrived_tx.send(tag.clone());

                    let mut probe = [0u8; 16];
                    let outcome = tokio::select! {
                        msg = &mut release_rx => msg.ok(),
                        read = stream.read(&mut probe) => {
                            let _ = read;
                            None
                        }
                    };

                    if is_audio {
                        state_conn.in_flight.fetch_sub(1, Ordering::SeqCst);
                    }
                    state_conn.gates.lock().unwrap().remove(&tag);

                    match outcome {
                        Some(body) => {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.flush().await;
                        }
                        None => {
                            let _ = state_conn.closed_tx.send(tag);
                        }
                    }
                });
            }
        });
    });

    HeldHttpServer {
        origin,
        state,
        arrived_rx,
        closed_rx,
        stop_tx,
        handle,
    }
}

fn audio_req(origin: &str, op_id: u64, slot_name: &str) -> ProviderRequest {
    ProviderRequest {
        operation_id: op_id,
        record_id: format!("rec-{slot_name}"),
        config: ProviderConfig::new(
            format!("{origin}/audio/{slot_name}"),
            String::new(),
            "test-key".into(),
        )
        .with_asr_mode(AsrTransportMode::DeepSeekHttp),
        task: ProviderTask::TranscribePcm16 {
            pcm16: vec![1, 0, 2, 0, 3, 0, 4, 0],
        },
        timeout: Duration::from_secs(10),
    }
}

fn chat_req(origin: &str, op_id: u64, tag: &str) -> ProviderRequest {
    ProviderRequest {
        operation_id: op_id,
        record_id: format!("rec-{tag}"),
        config: ProviderConfig::new(
            format!("{origin}/chat/{tag}"),
            "deepseek-flash".into(),
            "test-key".into(),
        ),
        task: ProviderTask::Chat {
            system: "sys".into(),
            user: tag.into(),
        },
        timeout: Duration::from_secs(10),
    }
}

fn release_tag(state: &HeldServerState, tag: &str, body: String) {
    let tx = state
        .gates
        .lock()
        .unwrap()
        .remove(tag)
        .unwrap_or_else(|| panic!("missing gate for {tag}"));
    let _ = tx.send(body);
}

fn wait_for_tag(rx: &std::sync::mpsc::Receiver<String>, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        if let Ok(tag) = rx.recv_timeout(Duration::from_millis(50)) {
            if tag == expected {
                return;
            }
            seen.push(tag);
        }
    }
    panic!("did not observe {expected}; saw {seen:?}");
}

#[test]
fn provider_pool_runs_three_audio_tasks_concurrently_rejects_fourth_and_isolates_cancellation() {
    assert_eq!(MAX_AUDIO_CONCURRENCY, 3);
    let HeldHttpServer {
        origin,
        state,
        arrived_rx,
        closed_rx,
        stop_tx,
        handle: server,
    } = spawn_held_http_server();
    let mut pool = ProviderPool::new().unwrap();

    pool.submit(ProviderLane::Audio, audio_req(&origin, 1, "a1"))
        .unwrap();
    assert_eq!(pool.active_lane_count(ProviderLane::Audio), 1);
    assert!(!pool.is_lane_busy(ProviderLane::Audio));

    pool.submit(ProviderLane::Audio, audio_req(&origin, 2, "a2"))
        .unwrap();
    assert_eq!(pool.active_lane_count(ProviderLane::Audio), 2);
    assert!(!pool.is_lane_busy(ProviderLane::Audio));

    pool.submit(ProviderLane::Audio, audio_req(&origin, 3, "a3"))
        .unwrap();
    assert_eq!(pool.active_lane_count(ProviderLane::Audio), 3);
    assert!(pool.is_lane_busy(ProviderLane::Audio));

    let fourth = pool.submit(ProviderLane::Audio, audio_req(&origin, 4, "a4"));
    assert_eq!(
        fourth.unwrap_err(),
        "已有云端任务正在处理，请稍后重试"
    );

    let mut initial_arrived = Vec::new();
    for _ in 0..3 {
        initial_arrived.push(arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    initial_arrived.sort();
    assert_eq!(initial_arrived, vec!["/audio/a1", "/audio/a2", "/audio/a3"]);
    assert_eq!(state.in_flight.load(Ordering::SeqCst), 3);
    assert_eq!(state.peak_in_flight.load(Ordering::SeqCst), 3);

    pool.submit(ProviderLane::Summary, chat_req(&origin, 10, "sum1"))
        .unwrap();
    assert!(pool.is_lane_busy(ProviderLane::Summary));
    assert_eq!(
        pool.submit(ProviderLane::Summary, chat_req(&origin, 11, "sum2"))
            .unwrap_err(),
        "已有云端任务正在处理，请稍后重试"
    );

    pool.submit(ProviderLane::Ask, chat_req(&origin, 20, "ask1"))
        .unwrap();
    assert!(pool.is_lane_busy(ProviderLane::Ask));
    assert_eq!(
        pool.submit(ProviderLane::Ask, chat_req(&origin, 21, "ask2"))
            .unwrap_err(),
        "已有云端任务正在处理，请稍后重试"
    );

    let mut chat_arrived = Vec::new();
    for _ in 0..2 {
        chat_arrived.push(arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    chat_arrived.sort();
    assert_eq!(chat_arrived, vec!["/chat/ask1", "/chat/sum1"]);

    pool.cancel(ProviderLane::Audio, 2);
    wait_for_tag(&closed_rx, "/audio/a2");
    assert_eq!(pool.active_lane_count(ProviderLane::Audio), 2);
    assert!(!pool.is_lane_busy(ProviderLane::Audio));

    pool.submit(ProviderLane::Audio, audio_req(&origin, 5, "a5"))
        .unwrap();
    assert!(pool.is_lane_busy(ProviderLane::Audio));
    assert_eq!(
        arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        "/audio/a5"
    );
    assert_eq!(state.in_flight.load(Ordering::SeqCst), 3);

    release_tag(&state, "/audio/a1", json!({"text": "seg-a1"}).to_string());
    release_tag(&state, "/audio/a3", json!({"text": "seg-a3"}).to_string());
    release_tag(&state, "/audio/a5", json!({"text": "seg-a5"}).to_string());

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut audio_events = HashMap::new();
    while audio_events.len() < 3 {
        for ev in pool.poll() {
            assert_ne!(ev.operation_id, 2, "cancelled op 2 must never emit an event");
            audio_events.insert(ev.operation_id, ev);
        }
        assert!(Instant::now() < deadline, "timed out waiting for a1/a3/a5");
        std::thread::sleep(Duration::from_millis(5));
    }
    for (op_id, expected_text) in [(1, "seg-a1"), (3, "seg-a3"), (5, "seg-a5")] {
        let ProviderOutput::Transcript { segments } =
            audio_events[&op_id].result.as_ref().unwrap()
        else {
            panic!("expected transcript for op {op_id}");
        };
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, expected_text);
    }
    assert!(!pool.is_lane_busy(ProviderLane::Audio));

    for (op_id, name) in [(6, "b1"), (7, "b2"), (8, "b3")] {
        pool.submit(ProviderLane::Audio, audio_req(&origin, op_id, name))
            .unwrap();
    }
    assert!(pool.is_lane_busy(ProviderLane::Audio));
    for _ in 0..3 {
        let tag = arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(tag.starts_with("/audio/b"), "unexpected tag {tag}");
    }
    assert_eq!(state.in_flight.load(Ordering::SeqCst), 3);

    pool.cancel_audio().unwrap();
    let mut cancelled_b = Vec::new();
    for _ in 0..3 {
        cancelled_b.push(closed_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    cancelled_b.sort();
    assert_eq!(cancelled_b, vec!["/audio/b1", "/audio/b2", "/audio/b3"]);
    assert_eq!(pool.active_lane_count(ProviderLane::Audio), 0);
    assert!(!pool.is_lane_busy(ProviderLane::Audio));
    assert!(pool.is_lane_busy(ProviderLane::Summary));
    assert!(pool.is_lane_busy(ProviderLane::Ask));

    release_tag(
        &state,
        "/chat/sum1",
        json!({"choices": [{"message": {"content": "sum-ok"}}]}).to_string(),
    );
    release_tag(
        &state,
        "/chat/ask1",
        json!({"choices": [{"message": {"content": "ask-ok"}}]}).to_string(),
    );

    let mut chat_events = HashMap::new();
    while chat_events.len() < 2 {
        for ev in pool.poll() {
            assert!(
                !matches!(ev.operation_id, 6..=8),
                "cancelled audio op {} must never emit an event",
                ev.operation_id
            );
            chat_events.insert(ev.operation_id, ev);
        }
        assert!(Instant::now() < deadline, "timed out waiting for sum1/ask1");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        chat_events[&10].result,
        Ok(ProviderOutput::Chat {
            text: "sum-ok".into()
        })
    );
    assert_eq!(
        chat_events[&20].result,
        Ok(ProviderOutput::Chat {
            text: "ask-ok".into()
        })
    );

    let _ = stop_tx.send(());
    server.join().unwrap();
}

#[test]
fn qwen_filetrans_bypasses_client_silence_squeeze_and_preserves_original_pcm_and_timestamps() {
    use std::f64::consts::PI;

    let speech_ms = 2_000usize;
    let pause_ms = 5_000usize;
    let mut pcm = Vec::with_capacity((speech_ms * 2 + pause_ms) * 32);
    for i in 0..(speech_ms * 16) {
        let s = (10_000.0 * (2.0 * PI * 440.0 * (i as f64 / 16_000.0)).sin()).round() as i16;
        pcm.extend_from_slice(&s.to_le_bytes());
    }
    pcm.extend(std::iter::repeat_n(0u8, pause_ms * 32));
    for i in 0..(speech_ms * 16) {
        let s = (10_000.0 * (2.0 * PI * 440.0 * (i as f64 / 16_000.0)).sin()).round() as i16;
        pcm.extend_from_slice(&s.to_le_bytes());
    }
    assert!(
        koe_engine::audio::silence_squeeze::SilenceSqueezePlan::analyze_pcm16_le(&pcm)
            .was_squeezed(),
        "fixture must trigger SilenceSqueezePlan when squeezing is active"
    );
    let expected_pcm = pcm.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let ft_url = format!("{origin}/api/v1/services/audio/asr/transcription");
    let origin_srv = origin.clone();

    let server = std::thread::spawn(move || {
        let (mut s1, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s1);
        write_json_response(
            &mut s1,
            &json!({
                "data": {
                    "upload_host": format!("{origin_srv}/oss"),
                    "oss_access_key_id": "ak",
                    "signature": "sig",
                    "policy": "pol",
                    "upload_dir": "dir"
                }
            })
            .to_string(),
        );

        let (mut s2, _) = listener.accept().unwrap();
        let (_, upload_body) = read_http_request(&mut s2);
        let riff_pos = upload_body
            .windows(4)
            .position(|w| w == b"RIFF")
            .expect("uploaded multipart body must contain RIFF WAV header");
        let data_size = u32::from_le_bytes([
            upload_body[riff_pos + 40],
            upload_body[riff_pos + 41],
            upload_body[riff_pos + 42],
            upload_body[riff_pos + 43],
        ]) as usize;
        let uploaded_pcm = upload_body[riff_pos + 44..riff_pos + 44 + data_size].to_vec();
        write!(
            s2,
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();

        let (mut s3, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s3);
        write_json_response(
            &mut s3,
            &json!({"output": {"task_id": "task-bypass-1"}}).to_string(),
        );

        let (mut s4, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s4);
        write_json_response(
            &mut s4,
            &json!({
                "output": {
                    "task_status": "SUCCEEDED",
                    "results": [{"transcription_url": format!("{origin_srv}/result.json")}]
                }
            })
            .to_string(),
        );

        let (mut s5, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s5);
        write_json_response(
            &mut s5,
            &json!({
                "transcripts": [{
                    "channel_id": 0,
                    "sentences": [
                        {"begin_time": 0, "end_time": 2000, "text": "第一句", "speaker_id": 0},
                        {"begin_time": 7000, "end_time": 9000, "text": "第二句", "speaker_id": 1}
                    ]
                }]
            })
            .to_string(),
        );

        uploaded_pcm
    });

    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Audio,
        ProviderRequest {
            operation_id: 901,
            record_id: "rec-filetrans-bypass".into(),
            config: ProviderConfig::new(
                ft_url,
                "qwen-audio-3.1-asr-flash-filetrans".into(),
                "qwen-test-key".into(),
            )
            .with_asr_mode(AsrTransportMode::DashScopeFiletransHttp),
            task: ProviderTask::TranscribePcm16 { pcm16: pcm },
            timeout: Duration::from_secs(10),
        },
    )
    .unwrap();

    let ProviderOutput::Transcript { segments } = wait_event(&mut pool).result.unwrap() else {
        panic!("expected transcript");
    };
    let uploaded_pcm = server.join().unwrap();

    assert_eq!(uploaded_pcm.len(), expected_pcm.len());
    assert_eq!(uploaded_pcm, expected_pcm);
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].start_ms, 0);
    assert_eq!(segments[0].end_ms, 2_000);
    assert_eq!(segments[1].start_ms, 7_000);
    assert_eq!(segments[1].end_ms, 9_000);
}
