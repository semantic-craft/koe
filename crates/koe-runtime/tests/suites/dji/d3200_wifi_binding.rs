#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use koe_client_services::recording_assets;
use koe_engine::commands::DeviceCommands;
use koe_engine::crypto::{AesCtrStreamDecrypt, DeviceCrypto, FILE_KEY_MAGIC};
use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
use koe_engine::hash::{sha256, sha256_hex};
use koe_engine::ogg_opus::OggOpus;
use koe_engine::protocol::binding::{
    parse_btsnoop_binding_credentials, verify_authenticate_binding_payload, BindingAuthError,
    BindingAuthState, BindingCredentials, BTSNOOP_MAGIC,
};
use koe_engine::protocol::wifi::{
    parse_wifi_file_request_hex, WifiSoftApEndpoint, WifiSyncOptions, D3200_WIFI_FINISH_TEXT,
    D3200_WIFI_UDP_KEEPALIVE_PAYLOAD,
};
use koe_engine::session::{CustodyReceipt, REAL_OPUS_20MS_440HZ_PACKET};
use koe_engine::transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES};
use koe_engine::wav::OpusWave;
use koe_runtime::{KoeRuntime, RecordQuery};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::crypto::ring::default_provider;
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, UdpSocket};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::Message;

const NOW: u64 = 1_800_000_000;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "koe-d3200-wifi-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn padded_opus_frame(packet: &[u8]) -> [u8; OPUS_FRAME_BYTES] {
    let mut frame = [0u8; OPUS_FRAME_BYTES];
    frame[..packet.len()].copy_from_slice(packet);
    frame
}

fn build_rx(status: u8, cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
    let total = u16::try_from(10 + payload.len()).unwrap();
    let mut frame = Vec::with_capacity(usize::from(total));
    frame.extend_from_slice(&RX_MAGIC);
    frame.push(status);
    frame.push(cmd_type);
    frame.push(cmd_id);
    frame.extend_from_slice(&total.to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(ProtocolFrame::checksum(&frame));
    frame
}

fn build_telemetry(fw: &[u8; 5]) -> Vec<u8> {
    let mut p = vec![1u8, 8, 0];
    p.extend_from_slice(fw);
    p.extend_from_slice(b"D3200WIFI0000001");
    p.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
    p.extend_from_slice(&(58u32 * 1024 * 1024).to_le_bytes());
    p.push(0);
    p.extend_from_slice(b"2.1.0");
    p.push(9);
    p.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
    build_rx(0x01, 0x01, 0x01, &p)
}

fn build_encrypted_head(
    file_id: u32,
    total_slices: u32,
    session_key: &[u8; 32],
    file_key: &[u8; 32],
    file_nonce: &[u8; 16],
    session_nonce: &[u8; 16],
) -> Vec<u8> {
    let mut plain_km = Vec::with_capacity(46);
    plain_km.extend_from_slice(FILE_KEY_MAGIC);
    plain_km.extend_from_slice(file_key);
    let enc_km = DeviceCrypto::aes_ctr_decrypt(&plain_km, session_key, session_nonce).unwrap();
    let mut payload = Vec::with_capacity(87);
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&(total_slices * SLICE_RECORD_BYTES as u32).to_le_bytes());
    payload.extend_from_slice(file_nonce);
    payload.extend_from_slice(&enc_km);
    payload.extend_from_slice(session_nonce);
    payload.push(0x00);
    build_rx(0x01, 0x1A, 0x07, &payload)
}

fn build_encrypted_slice_batch(
    start_seq: u32,
    end_seq: u32,
    plain_frame: &[u8; OPUS_FRAME_BYTES],
    marks: &[u32],
    encryptor: &AesCtrStreamDecrypt,
) -> Vec<u8> {
    let count = (end_seq - start_seq) as usize;
    let mut payload = Vec::with_capacity(count * SLICE_RECORD_BYTES);
    for seq in start_seq..end_seq {
        let mut encrypted = *plain_frame;
        encryptor.decrypt_contiguous_in_place(&mut encrypted, seq);
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(u8::from(marks.contains(&seq)));
        payload.extend_from_slice(&encrypted);
        payload.push(0x00);
    }
    build_rx(0x01, 0x1A, 0x08, &payload)
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 5);
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    }
    out.extend_from_slice(content);
    out
}

fn der_seq(parts: &[&[u8]]) -> Vec<u8> {
    let mut body = Vec::new();
    for p in parts {
        body.extend_from_slice(p);
    }
    der_tlv(0x30, &body)
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(0x00);
    body.extend_from_slice(bytes);
    der_tlv(0x03, &body)
}

struct EphemeralSelfSignedCert {
    cert_der: Vec<u8>,
    pkcs8_der: Vec<u8>,
    sha256_pin: [u8; 32],
}

fn generate_expired_self_signed_p256_cert(serial_byte: u8) -> EphemeralSelfSignedCert {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let keypair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let pubkey_bytes = keypair.public_key().as_ref();

    let version_v3 = der_tlv(0xA0, &der_tlv(0x02, &[0x02]));
    let serial = der_tlv(0x02, &[0x01, serial_byte]);
    let oid_ecdsa_sha256 = der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02]);
    let sig_alg = der_seq(&[&oid_ecdsa_sha256]);

    let oid_cn = der_tlv(0x06, &[0x55, 0x04, 0x03]);
    let cn_val = der_tlv(0x0C, b"D3200-SoftAP");
    let rdn = der_tlv(0x31, &der_seq(&[&oid_cn, &cn_val]));
    let name = der_seq(&[&rdn]);

    // Intentionally expired validity window mirroring real D3200 hardware certs.
    let not_before = der_tlv(0x17, b"200101000000Z");
    let not_after = der_tlv(0x17, b"210101000000Z");
    let validity = der_seq(&[&not_before, &not_after]);

    let oid_ec_pub = der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]);
    let oid_p256 = der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]);
    let spki_alg = der_seq(&[&oid_ec_pub, &oid_p256]);
    let spki = der_seq(&[&spki_alg, &der_bit_string(pubkey_bytes)]);

    let tbs = der_seq(&[
        &version_v3,
        &serial,
        &sig_alg,
        &name,
        &validity,
        &name,
        &spki,
    ]);
    let signature = keypair.sign(&rng, &tbs).unwrap();
    let cert_der = der_seq(&[&tbs, &sig_alg, &der_bit_string(signature.as_ref())]);
    let sha256_pin = sha256(&cert_der);
    EphemeralSelfSignedCert {
        cert_der,
        pkcs8_der: pkcs8.as_ref().to_vec(),
        sha256_pin,
    }
}

struct MockWifiServerConfig {
    cert: EphemeralSelfSignedCert,
    file_id: u32,
    total_slices: u32,
    plain_frame: [u8; OPUS_FRAME_BYTES],
    marks: Vec<u32>,
    session_key: [u8; 32],
    file_key: [u8; 32],
    file_nonce: [u8; 16],
    session_nonce: [u8; 16],
    drop_after_slices: Option<u32>,
    slices_per_ws_frame: u32,
    max_connections: usize,
}

struct MockWifiServerHandle {
    endpoint: WifiSoftApEndpoint,
    udp_port: u16,
    received_1a07: Arc<AtomicUsize>,
    received_finish: Arc<AtomicUsize>,
    udp_keepalives_received: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl Drop for MockWifiServerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

fn spawn_mock_d3200_wifi_server(cfg: MockWifiServerConfig) -> MockWifiServerHandle {
    let received_1a07 = Arc::new(AtomicUsize::new(0));
    let received_finish = Arc::new(AtomicUsize::new(0));
    let udp_keepalives_received = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    let r1 = Arc::clone(&received_1a07);
    let rf = Arc::clone(&received_finish);
    let uk = Arc::clone(&udp_keepalives_received);
    let stop_flag = Arc::clone(&stop);

    let (addr_tx, addr_rx) = std::sync::mpsc::channel::<(u16, u16)>();

    let join = thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let tls_cfg = ServerConfig::builder_with_provider(Arc::new(default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(cfg.cert.cert_der)],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cfg.cert.pkcs8_der)),
                )
                .unwrap();
            let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let tcp_port = listener.local_addr().unwrap().port();
            let udp_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let udp_port = udp_socket.local_addr().unwrap().port();
            addr_tx.send((tcp_port, udp_port)).unwrap();

            let udp_stop = Arc::clone(&stop_flag);
            let udp_counter = Arc::clone(&uk);
            let udp_task = tokio::spawn(async move {
                let mut buf = [0u8; 128];
                while !udp_stop.load(Ordering::Relaxed) {
                    match tokio::time::timeout(Duration::from_millis(20), udp_socket.recv(&mut buf))
                        .await
                    {
                        Ok(Ok(n)) if &buf[..n] == D3200_WIFI_UDP_KEEPALIVE_PAYLOAD => {
                            udp_counter.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                }
            });

            let encryptor = AesCtrStreamDecrypt::new(&cfg.file_key, &cfg.file_nonce).unwrap();
            let head_rx = build_encrypted_head(
                cfg.file_id,
                cfg.total_slices,
                &cfg.session_key,
                &cfg.file_key,
                &cfg.file_nonce,
                &cfg.session_nonce,
            );
            let done_rx = build_rx(0x01, 0x1A, 0x0A, &cfg.file_id.to_le_bytes());
            let step = cfg.slices_per_ws_frame.max(1);
            let mut prebuilt_frames: Vec<(u32, Vec<u8>)> = Vec::new();
            let mut seq = 0u32;
            while seq < cfg.total_slices {
                let end = (seq + step).min(cfg.total_slices);
                prebuilt_frames.push((
                    seq,
                    build_encrypted_slice_batch(seq, end, &cfg.plain_frame, &cfg.marks, &encryptor),
                ));
                seq = end;
            }

            let mut handled = 0usize;
            while handled < cfg.max_connections && !stop_flag.load(Ordering::Relaxed) {
                let Ok(Ok((tcp, _))) =
                    tokio::time::timeout(Duration::from_millis(50), listener.accept()).await
                else {
                    continue;
                };
                handled += 1;
                let _ = tcp.set_nodelay(true);
                let Ok(tls_stream) = acceptor.accept(tcp).await else {
                    continue;
                };
                let Ok(mut ws) = tokio_tungstenite::accept_async(tls_stream).await else {
                    continue;
                };

                let Some(Ok(Message::Text(req_text))) = ws.next().await else {
                    continue;
                };
                let Some((req_fid, already_transferred)) = parse_wifi_file_request_hex(&req_text)
                else {
                    continue;
                };
                if req_fid != cfg.file_id {
                    continue;
                }
                r1.fetch_add(1, Ordering::Relaxed);

                if ws.send(Message::Binary(head_rx.clone().into())).await.is_err() {
                    continue;
                }
                let start_slice = already_transferred / SLICE_RECORD_BYTES as u32;
                let stop_at = cfg.drop_after_slices.unwrap_or(cfg.total_slices);

                let mut dropped_early = false;
                if start_slice == 0 {
                    for (batch_start, frame) in &prebuilt_frames {
                        if *batch_start >= stop_at {
                            dropped_early = true;
                            break;
                        }
                        if *batch_start + step > stop_at && stop_at < cfg.total_slices {
                            let partial = build_encrypted_slice_batch(
                                *batch_start,
                                stop_at,
                                &cfg.plain_frame,
                                &cfg.marks,
                                &encryptor,
                            );
                            let _ = ws.send(Message::Binary(partial.into())).await;
                            dropped_early = true;
                            break;
                        }
                        if ws.send(Message::Binary(frame.clone().into())).await.is_err() {
                            dropped_early = true;
                            break;
                        }
                    }
                } else {
                    let mut cur = start_slice;
                    while cur < stop_at {
                        let end = (cur + step).min(stop_at);
                        let frame = build_encrypted_slice_batch(
                            cur,
                            end,
                            &cfg.plain_frame,
                            &cfg.marks,
                            &encryptor,
                        );
                        if ws.send(Message::Binary(frame.into())).await.is_err() {
                            dropped_early = true;
                            break;
                        }
                        cur = end;
                    }
                    if stop_at < cfg.total_slices {
                        dropped_early = true;
                    }
                }

                if dropped_early {
                    drop(ws);
                    continue;
                }

                let _ = ws.send(Message::Binary(done_rx.clone().into())).await;
                while let Ok(Some(Ok(msg))) =
                    tokio::time::timeout(Duration::from_millis(250), ws.next()).await
                {
                    if let Message::Text(t) = msg {
                        if t.as_str() == D3200_WIFI_FINISH_TEXT {
                            rf.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
            stop_flag.store(true, Ordering::SeqCst);
            let _ = udp_task.await;
        });
    });

    let (tcp_port, udp_port) = addr_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    MockWifiServerHandle {
        endpoint: WifiSoftApEndpoint {
            ip: [127, 0, 0, 1],
            port: tcp_port,
        },
        udp_port,
        received_1a07,
        received_finish,
        udp_keepalives_received,
        stop,
        join: Some(join),
    }
}

fn build_synthetic_btsnoop(records: &[(bool, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(BTSNOOP_MAGIC);
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&1002u32.to_be_bytes());
    for (idx, (is_rx, att_value)) in records.iter().enumerate() {
        let att_op = if *is_rx { 0x1Bu8 } else { 0x52u8 };
        let mut hci = Vec::with_capacity(12 + att_value.len());
        let l2cap_len = (3 + att_value.len()) as u16;
        let acl_len = 4 + l2cap_len;
        hci.push(0x02);
        hci.extend_from_slice(&0x0040u16.to_le_bytes());
        hci.extend_from_slice(&acl_len.to_le_bytes());
        hci.extend_from_slice(&l2cap_len.to_le_bytes());
        hci.extend_from_slice(&0x0004u16.to_le_bytes());
        hci.push(att_op);
        hci.extend_from_slice(&0x0012u16.to_le_bytes());
        hci.extend_from_slice(att_value);

        let len = hci.len() as u32;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&u32::from(*is_rx).to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&((idx as u64 + 1) * 1_000).to_be_bytes());
        out.extend_from_slice(&hci);
    }
    out
}

fn staged_part(root: &std::path::Path) -> std::path::PathBuf {
    fs::read_dir(root.join(".bean-pull-staging"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "part"))
        .expect("staged audio prefix")
}

fn handshake_ble_runtime(
    runtime: &mut KoeRuntime,
    connection_id: &str,
    firmware: &[u8; 5],
) -> ([u8; 32], Vec<Vec<u8>>) {
    let mut dev_priv = [0u8; 32];
    dev_priv[31] = 17;
    let dev_pub = DeviceCrypto::p256_public_key(&dev_priv).unwrap();

    runtime.dispatch_json(
        &serde_json::json!({
            "type": "device_event",
            "event": "connecting",
            "connectionId": connection_id,
            "deviceName": "soundcore Work"
        })
        .to_string(),
        NOW,
    );
    runtime.dispatch_json(
        &serde_json::json!({
            "type": "device_event",
            "event": "ready",
            "connectionId": connection_id,
            "deviceName": "soundcore Work"
        })
        .to_string(),
        NOW,
    );
    let init_tx = runtime.drain_outbound_ble_frames();
    let ecdh_tx = init_tx
        .iter()
        .find(|f| f.len() >= 74 && f[5] == 0x2E && f[6] == 0x01)
        .expect("ready must emit 2E/01 ECDH frame");
    let host_pub = &ecdh_tx[9..74];
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&dev_priv, host_pub).unwrap();
    let session_key: [u8; 32] = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32)
        .try_into()
        .unwrap();

    let mut ecdh_payload = Vec::with_capacity(97);
    ecdh_payload.extend_from_slice(&dev_pub);
    ecdh_payload.extend_from_slice(&shared);
    runtime.ingest_ble_chunk(&build_rx(0x01, 0x2E, 0x01, &ecdh_payload), NOW);
    let mut all_tx = init_tx;
    all_tx.extend(runtime.drain_outbound_ble_frames());

    runtime.ingest_ble_chunk(&build_telemetry(firmware), NOW);
    all_tx.extend(runtime.drain_outbound_ble_frames());
    (session_key, all_tx)
}

#[test]
fn wifi_wss_pinned_cert_full_transfer_stages_decrypts_verifies_custody_and_udp_keepalive() {
    let dir = Sandbox::new("e2e");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let cert = generate_expired_self_signed_p256_cert(0x11);
    let pin = cert.sha256_pin;

    let file_id = 1_792_377_669u32;
    let total_slices = 200u32;
    let plain_frame = padded_opus_frame(&REAL_OPUS_20MS_440HZ_PACKET);
    let marks = vec![10u32, 100, 195];
    let session_key = [0x42u8; 32];

    let server = spawn_mock_d3200_wifi_server(MockWifiServerConfig {
        cert,
        file_id,
        total_slices,
        plain_frame,
        marks: marks.clone(),
        session_key,
        file_key: [0x99u8; 32],
        file_nonce: [0x33u8; 16],
        session_nonce: [0x11u8; 16],
        drop_after_slices: None,
        slices_per_ws_frame: 25,
        max_connections: 1,
    });

    let mut opts = WifiSyncOptions::with_pinned_sha256(server.endpoint, pin);
    opts.udp_keepalive_port = server.udp_port;
    opts.udp_keepalive_interval_ms = 20;

    let receipt = runtime
        .sync_bean_file_over_wifi(&opts, file_id, Some(session_key), NOW)
        .expect("pinned-TLS WSS pull must succeed");
    assert_eq!(receipt.file_id, file_id);
    assert_eq!(receipt.received_slices, total_slices);
    assert_eq!(receipt.newly_downloaded_slices, total_slices);
    assert!(receipt.udp_keepalives_sent >= 1);
    assert_eq!(receipt.record_ids.len(), 1);
    assert_eq!(server.received_1a07.load(Ordering::Relaxed), 1);
    assert_eq!(server.received_finish.load(Ordering::Relaxed), 1);

    let deadline = Instant::now() + Duration::from_secs(1);
    while server.udp_keepalives_received.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        server.udp_keepalives_received.load(Ordering::Relaxed) >= 1,
        "mock D3200 UDP listener must receive soundcore-keep-alive-unicast"
    );

    let saved_id = &receipt.record_ids[0];
    let saved_opus = fs::read(recording_assets::opus_path(&dir.0, saved_id).unwrap()).unwrap();
    let expected_opus = OggOpus::mux_raw_frames(&plain_frame.repeat(total_slices as usize));
    assert_eq!(saved_opus, expected_opus);

    let verified = receipt
        .custody_receipt
        .expect("custody receipt must be issued after fsync");
    assert_eq!(verified.file_id(), file_id);
    assert_eq!(verified.sha256_hex(), sha256_hex(&expected_opus));
    assert_eq!(runtime.bean_custody_receipt(file_id), Some(verified.clone()));
    let del_frame = DeviceCommands::delete_file(&verified);
    assert_eq!(&del_frame[5..7], &[0x1A, 0x10]);

    let record = runtime.record(saved_id).unwrap();
    assert_eq!(record.aggregate.bookmarks, vec![200, 2_000, 3_900]);
    assert!(fs::read_dir(dir.0.join(".bean-pull-staging"))
        .unwrap()
        .next()
        .is_none());
}

#[test]
fn wifi_wss_mismatched_tls_cert_rejected_before_sending_1a07() {
    let dir = Sandbox::new("pin-reject");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let server_cert = generate_expired_self_signed_p256_cert(0x21);
    let wrong_cert = generate_expired_self_signed_p256_cert(0x22);
    assert_ne!(server_cert.sha256_pin, wrong_cert.sha256_pin);

    let server = spawn_mock_d3200_wifi_server(MockWifiServerConfig {
        cert: server_cert,
        file_id: 777,
        total_slices: 10,
        plain_frame: padded_opus_frame(&REAL_OPUS_20MS_440HZ_PACKET),
        marks: vec![],
        session_key: [0x42u8; 32],
        file_key: [0x99u8; 32],
        file_nonce: [0x33u8; 16],
        session_nonce: [0x11u8; 16],
        drop_after_slices: None,
        slices_per_ws_frame: 10,
        max_connections: 1,
    });

    let mut opts = WifiSyncOptions::with_pinned_sha256(server.endpoint, wrong_cert.sha256_pin);
    opts.udp_keepalive_port = server.udp_port;

    let err = runtime
        .sync_bean_file_over_wifi(&opts, 777, Some([0x42u8; 32]), NOW)
        .expect_err("mismatched TLS certificate must be rejected");
    assert!(
        err.to_ascii_lowercase().contains("pin") || err.to_ascii_lowercase().contains("tls"),
        "expected pin mismatch error, got: {err}"
    );
    assert_eq!(
        server.received_1a07.load(Ordering::Relaxed),
        0,
        "client must abort before sending 1A/07 when TLS pin does not match"
    );
    assert!(runtime.query_headers(RecordQuery::All).is_empty());
}

#[test]
fn wifi_wss_mid_transfer_drop_resumes_seamlessly_over_ble_part_with_zero_duplicates() {
    let dir = Sandbox::new("wifi-ble-resume");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    // Only an identified device may resume its Wi-Fi prefix over a new BLE link.
    handshake_ble_runtime(&mut runtime, "ble-before-wifi", b"04.92");
    let cert = generate_expired_self_signed_p256_cert(0x31);
    let pin = cert.sha256_pin;

    let file_id = 1_792_400_123u32;
    let total_slices = 500u32;
    let half_slices = 250u32;
    let plain_frame = padded_opus_frame(&REAL_OPUS_20MS_440HZ_PACKET);
    let marks = vec![50u32, 350];
    let wifi_session_key = [0x42u8; 32];
    let file_key = [0x88u8; 32];
    let file_nonce = [0x44u8; 16];
    let session_nonce = [0x12u8; 16];

    let server = spawn_mock_d3200_wifi_server(MockWifiServerConfig {
        cert,
        file_id,
        total_slices,
        plain_frame,
        marks: marks.clone(),
        session_key: wifi_session_key,
        file_key,
        file_nonce,
        session_nonce,
        drop_after_slices: Some(half_slices),
        slices_per_ws_frame: 50,
        max_connections: 1,
    });

    let mut opts = WifiSyncOptions::with_pinned_sha256(server.endpoint, pin);
    opts.udp_keepalive_port = server.udp_port;
    let err = runtime
        .sync_bean_file_over_wifi(&opts, file_id, Some(wifi_session_key), NOW)
        .expect_err("mid-transfer WSS drop must return error");
    assert!(
        err.contains("250") || err.contains("interrupted"),
        "unexpected error: {err}"
    );

    let part_path = staged_part(&dir.0);
    assert_eq!(
        fs::metadata(&part_path).unwrap().len(),
        u64::from(half_slices) * OPUS_FRAME_BYTES as u64,
        "durable .part prefix must hold exact 50% slices"
    );

    runtime.dispatch_json(
        r#"{"type":"device_event","event":"disconnected","connectionId":"ble-before-wifi"}"#,
        NOW,
    );
    let (ble_session_key, _) = handshake_ble_runtime(&mut runtime, "ble-resume-1", b"04.92");

    let mut cat_payload = Vec::new();
    cat_payload.extend_from_slice(&1u16.to_le_bytes());
    cat_payload.extend_from_slice(&file_id.to_le_bytes());
    cat_payload.extend_from_slice(&(file_id + 10).to_le_bytes());
    cat_payload.extend_from_slice(&(total_slices * 20).to_le_bytes());
    cat_payload.extend_from_slice(&0u32.to_le_bytes());
    cat_payload.extend_from_slice(&0u32.to_le_bytes());
    runtime.ingest_ble_chunk(&build_rx(0x01, 0x1B, 0x0E, &cat_payload), NOW + 1);
    let pull_frames = runtime.drain_outbound_ble_frames();
    let expected_resume_tx = DeviceCommands::start_transport_audio_file(
        file_id,
        half_slices * SLICE_RECORD_BYTES as u32,
        0,
    );
    assert!(
        pull_frames.contains(&expected_resume_tx),
        "BLE auto-pull must resume from exact 50% slice offset 250 * 166"
    );

    let ble_head = build_encrypted_head(
        file_id,
        total_slices,
        &ble_session_key,
        &file_key,
        &file_nonce,
        &session_nonce,
    );
    runtime.ingest_ble_chunk(&ble_head, NOW + 2);
    let encryptor = AesCtrStreamDecrypt::new(&file_key, &file_nonce).unwrap();
    for start in (half_slices..total_slices).step_by(50) {
        let end = (start + 50).min(total_slices);
        let batch = build_encrypted_slice_batch(start, end, &plain_frame, &marks, &encryptor);
        runtime.ingest_ble_chunk(&batch, NOW + 2);
    }
    runtime.ingest_ble_chunk(&build_rx(0x01, 0x1A, 0x0A, &file_id.to_le_bytes()), NOW + 3);

    let headers = runtime.query_headers(RecordQuery::All);
    assert_eq!(headers.len(), 1);
    let id = headers[0].id();
    let saved_opus = fs::read(recording_assets::opus_path(&dir.0, id).unwrap()).unwrap();
    let expected_opus = OggOpus::mux_raw_frames(&plain_frame.repeat(total_slices as usize));
    assert_eq!(
        saved_opus, expected_opus,
        "Wi-Fi 50% + BLE 50% resume must produce byte-identical Ogg Opus with zero duplicates"
    );
    let rec = runtime.record(id).unwrap();
    assert_eq!(rec.aggregate.bookmarks, vec![1_000, 7_000]);
    let receipt = runtime
        .bean_custody_receipt(file_id)
        .expect("verified custody receipt must be issued after BLE resume finish");
    assert_eq!(receipt.sha256_hex(), sha256_hex(&expected_opus));
}

#[test]
fn firmware_0368_binding_auth_btsnoop_extract_1a0e_fallback_and_rejection_guards() {
    let account = "0123456789abcdef0123456789abcdef01234567";
    let mut btsnoop_host_priv = [0u8; 32];
    btsnoop_host_priv[31] = 9;
    let mut btsnoop_dev_priv = [0u8; 32];
    btsnoop_dev_priv[31] = 19;
    let host_pub = DeviceCrypto::p256_public_key(&btsnoop_host_priv).unwrap();
    let dev_pub = DeviceCrypto::p256_public_key(&btsnoop_dev_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&btsnoop_dev_priv, &host_pub).unwrap();
    let binding_key: [u8; 32] = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32)
        .try_into()
        .unwrap();
    let expected_creds = BindingCredentials::new(account, binding_key).unwrap();

    let tx_0b87 = DeviceCommands::bind_key(account, NOW as u32, &host_pub).unwrap();
    let mut rx_0b88_payload = Vec::with_capacity(97);
    rx_0b88_payload.extend_from_slice(&dev_pub);
    rx_0b88_payload.extend_from_slice(&shared);
    let rx_0b88 = build_rx(0x01, 0x0B, 0x88, &rx_0b88_payload);
    let tx_0b8b_sample =
        DeviceCommands::authenticate_binding(&expected_creds, NOW as u32 + 5, [0x66; 16]).unwrap();
    let btsnoop = build_synthetic_btsnoop(&[
        (false, tx_0b87),
        (true, rx_0b88),
        (false, tx_0b8b_sample),
    ]);
    let extracted = parse_btsnoop_binding_credentials(&btsnoop)
        .unwrap()
        .expect("btsnoop parser must recover credentials");
    assert_eq!(extracted, expected_creds);

    let dir = Sandbox::new("0368-ok");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.set_bean_binding_credentials(Some(extracted.clone()));
    let (session_key, tx_after_tel) = handshake_ble_runtime(&mut runtime, "ble-0368", b"03.68");
    assert_eq!(runtime.bean_binding_auth_state(), BindingAuthState::Authenticating);
    assert!(tx_after_tel.iter().any(|f| f.get(5..7) == Some(&[0x0B, 0x03])));
    let auth_frame = tx_after_tel
        .iter()
        .find(|f| f.get(5..7) == Some(&[0x0B, 0x8B]))
        .expect("03.68 must emit 0B/8B authentication frame");
    let auth_payload = &auth_frame[9..auth_frame.len() - 1];
    assert_eq!(
        verify_authenticate_binding_payload(auth_payload, &extracted),
        Some(NOW as u32)
    );

    runtime.ingest_ble_chunk(&build_rx(0x01, 0x0B, 0x8B, &[0x00]), NOW + 1);
    assert_eq!(runtime.bean_binding_auth_state(), BindingAuthState::Authenticated);
    let tx_cat = runtime.drain_outbound_ble_frames();
    assert!(tx_cat.contains(&DeviceCommands::list_files_with_end_time(0)));

    runtime.ingest_ble_chunk(&build_rx(0x01, 0x1B, 0x0E, &[]), NOW + 2);
    let tx_fallback = runtime.drain_outbound_ble_frames();
    assert!(
        tx_fallback.contains(&DeviceCommands::list_files_legacy(0)),
        "empty 1B/0E on 03.68 must fall back to 1A/0E"
    );

    let file_id = NOW as u32 - 60;
    let total_slices = 20u32;
    let mut legacy_cat = Vec::new();
    legacy_cat.extend_from_slice(&1u16.to_le_bytes());
    legacy_cat.extend_from_slice(&file_id.to_le_bytes());
    legacy_cat.extend_from_slice(&(total_slices * 20).to_le_bytes());
    legacy_cat.extend_from_slice(&0u32.to_le_bytes());
    legacy_cat.extend_from_slice(&0u32.to_le_bytes());
    runtime.ingest_ble_chunk(&build_rx(0x01, 0x1A, 0x0E, &legacy_cat), NOW + 3);
    let pull_tx = runtime.drain_outbound_ble_frames();
    assert!(pull_tx.contains(&DeviceCommands::start_transport_audio_file(file_id, 0, 0)));

    let file_key = [0x61u8; 32];
    let file_nonce = [0x71u8; 16];
    let session_nonce = [0x81u8; 16];
    let plain_frame = padded_opus_frame(&REAL_OPUS_20MS_440HZ_PACKET);
    let enc = AesCtrStreamDecrypt::new(&file_key, &file_nonce).unwrap();
    runtime.ingest_ble_chunk(
        &build_encrypted_head(
            file_id,
            total_slices,
            &session_key,
            &file_key,
            &file_nonce,
            &session_nonce,
        ),
        NOW + 4,
    );
    runtime.ingest_ble_chunk(
        &build_encrypted_slice_batch(0, total_slices, &plain_frame, &[], &enc),
        NOW + 4,
    );
    runtime.ingest_ble_chunk(&build_rx(0x01, 0x1A, 0x0A, &file_id.to_le_bytes()), NOW + 5);
    assert_eq!(runtime.query_headers(RecordQuery::All).len(), 1);
    assert!(runtime.bean_custody_receipt(file_id).is_some());

    for (code, expected_err) in [
        (0xFFu8, BindingAuthError::Rejected),
        (0xFDu8, BindingAuthError::NoKeyOnDevice),
    ] {
        let dir_err = Sandbox::new("0368-err");
        let mut rt_err = KoeRuntime::open(&dir_err.0).unwrap();
        rt_err.set_bean_binding_credentials(Some(extracted.clone()));
        let _ = handshake_ble_runtime(&mut rt_err, "ble-0368-err", b"03.68");
        rt_err.ingest_ble_chunk(&build_rx(0x01, 0x0B, 0x8B, &[code]), NOW + 1);
        assert_eq!(
            rt_err.bean_binding_auth_state(),
            BindingAuthState::Failed(expected_err)
        );
        let detail = rt_err.snapshot(NOW + 1)["device"]["statusDetail"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            detail.contains("绑定密钥"),
            "expected actionable binding error in statusDetail, got: {detail}"
        );
        assert!(rt_err.drain_outbound_ble_frames().is_empty());
        rt_err.poll_timers(10_000, NOW + 11);
        rt_err.ingest_ble_chunk(&build_telemetry(b"03.68"), NOW + 12);
        assert!(
            rt_err.drain_outbound_ble_frames().is_empty(),
            "rejected/unbound 03.68 must never enter an infinite retry loop"
        );
    }
}

#[test]
fn firmware_0492_zero_regression_emits_zero_binding_and_zero_auto_wifi_frames() {
    let dir = Sandbox::new("0492-guard");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let creds = BindingCredentials::new(
        "0123456789abcdef0123456789abcdef01234567",
        [0x55u8; 32],
    )
    .unwrap();
    runtime.set_bean_binding_credentials(Some(creds));

    let (session_key, mut all_outbound) =
        handshake_ble_runtime(&mut runtime, "ble-0492", b"04.92");
    assert_eq!(runtime.bean_binding_auth_state(), BindingAuthState::NotRequired);

    // Advertise a 10-minute recording (> 300s Wi-Fi eligibility threshold) to prove
    // background BLE sync NEVER automatically triggers 1A/05 SoftAP open.
    let file_id = NOW as u32 - 600;
    let mut cat_payload = Vec::new();
    cat_payload.extend_from_slice(&1u16.to_le_bytes());
    cat_payload.extend_from_slice(&file_id.to_le_bytes());
    cat_payload.extend_from_slice(&(file_id + 600).to_le_bytes());
    cat_payload.extend_from_slice(&600_000u32.to_le_bytes());
    cat_payload.extend_from_slice(&0u32.to_le_bytes());
    cat_payload.extend_from_slice(&0u32.to_le_bytes());
    runtime.ingest_ble_chunk(&build_rx(0x01, 0x1B, 0x0E, &cat_payload), NOW + 1);
    all_outbound.extend(runtime.drain_outbound_ble_frames());
    runtime.poll_timers(5_000, NOW + 6);
    all_outbound.extend(runtime.drain_outbound_ble_frames());

    assert!(
        !all_outbound.iter().any(|f| f.len() >= 7 && f[5] == 0x0B),
        "04.92 must emit zero 0B/* binding commands"
    );
    assert!(
        !all_outbound
            .iter()
            .any(|f| f.len() >= 7 && f[5] == 0x1A && f[6] == 0x05),
        "background BLE sync must emit zero automatic 1A/05 Wi-Fi SoftAP commands"
    );
    assert!(
        all_outbound
            .iter()
            .any(|f| f.len() >= 7 && f[5] == 0x1A && f[6] == 0x07),
        "04.92 must continue pulling over BLE 1A/07"
    );
    let _ = session_key;
}

#[test]
#[ignore = "run in release mode with -- --ignored --nocapture"]
fn d3200_wifi_wss_throughput_benchmark() {
    const ROUNDS: usize = 5;
    const TOTAL_SLICES: u32 = 90_000;
    const WIRE_BYTES: f64 = (TOTAL_SLICES as f64) * (SLICE_RECORD_BYTES as f64);
    const BLE_BASELINE_MB_S: f64 = 0.03;

    let plain_frame = padded_opus_frame(&REAL_OPUS_20MS_440HZ_PACKET);
    let session_key = [0x42u8; 32];
    let file_key = [0x99u8; 32];
    let file_nonce = [0x33u8; 16];
    let session_nonce = [0x11u8; 16];
    let file_id = 1_792_900_001u32;

    let cert = generate_expired_self_signed_p256_cert(0x51);
    let pin = cert.sha256_pin;

    let server = spawn_mock_d3200_wifi_server(MockWifiServerConfig {
        cert,
        file_id,
        total_slices: TOTAL_SLICES,
        plain_frame,
        marks: vec![1_500, 45_000],
        session_key,
        file_key,
        file_nonce,
        session_nonce,
        drop_after_slices: None,
        slices_per_ws_frame: 128,
        max_connections: ROUNDS,
    });

    let mut round_ms = Vec::with_capacity(ROUNDS);
    let mut total_udp_sent = 0u64;
    let mut verified_opus_bytes = 0u64;
    let mut expected_sha: Option<String> = None;

    for round in 0..ROUNDS {
        let dir = Sandbox::new(&format!("bench-{round}"));
        let runtime = KoeRuntime::open(&dir.0).unwrap();
        let staging = runtime.bean_offline_staging().unwrap();
        let tls_cfg = koe_client_providers::D3200WifiTransferConfig {
            endpoint: server.endpoint,
            udp_keepalive_port: server.udp_port,
            udp_keepalive_interval: Duration::from_millis(20),
            tls_mode: koe_client_providers::D3200WifiTlsMode::PinnedSha256(pin),
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(30),
        };

        let start = Instant::now();
        let transfer = koe_client_providers::D3200WifiClient::pull_file_to_staging_blocking(
            &tls_cfg,
            file_id,
            Some(&session_key),
            staging.as_ref(),
        )
        .expect("benchmark Wi-Fi WSS transfer must succeed");
        assert_eq!(transfer.received_slices, TOTAL_SLICES);
        total_udp_sent += transfer.udp_keepalives_sent;

        let part_path = staged_part(&dir.0);
        let opus_path = dir.0.join(format!("bench-{round}.opus"));
        let mut reader = BufReader::with_capacity(64 * 1024, File::open(&part_path).unwrap());
        let out_file = File::create(&opus_path).unwrap();
        let mut writer = BufWriter::with_capacity(64 * 1024, out_file);
        let written =
            OpusWave::mux_raw_slice_range_to_ogg_writer(&mut reader, 0, TOTAL_SLICES, &mut writer)
                .unwrap();
        let out_file = writer.into_inner().unwrap();
        out_file.sync_all().unwrap();
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        round_ms.push(elapsed_ms);

        let opus_bytes = fs::read(&opus_path).unwrap();
        let digest = sha256_hex(&opus_bytes);
        let receipt = CustodyReceipt {
            file_id,
            byte_count: written as u32,
            sha256_hex: digest.clone(),
            fsynced_at_epoch_sec: NOW,
        }
        .verify()
        .expect("benchmark custody receipt must verify");
        assert_eq!(receipt.byte_count(), opus_bytes.len());
        verified_opus_bytes = written;
        if let Some(prev) = &expected_sha {
            assert_eq!(prev, &digest);
        } else {
            expected_sha = Some(digest);
        }
    }

    let deadline = Instant::now() + Duration::from_secs(1);
    while server.udp_keepalives_received.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    let udp_received = server.udp_keepalives_received.load(Ordering::Relaxed);

    let creds = BindingCredentials::new(
        "0123456789abcdef0123456789abcdef01234567",
        [0x5Au8; 32],
    )
    .unwrap();
    let mut auth_us = Vec::with_capacity(100);
    for i in 0..100u32 {
        let t0 = Instant::now();
        let frame = DeviceCommands::authenticate_binding(&creds, NOW as u32 + i, [0x22; 16]).unwrap();
        let payload = &frame[9..frame.len() - 1];
        assert_eq!(verify_authenticate_binding_payload(payload, &creds), Some(NOW as u32 + i));
        auth_us.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
    }
    auth_us.sort_by(|a, b| a.total_cmp(b));
    let auth_p50_us = auth_us[auth_us.len() / 2];
    let auth_p95_ms = auth_us[(auth_us.len() * 95) / 100] / 1000.0;

    round_ms.sort_by(|a, b| a.total_cmp(b));
    let p50_ms = round_ms[round_ms.len() / 2];
    let min_ms = round_ms[0];
    let max_ms = round_ms[round_ms.len() - 1];
    let wire_mb = WIRE_BYTES / (1024.0 * 1024.0);
    let throughput_mb_s = wire_mb / (p50_ms / 1000.0);
    let speedup_vs_ble = throughput_mb_s / BLE_BASELINE_MB_S;

    println!(
        "d3200_wifi_wss_throughput_benchmark: rounds={ROUNDS} slices={TOTAL_SLICES} wire_mb={wire_mb:.2} ogg_bytes={verified_opus_bytes} p50_ms={p50_ms:.2} min_ms={min_ms:.2} max_ms={max_ms:.2} throughput_mb_s={throughput_mb_s:.2} ble_baseline_mb_s={BLE_BASELINE_MB_S:.2} speedup_vs_ble={speedup_vs_ble:.1}x udp_sent={total_udp_sent} udp_received={udp_received} auth_0b8b_p50_us={auth_p50_us:.2} auth_0b8b_p95_ms={auth_p95_ms:.4} errors=0"
    );

    assert!(
        throughput_mb_s > 5.0,
        "WSS + decrypt + .part + Ogg pipeline throughput {throughput_mb_s:.2} MB/s must exceed 5.0 MB/s"
    );
    assert!(
        auth_p95_ms < 5.0,
        "0B/8B auth CPU p95 {auth_p95_ms:.4} ms must stay under 5.0 ms"
    );
    assert!(
        udp_received >= ROUNDS,
        "expected at least {ROUNDS} UDP keepalive datagrams received, got {udp_received}"
    );
}
