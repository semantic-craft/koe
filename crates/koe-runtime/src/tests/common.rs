#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use crate::KoeRuntime;
use koe_engine::{
    crypto::{AesCtrStreamDecrypt, DeviceCrypto},
    frame::{ProtocolFrame, RX_MAGIC},
    models::OfflineFileEntry,
    session::REAL_OPUS_20MS_440HZ_PACKET,
    transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES},
};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    io::Read,
    net::{TcpListener, TcpStream},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

pub(super) const NOW: u64 = 1_800_000_000;

pub(super) struct Sandbox(pub(super) PathBuf);

impl Sandbox {
    pub(super) fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn command_at(runtime: &mut KoeRuntime, value: Value, now: u64) -> Value {
    if value["type"] == "configure_provider" {
        runtime.dispatch_json(r#"{"type":"configure_speech","engine":"cloud"}"#, now);
        runtime.dispatch_json(
            r#"{"type":"set_meeting_audio_policy","policy":"cloud_allowed"}"#,
            now,
        );
    }
    let result: Value =
        serde_json::from_str(&runtime.dispatch_json(&value.to_string(), now)).unwrap();
    assert!(result["error"].is_null(), "{}", result["error"]);
    result
}

/// Wait for the actual condition. Provider callbacks wake us immediately.
/// Loopback sockets and a worker exiting after its callback still need a timer tick.
#[track_caller]
pub(super) fn poll_until<T>(
    runtime: &mut KoeRuntime,
    timeout: Duration,
    mut step: impl FnMut(&mut KoeRuntime) -> Option<T>,
) -> T {
    let (tx, rx) = mpsc::sync_channel(1);
    let wake = runtime.wakeup_signal();
    assert!(wake.set(Arc::new(move || {
        let _ = tx.try_send(());
    })));
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(result) = step(runtime) {
            wake.clear();
            return result;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out: {:?}", runtime.error_str());
        let _ = rx.recv_timeout(remaining.min(Duration::from_millis(5)));
    }
}

pub(super) fn poll_timers_until(
    runtime: &mut KoeRuntime,
    elapsed_ms: u64,
    now: u64,
    timeout: Duration,
    done: impl Fn(&KoeRuntime) -> bool,
) -> Value {
    poll_until(runtime, timeout, |rt| {
        rt.poll_timers(elapsed_ms, now);
        let snapshot = rt.snapshot(now);
        assert!(snapshot["error"].is_null(), "{}", snapshot["error"]);
        done(rt).then_some(snapshot)
    })
}

pub(super) fn accept_provider_request(rt: &mut KoeRuntime, listener: &TcpListener) -> TcpStream {
    let stream = poll_until(rt, Duration::from_secs(12), |runtime| {
        runtime.poll_provider();
        match listener.accept() {
            Ok((stream, _)) => Some(stream),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
            Err(e) => panic!("loopback accept failed: {e}"),
        }
    });
    stream.set_nonblocking(false).unwrap();
    stream
}

pub(super) fn read_http_request(stream: &mut std::net::TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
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
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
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
}

pub(super) fn build_rx_frame(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::from(RX_MAGIC);
    frame.extend_from_slice(&[0x01, cmd_type, cmd_id]);
    frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(ProtocolFrame::checksum(&frame));
    frame
}

pub(super) fn build_telemetry_rx_with(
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

pub(super) fn connect_simulated_bean_raw(
    runtime: &mut KoeRuntime,
    connection_id: &str,
    now: u64,
    telemetry_rx: Option<&[u8]>,
    include_empty_catalog: bool,
    drain_after: bool,
) -> [u8; 32] {
    for event in ["connecting", "ready"] {
        let snap: Value = serde_json::from_str(
            &runtime.dispatch_json(
                &json!({
                    "type": "device_event",
                    "event": event,
                    "connectionId": connection_id,
                    "deviceName": "Soundcore Work"
                })
                .to_string(),
                now,
            ),
        )
        .unwrap();
        assert!(snap["error"].is_null(), "{snap}");
    }
    let outbound = runtime.drain_outbound_ble_frames();
    let ecdh_tx = outbound
        .iter()
        .find(|f| f.len() >= 75 && f[5] == 0x2E && f[6] == 0x01)
        .expect("ready event must emit 2E/01 public key frame");
    let client_pub = &ecdh_tx[9..74];
    let bean_priv = [0x24u8; 32];
    let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, client_pub).unwrap();
    let mut ecdh_payload = Vec::with_capacity(97);
    ecdh_payload.extend_from_slice(&bean_pub);
    ecdh_payload.extend_from_slice(&shared);
    runtime.ingest_ble_chunk(&build_rx_frame(0x2E, 0x01, &ecdh_payload), now);
    if let Some(telemetry) = telemetry_rx {
        runtime.ingest_ble_chunk(telemetry, now);
    }
    if include_empty_catalog {
        runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &[0, 0]), now);
    }
    if drain_after {
        runtime.drain_outbound_ble_frames();
    }
    let derived = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
    let mut session_key = [0u8; 32];
    session_key.copy_from_slice(&derived);
    session_key
}

pub(super) fn build_head_rx(
    session_key: &[u8; 32],
    file_id: u32,
    file_size: u32,
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
    session_nonce: &[u8; 16],
) -> Vec<u8> {
    let mut plain_key_mat = Vec::with_capacity(46);
    plain_key_mat.extend_from_slice(b"soundcored3200");
    plain_key_mat.extend_from_slice(file_key);
    let enc_file_key =
        DeviceCrypto::aes_ctr_decrypt(&plain_key_mat, session_key, session_nonce).unwrap();
    let mut payload = Vec::with_capacity(87);
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&file_size.to_le_bytes());
    payload.extend_from_slice(file_nonce);
    payload.extend_from_slice(&enc_file_key);
    payload.extend_from_slice(session_nonce);
    payload.push(0);
    build_rx_frame(0x1A, 0x07, &payload)
}

pub(super) fn catalog_1b0e_rx(entries: &[OfflineFileEntry]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(2 + entries.len() * 12);
    payload.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
    for entry in entries {
        payload.extend_from_slice(&entry.file_id.to_le_bytes());
        payload.extend_from_slice(&entry.end_time.unwrap_or(0).to_le_bytes());
        payload.extend_from_slice(&entry.duration_ms.to_le_bytes());
    }
    build_rx_frame(0x1B, 0x0E, &payload)
}

pub(super) fn build_encrypted_slices_rx(
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
    sequences: std::ops::Range<u32>,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(sequences.len() * SLICE_RECORD_BYTES);
    let dec = AesCtrStreamDecrypt::new(file_key, file_nonce).unwrap();
    for seq in sequences {
        let mut opus = [0u8; OPUS_FRAME_BYTES];
        opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        dec.decrypt_contiguous_in_place(&mut opus, seq);
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(0);
        payload.extend_from_slice(&opus);
        payload.push(0);
    }
    build_rx_frame(0x1A, 0x08, &payload)
}

#[test]
fn default_production_thresholds_remain_unchanged() {
    let vad = koe_engine::VadSegmenterConfig::default();
    assert_eq!(vad.soft_min_ms, 120_000);
    assert_eq!(vad.hard_max_ms, 300_000);
    assert_eq!(vad.min_silence_ms, 2_000);
    assert_eq!(vad.frame_ms, 20);
    assert_eq!(vad.speech_onset_ms, 160);
    assert_eq!(vad.hangover_ms, 400);
    assert_eq!(crate::command::ALL_DAY_SEGMENT_MS, 300_000);
    assert_eq!(crate::capture::BEAN_HARD_CAP_SLICES, 15_000);
    assert_eq!(crate::device::OFFLINE_ALL_DAY_MIN_DURATION_MS, 180_000);
    assert_eq!(koe_engine::dji::import::DJI_IMPORT_ALL_DAY_THRESHOLD_MS, 180_000);
    assert_eq!(koe_engine::wav::TRANSCRIPTION_WINDOW_MS, 900_000);

    let root = Sandbox::new("koe-default-thresholds");
    let rt = KoeRuntime::open(&root.0).unwrap();
    assert_eq!(rt.capture.effective_all_day_vad_config().hard_max_ms, 300_000);
    assert_eq!(rt.capture.effective_bean_hard_cap_slices(), 15_000);
    assert_eq!(rt.device.effective_offline_all_day_min_duration_ms(), 180_000);
    assert_eq!(rt.device.effective_transcription_window_ms(), 900_000);
    assert_eq!(rt.processing.effective_transcription_window_ms(), 900_000);
}
