#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use koe_client_providers::{
    AsrTransportMode, ProviderConfig, ProviderEvent, ProviderPool, ProviderRequest, ProviderTask,
};
use serde_json::json;

pub fn accept_with_timeout(listener: &TcpListener, label: &str) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "{label} accept timeout");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("{error}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
}

pub fn read_http_headers(stream: &mut TcpStream) {
    let mut req_bytes = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "unexpected EOF before HTTP headers");
        req_bytes.extend_from_slice(&buf[..n]);
        if req_bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
}

pub fn read_http_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let header_end = loop {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "unexpected EOF reading HTTP request");
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&raw[..header_end - 4]).into_owned();
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| val.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while raw.len() < header_end + content_length {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "unexpected EOF reading HTTP body");
        raw.extend_from_slice(&buf[..n]);
    }
    (head, raw[header_end..header_end + content_length].to_vec())
}

pub fn read_streamed_http_head(reader: &mut impl BufRead) -> (String, usize) {
    let mut head = String::new();
    loop {
        assert!(reader.read_line(&mut head).unwrap() > 0);
        if head.ends_with("\r\n\r\n") {
            break;
        }
    }
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().unwrap())
        })
        .unwrap();
    (head, length)
}

pub fn write_json_response(stream: &mut TcpStream, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.flush();
}

pub fn write_empty_ok(stream: &mut TcpStream) {
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.flush();
}

pub fn wait_pool_event(pool: &mut ProviderPool, timeout_secs: u64, msg: &str) -> ProviderEvent {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        if let Some(event) = pool.poll().pop() {
            return event;
        }
        assert!(Instant::now() < deadline, "{msg}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[allow(clippy::too_many_arguments)]
pub fn chat_req(
    endpoint: String,
    op_id: u64,
    record_id: &str,
    model: &str,
    key: &str,
    system: &str,
    user: &str,
    timeout: Duration,
) -> ProviderRequest {
    ProviderRequest {
        operation_id: op_id,
        record_id: record_id.into(),
        config: ProviderConfig::new(endpoint, model.into(), key.into()),
        task: ProviderTask::Chat {
            system: system.into(),
            user: user.into(),
        },
        timeout,
    }
}

pub fn filetrans_req(
    endpoint: String,
    op_id: u64,
    record_id: &str,
    key: &str,
    pcm16: Vec<u8>,
    timeout: Duration,
) -> ProviderRequest {
    ProviderRequest {
        operation_id: op_id,
        record_id: record_id.into(),
        config: ProviderConfig::new(
            endpoint,
            "qwen-audio-3.1-asr-flash-filetrans".into(),
            key.into(),
        )
        .with_asr_mode(AsrTransportMode::DashScopeFiletransHttp),
        task: ProviderTask::TranscribePcm16 { pcm16 },
        timeout,
    }
}

pub fn spawn_filetrans_policy_server(upload_host: String) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let endpoint = format!("{origin}/api/v1/services/audio/asr/transcription");
    let handle = std::thread::spawn(move || {
        let (mut s1, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s1);
        let policy = json!({
            "data": {
                "upload_host": upload_host,
                "oss_access_key_id": "ak",
                "signature": "sig",
                "policy": "pol",
                "upload_dir": "dir"
            }
        })
        .to_string();
        write_json_response(&mut s1, &policy);
    });
    (endpoint, handle)
}

pub fn spawn_filetrans_poll_server(
    label: String,
    task_id: String,
    poll_body: String,
    expect_no_extra_req: bool,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let endpoint = format!("{origin}/api/v1/services/audio/asr/transcription");
    let origin_srv = origin.clone();
    let handle = std::thread::spawn(move || {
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
        write_empty_ok(&mut s2);

        let (mut s3, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s3);
        let submit = json!({"output": {"task_id": task_id}}).to_string();
        write_json_response(&mut s3, &submit);

        let (mut s4, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s4);
        write_json_response(&mut s4, &poll_body);

        if expect_no_extra_req {
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock,
                "{label}: no extra download request expected after terminal poll"
            );
        }
    });
    (endpoint, handle)
}
