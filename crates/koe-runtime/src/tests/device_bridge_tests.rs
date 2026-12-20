use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

use koe_engine::{
    commands::DeviceCommands,
    crypto::{AesCtrStreamDecrypt, DeviceCrypto},
    frame::{ProtocolFrame, RX_MAGIC},
    session::REAL_OPUS_20MS_440HZ_PACKET,
    transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES},
};
use serde_json::{json, Value};

use crate::{resolve_bridge_socket_path_with_env, KoeRuntime};
use std::path::{Path, PathBuf};

pub(super) const NOW: u64 = 1_800_000_000;

pub(super) struct Sandbox(pub(super) PathBuf);

impl Sandbox {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-mcp-device-{}-{}",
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

pub(super) fn build_rx_frame(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::from(RX_MAGIC);
    frame.extend_from_slice(&[0x01, cmd_type, cmd_id]);
    frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(ProtocolFrame::checksum(&frame));
    frame
}

fn build_telemetry_rx(recording_status: u8, battery_level: u8) -> Vec<u8> {
    let mut pkt = Vec::from(RX_MAGIC);
    pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00]);
    pkt.push(1);
    pkt.push(battery_level);
    pkt.push(0);
    pkt.extend_from_slice(b"04.92");
    pkt.extend_from_slice(b"D3200COLLAR00001");
    pkt.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
    pkt.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
    pkt.push(0);
    pkt.extend_from_slice(b"2.1.0");
    pkt.push(9);
    pkt.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
    pkt.extend_from_slice(&[0, 0, 0, 0, 0]);
    pkt.push(recording_status);
    pkt.extend_from_slice(b"1.0.0");
    let total_len = (pkt.len() + 1) as u16;
    pkt[7] = (total_len & 0xFF) as u8;
    pkt[8] = ((total_len >> 8) & 0xFF) as u8;
    let csum = ProtocolFrame::checksum(&pkt);
    pkt.push(csum);
    pkt
}

pub(super) fn connect_simulated_bean(
    runtime: &mut KoeRuntime,
    connection_id: &str,
    now: u64,
) -> [u8; 32] {
    connect_simulated_bean_with_status(runtime, connection_id, now, 0)
}

fn connect_simulated_bean_raw(
    runtime: &mut KoeRuntime,
    connection_id: &str,
    now: u64,
    recording_status: u8,
) -> [u8; 32] {
    let connecting = runtime.dispatch_json(
        &json!({
            "type": "device_event",
            "event": "connecting",
            "connectionId": connection_id,
            "deviceName": "Soundcore Work"
        })
        .to_string(),
        now,
    );
    let snap: Value = serde_json::from_str(&connecting).unwrap();
    assert!(snap["error"].is_null(), "{snap}");

    let ready = runtime.dispatch_json(
        &json!({
            "type": "device_event",
            "event": "ready",
            "connectionId": connection_id,
            "deviceName": "Soundcore Work"
        })
        .to_string(),
        now,
    );
    let snap: Value = serde_json::from_str(&ready).unwrap();
    assert!(snap["error"].is_null(), "{snap}");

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
    let ecdh_rx = build_rx_frame(0x2E, 0x01, &ecdh_payload);

    let derived = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
    let mut session_key = [0u8; 32];
    session_key.copy_from_slice(&derived);

    runtime.ingest_ble_chunk(&ecdh_rx, now);
    runtime.ingest_ble_chunk(&build_telemetry_rx(recording_status, 8), now);
    session_key
}

fn connect_simulated_bean_with_status(
    runtime: &mut KoeRuntime,
    connection_id: &str,
    now: u64,
    recording_status: u8,
) -> [u8; 32] {
    let key = connect_simulated_bean_raw(runtime, connection_id, now, recording_status);
    if recording_status == 0 {
        runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &[0, 0]), now);
    }
    key
}

fn build_head_rx(
    session_key: &[u8; 32],
    file_id: u32,
    file_size: u32,
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
) -> Vec<u8> {
    let mut plain_key_mat = Vec::with_capacity(46);
    plain_key_mat.extend_from_slice(b"soundcored3200");
    plain_key_mat.extend_from_slice(file_key);
    let session_nonce = [0x33u8; 16];
    let enc_file_key =
        DeviceCrypto::aes_ctr_decrypt(&plain_key_mat, session_key, &session_nonce).unwrap();
    let mut payload = Vec::with_capacity(87);
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&file_size.to_le_bytes());
    payload.extend_from_slice(file_nonce);
    payload.extend_from_slice(&enc_file_key);
    payload.extend_from_slice(&session_nonce);
    payload.push(0);
    build_rx_frame(0x1A, 0x07, &payload)
}

fn build_encrypted_slices_rx(
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
    slices: &[(u32, u8)],
) -> Vec<u8> {
    let decryptor = AesCtrStreamDecrypt::new(file_key, file_nonce).unwrap();
    let mut payload = Vec::with_capacity(slices.len() * SLICE_RECORD_BYTES);
    for &(seq, flags) in slices {
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(flags);
        let mut opus = [0u8; OPUS_FRAME_BYTES];
        opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        decryptor.decrypt_contiguous_in_place(&mut opus, seq);
        payload.extend_from_slice(&opus);
        payload.push(0);
    }
    build_rx_frame(0x1A, 0x08, &payload)
}

#[test]
fn resolve_bridge_socket_path_maps_sandbox_container_env_overrides_and_length_cap() {
    use std::ffi::OsStr;

    let prod_ws = Path::new(
        "/Users/alice/Library/Containers/com.anker.ankerRecorder/Data/Library/Application Support/KoeWorkspace",
    );
    let prod_sock = resolve_bridge_socket_path_with_env(prod_ws, None).unwrap();
    assert_eq!(
        prod_sock,
        PathBuf::from("/Users/alice/Library/Containers/com.anker.ankerRecorder/Data/.koe/koe.sock")
    );
    assert!(prod_sock.as_os_str().as_encoded_bytes().len() < 103);

    let dev_ws = Path::new(
        "/Users/alice/Library/Containers/com.anker.ankerRecorder/Data/Library/Application Support/KoeWorkspaceDevelopment",
    );
    assert_eq!(
        resolve_bridge_socket_path_with_env(dev_ws, None).unwrap(),
        PathBuf::from(
            "/Users/alice/Library/Containers/com.anker.ankerRecorder/Data/.koe/koe-dev.sock"
        )
    );

    let custom_ws = Path::new("/tmp/koe-ws");
    assert_eq!(
        resolve_bridge_socket_path_with_env(custom_ws, None).unwrap(),
        PathBuf::from("/tmp/koe-ws/koe.sock")
    );

    assert!(resolve_bridge_socket_path_with_env(custom_ws, Some(OsStr::new(""))).is_none());
    assert!(resolve_bridge_socket_path_with_env(custom_ws, Some(OsStr::new("  "))).is_none());
    assert!(resolve_bridge_socket_path_with_env(custom_ws, Some(OsStr::new("0"))).is_none());
    assert!(resolve_bridge_socket_path_with_env(custom_ws, Some(OsStr::new("off"))).is_none());
    assert!(resolve_bridge_socket_path_with_env(custom_ws, Some(OsStr::new("OFF"))).is_none());
    assert_eq!(
        resolve_bridge_socket_path_with_env(custom_ws, Some(OsStr::new("/tmp/custom.sock")))
            .unwrap(),
        PathBuf::from("/tmp/custom.sock")
    );

    let overlong_ws = PathBuf::from(format!("/tmp/{}", "a".repeat(98)));
    assert!(resolve_bridge_socket_path_with_env(&overlong_ws, None).is_none());
    let exact_103 = format!("/tmp/{}.sock", "b".repeat(93));
    assert_eq!(exact_103.len(), 103);
    assert!(resolve_bridge_socket_path_with_env(custom_ws, Some(OsStr::new(&exact_103))).is_none());
}

#[test]
fn isolated_sandbox_workspaces_do_not_share_the_canonical_bridge_socket() {
    let data = Path::new("/tmp/Containers/com.anker.ankerRecorder/Data");
    let canonical = data.join("Library/Application Support/KoeWorkspace");
    let canonical_socket = resolve_bridge_socket_path_with_env(&canonical, None).unwrap();
    for workspace in [
        data.join("verify-self-123"),
        data.join("Library/Application Support/KoeWorkspace/verify-self"),
        data.join("qa/KoeWorkspaceDevelopment"),
    ] {
        let socket = resolve_bridge_socket_path_with_env(&workspace, None);
        assert_ne!(socket.as_ref(), Some(&canonical_socket));
        if let Some(socket) = socket {
            assert_eq!(socket, workspace.join("koe.sock"));
        }
    }
}

#[test]
fn failed_offline_pull_recovers_via_device_refresh_or_manual_download() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let _ = connect_simulated_bean(&mut runtime, "ble-failed-rec", NOW);
    let _ = runtime.drain_outbound_ble_frames();

    runtime.device.test_session_mut().transfer.phase =
        koe_engine::session::TransferPhaseTag::Failed;
    runtime.device.test_session_mut().transfer.file_id = 8501;
    runtime.device.test_session_mut().transfer.error_code = 1;

    let _ = runtime.dispatch_json(&json!({"type": "device_refresh"}).to_string(), NOW + 1);
    assert_eq!(
        runtime.device.test_session().transfer.phase,
        koe_engine::session::TransferPhaseTag::Idle
    );
    let refresh_tx = runtime.drain_outbound_ble_frames();
    assert!(refresh_tx.contains(&DeviceCommands::get_device_info()));
    assert!(refresh_tx.contains(&DeviceCommands::list_files_with_end_time(0)));

    let mut cat_bytes = Vec::new();
    cat_bytes.extend_from_slice(&1u16.to_le_bytes());
    cat_bytes.extend_from_slice(&8502u32.to_le_bytes());
    cat_bytes.extend_from_slice(&(NOW as u32).to_le_bytes());
    cat_bytes.extend_from_slice(&1_000u32.to_le_bytes());
    runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &cat_bytes), NOW + 3);
    let _ = runtime.drain_outbound_ble_frames();

    runtime.device.test_session_mut().transfer.phase =
        koe_engine::session::TransferPhaseTag::Failed;
    runtime.device.test_session_mut().transfer.file_id = 8502;
    let res = runtime.dispatch_json(
        &json!({"type": "device_download", "fileId": 8502}).to_string(),
        NOW + 4,
    );
    let snap: Value = serde_json::from_str(&res).unwrap();
    assert!(snap["error"].is_null(), "{snap}");
    assert_eq!(
        runtime.device.test_session().transfer.phase,
        koe_engine::session::TransferPhaseTag::PullingOffline
    );
    let dl_tx = runtime.drain_outbound_ble_frames();
    assert!(
        dl_tx.contains(&DeviceCommands::start_transport_audio_file(8502, 0, 0)),
        "manual download must recover from Failed phase and initiate 1A/07 offline pull"
    );
}

#[test]
fn failed_phase_survives_5s_poll_blocks_quit_and_clears_on_cancel_quit() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let _ = connect_simulated_bean(&mut runtime, "ble-failed-survive", NOW);
    let _ = runtime.drain_outbound_ble_frames();

    runtime.device.test_session_mut().transfer.phase =
        koe_engine::session::TransferPhaseTag::Failed;
    runtime.device.test_session_mut().transfer.file_id = 9901;
    runtime.device.test_session_mut().transfer.error_code = 1;

    runtime.poll_timers(5_500, NOW + 6);
    assert_eq!(
        runtime.device.test_session().transfer.phase,
        koe_engine::session::TransferPhaseTag::Failed,
        "Failed phase must survive 5-second poll timer"
    );

    let empty_cat = build_rx_frame(0x1B, 0x0E, &[0, 0]);
    runtime.ingest_ble_chunk(&empty_cat, NOW + 6);
    assert_eq!(
        runtime.device.test_session().transfer.phase,
        koe_engine::session::TransferPhaseTag::Failed,
        "Failed phase must survive catalog completion in finalize_staged_catalog"
    );

    let _ = runtime.dispatch_json(&json!({"type": "request_quit"}).to_string(), NOW + 7);
    let snap = runtime.snapshot(NOW + 7);
    assert_eq!(snap["lifecycle"]["quitPhase"], "blocked");
    assert_eq!(snap["lifecycle"]["keepAwake"], true);

    let _ = runtime.dispatch_json(&json!({"type": "cancel_quit"}).to_string(), NOW + 8);
    assert_eq!(
        runtime.device.test_session().transfer.phase,
        koe_engine::session::TransferPhaseTag::Idle,
        "CancelQuit must clear Failed phase to Idle"
    );
    let snap_after = runtime.snapshot(NOW + 8);
    assert_eq!(snap_after["lifecycle"]["quitPhase"], "running");
}

#[test]
fn release_ble_ignores_late_queued_ble_slices_and_allows_immediate_quit() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let session_key = connect_simulated_bean(&mut runtime, "ble-release-stray", NOW);
    let _ = runtime.drain_outbound_ble_frames();

    let file_key = [0x5Au8; 32];
    let file_nonce = [0x6Bu8; 16];

    let _ = runtime
        .call_mcp_tool_step("device_control", &json!({"action": "release_ble"}), NOW + 2)
        .unwrap();
    let after_release = runtime.snapshot(NOW + 2);
    assert_eq!(after_release["device"]["connected"], false);
    assert_eq!(after_release["device"]["autoConnect"], false);

    let stray_head = build_head_rx(&session_key, 7002, 1_000, &file_key, &file_nonce);
    runtime.ingest_ble_chunk(&stray_head, NOW + 3);
    let stray_slice = build_encrypted_slices_rx(&file_key, &file_nonce, &[(1, 0x01)]);
    runtime.ingest_ble_chunk(&stray_slice, NOW + 3);

    runtime.poll_timers(20_000, NOW + 23);

    let snap = runtime.snapshot(NOW + 23);
    assert_eq!(snap["device"]["transferPhase"], "idle");
    assert_eq!(snap["device"]["liveBytes"], 0);

    let _ = runtime.dispatch_json(&json!({"type": "request_quit"}).to_string(), NOW + 24);
    let quit_snap = runtime.snapshot(NOW + 24);
    assert_eq!(quit_snap["lifecycle"]["quitPhase"], "ready");
    assert_eq!(quit_snap["lifecycle"]["keepAwake"], false);
}

#[test]
fn teardown_stop_frames_projected_for_recording() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let expected_pause_hex = koe_engine::prng::to_hex_upper(&DeviceCommands::pause_record());
    assert_eq!(expected_pause_hex, "08EE00000018820B00029D");

    assert_eq!(
        runtime.snapshot(NOW)["device"]["teardownStopFramesHex"],
        json!([])
    );

    let _ = connect_simulated_bean(&mut runtime, "ble-teardown", NOW);
    assert_eq!(
        runtime.snapshot(NOW)["device"]["teardownStopFramesHex"],
        json!([])
    );

    let recording_snap: Value = serde_json::from_str(
        &runtime.dispatch_json(&json!({"type": "device_start"}).to_string(), NOW + 1),
    )
    .unwrap();
    assert!(recording_snap["error"].is_null(), "{recording_snap}");
    assert_eq!(recording_snap["device"]["recording"], true);
    assert_eq!(
        recording_snap["device"]["teardownStopFramesHex"],
        json!([expected_pause_hex])
    );

    runtime.ingest_ble_chunk(&build_rx_frame(0x18, 0x82, &[2]), NOW + 2);
    runtime.poll_timers(2_100, NOW + 5);
    let stopped_snap = runtime.snapshot(NOW + 5);
    assert_eq!(stopped_snap["device"]["recording"], false);
    assert_eq!(stopped_snap["device"]["teardownStopFramesHex"], json!([]));
}

#[test]
fn bean_notification_pause_resume_keeps_device_file_and_audio_offset() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let key = connect_simulated_bean(&mut runtime, "notification", NOW);
    let fid = 7331u32;
    runtime.ingest_ble_chunk(&build_rx_frame(0x1A, 0x06, &fid.to_le_bytes()), NOW);
    runtime.ingest_ble_chunk(&build_head_rx(&key, fid, u32::MAX, &[3; 32], &[1; 16]), NOW);
    runtime.ingest_ble_chunk(
        &build_encrypted_slices_rx(&[3; 32], &[1; 16], &[(0, 0)]),
        NOW,
    );
    assert_eq!(runtime.snapshot(NOW)["activeCapture"]["phase"], "recording");
    runtime.drain_outbound_ble_frames();
    let pause: Value = serde_json::from_str(
        &runtime.dispatch_json(r#"{"type":"capture_action","action":"pause"}"#, NOW),
    )
    .unwrap();
    assert!(pause["error"].is_null(), "{}", pause["error"]);
    assert!(runtime
        .drain_outbound_ble_frames()
        .contains(&DeviceCommands::pause_record()));
    runtime.ingest_ble_chunk(&build_rx_frame(0x18, 0x82, &[2]), NOW);
    runtime.ingest_ble_chunk(&build_telemetry_rx(2, 8), NOW);
    runtime.poll_timers(5_000, NOW + 5);
    assert_eq!(
        runtime.snapshot(NOW + 5)["activeCapture"]["phase"],
        "paused"
    );
    let resume: Value = serde_json::from_str(
        &runtime.dispatch_json(r#"{"type":"capture_action","action":"resume"}"#, NOW + 5),
    )
    .unwrap();
    assert!(resume["error"].is_null(), "{}", resume["error"]);
    assert!(runtime
        .drain_outbound_ble_frames()
        .contains(&DeviceCommands::start_app_recording()));
    runtime.ingest_ble_chunk(&build_rx_frame(0x18, 0x82, &[1]), NOW + 5);
    assert_eq!(
        runtime.snapshot(NOW + 5)["activeCapture"]["phase"],
        "recording"
    );
    assert!(runtime.drain_outbound_ble_frames().contains(
        &DeviceCommands::start_transport_audio_file(fid, SLICE_RECORD_BYTES as u32, 1)
    ));
}

#[test]
fn device_refresh_during_catalog_loading_emits_no_empty_ble_frames() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let _ = connect_simulated_bean(&mut runtime, "ble-refresh-loading", NOW);
    let _ = runtime.drain_outbound_ble_frames();

    let first_tx = runtime.device.test_session_mut().request_full_catalog();
    assert!(!first_tx.is_empty());
    assert!(runtime.device.test_session().is_catalog_loading());

    let _ = runtime.dispatch_json(&json!({"type": "device_refresh"}).to_string(), NOW + 1);
    let frames = runtime.drain_outbound_ble_frames();
    assert!(
        frames.iter().all(|f| !f.is_empty()),
        "device_refresh during catalog loading emitted empty BLE TX frame: {frames:?}"
    );
    assert!(frames.contains(&DeviceCommands::get_device_info()));
}

fn build_telemetry_rx_with_firmware(
    recording_status: u8,
    battery_level: u8,
    firmware_5bytes: &[u8; 5],
) -> Vec<u8> {
    let mut pkt = Vec::from(RX_MAGIC);
    pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00]);
    pkt.push(1);
    pkt.push(battery_level);
    pkt.push(0);
    pkt.extend_from_slice(firmware_5bytes);
    pkt.extend_from_slice(b"D3200COLLAR00001");
    pkt.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
    pkt.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
    pkt.push(0);
    pkt.extend_from_slice(b"2.1.0");
    pkt.push(9);
    pkt.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
    pkt.extend_from_slice(&[0, 0, 0, 0, 0]);
    pkt.push(recording_status);
    pkt.extend_from_slice(b"1.0.0");
    let total_len = (pkt.len() + 1) as u16;
    pkt[7] = (total_len & 0xFF) as u8;
    pkt[8] = ((total_len >> 8) & 0xFF) as u8;
    let csum = ProtocolFrame::checksum(&pkt);
    pkt.push(csum);
    pkt
}

fn build_catalog_1b0e_rx(entries: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(2 + entries.len() * 12);
    payload.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for &(file_id, duration_ms, end_time) in entries {
        payload.extend_from_slice(&file_id.to_le_bytes());
        payload.extend_from_slice(&end_time.to_le_bytes());
        payload.extend_from_slice(&duration_ms.to_le_bytes());
    }
    build_rx_frame(0x1B, 0x0E, &payload)
}

fn build_encrypted_custom_slices_rx(
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
    start_seq: u32,
    count: u32,
    packet: &[u8],
    marked_seq: Option<u32>,
) -> Vec<u8> {
    let decryptor = AesCtrStreamDecrypt::new(file_key, file_nonce).unwrap();
    let mut out = Vec::new();
    let mut cursor = start_seq;
    let end = start_seq + count;
    while cursor < end {
        let batch = (end - cursor).min(200);
        let mut payload = Vec::with_capacity(batch as usize * SLICE_RECORD_BYTES);
        for seq in cursor..cursor + batch {
            payload.extend_from_slice(&seq.to_le_bytes());
            let flags = if marked_seq == Some(seq) { 0x01 } else { 0x00 };
            payload.push(flags);
            let mut opus = [0u8; OPUS_FRAME_BYTES];
            opus[..packet.len()].copy_from_slice(packet);
            decryptor.decrypt_contiguous_in_place(&mut opus, seq);
            payload.extend_from_slice(&opus);
            payload.push(0);
        }
        out.extend_from_slice(&build_rx_frame(0x1A, 0x08, &payload));
        cursor += batch;
    }
    out
}

fn extract_1a07_pull_requests(frames: &[Vec<u8>]) -> Vec<(u32, u32)> {
    frames
        .iter()
        .filter_map(|f| {
            if f.len() >= 18 && f[5] == 0x1A && f[6] == 0x07 && f[17] == 0 {
                let offset = u32::from_le_bytes([f[9], f[10], f[11], f[12]]);
                let file_id = u32::from_le_bytes([f[13], f[14], f[15], f[16]]);
                Some((file_id, offset))
            } else {
                None
            }
        })
        .collect()
}

fn read_raw_http_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    use std::io::Read;
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "HTTP stream closed before full request arrived");
        buf.extend_from_slice(&chunk[..n]);
        let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let headers = std::str::from_utf8(&buf[..hdr_end]).unwrap().to_owned();
        let content_len: usize = headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().unwrap())
            })
            .unwrap_or(0);
        if buf.len() >= hdr_end + 4 + content_len {
            let body = buf[hdr_end + 4..hdr_end + 4 + content_len].to_vec();
            return (headers, body);
        }
    }
}

#[test]
fn staged_offline_pull_recovers_mid_pull_and_final_save_faults_with_zero_key_leak() {
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
    use koe_client_services::{product_store::RecordQuery, recording_assets};
    use koe_engine::hash::sha256_hex;
    use std::io::Write;

    let fid = NOW as u32 + 101;
    let total_slices = 120u32;
    let duration_ms = total_slices * 20;
    let wire_bytes = total_slices * SLICE_RECORD_BYTES as u32;
    let file_key = [0xA5u8; 32];
    let file_nonce = [0x5Au8; 16];

    let reference_sha256 = {
        let ref_box = Sandbox::new();
        let mut ref_rt = KoeRuntime::open(&ref_box.0).unwrap();
        let ref_sk = connect_simulated_bean(&mut ref_rt, "ble-ref", NOW);
        let _ = ref_rt.drain_outbound_ble_frames();
        ref_rt.ingest_ble_chunk(
            &build_catalog_1b0e_rx(&[(fid, duration_ms, NOW as u32 + 110)]),
            NOW + 1,
        );
        let _ = ref_rt.drain_outbound_ble_frames();
        ref_rt.ingest_ble_chunk(
            &build_head_rx(&ref_sk, fid, wire_bytes, &file_key, &file_nonce),
            NOW + 2,
        );
        ref_rt.ingest_ble_chunk(
            &build_encrypted_custom_slices_rx(
                &file_key,
                &file_nonce,
                0,
                50,
                &REAL_OPUS_20MS_440HZ_PACKET,
                Some(10),
            ),
            NOW + 2,
        );
        ref_rt.ingest_ble_chunk(
            &build_encrypted_custom_slices_rx(
                &file_key,
                &file_nonce,
                50,
                70,
                &REAL_OPUS_20MS_440HZ_PACKET,
                Some(75),
            ),
            NOW + 3,
        );
        ref_rt.ingest_ble_chunk(&build_rx_frame(0x1A, 0x0A, &fid.to_le_bytes()), NOW + 4);
        let rec = &ref_rt.query_records(RecordQuery::All)[0];
        assert_eq!(rec.aggregate.bookmarks, vec![200, 1_500]);
        let opus_bytes =
            fs::read(recording_assets::opus_path(&ref_box.0, &rec.aggregate.recording_id).unwrap())
                .unwrap();
        sha256_hex(&opus_bytes)
    };

    let sandbox = Sandbox::new();
    let staging_dir = sandbox.0.join(".bean-pull-staging");
    let part_path = staging_dir.join(format!("{fid}.part"));
    let meta_path = staging_dir.join(format!("{fid}.part.meta"));

    let session_key_1 = {
        let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
        let sk = connect_simulated_bean(&mut runtime, "ble-crash-1", NOW);
        let _ = runtime.drain_outbound_ble_frames();

        runtime.ingest_ble_chunk(
            &build_catalog_1b0e_rx(&[(fid, duration_ms, NOW as u32 + 110)]),
            NOW + 1,
        );
        assert_eq!(
            extract_1a07_pull_requests(&runtime.drain_outbound_ble_frames()),
            vec![(fid, 0)]
        );

        runtime.ingest_ble_chunk(
            &build_head_rx(&sk, fid, wire_bytes, &file_key, &file_nonce),
            NOW + 2,
        );
        runtime.ingest_ble_chunk(
            &build_encrypted_custom_slices_rx(
                &file_key,
                &file_nonce,
                0,
                50,
                &REAL_OPUS_20MS_440HZ_PACKET,
                Some(10),
            ),
            NOW + 2,
        );

        let mid_fault = arm_fs_fault(
            FsFaultPoint::CaptureAssetAppend,
            0,
            "simulated mid-pull disk fault",
        );
        runtime.ingest_ble_chunk(
            &build_encrypted_custom_slices_rx(
                &file_key,
                &file_nonce,
                50,
                40,
                &REAL_OPUS_20MS_440HZ_PACKET,
                Some(75),
            ),
            NOW + 3,
        );
        assert!(runtime.device.test_session().is_offline_pull_suspended());
        drop(mid_fault);
        sk
    };

    assert_eq!(
        fs::metadata(&part_path).unwrap().len(),
        50 * OPUS_FRAME_BYTES as u64
    );
    let meta_raw = fs::read(&meta_path).unwrap();
    let meta_text = std::str::from_utf8(&meta_raw).unwrap();
    let meta_json: Value = serde_json::from_slice(&meta_raw).unwrap();
    assert_eq!(meta_json["file_id"], json!(fid));
    assert_eq!(meta_json["expected_wire_bytes"], json!(wire_bytes));
    assert_eq!(meta_json["marks_ms"], json!([200]));
    for secret in [
        session_key_1.as_slice(),
        file_key.as_slice(),
        file_nonce.as_slice(),
    ] {
        assert!(
            !meta_raw.windows(secret.len()).any(|w| w == secret),
            ".part.meta leaked raw cryptographic secret bytes"
        );
        let hex_lower = koe_engine::prng::to_hex_upper(secret).to_ascii_lowercase();
        assert!(
            !meta_text.to_ascii_lowercase().contains(&hex_lower),
            ".part.meta leaked hex cryptographic secret"
        );
    }
    assert!(!meta_text.to_ascii_lowercase().contains("nonce"));
    assert!(!meta_text.to_ascii_lowercase().contains("key"));

    {
        let mut torn = fs::OpenOptions::new()
            .append(true)
            .open(&part_path)
            .unwrap();
        torn.write_all(&[0xEE; 73]).unwrap();
    }

    let mut reopened = KoeRuntime::open(&sandbox.0).unwrap();
    let session_key_2 = connect_simulated_bean(&mut reopened, "ble-crash-2", NOW + 10);
    let _ = reopened.drain_outbound_ble_frames();

    reopened.ingest_ble_chunk(
        &build_catalog_1b0e_rx(&[(fid, duration_ms, NOW as u32 + 110)]),
        NOW + 11,
    );
    assert_eq!(
        extract_1a07_pull_requests(&reopened.drain_outbound_ble_frames()),
        vec![(fid, 50 * SLICE_RECORD_BYTES as u32)],
        "restart must request exact 166 * 50 resume offset from .part"
    );

    reopened.ingest_ble_chunk(
        &build_head_rx(&session_key_2, fid, wire_bytes, &file_key, &file_nonce),
        NOW + 12,
    );
    assert_eq!(
        fs::metadata(&part_path).unwrap().len(),
        50 * OPUS_FRAME_BYTES as u64,
        "reconcile_head must truncate torn < 160 tail before appending resumed slices"
    );

    reopened.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(
            &file_key,
            &file_nonce,
            50,
            70,
            &REAL_OPUS_20MS_440HZ_PACKET,
            Some(75),
        ),
        NOW + 13,
    );

    let rename_fault = arm_fs_fault(
        FsFaultPoint::AtomicRename,
        1,
        "simulated final opus rename crash",
    );
    reopened.ingest_ble_chunk(&build_rx_frame(0x1A, 0x0A, &fid.to_le_bytes()), NOW + 14);
    assert!(reopened
        .error_str()
        .is_some_and(|m| m.contains("simulated final opus rename crash")));
    assert!(
        reopened
            .device
            .test_session()
            .request_reclaim_bean_file(fid)
            .is_err(),
        "CustodyReceipt must not be confirmed when final .opus rename faults"
    );
    assert!(
        part_path.is_file(),
        ".part must remain staged until final .opus and ProductStore commit succeed"
    );
    drop(rename_fault);

    reopened.poll_timers(0, NOW + 15);
    assert!(reopened.error_str().is_none(), "{:?}", reopened.error_str());
    assert!(
        reopened
            .device
            .test_session()
            .request_reclaim_bean_file(fid)
            .is_ok(),
        "retry after AtomicRename fault must confirm CustodyReceipt"
    );
    let remaining_staged: Vec<_> = fs::read_dir(&staging_dir)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(
        remaining_staged.is_empty(),
        ".bean-pull-staging must be completely clean after completion, found {remaining_staged:?}"
    );

    let records = reopened.query_records(RecordQuery::All);
    assert_eq!(records.len(), 1);
    let saved = &records[0];
    assert_eq!(saved.aggregate.bookmarks, vec![200, 1_500]);
    let final_opus =
        fs::read(recording_assets::opus_path(&sandbox.0, &saved.aggregate.recording_id).unwrap())
            .unwrap();
    assert_eq!(
        sha256_hex(&final_opus),
        reference_sha256,
        "resumed pull .opus SHA-256 must match uninterrupted reference byte-for-byte"
    );
}

#[test]
fn fast_lane_newest_first_and_anti_starvation_promotes_waiting_long_pull_after_three_short_notes() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let sk = connect_simulated_bean(&mut runtime, "ble-fast-lane", NOW);
    let _ = runtime.drain_outbound_ble_frames();

    let old_two_hour = NOW as u32 + 10;
    let short_1 = NOW as u32 + 20;
    let short_2 = NOW as u32 + 30;
    let short_3 = NOW as u32 + 40;
    let short_4 = NOW as u32 + 50;

    runtime.ingest_ble_chunk(
        &build_catalog_1b0e_rx(&[
            (old_two_hour, 2 * 3_600 * 1_000, NOW as u32 + 100),
            (short_1, 60_000, NOW as u32 + 120),
            (short_3, 180_000, NOW as u32 + 140),
            (short_2, 120_000, NOW as u32 + 130),
            (short_4, 90_000, NOW as u32 + 150),
        ]),
        NOW + 1,
    );

    let file_key = [0x31u8; 32];
    let file_nonce = [0x42u8; 16];
    let expected_order = [short_4, short_3, short_2, old_two_hour, short_1];
    let mut observed_order = Vec::new();

    for (step, &expected_fid) in expected_order.iter().enumerate() {
        let pulls = extract_1a07_pull_requests(&runtime.drain_outbound_ble_frames());
        assert_eq!(
            pulls,
            vec![(expected_fid, 0)],
            "unexpected pull selection at step {step}"
        );
        observed_order.push(pulls[0].0);

        let mock_slices = 10u32;
        runtime.ingest_ble_chunk(
            &build_head_rx(
                &sk,
                expected_fid,
                mock_slices * SLICE_RECORD_BYTES as u32,
                &file_key,
                &file_nonce,
            ),
            NOW + 2 + step as u64,
        );
        runtime.ingest_ble_chunk(
            &build_encrypted_custom_slices_rx(
                &file_key,
                &file_nonce,
                0,
                mock_slices,
                &REAL_OPUS_20MS_440HZ_PACKET,
                None,
            ),
            NOW + 2 + step as u64,
        );
        runtime.ingest_ble_chunk(
            &build_rx_frame(0x1A, 0x0A, &expected_fid.to_le_bytes()),
            NOW + 2 + step as u64,
        );
    }

    assert_eq!(observed_order, expected_order);
    assert!(extract_1a07_pull_requests(&runtime.drain_outbound_ble_frames()).is_empty());
}

#[test]
fn offline_smart_duration_routes_short_to_quick_note_and_long_vad_splits_to_all_day_across_reopen()
{
    use koe_client_services::{product_store::RecordQuery, recording_assets};
    use koe_engine::product::RecordMode;

    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let sk = connect_simulated_bean(&mut runtime, "ble-smart-route", NOW);
    let _ = runtime.drain_outbound_ble_frames();

    let long_fid = NOW as u32 + 200;
    let long_slices = 18_000u32;
    let long_duration_ms = long_slices * 20;

    let short_fid = NOW as u32 + 300;
    let short_slices = 4_500u32;
    let short_duration_ms = short_slices * 20;

    runtime.ingest_ble_chunk(
        &build_catalog_1b0e_rx(&[
            (long_fid, long_duration_ms, NOW as u32 + 660),
            (short_fid, short_duration_ms, NOW as u32 + 290),
        ]),
        NOW + 1,
    );

    let file_key = [0x77u8; 32];
    let file_nonce = [0x88u8; 16];

    assert_eq!(
        extract_1a07_pull_requests(&runtime.drain_outbound_ble_frames()),
        vec![(short_fid, 0)]
    );
    runtime.ingest_ble_chunk(
        &build_head_rx(
            &sk,
            short_fid,
            short_slices * SLICE_RECORD_BYTES as u32,
            &file_key,
            &file_nonce,
        ),
        NOW + 2,
    );
    runtime.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(
            &file_key,
            &file_nonce,
            0,
            short_slices,
            &REAL_OPUS_20MS_440HZ_PACKET,
            Some(500),
        ),
        NOW + 2,
    );
    runtime.ingest_ble_chunk(
        &build_rx_frame(0x1A, 0x0A, &short_fid.to_le_bytes()),
        NOW + 3,
    );

    let short_rec = runtime
        .query_records(RecordQuery::All)
        .into_iter()
        .find(|r| r.aggregate.file_id == short_fid)
        .expect("90-second offline pull must commit a QuickNote record");
    assert_eq!(short_rec.mode, RecordMode::QuickNote);
    assert!(short_rec.all_day.is_none());
    assert_eq!(
        short_rec.aggregate.duration_ms,
        u64::from(short_duration_ms)
    );
    assert_eq!(short_rec.aggregate.bookmarks, vec![10_000]);
    assert!(
        recording_assets::opus_path(&sandbox.0, &short_rec.aggregate.recording_id)
            .unwrap()
            .is_file()
    );
    assert!(runtime
        .device
        .test_session()
        .request_reclaim_bean_file(short_fid)
        .is_ok());

    assert_eq!(
        extract_1a07_pull_requests(&runtime.drain_outbound_ble_frames()),
        vec![(long_fid, 0)]
    );
    runtime.ingest_ble_chunk(
        &build_head_rx(
            &sk,
            long_fid,
            long_slices * SLICE_RECORD_BYTES as u32,
            &file_key,
            &file_nonce,
        ),
        NOW + 4,
    );
    let silence_opus = [0xF8u8, 0xFF, 0xFE];
    runtime.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(
            &file_key,
            &file_nonce,
            0,
            6_500,
            &REAL_OPUS_20MS_440HZ_PACKET,
            Some(1_000),
        ),
        NOW + 4,
    );
    runtime.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(&file_key, &file_nonce, 6_500, 200, &silence_opus, None),
        NOW + 5,
    );
    runtime.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(
            &file_key,
            &file_nonce,
            6_700,
            11_300,
            &REAL_OPUS_20MS_440HZ_PACKET,
            Some(8_000),
        ),
        NOW + 6,
    );
    runtime.ingest_ble_chunk(
        &build_rx_frame(0x1A, 0x0A, &long_fid.to_le_bytes()),
        NOW + 7,
    );

    let mut split_recs: Vec<_> = runtime
        .query_records(RecordQuery::All)
        .into_iter()
        .filter(|r| r.aggregate.file_id == long_fid)
        .collect();
    split_recs.sort_by_key(|r| r.all_day.as_ref().map(|g| g.ordinal));
    assert_eq!(
        split_recs.len(),
        2,
        "6-minute pull with >2s silence valley past 2-minute soft window must split into 2 AllDay segments"
    );
    for (idx, rec) in split_recs.iter().enumerate() {
        assert_eq!(rec.mode, RecordMode::AllDay);
        let group = rec.all_day.as_ref().expect("must have AllDaySegment");
        assert!(group.run_id.starts_with("bean-day-"));
        assert_eq!(group.ordinal, (idx + 1) as u64);
        assert!(
            recording_assets::opus_path(&sandbox.0, &rec.aggregate.recording_id)
                .unwrap()
                .is_file()
        );
        assert!(
            runtime
                .processing
                .test_auto_transcribe_snapshot()
                .contains(&rec.aggregate.recording_id),
            "every split AllDay segment must be auto-queued for transcription"
        );
    }
    let seg1_dur = split_recs[0].aggregate.duration_ms;
    let seg2_dur = split_recs[1].aggregate.duration_ms;
    assert!(
        (130_000..140_000).contains(&seg1_dur),
        "segment 1 must close at the ~132.4s silence valley, got {seg1_dur} ms"
    );
    assert_eq!(seg1_dur + seg2_dur, u64::from(long_duration_ms));
    assert_eq!(split_recs[0].aggregate.bookmarks, vec![20_000]);
    assert_eq!(split_recs[1].aggregate.bookmarks, vec![160_000 - seg1_dur]);
    assert!(
        runtime
            .device
            .test_session()
            .request_reclaim_bean_file(long_fid)
            .is_ok(),
        ">= 3 min split AllDay pull must confirm CustodyReceipt"
    );
    assert!(runtime.is_device_file_synced(long_fid));

    drop(runtime);
    let mut reopened = KoeRuntime::open(&sandbox.0).unwrap();
    assert!(
        reopened.is_device_file_synced(long_fid),
        "grouped AllDay offline Bean pull must remain synced immediately on KoeRuntime::open"
    );
    let _ = connect_simulated_bean(&mut reopened, "ble-smart-reopen", NOW + 20);
    let _ = reopened.drain_outbound_ble_frames();
    reopened.ingest_ble_chunk(
        &build_catalog_1b0e_rx(&[
            (long_fid, long_duration_ms, NOW as u32 + 660),
            (short_fid, short_duration_ms, NOW as u32 + 290),
        ]),
        NOW + 21,
    );
    reopened.poll_timers(0, NOW + 22);
    assert!(reopened.is_device_file_synced(short_fid));
    assert!(reopened.is_device_file_synced(long_fid));
    assert!(
        extract_1a07_pull_requests(&reopened.drain_outbound_ble_frames()).is_empty(),
        "reopened runtime must not re-pull already synced QuickNote or AllDay split Bean files"
    );
}

#[test]
fn double_tap_marked_bean_pull_injects_starred_prompt_tags_and_grounds_minutes_citations() {
    use koe_client_services::product_store::RecordQuery;
    use koe_engine::product::{AnalysisState, QWEN_FLASH_ASR_MODEL};
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    let asr_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    asr_listener.set_nonblocking(true).unwrap();
    let asr_endpoint = format!(
        "http://{}/v1/services/aigc/multimodal-generation/generation",
        asr_listener.local_addr().unwrap()
    );

    let chat_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    chat_listener.set_nonblocking(true).unwrap();
    let chat_endpoint = format!(
        "http://{}/chat/completions",
        chat_listener.local_addr().unwrap()
    );

    let asr_thread = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match asr_listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for ASR HTTP request"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("ASR accept failed: {e}"),
            }
        };
        let (_headers, _body) = read_raw_http_request(&mut stream);
        let resp = json!({
            "output": {
                "sentences": [
                    {"begin_time": 0, "end_time": 1_000, "text": "常规进度同步开场。"},
                    {"begin_time": 1_000, "end_time": 2_600, "text": "周五前必须完成离线流水线压测验收。"}
                ]
            }
        })
        .to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp.len(),
            resp
        )
        .unwrap();
    });

    let (prompt_tx, prompt_rx) = mpsc::channel::<String>();
    let chat_thread = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match chat_listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for Chat HTTP request"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("Chat accept failed: {e}"),
            }
        };
        let (_headers, body) = read_raw_http_request(&mut stream);
        let req_json: Value = serde_json::from_slice(&body).unwrap();
        let user_msg = req_json["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .and_then(|m| m["content"].as_str())
            .unwrap()
            .to_owned();
        prompt_tx.send(user_msg).unwrap();

        let minutes = json!({
            "schemaVersion": 2,
            "title": "离线流水线压测安排",
            "overview": "明确了周五前完成离线流水线压测验收的重点目标。",
            "topics": [
                {
                    "text": "压测验收",
                    "summary": "落实离线流水线压测截止时间。",
                    "sources": ["S2"],
                    "points": [
                        {"text": "周五前必须完成离线流水线压测验收", "sources": ["S2"]}
                    ]
                }
            ],
            "decisions": [
                {"text": "周五前必须完成离线流水线压测验收", "sources": ["S2"]}
            ],
            "actions": [
                {"text": "完成离线流水线压测验收", "due": "周五前", "sources": ["S2"]}
            ],
            "questions": [],
            "terms": [],
            "reviewItems": []
        })
        .to_string();
        let resp = json!({"choices": [{"message": {"content": minutes}}]}).to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp.len(),
            resp
        )
        .unwrap();
    });

    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let _ = runtime.dispatch_json(r#"{"type":"configure_speech","engine":"cloud"}"#, NOW);
    let _ = runtime.dispatch_json(
        r#"{"type":"set_meeting_audio_policy","policy":"cloud_allowed"}"#,
        NOW,
    );
    let cfg_snap: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "apiKey": "mark-prompt-test-key",
                "asrProvider": "qwen",
                "asrModel": QWEN_FLASH_ASR_MODEL,
                "llmProvider": "custom",
                "model": "fixture-minutes-model",
                "asrEndpoint": asr_endpoint,
                "chatEndpoint": chat_endpoint
            })
            .to_string(),
            NOW,
        ),
    )
    .unwrap();
    assert!(cfg_snap["error"].is_null(), "{cfg_snap}");

    let sk = connect_simulated_bean(&mut runtime, "ble-mark-minutes", NOW + 1);
    let _ = runtime.drain_outbound_ble_frames();

    let fid = NOW as u32 + 400;
    let slices = 150u32;
    let file_key = [0x12u8; 32];
    let file_nonce = [0x34u8; 16];
    runtime.ingest_ble_chunk(
        &build_catalog_1b0e_rx(&[(fid, slices * 20, NOW as u32 + 410)]),
        NOW + 2,
    );
    let _ = runtime.drain_outbound_ble_frames();
    runtime.ingest_ble_chunk(
        &build_head_rx(
            &sk,
            fid,
            slices * SLICE_RECORD_BYTES as u32,
            &file_key,
            &file_nonce,
        ),
        NOW + 3,
    );
    runtime.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(
            &file_key,
            &file_nonce,
            0,
            slices,
            &REAL_OPUS_20MS_440HZ_PACKET,
            Some(75),
        ),
        NOW + 3,
    );
    runtime.ingest_ble_chunk(&build_rx_frame(0x1A, 0x0A, &fid.to_le_bytes()), NOW + 4);

    let record_id = runtime.query_records(RecordQuery::All)[0]
        .aggregate
        .recording_id
        .clone();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        runtime.poll_timers(10, NOW + 5);
        let rec = runtime.record(&record_id).unwrap();
        if matches!(rec.analysis, AnalysisState::Ready { .. }) {
            break;
        }
        assert!(runtime.error_str().is_none(), "{:?}", runtime.error_str());
        assert!(
            Instant::now() < deadline,
            "timed out waiting for marked minutes pipeline"
        );
        thread::sleep(Duration::from_millis(5));
    }

    asr_thread.join().unwrap();
    chat_thread.join().unwrap();

    let outbound_user_prompt = prompt_rx.recv().unwrap();
    assert!(
        outbound_user_prompt.contains("[S1] 常规进度同步开场。"),
        "unmarked utterance must remain [S1], got:\n{outbound_user_prompt}"
    );
    assert!(
        outbound_user_prompt.contains("[S2 ★ 重点标记] 周五前必须完成离线流水线压测验收。"),
        "double-tap marked utterance must carry [S2 ★ 重点标记], got:\n{outbound_user_prompt}"
    );

    let final_rec = runtime.record(&record_id).unwrap();
    assert_eq!(final_rec.aggregate.bookmarks, vec![1_500]);
    let minutes = final_rec
        .aggregate
        .minutes
        .as_ref()
        .expect("minutes must be persisted");
    assert_eq!(minutes.title, "离线流水线压测安排");
    assert_eq!(minutes.decisions.len(), 1);
}

#[test]
fn sync_time_01a6_obeys_firmware_0492_policy_and_low_file_id_prevents_blind_cross_session_merge() {
    use koe_client_services::{product_store::RecordQuery, recording_assets};
    use koe_engine::session::SyncTimePolicy;

    let run_handshake = |policy: SyncTimePolicy, fw: &[u8; 5]| -> Vec<Vec<u8>> {
        let box_dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&box_dir.0).unwrap();
        rt.set_bean_sync_time_policy(policy);
        let _ = rt.dispatch_json(
            &json!({
                "type": "device_event",
                "event": "connecting",
                "connectionId": "ble-sync-time",
                "deviceName": "Soundcore Work"
            })
            .to_string(),
            NOW,
        );
        let _ = rt.dispatch_json(
            &json!({
                "type": "device_event",
                "event": "ready",
                "connectionId": "ble-sync-time",
                "deviceName": "Soundcore Work"
            })
            .to_string(),
            NOW,
        );
        let ready_tx = rt.drain_outbound_ble_frames();
        let ecdh_tx = ready_tx
            .iter()
            .find(|f| f.len() >= 75 && f[5] == 0x2E && f[6] == 0x01)
            .unwrap();
        let client_pub = &ecdh_tx[9..74];
        let bean_priv = [0x24u8; 32];
        let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
        let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, client_pub).unwrap();
        let mut ecdh_payload = Vec::with_capacity(97);
        ecdh_payload.extend_from_slice(&bean_pub);
        ecdh_payload.extend_from_slice(&shared);
        rt.ingest_ble_chunk(&build_rx_frame(0x2E, 0x01, &ecdh_payload), NOW);
        rt.ingest_ble_chunk(&build_telemetry_rx_with_firmware(0, 8, fw), NOW);
        let mut out = rt.drain_outbound_ble_frames();
        rt.ingest_ble_chunk(&build_telemetry_rx_with_firmware(0, 8, fw), NOW + 5);
        out.extend(rt.drain_outbound_ble_frames());
        out
    };

    let count_01a6 = |frames: &[Vec<u8>]| -> usize {
        frames
            .iter()
            .filter(|f| f.len() >= 7 && f[5] == 0x01 && f[6] == 0xA6)
            .count()
    };

    let default_0492 = run_handshake(SyncTimePolicy::DisabledUntilVerified0492, b"04.92");
    assert_eq!(
        count_01a6(&default_0492),
        0,
        "default DisabledUntilVerified0492 policy must emit zero 0x01/0xA6 frames"
    );

    let verified_0491 = run_handshake(
        SyncTimePolicy::VerifiedFirmware0492 { tz_offset_hours: 8 },
        b"04.91",
    );
    assert_eq!(
        count_01a6(&verified_0491),
        0,
        "firmware 04.91 must emit zero 0x01/0xA6 frames even when VerifiedFirmware0492 is configured"
    );

    let verified_0492 = run_handshake(
        SyncTimePolicy::VerifiedFirmware0492 { tz_offset_hours: 8 },
        b"04.92",
    );
    assert_eq!(
        count_01a6(&verified_0492),
        1,
        "firmware 04.92 under VerifiedFirmware0492 must emit exactly one 0x01/0xA6 frame per connection"
    );
    assert!(verified_0492.contains(&DeviceCommands::sync_time(NOW as u32, 8)));

    let low_box = Sandbox::new();
    let low_fid = 120u32;
    let key_a = [0xAAu8; 32];
    let nonce_a = [0x11u8; 16];
    let key_b = [0xBBu8; 32];
    let nonce_b = [0x22u8; 16];

    let (live_prefix_id, first_offline_id, first_opus_bytes) = {
        let mut rt1 = KoeRuntime::open(&low_box.0).unwrap();
        let sk1 = connect_simulated_bean(&mut rt1, "ble-low-1", NOW);
        let _ = rt1.drain_outbound_ble_frames();

        rt1.ingest_ble_chunk(
            &build_head_rx(&sk1, low_fid, u32::MAX, &key_a, &nonce_a),
            NOW + 1,
        );
        rt1.ingest_ble_chunk(
            &build_encrypted_custom_slices_rx(
                &key_a,
                &nonce_a,
                0,
                25,
                &REAL_OPUS_20MS_440HZ_PACKET,
                None,
            ),
            NOW + 1,
        );
        let live_id = rt1.query_records(RecordQuery::All)[0]
            .aggregate
            .recording_id
            .clone();
        assert!(live_id.starts_with("live-"));
        rt1.device.test_session_mut().on_transport_interrupted();
        rt1.device.test_collect_finalized();
        rt1.save_captures(NOW + 2).unwrap();

        let sk1b = connect_simulated_bean(&mut rt1, "ble-low-1b", NOW + 3);
        let _ = rt1.drain_outbound_ble_frames();
        rt1.ingest_ble_chunk(&build_catalog_1b0e_rx(&[(low_fid, 2_000, 200)]), NOW + 4);
        assert_eq!(
            extract_1a07_pull_requests(&rt1.drain_outbound_ble_frames()),
            vec![(low_fid, 0)]
        );
        rt1.ingest_ble_chunk(
            &build_head_rx(
                &sk1b,
                low_fid,
                100 * SLICE_RECORD_BYTES as u32,
                &key_a,
                &nonce_a,
            ),
            NOW + 5,
        );
        rt1.ingest_ble_chunk(
            &build_encrypted_custom_slices_rx(
                &key_a,
                &nonce_a,
                0,
                100,
                &REAL_OPUS_20MS_440HZ_PACKET,
                None,
            ),
            NOW + 5,
        );
        rt1.ingest_ble_chunk(&build_rx_frame(0x1A, 0x0A, &low_fid.to_le_bytes()), NOW + 6);

        let recs = rt1.query_records(RecordQuery::All);
        assert_eq!(
            recs.len(),
            2,
            "low file_id < 1_700_000_000 offline pull must not blindly overwrite saved live prefix"
        );
        let bean_rec = recs
            .iter()
            .find(|r| r.aggregate.recording_id.starts_with("bean-120-"))
            .unwrap();
        let bytes = fs::read(
            recording_assets::opus_path(&low_box.0, &bean_rec.aggregate.recording_id).unwrap(),
        )
        .unwrap();
        (live_id, bean_rec.aggregate.recording_id.clone(), bytes)
    };

    let mut rt2 = KoeRuntime::open(&low_box.0).unwrap();
    let sk2 = connect_simulated_bean(&mut rt2, "ble-low-2", NOW + 20);
    let _ = rt2.drain_outbound_ble_frames();

    rt2.ingest_ble_chunk(&build_catalog_1b0e_rx(&[(low_fid, 6_000, 450)]), NOW + 21);
    assert_eq!(
        extract_1a07_pull_requests(&rt2.drain_outbound_ble_frames()),
        vec![(low_fid, 0)],
        "new post-reboot recording with colliding low file_id=120 and 6_000 ms duration must not be skipped"
    );
    rt2.ingest_ble_chunk(
        &build_head_rx(
            &sk2,
            low_fid,
            300 * SLICE_RECORD_BYTES as u32,
            &key_b,
            &nonce_b,
        ),
        NOW + 22,
    );
    rt2.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(
            &key_b,
            &nonce_b,
            0,
            300,
            &REAL_OPUS_20MS_440HZ_PACKET,
            None,
        ),
        NOW + 22,
    );
    rt2.ingest_ble_chunk(
        &build_rx_frame(0x1A, 0x0A, &low_fid.to_le_bytes()),
        NOW + 23,
    );

    let all_recs = rt2.query_records(RecordQuery::All);
    assert_eq!(
        all_recs.len(),
        3,
        "colliding low file_id=120 across sessions must preserve live prefix + both distinct offline records"
    );
    assert_eq!(
        rt2.record(&live_prefix_id).unwrap().aggregate.duration_ms,
        500
    );
    assert_eq!(
        rt2.record(&first_offline_id).unwrap().aggregate.duration_ms,
        2_000
    );
    assert_eq!(
        fs::read(recording_assets::opus_path(&low_box.0, &first_offline_id).unwrap()).unwrap(),
        first_opus_bytes
    );
    let second_offline = all_recs
        .iter()
        .find(|r| {
            r.aggregate.recording_id.starts_with("bean-120-")
                && r.aggregate.recording_id != first_offline_id
        })
        .expect("second distinct bean-120 record must exist");
    assert_eq!(second_offline.aggregate.duration_ms, 6_000);
    assert!(rt2.is_device_file_synced(low_fid));
}

#[test]
fn synthetic_13h_cold_opus_transcribes_in_bounded_15m_windows_without_wav_capacity_exceeded() {
    use koe_client_services::recording_assets;
    use koe_engine::product::{AnalysisState, RecordOrigin};
    use koe_engine::wav::{OpusWave, SAFE_WAV_DURATION_MS, TRANSCRIPTION_WINDOW_MS};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    struct RepeatedFrameReader {
        frame: [u8; OPUS_FRAME_BYTES],
        remaining_bytes: usize,
        offset_in_frame: usize,
    }

    impl RepeatedFrameReader {
        fn new(frame_count: usize) -> Self {
            let mut frame = [0u8; OPUS_FRAME_BYTES];
            frame[..REAL_OPUS_20MS_440HZ_PACKET.len()]
                .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
            Self {
                frame,
                remaining_bytes: frame_count * OPUS_FRAME_BYTES,
                offset_in_frame: 0,
            }
        }
    }

    impl Read for RepeatedFrameReader {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.remaining_bytes == 0 || out.is_empty() {
                return Ok(0);
            }
            let max_n = out.len().min(self.remaining_bytes);
            let mut written = 0usize;
            while written < max_n {
                let avail = OPUS_FRAME_BYTES - self.offset_in_frame;
                let take = (max_n - written).min(avail);
                out[written..written + take].copy_from_slice(
                    &self.frame[self.offset_in_frame..self.offset_in_frame + take],
                );
                self.offset_in_frame = (self.offset_in_frame + take) % OPUS_FRAME_BYTES;
                written += take;
            }
            self.remaining_bytes -= written;
            Ok(written)
        }
    }

    let sandbox = Sandbox::new();
    let id = "bean-13h-windowed";
    let synthetic_13h_ms = 13 * 3_600 * 1_000u64;
    const {
        assert!(13 * 3_600 * 1_000u64 > SAFE_WAV_DURATION_MS);
    }

    let asr_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    asr_listener.set_nonblocking(true).unwrap();
    let asr_endpoint = format!(
        "http://{}/v1/audio/transcriptions",
        asr_listener.local_addr().unwrap()
    );

    let window_pcm_totals: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let totals_clone = Arc::clone(&window_pcm_totals);

    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut chunk0_seen = 0usize;
        loop {
            let mut stream = loop {
                match asr_listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if chunk0_seen == 3
                            && totals_clone.lock().unwrap().last().copied() == Some(2 * 60 * 32_000)
                        {
                            return;
                        }
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for windowed DeepSeek HTTP ASR chunk"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("windowed ASR accept failed: {e}"),
                }
            };
            let (_headers, body) = read_raw_http_request(&mut stream);
            let is_chunk_0 = body
                .windows(b"filename=\"chunk-0.wav\"".len())
                .any(|w| w == b"filename=\"chunk-0.wav\"");
            let riff_pos = body
                .windows(4)
                .position(|w| w == b"RIFF")
                .expect("multipart body must embed RIFF WAV chunk");
            let pcm_len = u32::from_le_bytes([
                body[riff_pos + 40],
                body[riff_pos + 41],
                body[riff_pos + 42],
                body[riff_pos + 43],
            ]) as usize;

            let mut guard = totals_clone.lock().unwrap();
            if is_chunk_0 {
                chunk0_seen += 1;
                guard.push(pcm_len);
            } else {
                *guard
                    .last_mut()
                    .expect("chunk-0 must precede continuation chunks") += pcm_len;
            }
            let cur_win = guard.len();
            let cur_win_done = (cur_win <= 2 && *guard.last().unwrap() == 15 * 60 * 32_000)
                || (cur_win == 3 && *guard.last().unwrap() == 2 * 60 * 32_000);
            drop(guard);

            let text = if is_chunk_0 {
                format!("第{cur_win}窗口首段内容。")
            } else {
                String::new()
            };
            let resp = json!({"text": text}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp.len(),
                resp
            )
            .unwrap();
            if cur_win == 3 && cur_win_done {
                return;
            }
        }
    });

    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let frames_32m = 32 * 60 * 50usize;
    let opus_path = recording_assets::opus_path(&sandbox.0, id).unwrap();
    fs::create_dir_all(opus_path.parent().unwrap()).unwrap();
    {
        let mut raw_reader = RepeatedFrameReader::new(frames_32m);
        let out_file = fs::File::create(&opus_path).unwrap();
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, out_file);
        let written = OpusWave::mux_raw_reader_to_ogg_writer(&mut raw_reader, &mut writer).unwrap();
        assert!(written > 0);
        writer.flush().unwrap();
    }
    let _ = runtime.dispatch_json(r#"{"type":"configure_speech","engine":"cloud"}"#, NOW);
    let _ = runtime.dispatch_json(
        r#"{"type":"set_meeting_audio_policy","policy":"cloud_allowed"}"#,
        NOW,
    );
    let cfg: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "deepseekApiKey": "windowed-13h-test-key",
                "asrProvider": "deepseek",
                "llmProvider": "custom",
                "model": "fixture-chat-model",
                "chatEndpoint": "http://127.0.0.1:9/chat/completions",
                "asrEndpoint": asr_endpoint
            })
            .to_string(),
            NOW,
        ),
    )
    .unwrap();
    assert!(cfg["error"].is_null(), "{cfg}");

    runtime
        .commit(|w| {
            w.insert_record(
                id.into(),
                "13h Cold Opus".into(),
                RecordOrigin::Bean,
                NOW as u32 + 999,
                NOW,
                synthetic_13h_ms,
            )?;
            w.finish_capture(id, synthetic_13h_ms, &[])
        })
        .unwrap();

    let wav_path = recording_assets::audio_path(&sandbox.0, id).unwrap();
    assert!(!wav_path.exists());
    assert!(runtime
        .device
        .needs_windowed_transcription(&sandbox.0, id, synthetic_13h_ms));

    let (w0_pcm, w0_more) = runtime
        .device
        .decode_transcription_window(&sandbox.0, id, 0, TRANSCRIPTION_WINDOW_MS)
        .unwrap();
    assert_eq!(w0_pcm.len(), 15 * 60 * 32_000);
    assert!(w0_more);
    drop(w0_pcm);

    let start_snap: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({"type": "transcribe", "recordId": id}).to_string(),
        NOW + 1,
    ))
    .unwrap();
    assert!(start_snap["error"].is_null(), "{start_snap}");

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        runtime.poll_timers(10, NOW + 2);
        let rec = runtime.record(id).unwrap();
        if rec.aggregate.spine.len() == 3 && !matches!(rec.analysis, AnalysisState::Pending { .. })
        {
            break;
        }
        assert!(runtime.error_str().is_none(), "{:?}", runtime.error_str());
        assert!(
            Instant::now() < deadline,
            "timed out waiting for 3-window Opus transcription"
        );
        thread::sleep(Duration::from_millis(5));
    }
    server.join().unwrap();

    assert!(
        !wav_path.exists(),
        "13-hour cold Opus windowed transcription must never materialize a 48 kHz RIFF .wav"
    );
    let observed_windows = window_pcm_totals.lock().unwrap().clone();
    assert_eq!(
        observed_windows,
        vec![15 * 60 * 32_000, 15 * 60 * 32_000, 2 * 60 * 32_000],
        "each window must decode at most 15 minutes (28.8 MiB) of 16 kHz mono PCM16"
    );

    let rec = runtime.record(id).unwrap();
    let segs: Vec<_> = rec.aggregate.spine.iter().collect();
    assert_eq!(segs.len(), 3);
    assert_eq!(segs[0].text, "第1窗口首段内容。");
    assert_eq!(segs[0].start_ms, 0);
    assert_eq!(segs[1].text, "第2窗口首段内容。");
    assert_eq!(segs[1].start_ms, TRANSCRIPTION_WINDOW_MS);
    assert_eq!(segs[2].text, "第3窗口首段内容。");
    assert_eq!(segs[2].start_ms, 2 * TRANSCRIPTION_WINDOW_MS);
}

#[test]
fn low_file_id_live_quick_note_and_two_all_day_pulls_remain_synced_across_restarts() {
    use koe_client_services::recording_assets;
    use koe_engine::ogg_opus::OggOpus;
    use koe_engine::product::{AllDaySegment, RecordMode, RecordOrigin};

    let sandbox = Sandbox::new();
    let low_fid = 77u32;
    {
        let mut rt = KoeRuntime::open(&sandbox.0).unwrap();
        let prior_id = "bean-77-prior";
        let opus_p = recording_assets::opus_path(&sandbox.0, prior_id).unwrap();
        fs::create_dir_all(opus_p.parent().unwrap()).unwrap();
        let mut one_frame = [0u8; OPUS_FRAME_BYTES];
        one_frame[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        let dummy_ogg = OggOpus::mux_raw_frames(&one_frame.repeat(50));
        fs::write(&opus_p, &dummy_ogg).unwrap();
        rt.commit(|w| {
            w.insert_record(prior_id.into(), "旧短录音".into(), RecordOrigin::Bean, low_fid, NOW, 1_000)?;
            w.set_record_mode(prior_id, RecordMode::QuickNote)?;
            w.finish_capture(prior_id, 1_000, &[])
        }).unwrap();
        let _ = connect_simulated_bean(&mut rt, "ble-low-77-a", NOW + 1);
        let _ = rt.drain_outbound_ble_frames();
        rt.ingest_ble_chunk(&build_catalog_1b0e_rx(&[(low_fid, 4_000, 180)]), NOW + 2);
        assert_eq!(extract_1a07_pull_requests(&rt.drain_outbound_ble_frames()), vec![(low_fid, 0)]);

        for (seg_id, ord, dur_ms) in [
            ("bean-77-1-aaaaaaaaaaaa", 1u64, 120_000u64),
            ("bean-77-2-bbbbbbbbbbbb", 2u64, 120_000u64),
            ("bean-77-1-cccccccccccc", 3u64, 100_000u64),
            ("bean-77-2-dddddddddddd", 4u64, 100_000u64),
            ("bean-77-3-eeeeeeeeeeee", 5u64, 100_000u64),
        ] {
            fs::write(recording_assets::opus_path(&sandbox.0, seg_id).unwrap(), &dummy_ogg).unwrap();
            rt.commit(|w| {
                w.insert_record(seg_id.into(), seg_id.into(), RecordOrigin::Bean, low_fid, NOW + ord, dur_ms)?;
                w.set_record_mode(seg_id, RecordMode::AllDay)?;
                w.group_all_day(seg_id, AllDaySegment { run_id: "bean-day-19700101".into(), ordinal: ord })?;
                w.finish_capture(seg_id, dur_ms, &[])
            }).unwrap();
        }
    }

    let mut reopened = KoeRuntime::open(&sandbox.0).unwrap();
    let _ = connect_simulated_bean(&mut reopened, "ble-low-77-b", NOW + 30);
    let _ = reopened.drain_outbound_ble_frames();
    reopened.ingest_ble_chunk(&build_catalog_1b0e_rx(&[(low_fid, 300_000, 500)]), NOW + 31);
    assert!(reopened.is_device_file_synced(low_fid));
    assert!(extract_1a07_pull_requests(&reopened.drain_outbound_ble_frames()).is_empty());
}

#[test]
fn local_asr_windowed_opus_advances_one_window_at_a_time_and_resumes_final_window() {
    use koe_client_services::recording_assets;
    use koe_engine::product::{AnalysisStage, RecordOrigin};
    use koe_engine::wav::{OpusWave, TRANSCRIPTION_WINDOW_MS};
    use std::io::Write;

    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let id = "bean-local-win";
    let total_frames = 16 * 60 * 50usize;
    let total_ms = (total_frames as u64) * 20;
    let opus_path = recording_assets::opus_path(&sandbox.0, id).unwrap();
    fs::create_dir_all(opus_path.parent().unwrap()).unwrap();
    {
        let mut frame = [0u8; OPUS_FRAME_BYTES];
        frame[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        let mut cursor = std::io::Cursor::new(frame.repeat(total_frames));
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, fs::File::create(&opus_path).unwrap());
        OpusWave::mux_raw_reader_to_ogg_writer(&mut cursor, &mut writer).unwrap();
        writer.flush().unwrap();
    }
    let _ = runtime.dispatch_json(r#"{"type":"configure_speech","engine":"apple_speech"}"#, NOW);
    let _ = runtime.dispatch_json(r#"{"type":"local_asr_readiness","state":"ready","message":"ok"}"#, NOW);
    let _ = runtime.dispatch_json(
        r#"{"type":"configure_provider","deepseekApiKey":"local-win-key","llmProvider":"custom","model":"fixture-chat","chatEndpoint":"http://127.0.0.1:9/chat"}"#,
        NOW,
    );
    runtime.commit(|w| {
        w.insert_record(id.into(), "Local Windowed Opus".into(), RecordOrigin::Bean, NOW as u32 + 111, NOW, total_ms)?;
        w.finish_capture(id, total_ms, &[])
    }).unwrap();

    let start_snap: Value = serde_json::from_str(&runtime.dispatch_json(&json!({"type": "transcribe", "recordId": id}).to_string(), NOW + 1)).unwrap();
    assert!(start_snap["error"].is_null(), "{start_snap}");

    let mut saw_second_window = false;
    for step in 0..80u64 {
        runtime.poll_timers(10, NOW + 2 + step);
        assert!(runtime.error_str().is_none(), "spurious busy error during multi-window local ASR: {:?}", runtime.error_str());
        let jobs = runtime.active_local_speech_jobs();
        if jobs.is_empty() {
            if saw_second_window {
                break;
            }
            continue;
        }
        for job in jobs {
            runtime.local_asr_result(job.operation_id, "窗口识别句。".into(), 0, 1_000, true).unwrap();
            runtime.local_asr_finished(job.operation_id);
        }
        if runtime.record(id).unwrap().aggregate.spine.iter().any(|s| s.start_ms >= TRANSCRIPTION_WINDOW_MS) {
            saw_second_window = true;
        }
    }
    assert!(saw_second_window, "second 15m window must run lazily after first window completes");

    let id_resume = "bean-local-resume-tail";
    fs::copy(&opus_path, recording_assets::opus_path(&sandbox.0, id_resume).unwrap()).unwrap();
    runtime.commit(|w| {
        w.insert_record(id_resume.into(), "Local Tail Resume".into(), RecordOrigin::Bean, NOW as u32 + 112, NOW, total_ms)?;
        w.finish_capture(id_resume, total_ms, &[])?;
        let key = w.begin_analysis(id_resume, AnalysisStage::Transcribing)?;
        w.accept_transcript(&key, "prior-0", "前序已保存段落。", 0, TRANSCRIPTION_WINDOW_MS + 10_000, "apple-speech")?;
        w.fail_analysis(&key, "模拟中断")
    }).unwrap();

    let resume_snap: Value = serde_json::from_str(&runtime.dispatch_json(&json!({"type": "transcribe", "recordId": id_resume}).to_string(), NOW + 100)).unwrap();
    assert!(resume_snap["error"].is_null(), "{resume_snap}");
    let jobs = runtime.active_local_speech_jobs();
    assert_eq!(jobs.len(), 1, "final-window resume must feed remaining tail PCM instead of double-draining to zero");
    let op = jobs[0].operation_id;
    runtime.local_asr_result(op, "尾窗续跑成功。".into(), 0, 2_000, true).unwrap();
    runtime.local_asr_finished(op);
    runtime.poll_timers(10, NOW + 101);

    let resumed = runtime.record(id_resume).unwrap();
    let tail_seg = resumed.aggregate.spine.iter().last().unwrap();
    assert_eq!(tail_seg.text, "尾窗续跑成功。");
    assert_eq!(tail_seg.start_ms, TRANSCRIPTION_WINDOW_MS + 10_000);
}

mod offline_priority;
