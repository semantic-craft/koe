#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use koe_engine::{
    crypto::{AesCtrStreamDecrypt, DeviceCrypto},
    frame::{ProtocolFrame, RX_MAGIC},
    session::REAL_OPUS_20MS_440HZ_PACKET,
    transport::OPUS_FRAME_BYTES,
};
use koe_runtime::KoeRuntime;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub struct TestDir(pub PathBuf);

impl TestDir {
    pub fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TestDir {
    type Target = PathBuf;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for TestDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

pub fn dispatch(runtime: &mut KoeRuntime, cmd: Value, now: u64) -> Value {
    serde_json::from_str(&runtime.dispatch_json(&cmd.to_string(), now)).unwrap()
}

pub fn dispatch_ok(runtime: &mut KoeRuntime, cmd: Value, now: u64) -> Value {
    let snap = dispatch(runtime, cmd, now);
    assert!(snap["error"].is_null(), "unexpected error: {}", snap["error"]);
    snap
}

pub fn poll_until(
    runtime: &mut KoeRuntime,
    elapsed_ms: u64,
    now: u64,
    timeout: Duration,
    done: impl Fn(&KoeRuntime) -> bool,
) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        runtime.poll_timers(elapsed_ms, now);
        if done(runtime) {
            return runtime.snapshot(now);
        }
        let snapshot = runtime.snapshot(now);
        assert!(snapshot["error"].is_null(), "{}", snapshot["error"]);
        assert!(
            Instant::now() < deadline,
            "runtime did not reach expected state: {snapshot}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn build_rx_frame(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::from(RX_MAGIC);
    frame.extend_from_slice(&[0x01, cmd_type, cmd_id]);
    frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(ProtocolFrame::checksum(&frame));
    frame
}

pub fn build_telemetry_rx_with(
    serial: &[u8; 16],
    battery_level: u8,
    recording_flag_early: u8,
    recording_status_late: u8,
) -> Vec<u8> {
    let mut pkt = Vec::from(RX_MAGIC);
    pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00]);
    pkt.push(1);
    pkt.push(battery_level);
    pkt.push(recording_flag_early);
    pkt.extend_from_slice(b"04.92");
    pkt.extend_from_slice(serial);
    pkt.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
    pkt.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
    pkt.push(0);
    pkt.extend_from_slice(b"2.1.0");
    pkt.push(9);
    pkt.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
    pkt.extend_from_slice(&[0, 0, 0, 0, 0]);
    pkt.push(recording_status_late);
    pkt.extend_from_slice(b"1.0.0");
    let total_len = u16::try_from(pkt.len() + 1).unwrap().to_le_bytes();
    pkt[7] = total_len[0];
    pkt[8] = total_len[1];
    let csum = ProtocolFrame::checksum(&pkt);
    pkt.push(csum);
    pkt
}

pub fn build_telemetry_rx(recording_status: u8, battery_level: u8) -> Vec<u8> {
    build_telemetry_rx_with(b"D3200REPLAY00001", battery_level, 0, recording_status)
}

pub struct BeanConnect<'a> {
    pub device_name: &'a str,
    pub bean_priv: [u8; 32],
    pub telemetry_rx: Option<&'a [u8]>,
    pub telemetry_before_ecdh: bool,
    pub include_empty_catalog: bool,
    pub drain_after: bool,
}

impl Default for BeanConnect<'_> {
    fn default() -> Self {
        Self {
            device_name: "Soundcore Work",
            bean_priv: [0x24u8; 32],
            telemetry_rx: None,
            telemetry_before_ecdh: false,
            include_empty_catalog: true,
            drain_after: false,
        }
    }
}

pub fn connect_bean_with_telemetry(
    runtime: &mut KoeRuntime,
    connection_id: &str,
    now: u64,
    opts: BeanConnect<'_>,
) -> [u8; 32] {
    dispatch_ok(
        runtime,
        json!({
            "type": "device_event",
            "event": "connecting",
            "connectionId": connection_id,
            "deviceName": opts.device_name
        }),
        now,
    );
    dispatch_ok(
        runtime,
        json!({
            "type": "device_event",
            "event": "ready",
            "connectionId": connection_id,
            "deviceName": opts.device_name
        }),
        now,
    );

    let outbound = runtime.drain_outbound_ble_frames();
    let ecdh_tx = outbound
        .iter()
        .find(|f| f.len() >= 75 && f[5] == 0x2E && f[6] == 0x01)
        .expect("ready event must emit 2E/01 public key frame");
    let client_pub = &ecdh_tx[9..74];

    let bean_pub = DeviceCrypto::p256_public_key(&opts.bean_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&opts.bean_priv, client_pub).unwrap();
    let mut ecdh_payload = Vec::with_capacity(97);
    ecdh_payload.extend_from_slice(&bean_pub);
    ecdh_payload.extend_from_slice(&shared);
    let ecdh_rx = build_rx_frame(0x2E, 0x01, &ecdh_payload);

    let derived = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
    let mut session_key = [0u8; 32];
    session_key.copy_from_slice(&derived);

    if opts.telemetry_before_ecdh {
        if let Some(telemetry) = opts.telemetry_rx {
            runtime.ingest_ble_chunk(telemetry, now);
        }
    }
    runtime.ingest_ble_chunk(&ecdh_rx, now);
    if !opts.telemetry_before_ecdh {
        if let Some(telemetry) = opts.telemetry_rx {
            runtime.ingest_ble_chunk(telemetry, now);
        }
    }
    if opts.include_empty_catalog {
        runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &[0, 0]), now);
    }
    if opts.drain_after {
        runtime.drain_outbound_ble_frames();
    }
    session_key
}

pub fn connect_deterministic_bean(
    runtime: &mut KoeRuntime,
    connection_id: &str,
    now: u64,
) -> [u8; 32] {
    let telemetry = build_telemetry_rx(0, 8);
    connect_bean_with_telemetry(
        runtime,
        connection_id,
        now,
        BeanConnect {
            telemetry_rx: Some(&telemetry),
            ..Default::default()
        },
    )
}

pub fn build_file_head_rx(
    session_key: &[u8; 32],
    file_id: u32,
    file_size: u32,
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
    session_nonce: &[u8; 16],
) -> Vec<u8> {
    let mut key_material = b"soundcored3200".to_vec();
    key_material.extend_from_slice(file_key);
    let wrapped_key =
        DeviceCrypto::aes_ctr_decrypt(&key_material, session_key, session_nonce).unwrap();
    let mut payload = Vec::with_capacity(87);
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&file_size.to_le_bytes());
    payload.extend_from_slice(file_nonce);
    payload.extend_from_slice(&wrapped_key);
    payload.extend_from_slice(session_nonce);
    payload.push(0);
    build_rx_frame(0x1A, 0x07, &payload)
}

pub fn build_catalog_1b0e_rx(entries: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(2 + entries.len() * 12);
    payload.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
    for (a, b, c) in entries {
        payload.extend_from_slice(&a.to_le_bytes());
        payload.extend_from_slice(&b.to_le_bytes());
        payload.extend_from_slice(&c.to_le_bytes());
    }
    build_rx_frame(0x1B, 0x0E, &payload)
}

pub fn build_encrypted_audio_rx(
    sequence: u32,
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
) -> Vec<u8> {
    let mut opus = [0u8; OPUS_FRAME_BYTES];
    opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    build_encrypted_slice_rx(sequence, file_key, file_nonce, &opus)
}

pub fn build_encrypted_slice_rx(
    sequence: u32,
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
    plain_opus: &[u8],
) -> Vec<u8> {
    let mut opus = [0u8; OPUS_FRAME_BYTES];
    opus[..plain_opus.len()].copy_from_slice(plain_opus);
    AesCtrStreamDecrypt::new(file_key, file_nonce)
        .unwrap()
        .decrypt_contiguous_in_place(&mut opus, sequence);
    let mut payload = Vec::with_capacity(166);
    payload.extend_from_slice(&sequence.to_le_bytes());
    payload.push(0);
    payload.extend_from_slice(&opus);
    payload.push(0);
    build_rx_frame(0x1A, 0x08, &payload)
}

pub fn accept_tcp(listener: &TcpListener, timeout: Duration, label: &str) -> TcpStream {
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((stream, _)) => return stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "{label}");
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("fixture accept failed: {error}"),
        }
    }
}

pub fn read_http_json_request(
    stream: &mut TcpStream,
    timeout: Duration,
    expected_start: Option<&str>,
    expected_bearer: Option<&str>,
) -> Value {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(timeout)).unwrap();
    stream.set_write_timeout(Some(timeout)).unwrap();
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let count = stream.read(&mut chunk).unwrap();
        assert!(count > 0, "HTTP request ended before its body");
        bytes.extend_from_slice(&chunk[..count]);
        assert!(bytes.len() < 512 * 1024, "unexpectedly large fixture request");
        let Some(boundary) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let headers = std::str::from_utf8(&bytes[..boundary]).unwrap();
        if let Some(start) = expected_start {
            assert!(headers.starts_with(start), "unexpected request line: {headers}");
        }
        if let Some(bearer) = expected_bearer {
            let needle = format!("authorization: bearer {bearer}");
            assert!(headers.to_lowercase().contains(&needle), "missing bearer auth");
        }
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

pub fn write_http_json_response(stream: &mut TcpStream, body: &str) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

pub fn spawn_chat_server(
    answers: Vec<String>,
    path: &'static str,
    timeout: Duration,
    expected_bearer: Option<&'static str>,
) -> (String, mpsc::Receiver<Value>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}{path}", listener.local_addr().unwrap());
    let (send_request, requests) = mpsc::channel();
    let expected_start = format!("POST {path} HTTP/1.1");
    let worker = thread::spawn(move || {
        for answer in answers {
            let mut stream = accept_tcp(&listener, timeout, "no chat request");
            let request = read_http_json_request(
                &mut stream,
                timeout,
                Some(&expected_start),
                expected_bearer,
            );
            let _ = send_request.send(request);
            let body = json!({"choices":[{"message":{"content":answer}}]}).to_string();
            write_http_json_response(&mut stream, &body);
        }
    });
    (endpoint, requests, worker)
}
