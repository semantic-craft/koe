use std::f64::consts::PI;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use super::{ProviderEvent, ProviderPool};

pub(super) fn synthetic_speech_and_silence_pcm16(
    cycles: u64,
    speech_ms: u64,
    pause_ms: u64,
) -> (Vec<u8>, Vec<(u64, u64)>) {
    let speech_samples = (speech_ms as usize) * 16;
    let mut speech = Vec::with_capacity(speech_samples * 2);
    for i in 0..speech_samples {
        let t = i as f64 / 16_000.0;
        let sample = (9_000.0 * (2.0 * PI * 440.0 * t).sin()).round() as i16;
        speech.extend_from_slice(&sample.to_le_bytes());
    }
    let silence = vec![0u8; (pause_ms as usize) * 32];
    let mut pcm = Vec::with_capacity(((cycles * (speech_ms + pause_ms)) as usize) * 32);
    let mut spans = Vec::with_capacity(cycles as usize);
    for i in 0..cycles {
        let orig_start = i * (speech_ms + pause_ms);
        spans.push((orig_start, orig_start + speech_ms));
        pcm.extend_from_slice(&speech);
        pcm.extend_from_slice(&silence);
    }
    (pcm, spans)
}

pub(super) fn read_http_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let mut header_end = None;
    let mut content_length = 0usize;
    loop {
        let n = stream.read(&mut buf).expect("read http");
        assert!(n > 0, "unexpected EOF");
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

pub(super) fn write_json_response(stream: &mut TcpStream, body: &str) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .expect("write resp");
}

pub(super) fn wait_pool(pool: &mut ProviderPool) -> ProviderEvent {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(event) = pool.poll().pop() {
            return event;
        }
        assert!(Instant::now() < deadline, "provider pool result timeout");
        std::thread::sleep(Duration::from_millis(5));
    }
}
