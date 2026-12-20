use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use koe_engine::{
    crypto::DeviceCrypto,
    frame::{ProtocolFrame, RX_MAGIC},
    models::OfflineFileEntry,
    session::{
        CatalogLoadPhase, ConnectionPhaseTag, CustodyReceipt, PausedOnDevice, SliceRange,
        TransportSession,
    },
};
use koe_runtime::{KoeRuntime, RecordQuery};
use serde_json::{json, Value};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-ble-reg-{tag}-{}-{}",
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

#[derive(Clone, Copy)]
struct FileCrypto {
    key: [u8; 32],
    nonce: [u8; 16],
    wrap_nonce: [u8; 16],
}

const BLE_CRYPTO: FileCrypto = FileCrypto {
    key: [0x5A; 32],
    nonce: [0x11; 16],
    wrap_nonce: [0x33; 16],
};

const CAT_CRYPTO: FileCrypto = FileCrypto {
    key: [0x6B; 32],
    nonce: [0x22; 16],
    wrap_nonce: [0x44; 16],
};

const NOW: u64 = 1_800_000_000;

fn rx_cmd(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
    let mut pkt = RX_MAGIC.to_vec();
    pkt.extend_from_slice(&[0x01, cmd_type, cmd_id]);
    let total = u16::try_from(10 + payload.len()).unwrap().to_le_bytes();
    pkt.extend_from_slice(&total);
    pkt.extend_from_slice(payload);
    let csum = ProtocolFrame::checksum(&pkt);
    pkt.push(csum);
    pkt
}

fn telemetry_rx(recording_status: u8) -> Vec<u8> {
    let mut pkt = RX_MAGIC.to_vec();
    pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00]);
    pkt.push(1);
    pkt.push(8);
    pkt.push(recording_status);
    pkt.extend_from_slice(b"04.92");
    pkt.extend_from_slice(b"D3200MODEL000001");
    pkt.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
    pkt.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
    pkt.push(0);
    pkt.extend_from_slice(b"2.1.0");
    pkt.push(9);
    pkt.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
    pkt.extend_from_slice(&[0, 0, 0, 0, 0]);
    pkt.push(0);
    pkt.extend_from_slice(b"1.0.0");
    let total = u16::try_from(pkt.len() + 1).unwrap().to_le_bytes();
    pkt[7] = total[0];
    pkt[8] = total[1];
    let csum = ProtocolFrame::checksum(&pkt);
    pkt.push(csum);
    pkt
}

fn catalog_1b0e_rx(entries: &[OfflineFileEntry]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(2 + entries.len() * 12);
    payload.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
    for e in entries {
        payload.extend_from_slice(&e.file_id.to_le_bytes());
        payload.extend_from_slice(&e.end_time.unwrap_or(0).to_le_bytes());
        payload.extend_from_slice(&e.duration_ms.to_le_bytes());
    }
    rx_cmd(0x1B, 0x0E, &payload)
}

fn wrapped_file_head_rx(
    crypto: FileCrypto,
    session_key: &[u8; 32],
    file_id: u32,
    file_size: u32,
) -> Vec<u8> {
    let mut key_material = b"soundcored3200".to_vec();
    key_material.extend_from_slice(&crypto.key);
    let wrapped =
        DeviceCrypto::aes_ctr_decrypt(&key_material, session_key, &crypto.wrap_nonce).unwrap();
    let mut payload = Vec::with_capacity(87);
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&file_size.to_le_bytes());
    payload.extend_from_slice(&crypto.nonce);
    payload.extend_from_slice(&wrapped);
    payload.extend_from_slice(&crypto.wrap_nonce);
    payload.push(0);
    rx_cmd(0x1A, 0x07, &payload)
}

fn short_file_head_rx(file_id: u32, file_size: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(9);
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&file_size.to_le_bytes());
    payload.push(0);
    rx_cmd(0x1A, 0x07, &payload)
}

fn encrypted_slice_rx(crypto: FileCrypto, seq: u32) -> Vec<u8> {
    let dec = koe_engine::crypto::AesCtrStreamDecrypt::new(&crypto.key, &crypto.nonce).unwrap();
    let mut plain = [0u8; 160];
    plain[0..3].copy_from_slice(&[0xF8, 0xFF, 0xFE]);
    let cipher = dec.decrypt_chunk(&plain, seq);
    let mut payload = Vec::with_capacity(166);
    payload.extend_from_slice(&seq.to_le_bytes());
    payload.extend_from_slice(&cipher);
    payload.extend_from_slice(&[0u8, 0u8]);
    rx_cmd(0x1A, 0x08, &payload)
}

fn connect_runtime_bean(rt: &mut KoeRuntime, conn_id: &str) -> [u8; 32] {
    rt.dispatch_json(
        &json!({"type":"device_event","event":"connecting","connectionId":conn_id,"deviceName":"Soundcore Work"})
            .to_string(),
        NOW,
    );
    rt.dispatch_json(
        &json!({"type":"device_event","event":"ready","connectionId":conn_id,"deviceName":"Soundcore Work"})
            .to_string(),
        NOW,
    );
    let tx = rt.drain_outbound_ble_frames();
    let ecdh = tx
        .iter()
        .find(|f| f.len() >= 75 && f[5] == 0x2E && f[6] == 0x01)
        .expect("2E/01 public key frame");
    let bean_priv = [0x24u8; 32];
    let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, &ecdh[9..74]).unwrap();
    let mut payload = Vec::with_capacity(97);
    payload.extend_from_slice(&bean_pub);
    payload.extend_from_slice(&shared);
    rt.ingest_ble_chunk(&rx_cmd(0x2E, 0x01, &payload), NOW);
    rt.ingest_ble_chunk(&telemetry_rx(0), NOW);
    rt.ingest_ble_chunk(&rx_cmd(0x1B, 0x0E, &[0, 0]), NOW);
    rt.drain_outbound_ble_frames();
    let derived = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
    let mut sk = [0u8; 32];
    sk.copy_from_slice(&derived);
    sk
}

#[test]
fn ble_session_real_code_trace_replay() {
    let mut session = TransportSession::new();
    let priv_key = [0x17u8; 32];
    let tx = session.on_gatt_ready(priv_key).unwrap();
    let client_pub = &tx[0][9..74];
    let bean_priv = [0x24u8; 32];
    let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, client_pub).unwrap();
    let mut ecdh_payload = Vec::with_capacity(97);
    ecdh_payload.extend_from_slice(&bean_pub);
    ecdh_payload.extend_from_slice(&shared);
    let out = session.ingest_ble_chunk(&rx_cmd(0x2E, 0x01, &ecdh_payload), NOW);
    assert!(out.session_key_established);
    session.ingest_ble_chunk(&telemetry_rx(0), NOW);
    assert_eq!(session.connection_phase, ConnectionPhaseTag::Connected);
    let sk: [u8; 32] = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32)
        .try_into()
        .unwrap();

    session.ingest_ble_chunk(&wrapped_file_head_rx(BLE_CRYPTO, &sk, 42, u32::MAX), NOW);
    assert!(session.status().decrypt_ready);
    session.ingest_ble_chunk(&encrypted_slice_rx(BLE_CRYPTO, 0), NOW);
    assert!(session.finalize_active_transfer(NOW).is_some());

    session.ingest_ble_chunk(&short_file_head_rx(42, 166), NOW);
    assert!(
        session.status().decrypt_ready,
        "PR #676: connection-scoped decryption key must survive finalize on same BLE link"
    );
    session.on_disconnected();
    session.ingest_ble_chunk(&short_file_head_rx(42, 166), NOW);
    assert!(
        !session.status().decrypt_ready,
        "decryption key must clear on disconnect"
    );

    let dir = Sandbox::new("orphan-and-quit");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.dispatch_json(r#"{"type":"set_ble_auto_connect","enabled":false}"#, NOW);
    let sk = connect_runtime_bean(&mut rt, "conn-1");
    rt.ingest_ble_chunk(&rx_cmd(0x1A, 0x06, &77u32.to_le_bytes()), NOW);
    rt.ingest_ble_chunk(&wrapped_file_head_rx(BLE_CRYPTO, &sk, 77, u32::MAX), NOW);
    rt.ingest_ble_chunk(&encrypted_slice_rx(BLE_CRYPTO, 0), NOW);
    rt.drain_outbound_ble_frames();

    rt.dispatch_json(r#"{"type":"request_quit"}"#, NOW);
    assert_eq!(rt.snapshot(NOW)["lifecycle"]["quitPhase"], "draining");
    rt.poll_timers(1_000, NOW + 1);
    rt.dispatch_json(r#"{"type":"device_stop"}"#, NOW + 1);
    let retry_tx = rt.drain_outbound_ble_frames();
    assert!(
        retry_tx
            .iter()
            .any(|f| f.len() >= 10 && f[5] == 0x18 && f[6] == 0x82),
        "PR #613: retry stop must emit 18/82 pause_record frame"
    );
    rt.poll_timers(1_000, NOW + 2);
    assert_eq!(
        rt.snapshot(NOW + 2)["lifecycle"]["quitPhase"],
        "draining",
        "PR #613: quiet drain completion must not clear awaiting_stop before device ack"
    );
    rt.dispatch_json(
        r#"{"type":"device_event","event":"disconnected","connectionId":"conn-1"}"#,
        NOW + 2,
    );
    assert_eq!(rt.snapshot(NOW + 2)["lifecycle"]["quitPhase"], "blocked");
    rt.dispatch_json(
        r#"{"type":"device_event","event":"connecting","connectionId":"conn-2"}"#,
        NOW + 3,
    );
    rt.dispatch_json(
        r#"{"type":"device_event","event":"ready","connectionId":"conn-2"}"#,
        NOW + 3,
    );
    let re_tx = rt.drain_outbound_ble_frames();
    let ecdh = re_tx
        .iter()
        .find(|f| f.len() >= 75 && f[5] == 0x2E && f[6] == 0x01)
        .unwrap();
    let bean_priv = [0x24u8; 32];
    let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, &ecdh[9..74]).unwrap();
    let mut ecdh_payload = Vec::with_capacity(97);
    ecdh_payload.extend_from_slice(&bean_pub);
    ecdh_payload.extend_from_slice(&shared);
    rt.ingest_ble_chunk(&rx_cmd(0x2E, 0x01, &ecdh_payload), NOW + 3);
    let after_reconnect = rt.drain_outbound_ble_frames();
    assert!(
        after_reconnect
            .iter()
            .any(|f| f.len() >= 10 && f[5] == 0x18 && f[6] == 0x82),
        "PR #613: reconnect while awaiting_stop must re-emit 18/82 stop frame"
    );
    rt.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 3);
    rt.poll_timers(100, NOW + 4);
    assert_eq!(rt.snapshot(NOW + 4)["lifecycle"]["quitPhase"], "ready");

    let dir2 = Sandbox::new("disconnect-fence");
    let mut rt2 = KoeRuntime::open(&dir2.0).unwrap();
    rt2.dispatch_json(r#"{"type":"set_ble_auto_connect","enabled":false}"#, NOW);
    connect_runtime_bean(&mut rt2, "conn-a");
    let started: Value = serde_json::from_str(
        &rt2.dispatch_json(r#"{"type":"start_all_day","source":"bean"}"#, NOW),
    )
    .unwrap();
    assert!(started["error"].is_null(), "{started}");
    rt2.dispatch_json(r#"{"type":"device_disconnect"}"#, NOW + 1);
    let gen_before_orphan = rt2.generation();
    rt2.ingest_ble_chunk(&encrypted_slice_rx(BLE_CRYPTO, 0), NOW + 2);
    assert_eq!(
        rt2.generation(),
        gen_before_orphan,
        "PR #650: explicit disconnect must reject orphan slices without bumping generation"
    );
    assert!(rt2.query_records(RecordQuery::All).is_empty());
    rt2.poll_timers(100, NOW + 3);
    let snap = rt2.snapshot(NOW + 3);
    assert_eq!(
        snap["workspaces"]["allDay"]["isActive"], false,
        "PR #704: explicit disconnect must not leave all_day trapped active: {snap}"
    );
    assert!(snap["activeCapture"].is_null());

    connect_runtime_bean(&mut rt2, "conn-drop");
    let started_drop: Value = serde_json::from_str(
        &rt2.dispatch_json(r#"{"type":"start_all_day","source":"bean"}"#, NOW + 4),
    )
    .unwrap();
    assert!(started_drop["error"].is_null(), "{started_drop}");
    rt2.dispatch_json(
        r#"{"type":"device_event","event":"disconnected","connectionId":"conn-drop"}"#,
        NOW + 5,
    );
    rt2.poll_timers(100, NOW + 6);
    let snap_drop = rt2.snapshot(NOW + 6);
    assert_eq!(
        snap_drop["workspaces"]["allDay"]["isActive"], false,
        "PR #704: unexpected link drop must reconcile all_day to inactive: {snap_drop}"
    );
}

#[test]
fn catalog_custody_real_code_trace_replay() {
    let mut session = TransportSession::new();
    assert!(session.request_reclaim_bean_file(42).is_err());
    assert!(!session.confirm_disk_custody(CustodyReceipt {
        file_id: 42,
        byte_count: 0,
        sha256_hex: "a".repeat(64),
        fsynced_at_epoch_sec: NOW,
    }));
    assert!(session.request_reclaim_bean_file(42).is_err());
    let valid_receipt = CustodyReceipt {
        file_id: 42,
        byte_count: 1024,
        sha256_hex: "0123456789abcdef".repeat(4),
        fsynced_at_epoch_sec: NOW,
    };
    assert!(session.confirm_disk_custody(valid_receipt));
    let verified = session.custody_receipt(42).expect("verified custody receipt");
    assert_eq!(verified.file_id(), 42);
    let delete_frame = session.request_reclaim_bean_file(42).unwrap();
    assert_eq!(delete_frame[5], 0x1A);
    assert_eq!(delete_frame[6], 0x10);

    let pre_start_page0: Vec<OfflineFileEntry> = (100..110)
        .map(|fid| OfflineFileEntry {
            file_id: fid,
            end_time: Some(fid + 60),
            duration_ms: 5_000,
        })
        .collect();
    let tx_init = session.request_full_catalog();
    assert!(!tx_init.is_empty());
    let init_p0 = session.ingest_ble_chunk(&catalog_1b0e_rx(&pre_start_page0), NOW);
    assert_eq!(init_p0.outbound_tx_frames.len(), 1);
    session.ingest_ble_chunk(&catalog_1b0e_rx(&[]), NOW);
    assert!(session.has_complete_catalog());

    let start_out = session.start_realtime_recording(None, NOW * 1000);
    assert!(start_out.outbound_tx_frames.iter().all(|f| !f.is_empty()));
    assert!(session.catalog_started_for_subscribe);
    let page0_out = session.ingest_ble_chunk(&catalog_1b0e_rx(&pre_start_page0), NOW + 1);
    assert!(
        !session.status().has_active_file,
        "PR #649: full page 0 must paginate instead of selecting stale pre-start file"
    );
    assert_eq!(page0_out.outbound_tx_frames.len(), 1);

    let page1_new = vec![OfflineFileEntry {
        file_id: 200,
        end_time: Some(0),
        duration_ms: 0,
    }];
    let page1_out = session.ingest_ble_chunk(&catalog_1b0e_rx(&page1_new), NOW + 2);
    assert!(
        session.is_file_in_flight(200),
        "PR #649: page 1 open entry 200 must be selected"
    );
    assert!(session.active_is_realtime);
    assert!(page1_out.outbound_tx_frames.iter().all(|f| !f.is_empty()));

    let mut zero_head_payload = Vec::with_capacity(9);
    zero_head_payload.extend_from_slice(&200u32.to_le_bytes());
    zero_head_payload.extend_from_slice(&0u32.to_le_bytes());
    zero_head_payload.push(0);
    session.ingest_ble_chunk(&rx_cmd(0x1A, 0x07, &zero_head_payload), NOW + 3);
    assert!(
        session.active_is_realtime,
        "PR #592: zero-size 1A/07 head must preserve active_is_realtime"
    );
    assert!(session.is_file_in_flight(200));

    session.reset_active_transfer();
    session.device_recording_active = false;
    let first_tx = session.request_full_catalog();
    assert!(!first_tx.is_empty());
    let dup_tx = session.request_full_catalog();
    assert!(dup_tx.is_empty());
    let sub_while_loading = session.start_realtime_recording(None, (NOW + 4) * 1000);
    assert!(
        sub_while_loading.outbound_tx_frames.iter().all(|f| !f.is_empty()),
        "PR #809: never push empty TX frame when catalog is already loading"
    );

    session.catalog_load_phase = CatalogLoadPhase::Idle;
    session.catalog_refresh_queued = false;
    session.pending_realtime_subscribe = false;
    session.device_recording_active = false;
    let sub_fresh = session.start_realtime_recording(None, (NOW + 5) * 1000);
    assert!(sub_fresh.outbound_tx_frames.iter().all(|f| !f.is_empty()));
    assert!(session.catalog_started_for_subscribe);
    let mut head_201 = Vec::with_capacity(9);
    head_201.extend_from_slice(&201u32.to_le_bytes());
    head_201.extend_from_slice(&u32::MAX.to_le_bytes());
    head_201.push(0);
    session.ingest_ble_chunk(&rx_cmd(0x1A, 0x07, &head_201), NOW + 6);
    assert!(
        !session.is_catalog_loading() && !session.catalog_started_for_subscribe,
        "PR #809: 1A/07 realtime start must reset catalog_started_for_subscribe and catalog_load_phase"
    );

    let dir = Sandbox::new("pr704-queue");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let _: Value = serde_json::from_str(
        &rt.dispatch_json(r#"{"type":"set_ble_auto_connect","enabled":false}"#, NOW),
    )
    .unwrap();
    let sk = connect_runtime_bean(&mut rt, "conn-cat");
    let mut coalesced = Vec::new();
    coalesced.extend_from_slice(&rx_cmd(0x1A, 0x06, &951u32.to_le_bytes()));
    coalesced.extend_from_slice(&rx_cmd(0x1A, 0x0A, &951u32.to_le_bytes()));
    coalesced.extend_from_slice(&rx_cmd(0x1A, 0x06, &952u32.to_le_bytes()));
    coalesced.extend_from_slice(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 952, u32::MAX));
    coalesced.extend_from_slice(&encrypted_slice_rx(CAT_CRYPTO, 0));
    coalesced.extend_from_slice(&encrypted_slice_rx(CAT_CRYPTO, 1));
    coalesced.extend_from_slice(&rx_cmd(0x1A, 0x0A, &952u32.to_le_bytes()));
    rt.ingest_ble_chunk(&coalesced, NOW + 10);

    let ids: Vec<String> = rt
        .query_headers(RecordQuery::All)
        .into_iter()
        .map(|r| r.id().to_owned())
        .collect();
    assert!(
        !ids.iter().any(|id| id.starts_with("live-951-")),
        "PR #704: empty aborted 951 shell must be purged: {ids:?}"
    );
    assert!(
        !rt.store_state().is_bean_file_purged(951),
        "PR #704: purging empty 951 shell must not tombstone file 951"
    );
    assert!(
        ids.iter().any(|id| id.starts_with("live-952-")),
        "PR #704: non-empty 952 must save under live-952-*: {ids:?}"
    );
}

#[test]
fn paused_file_never_earns_custody_or_replays_prefix() {
    let mut direct = TransportSession::new();
    direct.set_session_key([0x55; 32]);
    let _ = direct.start_realtime_recording(Some(960), NOW * 1000);
    let _ = direct.ingest_ble_chunk(
        &wrapped_file_head_rx(CAT_CRYPTO, &[0x55; 32], 960, u32::MAX),
        NOW,
    );
    for seq in 0..3u32 {
        let _ = direct.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW);
    }
    let _ = direct.stop_realtime_recording();
    let _ = direct.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 1);
    let _ = direct.poll_timers(2_000, NOW + 3);
    let finalized = direct.take_next_finalized().expect("paused segment");
    assert!(
        !finalized.is_complete,
        "18/82 [02] pause must emit is_complete = false"
    );
    assert_eq!(finalized.slice_range(), SliceRange::new(0, 3));
    assert_eq!(
        direct.paused_on_device(),
        Some(PausedOnDevice {
            file_id: 960,
            captured_slices: 3,
            slice_range: SliceRange::new(0, 3),
        })
    );
    if finalized.is_complete {
        let _ = direct.confirm_disk_custody(CustodyReceipt {
            file_id: 960,
            byte_count: finalized.ogg_opus_bytes.len() as u32,
            sha256_hex: koe_engine::hash::sha256_hex(&finalized.ogg_opus_bytes),
            fsynced_at_epoch_sec: NOW + 3,
        });
    }
    assert!(!direct.has_disk_custody(960));
    assert!(direct.request_reclaim_bean_file(960).is_err());

    let dir = Sandbox::new("pr1-paused-custody");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_runtime_bean(&mut rt, "conn-pause");

    let start1: Value =
        serde_json::from_str(&rt.dispatch_json(r#"{"type":"device_start"}"#, NOW)).unwrap();
    assert!(start1["error"].is_null(), "{start1}");
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(
        &catalog_1b0e_rx(&[OfflineFileEntry {
            file_id: 960,
            duration_ms: 0,
            end_time: Some(0),
        }]),
        NOW + 1,
    );
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 960, u32::MAX), NOW + 1);
    rt.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 0), NOW + 1);
    rt.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 1), NOW + 1);
    rt.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 2), NOW + 1);

    let stop1: Value =
        serde_json::from_str(&rt.dispatch_json(r#"{"type":"device_stop"}"#, NOW + 2)).unwrap();
    assert!(stop1["error"].is_null(), "{stop1}");
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 2);
    rt.ingest_ble_chunk(&telemetry_rx(2), NOW + 2);
    rt.poll_timers(2_000, NOW + 4);
    let post_stop_tx = rt.drain_outbound_ble_frames();
    if post_stop_tx.contains(&koe_engine::commands::DeviceCommands::list_files_with_end_time(0)) {
        rt.ingest_ble_chunk(
            &catalog_1b0e_rx(&[OfflineFileEntry {
                file_id: 960,
                duration_ms: 60,
                end_time: Some(0),
            }]),
            NOW + 4,
        );
        rt.drain_outbound_ble_frames();
    }

    let first_records: Vec<String> = rt
        .query_headers(RecordQuery::All)
        .into_iter()
        .map(|r| r.id().to_owned())
        .collect();
    assert_eq!(first_records.len(), 1);
    let first_opus = dir.0.join("audio").join(format!("{}.opus", first_records[0]));
    assert!(first_opus.is_file(), "first segment opus must still save to disk");

    let start2: Value =
        serde_json::from_str(&rt.dispatch_json(r#"{"type":"device_start"}"#, NOW + 5)).unwrap();
    assert!(start2["error"].is_null(), "{start2}");
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(
        &catalog_1b0e_rx(&[OfflineFileEntry {
            file_id: 960,
            duration_ms: 60,
            end_time: Some(0),
        }]),
        NOW + 6,
    );
    let resume_tx = rt.drain_outbound_ble_frames();
    let expected_resume =
        koe_engine::commands::DeviceCommands::start_transport_audio_file(960, 3 * 166, 1);
    assert!(
        resume_tx.contains(&expected_resume),
        "second app session on paused file 960 must resume at slice 3 (498 bytes), got: {resume_tx:?}"
    );
    rt.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 960, u32::MAX), NOW + 6);
    rt.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 0), NOW + 6);
    rt.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 3), NOW + 6);
    rt.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 4), NOW + 6);
    let stop2: Value =
        serde_json::from_str(&rt.dispatch_json(r#"{"type":"device_stop"}"#, NOW + 7)).unwrap();
    assert!(stop2["error"].is_null(), "{stop2}");
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 7);
    rt.poll_timers(2_000, NOW + 9);

    let all_records: Vec<String> = rt
        .query_headers(RecordQuery::All)
        .into_iter()
        .map(|r| r.id().to_owned())
        .collect();
    assert_eq!(all_records.len(), 2);
    let second_id = all_records
        .iter()
        .find(|id| *id != &first_records[0])
        .expect("second segment record");
    let second_opus = fs::read(dir.0.join("audio").join(format!("{second_id}.opus"))).unwrap();
    let mut packet_count = 0usize;
    koe_engine::ogg_opus::read_audio_packets(&mut std::io::Cursor::new(&second_opus), |_| {
        packet_count += 1;
        Ok(true)
    })
    .unwrap();
    assert_eq!(
        packet_count, 2,
        "replayed seq 0 prefix must be rejected; only 2 new slices (3, 4) belong in second record"
    );
}

#[test]
fn adversarial_pause_switch_offline_and_seal_transitions() {
    let mut s1 = TransportSession::new();
    let sk = [0x55; 32];
    s1.set_session_key(sk);
    let _ = s1.start_realtime_recording(Some(960), NOW * 1000);
    let _ = s1.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 960, u32::MAX), NOW);
    for seq in 0..3u32 {
        let _ = s1.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW);
    }
    let _ = s1.stop_realtime_recording();
    let _ = s1.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 1);
    let _ = s1.enter_or_resume_realtime_stream_at(961, 0, NOW + 1);
    let f960 = s1.take_next_finalized().expect("switched away from paused 960");
    assert!(
        !f960.is_complete,
        "file switch after 18/82 [02] must keep 960 incomplete"
    );
    assert!(s1.is_file_paused_on_device(960));

    let _ = s1.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 961, u32::MAX), NOW + 2);
    let _ = s1.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 0), NOW + 2);
    let _ = s1.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 2);
    let _ = s1.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 962, u32::MAX), NOW + 2);
    let f961 = s1.take_next_finalized().expect("1A/07 switch from paused 961");
    assert!(
        !f961.is_complete,
        "1A/07 switch during paused quiet drain must stay incomplete"
    );
    assert!(s1.is_file_paused_on_device(961));

    let mut s2 = TransportSession::new();
    s2.set_session_key(sk);
    let _ = s2.start_realtime_recording(Some(970), NOW * 1000);
    let _ = s2.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 970, u32::MAX), NOW);
    for seq in 0..3u32 {
        let _ = s2.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW);
    }
    let _ = s2.stop_realtime_recording();
    let _ = s2.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 1);
    let _ = s2.poll_timers(2_000, NOW + 3);
    assert!(!s2.take_next_finalized().unwrap().is_complete);
    let _ = s2.begin_offline_pull(970, 60);
    let _ = s2.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 970, 3 * 166), NOW + 4);
    for seq in 0..3u32 {
        let _ = s2.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW + 4);
    }
    let _ = s2.ingest_ble_chunk(&rx_cmd(0x1A, 0x0A, &970u32.to_le_bytes()), NOW + 4);
    let offline_paused = s2.take_next_finalized().expect("offline pull of paused file");
    assert!(
        !offline_paused.is_complete,
        "offline pull of paused file must remain incomplete"
    );
    assert!(s2.is_file_paused_on_device(970));
    let _ = s2.start_realtime_recording(None, (NOW + 5) * 1000);
    let resumed = s2.ingest_ble_chunk(
        &catalog_1b0e_rx(&[OfflineFileEntry {
            file_id: 970,
            duration_ms: 60,
            end_time: Some(0),
        }]),
        NOW + 6,
    );
    assert!(resumed.outbound_tx_frames.contains(
        &koe_engine::commands::DeviceCommands::start_transport_audio_file(970, 3 * 166, 1)
    ));

    let dir = Sandbox::new("pr1-seal-after-pause");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let rsk = connect_runtime_bean(&mut rt, "conn-seal");
    let _ = rt.dispatch_json(r#"{"type":"device_start"}"#, NOW);
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(
        &catalog_1b0e_rx(&[OfflineFileEntry {
            file_id: 980,
            duration_ms: 0,
            end_time: Some(0),
        }]),
        NOW + 1,
    );
    rt.drain_outbound_ble_frames();
    rt.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &rsk, 980, u32::MAX), NOW + 1);
    rt.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 0), NOW + 1);
    rt.ingest_ble_chunk(&telemetry_rx(2), NOW + 1);
    rt.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x01]), NOW + 2);
    rt.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 1), NOW + 2);
    rt.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x00]), NOW + 3);
    rt.ingest_ble_chunk(&rx_cmd(0x1A, 0x0A, &980u32.to_le_bytes()), NOW + 3);
    let recs = rt.query_headers(RecordQuery::All);
    assert_eq!(recs.len(), 1);
}

#[test]
fn direct_1a07_switch_from_sealed_resumed_segment_and_into_paused_file_preserve_offsets() {
    let count_packets = |ogg: &[u8]| -> usize {
        let mut n = 0usize;
        koe_engine::ogg_opus::read_audio_packets(&mut std::io::Cursor::new(ogg), |_| {
            n += 1;
            Ok(true)
        })
        .unwrap();
        n
    };
    let sk = [0x61; 32];
    let mut s1 = TransportSession::new();
    s1.set_session_key(sk);

    let _ = s1.start_realtime_recording(Some(960), NOW * 1000);
    let _ = s1.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 960, u32::MAX), NOW);
    for seq in 0..3u32 {
        let _ = s1.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW);
    }
    let _ = s1.stop_realtime_recording();
    let _ = s1.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 1);
    let _ = s1.poll_timers(2_000, NOW + 3);
    let p1 = s1.take_next_finalized().expect("initial paused 960");
    assert!(!p1.is_complete && p1.base_slice_offset == 0);

    let _ = s1.enter_or_resume_realtime_stream_at(960, 3, NOW + 4);
    let _ = s1.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 960, u32::MAX), NOW + 4);
    for seq in 3..5u32 {
        let _ = s1.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW + 4);
    }
    let _ = s1.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x00]), NOW + 5);
    let _ = s1.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 961, u32::MAX), NOW + 5);
    let f960_suffix = s1
        .take_next_finalized()
        .expect("finalized sealed suffix for 960");
    assert!(f960_suffix.is_complete);
    assert_eq!(f960_suffix.entry.id, 960);
    assert_eq!(f960_suffix.base_slice_offset, 3);
    assert_eq!(count_packets(&f960_suffix.ogg_opus_bytes), 2);

    let mut s2 = TransportSession::new();
    s2.set_session_key(sk);
    let _ = s2.start_realtime_recording(Some(961), NOW * 1000);
    let _ = s2.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 961, u32::MAX), NOW);
    for seq in 0..3u32 {
        let _ = s2.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW);
    }
    let _ = s2.stop_realtime_recording();
    let _ = s2.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x02]), NOW + 1);
    let _ = s2.poll_timers(2_000, NOW + 3);
    let _ = s2.take_next_finalized().unwrap();

    let _ = s2.start_realtime_recording(Some(960), (NOW + 4) * 1000);
    let _ = s2.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 960, u32::MAX), NOW + 4);
    let _ = s2.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, 0), NOW + 4);
    let _ = s2.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 961, u32::MAX), NOW + 5);
    let _ = s2
        .take_next_finalized()
        .expect("finalized 960 on direct 1A/07 switch");
    for seq in 0..5u32 {
        let _ = s2.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW + 5);
    }
    let _ = s2.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x00]), NOW + 6);
    let _ = s2.poll_timers(2_000, NOW + 8);
    let f961 = s2.take_next_finalized().expect("finalized 961");
    assert_eq!(f961.entry.id, 961);
    assert_eq!(f961.base_slice_offset, 3);
    assert_eq!(count_packets(&f961.ogg_opus_bytes), 2);

    let mut s3 = TransportSession::new();
    s3.set_session_key(sk);
    let _ = s3.ingest_ble_chunk(&rx_cmd(0x18, 0x82, &[0x00]), NOW);
    let _ = s3.start_realtime_recording(None, (NOW + 1) * 1000);
    let _ = s3.ingest_ble_chunk(&wrapped_file_head_rx(CAT_CRYPTO, &sk, 962, u32::MAX), NOW + 1);
    for seq in 0..2u32 {
        let _ = s3.ingest_ble_chunk(&encrypted_slice_rx(CAT_CRYPTO, seq), NOW + 1);
    }
    let _ = s3.stop_realtime_recording();
    let _ = s3.poll_timers(2_000, NOW + 4);
    let f962 = s3.take_next_finalized().expect("finalized paused 962");
    assert!(
        !f962.is_complete,
        "stale idle 18/82 [00] must never seal a later stopped transfer"
    );
}
