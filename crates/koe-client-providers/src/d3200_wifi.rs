//! Pinned-TLS WebSocket (`wss://`) and UDP `32003` keepalive bulk transfer client
//! for the soundcore Work (D3200) Wi-Fi SoftAP fast-transfer channel (`PROTOCOL.md` §6.5).

use std::fmt;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use koe_engine::crypto::AesCtrStreamDecrypt;
use koe_engine::frame::FrameReassembler;
use koe_engine::hash::sha256;
use koe_engine::protocol::wifi::{
    encode_wifi_file_request_hex, encode_wifi_transfer_complete_hex, parse_wifi_rx_packet,
    WifiBulkFrame, WifiSoftApEndpoint, D3200_WIFI_CERT_SHA256, D3200_WIFI_FINISH_TEXT,
    D3200_WIFI_UDP_KEEPALIVE_INTERVAL_MS, D3200_WIFI_UDP_KEEPALIVE_PAYLOAD,
    D3200_WIFI_UDP_KEEPALIVE_PORT,
};
use koe_engine::session::{OfflinePullStaging, MAX_MARKS_PER_FILE};
use koe_engine::slice_marks::SliceMark;
use koe_engine::transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring::default_provider, CryptoProvider};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, Error as TlsError, OtherError, SignatureScheme};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use tokio::net::UdpSocket;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};

const MAX_WS_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const STAGING_BATCH_SLICES: usize = 400;
const STAGING_BATCH_BYTES: usize = STAGING_BATCH_SLICES * OPUS_FRAME_BYTES;

#[derive(Debug)]
struct PinMismatchError {
    expected_hex: String,
    actual_hex: String,
}

impl fmt::Display for PinMismatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "D3200 TLS certificate pin mismatch: expected {}, got {}",
            self.expected_hex, self.actual_hex
        )
    }
}

impl std::error::Error for PinMismatchError {}

/// TLS [`ServerCertVerifier`] accepting only an exact DER SHA-256 certificate pin while
/// verifying TLS 1.2/1.3 handshake signatures cryptographically against the pinned key.
///
/// The D3200 SoftAP presents an expired, IP-mismatched self-signed certificate; exact DER
/// pinning authenticates the device without disabling TLS verification globally.
#[derive(Debug)]
pub struct PinnedSha256CertVerifier {
    expected_sha256: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl PinnedSha256CertVerifier {
    /// Constructs a certificate verifier pinned to `expected_sha256`.
    #[must_use]
    pub fn new(expected_sha256: [u8; 32]) -> Self {
        Self {
            expected_sha256,
            provider: Arc::new(default_provider()),
        }
    }

    /// Constructs a certificate verifier pinned to the known D3200 SoftAP certificate digest.
    #[must_use]
    pub fn d3200_default() -> Self {
        Self::new(D3200_WIFI_CERT_SHA256)
    }
}

impl ServerCertVerifier for PinnedSha256CertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let actual = sha256(end_entity.as_ref());
        let mut diff = 0u8;
        for (&a, &b) in actual.iter().zip(self.expected_sha256.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return Err(TlsError::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(PinMismatchError {
                    expected_hex: format_sha256_lower(&self.expected_sha256),
                    actual_hex: format_sha256_lower(&actual),
                })),
            )));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn format_sha256_lower(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Builds a `rustls` [`ClientConfig`] pinned strictly to `expected_sha256`.
pub fn build_pinned_tls_client_config(
    expected_sha256: [u8; 32],
) -> Result<Arc<ClientConfig>, D3200WifiError> {
    let provider = Arc::new(default_provider());
    let verifier = Arc::new(PinnedSha256CertVerifier {
        expected_sha256,
        provider: Arc::clone(&provider),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| D3200WifiError::ConnectFailed(format!("TLS protocol setup failed: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// TLS verification mode for D3200 Wi-Fi WebSocket connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum D3200WifiTlsMode {
    /// Connect over `wss://` accepting only a server certificate matching this DER SHA-256 digest.
    PinnedSha256([u8; 32]),
    /// Connect over plaintext `ws://` (explicit opt-in fallback per `PROTOCOL.md` §6.5).
    PlaintextWs,
}

/// Connection, TLS pinning, and UDP keepalive parameters for a D3200 Wi-Fi file pull.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct D3200WifiTransferConfig {
    /// SoftAP IPv4 address and WebSocket TCP port returned by `0x1A/0x05`.
    pub endpoint: WifiSoftApEndpoint,
    /// Destination UDP keepalive port (hardware default `32003`).
    pub udp_keepalive_port: u16,
    /// Interval between UDP keepalive datagrams (hardware default `2_000 ms`).
    pub udp_keepalive_interval: Duration,
    /// TLS certificate pinning or plaintext WebSocket mode.
    pub tls_mode: D3200WifiTlsMode,
    /// Maximum duration allowed to establish the TCP + TLS + WebSocket connection.
    pub connect_timeout: Duration,
    /// Maximum idle wait between inbound WebSocket messages.
    pub idle_timeout: Duration,
}

impl D3200WifiTransferConfig {
    /// Creates a config pinned to the default D3200 certificate fingerprint and UDP port `32003`.
    #[must_use]
    pub const fn pinned(endpoint: WifiSoftApEndpoint) -> Self {
        Self::with_pinned_sha256(endpoint, D3200_WIFI_CERT_SHA256)
    }

    /// Creates a config pinned to an explicit 32-byte DER SHA-256 certificate fingerprint.
    #[must_use]
    pub const fn with_pinned_sha256(endpoint: WifiSoftApEndpoint, sha256: [u8; 32]) -> Self {
        Self {
            endpoint,
            udp_keepalive_port: D3200_WIFI_UDP_KEEPALIVE_PORT,
            udp_keepalive_interval: Duration::from_millis(D3200_WIFI_UDP_KEEPALIVE_INTERVAL_MS),
            tls_mode: D3200WifiTlsMode::PinnedSha256(sha256),
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(15),
        }
    }

    /// Creates an explicit plaintext `ws://` transfer configuration.
    #[must_use]
    pub const fn plaintext(endpoint: WifiSoftApEndpoint) -> Self {
        Self {
            endpoint,
            udp_keepalive_port: D3200_WIFI_UDP_KEEPALIVE_PORT,
            udp_keepalive_interval: Duration::from_millis(D3200_WIFI_UDP_KEEPALIVE_INTERVAL_MS),
            tls_mode: D3200WifiTlsMode::PlaintextWs,
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(15),
        }
    }
}

/// Summary receipt returned after streaming a D3200 file over Wi-Fi WebSocket into `.part` staging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct D3200WifiTransferResult {
    /// Transferred D3200 hardware file identifier.
    pub file_id: u32,
    /// Expected wire byte size reported by the `0x1A/0x07` file head.
    pub expected_wire_bytes: u32,
    /// Total contiguous 160-byte Opus slices persisted in `<file_id>.part` after completion.
    pub received_slices: u32,
    /// Number of new slices received during this Wi-Fi transfer session.
    pub newly_downloaded_slices: u32,
    /// Total wire frame bytes read from WebSocket binary messages.
    pub wire_bytes_received: u64,
    /// Sorted, deduplicated double-tap mark positions in milliseconds.
    pub marks_ms: Vec<u64>,
    /// Number of `soundcore-keep-alive-unicast` UDP datagrams sent during the transfer.
    pub udp_keepalives_sent: u64,
    /// Whether the server confirmed transfer completion (`0x1A/0x0A`) with full expected bytes.
    pub completed: bool,
}

/// Structured errors returned by [`D3200WifiClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum D3200WifiError {
    /// Server TLS certificate did not match the pinned DER SHA-256 fingerprint.
    TlsPinMismatch(String),
    /// TCP, TLS, or WebSocket handshake failed before transfer began.
    ConnectFailed(String),
    /// Device sent malformed frames or reported a non-zero transfer error code.
    ProtocolError(String),
    /// Encrypted file head arrived without a valid `session_key` capable of unwrapping the file key.
    DecryptionKeyMissing,
    /// Recording is still active on the device (`file_size == 0xFFFF_FFFF`).
    UnfinishedFile,
    /// Persisting decrypted slices to `.part` staging failed.
    StagingError(String),
    /// Connection dropped before all expected slices were received; `.part` retains the durable prefix.
    DisconnectedMidTransfer {
        /// Contiguous slices durably persisted in `<file_id>.part` before disconnect.
        received_slices: u32,
        /// Expected wire bytes announced by `0x1A/0x07`.
        expected_wire_bytes: u32,
        /// Underlying disconnect diagnostic detail.
        detail: String,
    },
    /// Connection or read timed out.
    Timeout(String),
}

impl fmt::Display for D3200WifiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TlsPinMismatch(detail) => write!(f, "Wi-Fi TLS pin rejected: {detail}"),
            Self::ConnectFailed(detail) => write!(f, "Wi-Fi WebSocket connect failed: {detail}"),
            Self::ProtocolError(detail) => write!(f, "Wi-Fi transfer protocol error: {detail}"),
            Self::DecryptionKeyMissing => {
                write!(f, "missing or invalid session key for encrypted D3200 file head")
            }
            Self::UnfinishedFile => write!(f, "D3200 file is still recording and cannot be pulled"),
            Self::StagingError(detail) => write!(f, "staging write failed: {detail}"),
            Self::DisconnectedMidTransfer {
                received_slices,
                expected_wire_bytes,
                detail,
            } => write!(
                f,
                "Wi-Fi transfer interrupted at {received_slices} slices (expected {expected_wire_bytes} wire bytes): {detail}"
            ),
            Self::Timeout(detail) => write!(f, "Wi-Fi transfer timed out: {detail}"),
        }
    }
}

impl std::error::Error for D3200WifiError {}

struct UdpKeepaliveGuard {
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
    sent_count: Arc<AtomicU64>,
}

impl UdpKeepaliveGuard {
    async fn start(
        target_ip: [u8; 4],
        target_port: u16,
        interval: Duration,
    ) -> Result<Self, D3200WifiError> {
        let bind_ip = if target_ip[0] == 127 {
            Ipv4Addr::LOCALHOST
        } else {
            Ipv4Addr::UNSPECIFIED
        };
        let socket = UdpSocket::bind(SocketAddrV4::new(bind_ip, 0))
            .await
            .map_err(|e| D3200WifiError::ConnectFailed(format!("UDP keepalive bind failed: {e}")))?;
        let dest = SocketAddrV4::new(Ipv4Addr::from(target_ip), target_port);
        let sent_count = Arc::new(AtomicU64::new(0));
        if socket
            .send_to(D3200_WIFI_UDP_KEEPALIVE_PAYLOAD, dest)
            .await
            .is_ok()
        {
            sent_count.fetch_add(1, Ordering::Relaxed);
        }
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let counter = Arc::clone(&sent_count);
        let effective_interval = interval.max(Duration::from_millis(5));
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(effective_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    _ = ticker.tick() => {
                        if socket.send_to(D3200_WIFI_UDP_KEEPALIVE_PAYLOAD, dest).await.is_ok() {
                            counter.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        });
        Ok(Self {
            shutdown_tx: Some(shutdown_tx),
            handle: Some(handle),
            sent_count,
        })
    }

    async fn stop(mut self) -> u64 {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
        self.sent_count.load(Ordering::Relaxed)
    }
}

impl Drop for UdpKeepaliveGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Stateless client driving opt-in D3200 Wi-Fi SoftAP bulk file transfers into `.part` staging.
pub struct D3200WifiClient;

impl D3200WifiClient {
    /// Streams and decrypts `file_id` from a D3200 SoftAP endpoint over pinned-TLS WebSocket
    /// with concurrent UDP `32003` keepalives directly into `staging` (`.part` + `.part.meta`).
    ///
    /// On mid-transfer disconnect, every decrypted contiguous slice received so far is flushed
    /// and checkpointed so BLE `.part` resume continues seamlessly from `received_slices * 166`.
    pub async fn pull_file_to_staging(
        config: &D3200WifiTransferConfig,
        file_id: u32,
        session_key: Option<&[u8; 32]>,
        staging: &dyn OfflinePullStaging,
    ) -> Result<D3200WifiTransferResult, D3200WifiError> {
        if file_id == 0 {
            return Err(D3200WifiError::ProtocolError("file_id must be non-zero".into()));
        }
        let existing = staging
            .load(file_id)
            .map_err(D3200WifiError::StagingError)?;
        let mut persisted_slices = existing.as_ref().map_or(0, |m| m.received_slices);
        let mut expected_wire_bytes = existing.as_ref().map_or(0, |m| m.expected_wire_bytes);
        let mut marks_ms = existing.map_or_else(Vec::new, |m| m.marks_ms);

        let (url, connector) = match config.tls_mode {
            D3200WifiTlsMode::PinnedSha256(pin) => {
                let tls_cfg = build_pinned_tls_client_config(pin)?;
                (config.endpoint.wss_url(), Connector::Rustls(tls_cfg))
            }
            D3200WifiTlsMode::PlaintextWs => (config.endpoint.ws_url(), Connector::Plain),
        };
        let ws_cfg = WebSocketConfig::default()
            .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_WS_MESSAGE_BYTES));

        let (mut ws, _response) = tokio::time::timeout(
            config.connect_timeout,
            connect_async_tls_with_config(url.as_str(), Some(ws_cfg), true, Some(connector)),
        )
        .await
        .map_err(|_| D3200WifiError::Timeout(format!("connect to {url} timed out")))?
        .map_err(classify_connect_error)?;

        let keepalive = UdpKeepaliveGuard::start(
            config.endpoint.ip,
            config.udp_keepalive_port,
            config.udp_keepalive_interval,
        )
        .await?;

        let already_transferred = persisted_slices.saturating_mul(SLICE_RECORD_BYTES as u32);
        let request_hex = encode_wifi_file_request_hex(file_id, already_transferred);
        ws.send(Message::Text(request_hex.into()))
            .await
            .map_err(|e| D3200WifiError::ConnectFailed(format!("failed to send 1A/07: {e}")))?;

        let mut reassembler = FrameReassembler::new();
        let mut decryptor: Option<AesCtrStreamDecrypt> = None;
        let mut head_received = false;
        let mut pending_opus = Vec::with_capacity(STAGING_BATCH_BYTES);
        let mut pending_slices = 0u32;
        let mut newly_downloaded_slices = 0u32;
        let mut wire_bytes_received = 0u64;

        let flush_pending = |pending_opus: &mut Vec<u8>,
                             pending_slices: &mut u32,
                             persisted_slices: &mut u32,
                             expected_wire_bytes: u32,
                             marks_ms: &[u64],
                             marks_changed: bool|
         -> Result<(), D3200WifiError> {
            if !pending_opus.is_empty() {
                let updated = staging
                    .append_slices(
                        file_id,
                        expected_wire_bytes,
                        pending_opus,
                        marks_ms,
                        marks_changed,
                    )
                    .map_err(D3200WifiError::StagingError)?;
                *persisted_slices = updated;
                pending_opus.clear();
                *pending_slices = 0;
            }
            Ok(())
        };

        let result: Result<bool, D3200WifiError> = loop {
            let next_msg = tokio::time::timeout(config.idle_timeout, ws.next()).await;
            let Some(item) = (match next_msg {
                Ok(item) => item,
                Err(_) => {
                    let _ = flush_pending(
                        &mut pending_opus,
                        &mut pending_slices,
                        &mut persisted_slices,
                        expected_wire_bytes,
                        &marks_ms,
                        false,
                    );
                    let _ = staging.flush_checkpoint(file_id, expected_wire_bytes, &marks_ms);
                    break Err(D3200WifiError::Timeout(
                        "timed out waiting for D3200 Wi-Fi slice data".into(),
                    ));
                }
            }) else {
                let _ = flush_pending(
                    &mut pending_opus,
                    &mut pending_slices,
                    &mut persisted_slices,
                    expected_wire_bytes,
                    &marks_ms,
                    false,
                );
                let _ = staging.flush_checkpoint(file_id, expected_wire_bytes, &marks_ms);
                break Err(D3200WifiError::DisconnectedMidTransfer {
                    received_slices: persisted_slices,
                    expected_wire_bytes,
                    detail: "WebSocket stream closed before 1A/0A completion".into(),
                });
            };

            let msg = match item {
                Ok(msg) => msg,
                Err(err) => {
                    let _ = flush_pending(
                        &mut pending_opus,
                        &mut pending_slices,
                        &mut persisted_slices,
                        expected_wire_bytes,
                        &marks_ms,
                        false,
                    );
                    let _ = staging.flush_checkpoint(file_id, expected_wire_bytes, &marks_ms);
                    break Err(D3200WifiError::DisconnectedMidTransfer {
                        received_slices: persisted_slices,
                        expected_wire_bytes,
                        detail: err.to_string(),
                    });
                }
            };

            match msg {
                Message::Binary(bytes) => {
                    wire_bytes_received = wire_bytes_received.saturating_add(bytes.len() as u64);
                    let packets = reassembler.ingest(&bytes);
                    let mut done = false;
                    let mut fatal_err: Option<D3200WifiError> = None;

                    for pkt in &packets {
                        let min_seq = persisted_slices.saturating_add(pending_slices);
                        match parse_wifi_rx_packet(
                            pkt,
                            session_key.map(|k| k.as_slice()),
                            decryptor.as_ref(),
                            min_seq,
                            true,
                        ) {
                            WifiBulkFrame::FileHead(head) => {
                                if head.unfinished {
                                    fatal_err = Some(D3200WifiError::UnfinishedFile);
                                    break;
                                }
                                if head.secret.error_code != 0 && head.secret.error_code != 0xFF {
                                    fatal_err = Some(D3200WifiError::ProtocolError(format!(
                                        "device reported file head error 0x{:02X}",
                                        head.secret.error_code
                                    )));
                                    break;
                                }
                                if head.secret.file_id != 0 && head.secret.file_id != file_id {
                                    fatal_err = Some(D3200WifiError::ProtocolError(format!(
                                        "file head mismatch: expected {file_id}, got {}",
                                        head.secret.file_id
                                    )));
                                    break;
                                }
                                if !head.secret.encrypted_file_key.is_empty() {
                                    let Some(file_key) = head.file_key else {
                                        fatal_err = Some(D3200WifiError::DecryptionKeyMissing);
                                        break;
                                    };
                                    decryptor =
                                        AesCtrStreamDecrypt::new(&file_key, &head.secret.nonce);
                                    if decryptor.is_none() {
                                        fatal_err = Some(D3200WifiError::DecryptionKeyMissing);
                                        break;
                                    }
                                } else {
                                    decryptor = None;
                                }
                                match staging.reconcile_head(file_id, head.secret.file_size) {
                                    Ok(meta) => {
                                        pending_opus.clear();
                                        pending_slices = 0;
                                        persisted_slices = meta.received_slices;
                                        expected_wire_bytes = meta.expected_wire_bytes;
                                        marks_ms = meta.marks_ms;
                                        head_received = true;
                                    }
                                    Err(err) => {
                                        fatal_err = Some(D3200WifiError::StagingError(err));
                                        break;
                                    }
                                }
                            }
                            WifiBulkFrame::Slices(batch) => {
                                if !head_received {
                                    fatal_err = Some(D3200WifiError::ProtocolError(
                                        "received 1A/08 slices before 1A/07 file head".into(),
                                    ));
                                    break;
                                }
                                if batch.slice_count == 0 {
                                    continue;
                                }
                                let mut marks_changed = false;
                                for seq in batch.marked_sequences {
                                    let ms = SliceMark::position_ms(seq);
                                    if marks_ms.len() < MAX_MARKS_PER_FILE && !marks_ms.contains(&ms)
                                    {
                                        marks_ms.push(ms);
                                        marks_changed = true;
                                    }
                                }
                                if marks_changed {
                                    marks_ms.sort_unstable();
                                }
                                pending_opus.extend_from_slice(&batch.opus_bytes);
                                let added = u32::try_from(batch.slice_count).unwrap_or(u32::MAX);
                                pending_slices = pending_slices.saturating_add(added);
                                newly_downloaded_slices =
                                    newly_downloaded_slices.saturating_add(added);
                                if marks_changed || pending_opus.len() >= STAGING_BATCH_BYTES {
                                    if let Err(err) = flush_pending(
                                        &mut pending_opus,
                                        &mut pending_slices,
                                        &mut persisted_slices,
                                        expected_wire_bytes,
                                        &marks_ms,
                                        marks_changed,
                                    ) {
                                        fatal_err = Some(err);
                                        break;
                                    }
                                }
                            }
                            WifiBulkFrame::TransferDone { .. } => {
                                if let Err(err) = flush_pending(
                                    &mut pending_opus,
                                    &mut pending_slices,
                                    &mut persisted_slices,
                                    expected_wire_bytes,
                                    &marks_ms,
                                    false,
                                ) {
                                    fatal_err = Some(err);
                                    break;
                                }
                                if let Err(err) = staging.flush_checkpoint(
                                    file_id,
                                    expected_wire_bytes,
                                    &marks_ms,
                                ) {
                                    fatal_err = Some(D3200WifiError::StagingError(err));
                                    break;
                                }
                                let received_wire =
                                    persisted_slices.saturating_mul(SLICE_RECORD_BYTES as u32);
                                if expected_wire_bytes > 0 && received_wire < expected_wire_bytes {
                                    fatal_err = Some(D3200WifiError::DisconnectedMidTransfer {
                                        received_slices: persisted_slices,
                                        expected_wire_bytes,
                                        detail: format!(
                                            "1A/0A arrived early with {received_wire}/{expected_wire_bytes} wire bytes"
                                        ),
                                    });
                                    break;
                                }
                                done = true;
                                break;
                            }
                            WifiBulkFrame::Other { .. } => {}
                        }
                    }

                    if let Some(err) = fatal_err {
                        let _ = flush_pending(
                            &mut pending_opus,
                            &mut pending_slices,
                            &mut persisted_slices,
                            expected_wire_bytes,
                            &marks_ms,
                            false,
                        );
                        let _ = staging.flush_checkpoint(file_id, expected_wire_bytes, &marks_ms);
                        break Err(err);
                    }
                    if done {
                        let _ = ws
                            .send(Message::Text(encode_wifi_transfer_complete_hex().into()))
                            .await;
                        let _ = ws.send(Message::Text(D3200_WIFI_FINISH_TEXT.into())).await;
                        let _ = ws.close(None).await;
                        break Ok(true);
                    }
                }
                Message::Ping(payload) => {
                    let _ = ws.send(Message::Pong(payload)).await;
                }
                Message::Close(frame) => {
                    let _ = flush_pending(
                        &mut pending_opus,
                        &mut pending_slices,
                        &mut persisted_slices,
                        expected_wire_bytes,
                        &marks_ms,
                        false,
                    );
                    let _ = staging.flush_checkpoint(file_id, expected_wire_bytes, &marks_ms);
                    let detail = frame
                        .map(|c| format!("server closed WebSocket ({}: {})", c.code, c.reason))
                        .unwrap_or_else(|| "server closed WebSocket before 1A/0A".into());
                    break Err(D3200WifiError::DisconnectedMidTransfer {
                        received_slices: persisted_slices,
                        expected_wire_bytes,
                        detail,
                    });
                }
                Message::Text(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        };

        let udp_keepalives_sent = keepalive.stop().await;
        let completed = result?;
        Ok(D3200WifiTransferResult {
            file_id,
            expected_wire_bytes,
            received_slices: persisted_slices,
            newly_downloaded_slices,
            wire_bytes_received,
            marks_ms,
            udp_keepalives_sent,
            completed,
        })
    }

    /// Blocking wrapper around [`Self::pull_file_to_staging`] safe to call both outside and
    /// inside an existing Tokio runtime without panicking or deadlocking the caller's executor.
    pub fn pull_file_to_staging_blocking(
        config: &D3200WifiTransferConfig,
        file_id: u32,
        session_key: Option<&[u8; 32]>,
        staging: &dyn OfflinePullStaging,
    ) -> Result<D3200WifiTransferResult, D3200WifiError> {
        let run_local = || -> Result<D3200WifiTransferResult, D3200WifiError> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| {
                    D3200WifiError::ConnectFailed(format!("failed to create Tokio runtime: {e}"))
                })?;
            rt.block_on(Self::pull_file_to_staging(
                config,
                file_id,
                session_key,
                staging,
            ))
        };

        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                scope
                    .spawn(run_local)
                    .join()
                    .map_err(|_| D3200WifiError::ConnectFailed("Wi-Fi worker thread panicked".into()))?
            })
        } else {
            run_local()
        }
    }
}

fn classify_connect_error(err: tokio_tungstenite::tungstenite::Error) -> D3200WifiError {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("pinmismatch")
        || lower.contains("pin mismatch")
        || lower.contains("invalid peer certificate")
        || lower.contains("invalid certificate")
        || lower.contains("bad certificate")
        || lower.contains("certificate")
    {
        D3200WifiError::TlsPinMismatch(msg)
    } else {
        D3200WifiError::ConnectFailed(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls_pki_types::ServerName;
    use std::convert::TryFrom;

    #[test]
    fn pinned_cert_verifier_accepts_exact_match_and_rejects_mismatch() {
        let cert_a = CertificateDer::from(vec![0x30u8, 0x82, 0x01, 0x0A, 0xDE, 0xAD, 0xBE, 0xEF]);
        let cert_b = CertificateDer::from(vec![0x30u8, 0x82, 0x01, 0x0A, 0xCA, 0xFE, 0xBA, 0xBE]);
        let pin_a = sha256(cert_a.as_ref());
        let verifier = PinnedSha256CertVerifier::new(pin_a);
        let server_name = ServerName::try_from("127.0.0.1").unwrap();
        let now = UnixTime::since_unix_epoch(Duration::from_secs(1_800_000_000));

        assert!(verifier
            .verify_server_cert(&cert_a, &[], &server_name, &[], now)
            .is_ok());

        let err = verifier
            .verify_server_cert(&cert_b, &[], &server_name, &[], now)
            .expect_err("mismatched certificate must be rejected");
        assert!(
            err.to_string().contains("PinMismatchError"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn build_pinned_tls_client_config_succeeds_without_global_provider() {
        let cfg = build_pinned_tls_client_config(D3200_WIFI_CERT_SHA256)
            .expect("pinned rustls ClientConfig must build");
        assert!(cfg.alpn_protocols.is_empty());
    }
}
