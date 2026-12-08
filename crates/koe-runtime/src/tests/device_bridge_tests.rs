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

    runtime.device.test_session_mut().transfer.phase = koe_engine::session::TransferPhaseTag::Failed;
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

    runtime.device.test_session_mut().transfer.phase = koe_engine::session::TransferPhaseTag::Failed;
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

    runtime.device.test_session_mut().transfer.phase = koe_engine::session::TransferPhaseTag::Failed;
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
        .call_mcp_tool_step(
            "device_control",
            &json!({"action": "release_ble"}),
            NOW + 2,
        )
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
