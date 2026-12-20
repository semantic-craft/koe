use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use koe_engine::crypto::DeviceCrypto;
use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
use koe_engine::session::REAL_OPUS_20MS_440HZ_PACKET;
use koe_engine::transport::OPUS_FRAME_BYTES;
use koe_engine::wav::OpusWave;
use koe_runtime::KoeRuntime;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

pub const NOW: u64 = 1_800_000_000;

pub struct Sandbox(pub PathBuf, pub PathBuf);

impl Sandbox {
    pub fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("{prefix}-{pid}-{id}"));
        let external = std::env::temp_dir().join(format!("{prefix}-ext-{pid}-{id}"));
        fs::create_dir_all(&path).unwrap();
        fs::create_dir_all(&external).unwrap();
        Self(path, external)
    }

    pub fn open(&self) -> KoeRuntime {
        KoeRuntime::open(&self.0).unwrap()
    }

    pub fn external(&self, name: &str) -> PathBuf {
        self.1.join(name)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        let _ = fs::remove_dir_all(&self.1);
    }
}

pub fn dispatch_raw(runtime: &mut KoeRuntime, cmd: Value, now: u64) -> Value {
    serde_json::from_str(&runtime.dispatch_json(&cmd.to_string(), now)).unwrap()
}

pub fn dispatch_ok(runtime: &mut KoeRuntime, cmd: Value, now: u64) -> Value {
    if cmd["type"] == "configure_provider" {
        runtime.dispatch_json(
            r#"{"type":"set_meeting_audio_policy","policy":"cloud_allowed"}"#,
            now,
        );
    }
    let snap = dispatch_raw(runtime, cmd.clone(), now);
    assert!(
        snap["error"].is_null(),
        "unexpected error for {cmd}: {}",
        snap["error"]
    );
    snap
}

pub fn create_note(runtime: &mut KoeRuntime, title: &str, text: &str, now: u64) -> String {
    dispatch_ok(
        runtime,
        json!({"type": "create_note", "title": title, "text": text}),
        now,
    )["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub fn create_note_stay(runtime: &mut KoeRuntime, title: &str, text: &str, now: u64) -> String {
    let snap = dispatch_ok(
        runtime,
        json!({"type": "create_note", "title": title, "text": text, "stayOnPage": true}),
        now,
    );
    snap["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["title"] == title)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub fn write_wav(path: &Path, sample_byte: u8) -> Vec<u8> {
    let mut wav = OpusWave::wav_header_with_rate(3200, 16000).to_vec();
    wav.extend(vec![sample_byte; 3200]);
    fs::write(path, &wav).unwrap();
    wav
}

pub fn rx_frame(group: u8, cmd: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = RX_MAGIC.to_vec();
    frame.extend_from_slice(&[1, group, cmd]);
    frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(ProtocolFrame::checksum(&frame));
    frame
}

pub fn unencrypted_file_head_rx(file_id: u32, file_size: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(9);
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&file_size.to_le_bytes());
    payload.push(0);
    rx_frame(0x1a, 0x07, &payload)
}

pub fn slices_rx(sequences: std::ops::Range<u32>) -> Vec<u8> {
    let mut payload = Vec::new();
    for seq in sequences {
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(0);
        let mut opus = [0u8; OPUS_FRAME_BYTES];
        opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        payload.extend_from_slice(&opus);
        payload.push(0);
    }
    rx_frame(0x1a, 0x08, &payload)
}

pub fn catalog_1b0e_rx(file_id: u32, duration_ms: u32, end_time: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(14);
    payload.extend_from_slice(&1u16.to_le_bytes());
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&duration_ms.to_le_bytes());
    payload.extend_from_slice(&end_time.to_le_bytes());
    rx_frame(0x1b, 0x0e, &payload)
}

pub fn connect_bean(runtime: &mut KoeRuntime, connection_id: &str, now: u64) {
    dispatch_ok(
        runtime,
        json!({"type": "device_event", "event": "connecting", "connectionId": connection_id}),
        now,
    );
    dispatch_ok(
        runtime,
        json!({"type": "device_event", "event": "ready", "connectionId": connection_id}),
        now,
    );
    let outbound = runtime.drain_outbound_ble_frames();
    let ecdh_tx = outbound
        .iter()
        .find(|f| f.len() >= 75 && f[5] == 0x2e && f[6] == 0x01)
        .expect("ready event must emit 2E/01 ECDH public key");
    let host_pub = &ecdh_tx[9..74];
    let bean_priv = [0x42u8; 32];
    let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, host_pub).unwrap();

    let mut telemetry = vec![0u8; 40];
    telemetry[0] = 1;
    telemetry[1] = 8;
    telemetry[2] = 1;
    telemetry[3..8].copy_from_slice(b"4.92.");
    telemetry[8..24].copy_from_slice(b"007f1d04cca30000");
    telemetry[24..28].copy_from_slice(&65536u32.to_le_bytes());
    telemetry[28..32].copy_from_slice(&32768u32.to_le_bytes());
    telemetry[33..38].copy_from_slice(b"1.0.0");
    telemetry[38] = 9;
    runtime.ingest_ble_chunk(&rx_frame(0x01, 0x01, &telemetry), now);

    let mut ecdh_reply = Vec::with_capacity(97);
    ecdh_reply.extend_from_slice(&bean_pub);
    ecdh_reply.extend_from_slice(&shared);
    runtime.ingest_ble_chunk(&rx_frame(0x2e, 0x01, &ecdh_reply), now);
    runtime.drain_outbound_ble_frames();
    assert_eq!(runtime.snapshot(now)["device"]["connected"], true);
}

pub fn start_and_ingest_mic(
    runtime: &mut KoeRuntime,
    include_system: bool,
    sample: i16,
    now: u64,
) -> (String, String) {
    let mic = dispatch_ok(
        runtime,
        json!({"type": "start_microphone", "inputId": "built-in", "includeSystem": include_system}),
        now,
    )["microphone"]
        .clone();
    let record_id = mic["recordId"].as_str().unwrap().to_owned();
    let session_id = mic["sessionId"].as_str().unwrap().to_owned();
    let lanes: &[&str] = if include_system {
        &["microphone", "system"]
    } else {
        &["microphone"]
    };
    for lane in lanes {
        dispatch_ok(
            runtime,
            json!({
                "type": "microphone_started",
                "recordId": record_id,
                "sessionId": session_id,
                "lane": lane,
                "sampleRate": 16000
            }),
            now,
        );
        let receipt = runtime.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane,
            sequence: 0,
            samples: &vec![sample; 320],
            timing: None,
            last_projected_now_sec: 0,
            now,
        });
        assert_eq!(receipt.status, koe_runtime::PcmIngestStatus::Accepted);
    }
    (record_id, session_id)
}

pub fn finish_mic_capture(runtime: &mut KoeRuntime, snap: &Value, now: u64) -> Value {
    let rec_id = snap["microphone"]["recordId"].as_str().unwrap();
    let session_id = snap["microphone"]["sessionId"].as_str().unwrap();
    dispatch_ok(
        runtime,
        json!({
            "type": "microphone_prepared",
            "recordId": rec_id,
            "sessionId": session_id,
            "epoch": 0,
            "clockNs": 1_000_000_000_u64
        }),
        now,
    );
    dispatch_ok(
        runtime,
        json!({
            "type": "microphone_started",
            "recordId": rec_id,
            "sessionId": session_id,
            "lane": "microphone",
            "sampleRate": 16000
        }),
        now,
    );
    let receipt = runtime.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
        record_id: rec_id,
        session_id,
        lane: "microphone",
        sequence: 0,
        samples: &vec![120_i16; 320],
        timing: Some((0, 1_000_000_000_u64)),
        last_projected_now_sec: 0,
        now,
    });
    assert_eq!(receipt.status, koe_runtime::PcmIngestStatus::Accepted);
    dispatch_ok(runtime, json!({ "type": "capture_action", "action": "end" }), now + 1);
    dispatch_ok(
        runtime,
        json!({
            "type": "microphone_stopped",
            "recordId": rec_id,
            "sessionId": session_id,
            "lane": "microphone",
            "sequence": 1,
            "epoch": 0
        }),
        now + 1,
    )
}

pub fn poll_until(
    runtime: &mut KoeRuntime,
    now: u64,
    predicate: impl Fn(&KoeRuntime) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        runtime.poll_timers(5, now);
        if predicate(runtime) {
            return runtime.snapshot(now);
        }
        let snap = runtime.snapshot(now);
        assert!(snap["error"].is_null(), "unexpected poll error: {}", snap["error"]);
        assert!(Instant::now() < deadline, "timed out waiting for predicate: {snap}");
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn accept_http_stream(listener: &TcpListener) -> Option<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("accept failed: {e}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let Ok(count) = stream.read(&mut chunk) else {
            return None;
        };
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(boundary) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..boundary]);
            let length: usize = headers
                .lines()
                .find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| val.trim().parse().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if bytes.len() >= boundary + 4 + length {
                break;
            }
        }
    }
    Some(stream)
}

pub fn write_http_json(mut stream: TcpStream, status_line: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

pub fn write_chat_response(stream: TcpStream, content: &str) {
    let body = json!({"choices": [{"message": {"content": content}}]}).to_string();
    write_http_json(stream, "200 OK", &body);
}

pub fn single_chat_server(answer: String) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let stream = accept_http_stream(&listener).expect("timed out waiting for chat request");
        write_chat_response(stream, &answer);
    });
    (endpoint, handle)
}

pub fn gated_chat_server(
    answer: String,
) -> (String, mpsc::Receiver<()>, mpsc::Sender<()>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let (req_tx, req_rx) = mpsc::channel();
    let (rel_tx, rel_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let Some(stream) = accept_http_stream(&listener) else {
            return;
        };
        let _ = req_tx.send(());
        if rel_rx.recv_timeout(Duration::from_secs(5)).is_err() {
            return;
        }
        write_chat_response(stream, &answer);
    });
    (endpoint, req_rx, rel_tx, handle)
}

pub fn gated_chat_status_server(
    status_line: &'static str,
    response_body: String,
) -> (String, mpsc::Receiver<()>, mpsc::Sender<()>, thread::JoinHandle<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let Some(stream) = accept_http_stream(&listener) else {
            return false;
        };
        let _ = arrived_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
        write_http_json(stream, status_line, &response_body);
        true
    });
    (url, arrived_rx, release_tx, handle)
}

#[allow(clippy::result_large_err)]
pub fn gated_asr_server(
    expected_key: &'static str,
    transcript_text: &'static str,
) -> (String, mpsc::Receiver<()>, mpsc::Sender<()>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let (audio_received, wait_audio) = mpsc::channel();
    let (release_finals, wait_release) = mpsc::channel();
    let handle = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let Ok(Ok((stream, _))) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
                else {
                    return;
                };
                let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                    stream,
                    |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                     response| {
                        assert_eq!(
                            request.headers()["authorization"],
                            format!("Bearer {expected_key}")
                        );
                        Ok(response)
                    },
                )
                .await
                else {
                    return;
                };
                let Some(Ok(first)) = ws.next().await else {
                    return;
                };
                let run: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
                let id = run["header"]["task_id"].as_str().unwrap().to_owned();
                let _ = ws
                    .send(Message::Text(
                        json!({"header":{"event":"task-started","task_id":id},"payload":{}})
                            .to_string()
                            .into(),
                    ))
                    .await;
                while let Some(Ok(frame)) = ws.next().await {
                    if let Message::Text(text) = frame {
                        let finish: Value = serde_json::from_str(&text).unwrap();
                        if finish["header"]["action"] == "finish-task" {
                            break;
                        }
                    }
                }
                let _ = audio_received.send(());
                if wait_release.recv_timeout(Duration::from_secs(5)).is_err() {
                    return;
                }
                let _ = ws
                    .send(Message::Text(
                        json!({
                            "header":{"event":"result-generated","task_id":id},
                            "payload":{"output":{"sentence":{"sentence_id":0,"sentence_end":true,"begin_time":0,"end_time":100,"text":transcript_text}}}
                        })
                        .to_string()
                        .into(),
                    ))
                    .await;
                let _ = ws
                    .send(Message::Text(
                        json!({"header":{"event":"task-finished","task_id":id},"payload":{}})
                            .to_string()
                            .into(),
                    ))
                    .await;
                let _ = ws.close(None).await;
            });
    });
    (endpoint, wait_audio, release_finals, handle)
}
