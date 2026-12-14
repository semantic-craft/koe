//! Pure-Rust D3200 Wi-Fi SoftAP control (`0x1A/0x05`, `0x1A/0x02`), pinned TLS
//! certificate fingerprint constants, UDP `32003` keepalive constants, and WebSocket
//! bulk transfer framing (`PROTOCOL.md` §6.4–§6.5).

use core::fmt;

use crate::commands::VerifiedCustodyReceipt;
use crate::crypto::{AesCtrStreamDecrypt, AudioFileSecretKey};
use crate::frame::{read_u16_le, read_u32_le, DecodedPacket, ProtocolFrame, TX_MAGIC};
use crate::transport::{
    OpenedFileHead, TransportSliceProcessor, UnpackedSliceBatch, UNFINISHED_FILE_SIZE,
};

/// Lowercase hex SHA-256 fingerprint of the D3200 SoftAP TLS certificate DER bytes.
pub const D3200_WIFI_CERT_SHA256_HEX: &str =
    "3f2667135cafff135614944392d6b3bc0e991b2ca55dbe9e469caca44d5a0125";

/// Pinned SHA-256 digest of the D3200 SoftAP self-signed DER certificate.
pub const D3200_WIFI_CERT_SHA256: [u8; 32] = [
    0x3f, 0x26, 0x67, 0x13, 0x5c, 0xaf, 0xff, 0x13, 0x56, 0x14, 0x94, 0x43, 0x92, 0xd6, 0xb3, 0xbc,
    0x0e, 0x99, 0x1b, 0x2c, 0xa5, 0x5d, 0xbe, 0x9e, 0x46, 0x9c, 0xac, 0xa4, 0x4d, 0x5a, 0x01, 0x25,
];

/// UDP port receiving D3200 SoftAP keepalive datagrams while a Wi-Fi session is active.
pub const D3200_WIFI_UDP_KEEPALIVE_PORT: u16 = 32003;

/// ASCII datagram payload sent every ~2 s to [`D3200_WIFI_UDP_KEEPALIVE_PORT`].
pub const D3200_WIFI_UDP_KEEPALIVE_PAYLOAD: &[u8] = b"soundcore-keep-alive-unicast";

/// Default UDP keepalive interval in milliseconds.
pub const D3200_WIFI_UDP_KEEPALIVE_INTERVAL_MS: u64 = 2_000;

/// Minimum recording duration in milliseconds (5 minutes) where SoftAP fast transfer pays off.
pub const WIFI_FAST_TRANSFER_MIN_DURATION_MS: u64 = 300_000;

/// Minimum wire transfer size in bytes (2 MiB) where SoftAP fast transfer pays off.
pub const WIFI_FAST_TRANSFER_MIN_WIRE_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum UTF-8 byte length for an IEEE 802.11 SoftAP SSID.
pub const D3200_WIFI_MAX_SSID_BYTES: usize = 32;

/// Maximum UTF-8 byte length for a WPA2 SoftAP passphrase.
pub const D3200_WIFI_MAX_PASSWORD_BYTES: usize = 63;

/// Text control message sent over WebSocket to terminate a Wi-Fi transfer session.
pub const D3200_WIFI_FINISH_TEXT: &str = "FINISH";

/// Text ping message sent over WebSocket for application-level liveness.
pub const D3200_WIFI_PING_TEXT: &str = "ping";

/// Validation and wire-parsing errors for D3200 Wi-Fi SoftAP commands and responses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiProtocolError {
    /// SoftAP SSID was empty.
    EmptySsid,
    /// SoftAP SSID exceeded [`D3200_WIFI_MAX_SSID_BYTES`].
    SsidTooLong(usize),
    /// SoftAP password was empty.
    EmptyPassword,
    /// SoftAP password exceeded [`D3200_WIFI_MAX_PASSWORD_BYTES`].
    PasswordTooLong(usize),
    /// Response buffer was shorter than required or malformed.
    InvalidResponseLength(usize),
    /// Frame header, command type/id, or checksum did not match `0x1A/0x05`.
    InvalidFrameHeader,
    /// Device rejected the `0x1A/0x05` open request (`status_byte & 0x0F != 1`).
    CommandRejected(u8),
    /// Parsed endpoint had an unusable zero IPv4 address or port `0`.
    InvalidEndpoint,
}

impl fmt::Display for WifiProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySsid => write!(f, "SoftAP SSID must not be empty"),
            Self::SsidTooLong(n) => {
                write!(
                    f,
                    "SoftAP SSID length {n} exceeds {D3200_WIFI_MAX_SSID_BYTES} bytes"
                )
            }
            Self::EmptyPassword => write!(f, "SoftAP password must not be empty"),
            Self::PasswordTooLong(n) => {
                write!(
                    f,
                    "SoftAP password length {n} exceeds {D3200_WIFI_MAX_PASSWORD_BYTES} bytes"
                )
            }
            Self::InvalidResponseLength(n) => {
                write!(f, "invalid Wi-Fi SoftAP response length: {n} bytes")
            }
            Self::InvalidFrameHeader => write!(f, "invalid 0x1A/0x05 Wi-Fi SoftAP RX frame"),
            Self::CommandRejected(status) => {
                write!(f, "device rejected Wi-Fi SoftAP open (status 0x{status:02X})")
            }
            Self::InvalidEndpoint => write!(f, "device returned zero Wi-Fi SoftAP IP or port"),
        }
    }
}

impl std::error::Error for WifiProtocolError {}

/// Parsed D3200 SoftAP WebSocket endpoint returned by `0x1A/0x05` (`PROTOCOL.md` §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WifiSoftApEndpoint {
    /// IPv4 octets in network display order (e.g. `[192, 168, 43, 1]`).
    pub ip: [u8; 4],
    /// TCP port hosting the D3200 WebSocket server (e.g. `443`).
    pub port: u16,
}

impl WifiSoftApEndpoint {
    /// Parses a full `0x1A/0x05` RX frame (`09 FF 00 00 <status> 1A 05 <len> <ip3..0> <port_le> <csum>`),
    /// checking `status & 0x0F == 1`, reversing the 4 IPv4 octets, and reading the little-endian port.
    pub fn parse_open_response(frame: &[u8]) -> Result<Self, WifiProtocolError> {
        if frame.len() < 15 {
            return Err(WifiProtocolError::InvalidResponseLength(frame.len()));
        }
        if !ProtocolFrame::is_rx_header(frame, 0) || frame[5] != 0x1A || frame[6] != 0x05 {
            return Err(WifiProtocolError::InvalidFrameHeader);
        }
        let declared_len = read_u16_le(frame, 7) as usize;
        if frame.len() >= 16 {
            if declared_len < 16 || declared_len > frame.len() {
                return Err(WifiProtocolError::InvalidResponseLength(frame.len()));
            }
            if !ProtocolFrame::verify_checksum(&frame[..declared_len]) {
                return Err(WifiProtocolError::InvalidFrameHeader);
            }
        }
        let status = frame[4];
        if (status & 0x0F) != 1 {
            return Err(WifiProtocolError::CommandRejected(status));
        }
        Self::parse_open_payload(&frame[9..15])
    }

    /// Parses a checksum-verified [`DecodedPacket`] for `0x1A/0x05`.
    pub fn parse_open_packet(packet: &DecodedPacket) -> Result<Self, WifiProtocolError> {
        if packet.cmd_type != 0x1A || packet.cmd_id != 0x05 {
            return Err(WifiProtocolError::InvalidFrameHeader);
        }
        if (packet.status_byte & 0x0F) != 1 {
            return Err(WifiProtocolError::CommandRejected(packet.status_byte));
        }
        Self::parse_open_payload(&packet.payload)
    }

    /// Parses the 6-byte `0x1A/0x05` payload (`ip3, ip2, ip1, ip0, port_lo, port_hi`).
    pub fn parse_open_payload(payload: &[u8]) -> Result<Self, WifiProtocolError> {
        if payload.len() < 6 {
            return Err(WifiProtocolError::InvalidResponseLength(payload.len()));
        }
        let ip = [payload[3], payload[2], payload[1], payload[0]];
        let port = read_u16_le(payload, 4);
        if ip == [0, 0, 0, 0] || port == 0 {
            return Err(WifiProtocolError::InvalidEndpoint);
        }
        Ok(Self { ip, port })
    }

    /// Formats the IPv4 address as dotted decimal (for example `"192.168.43.1"`).
    #[must_use]
    pub fn ipv4_string(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            self.ip[0], self.ip[1], self.ip[2], self.ip[3]
        )
    }

    /// Formats the TLS WebSocket URL (`wss://<ip>:<port>`).
    #[must_use]
    pub fn wss_url(&self) -> String {
        format!("wss://{}:{}", self.ipv4_string(), self.port)
    }

    /// Formats the plaintext WebSocket URL (`ws://<ip>:<port>`).
    #[must_use]
    pub fn ws_url(&self) -> String {
        format!("ws://{}:{}", self.ipv4_string(), self.port)
    }
}

/// Explicit opt-in configuration for pulling a D3200 recording over Wi-Fi SoftAP WebSocket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiSyncOptions {
    /// SoftAP IPv4 address and WebSocket port returned by `0x1A/0x05`.
    pub endpoint: WifiSoftApEndpoint,
    /// Destination UDP keepalive port (hardware default `32003`).
    pub udp_keepalive_port: u16,
    /// Interval in milliseconds between `soundcore-keep-alive-unicast` datagrams.
    pub udp_keepalive_interval_ms: u64,
    /// `Some(sha256)` enables pinned-TLS `wss://`; `None` uses explicit plaintext `ws://`.
    pub pinned_cert_sha256: Option<[u8; 32]>,
    /// Connect timeout in milliseconds.
    pub connect_timeout_ms: u64,
    /// Idle read timeout in milliseconds.
    pub idle_timeout_ms: u64,
}

impl WifiSyncOptions {
    /// Creates options pinned to [`D3200_WIFI_CERT_SHA256`] with default UDP port `32003`.
    #[must_use]
    pub const fn pinned(endpoint: WifiSoftApEndpoint) -> Self {
        Self {
            endpoint,
            udp_keepalive_port: D3200_WIFI_UDP_KEEPALIVE_PORT,
            udp_keepalive_interval_ms: D3200_WIFI_UDP_KEEPALIVE_INTERVAL_MS,
            pinned_cert_sha256: Some(D3200_WIFI_CERT_SHA256),
            connect_timeout_ms: 10_000,
            idle_timeout_ms: 15_000,
        }
    }

    /// Creates options pinned to an explicit 32-byte DER SHA-256 certificate digest.
    #[must_use]
    pub const fn with_pinned_sha256(endpoint: WifiSoftApEndpoint, sha256: [u8; 32]) -> Self {
        Self {
            pinned_cert_sha256: Some(sha256),
            ..Self::pinned(endpoint)
        }
    }

    /// Creates explicit plaintext `ws://` options.
    #[must_use]
    pub const fn plaintext(endpoint: WifiSoftApEndpoint) -> Self {
        Self {
            pinned_cert_sha256: None,
            ..Self::pinned(endpoint)
        }
    }
}

/// Durable completion receipt returned after committing a D3200 Wi-Fi SoftAP file transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiSyncReceipt {
    /// Originating D3200 hardware file identifier.
    pub file_id: u32,
    /// Expected wire transfer byte size reported by `0x1A/0x07`.
    pub expected_wire_bytes: u32,
    /// Total contiguous 160-byte Opus slices persisted into the workspace.
    pub received_slices: u32,
    /// Number of newly downloaded slices transferred over Wi-Fi in this session.
    pub newly_downloaded_slices: u32,
    /// Total WebSocket binary bytes received on the wire.
    pub wire_bytes_received: u64,
    /// Number of UDP `32003` keepalive datagrams transmitted during transfer.
    pub udp_keepalives_sent: u64,
    /// Workspace record identifier(s) created or updated for `file_id`.
    pub record_ids: Vec<String>,
    /// Verified disk `fsync` custody receipt authorizing later hardware reclamation, if issued.
    pub custody_receipt: Option<VerifiedCustodyReceipt>,
}

/// Decoded inbound message from a D3200 Wi-Fi WebSocket binary frame (`09 FF ...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiBulkFrame {
    /// `0x1A/0x07` file transfer head with optional unwrapped per-file AES key.
    FileHead(OpenedFileHead),
    /// `0x1A/0x08` or `0x1A/0x12` unpacked (and optionally decrypted) slice batch.
    Slices(UnpackedSliceBatch),
    /// `0x1A/0x0A` end-of-file transfer marker.
    TransferDone {
        /// Optional file identifier included in the `1A/0A` payload.
        file_id: Option<u32>,
    },
    /// Any other `09 FF` control packet.
    Other {
        /// Command group byte.
        cmd_type: u8,
        /// Sub-command identifier byte.
        cmd_id: u8,
    },
}

/// Returns `true` when a recording meets either the duration (`>= 5 min`) or wire-size
/// (`>= 2 MiB`) threshold where Wi-Fi SoftAP transfer outweighs hotspot setup latency.
#[must_use]
pub const fn wifi_fast_transfer_eligible(duration_ms: u64, wire_bytes: u64) -> bool {
    duration_ms >= WIFI_FAST_TRANSFER_MIN_DURATION_MS
        || wire_bytes >= WIFI_FAST_TRANSFER_MIN_WIRE_BYTES
}

/// Generates D3200 SoftAP credentials matching the stock SDK convention (`"WiFi-{ms}"`, `"{ms}"`).
#[must_use]
pub fn generate_softap_credentials(now_ms: u64) -> (String, String) {
    let ts = now_ms.to_string();
    (format!("WiFi-{ts}"), ts)
}

/// Validates and encodes the `0x1A/0x05` SoftAP open payload (`[ssid_len][ssid][pwd_len][pwd]`).
pub fn encode_open_wifi_softap_payload(
    ssid: &str,
    password: &str,
) -> Result<Vec<u8>, WifiProtocolError> {
    if ssid.is_empty() {
        return Err(WifiProtocolError::EmptySsid);
    }
    if ssid.len() > D3200_WIFI_MAX_SSID_BYTES {
        return Err(WifiProtocolError::SsidTooLong(ssid.len()));
    }
    if password.is_empty() {
        return Err(WifiProtocolError::EmptyPassword);
    }
    if password.len() > D3200_WIFI_MAX_PASSWORD_BYTES {
        return Err(WifiProtocolError::PasswordTooLong(password.len()));
    }
    let mut payload = Vec::with_capacity(2 + ssid.len() + password.len());
    payload.push(ssid.len() as u8);
    payload.extend_from_slice(ssid.as_bytes());
    payload.push(password.len() as u8);
    payload.extend_from_slice(password.as_bytes());
    Ok(payload)
}

/// Encodes the 18-byte `0x1A/0x07` Wi-Fi WebSocket file request (`PROTOCOL.md` §6.5):
/// `08 EE 00 00 00 1A 07 12 00 | already_transferred_le | file_id_le | 1B`.
#[must_use]
pub fn encode_wifi_file_request_bytes(file_id: u32, already_transferred: u32) -> [u8; 18] {
    let mut frame = [0u8; 18];
    frame[0..5].copy_from_slice(&TX_MAGIC);
    frame[5] = 0x1A;
    frame[6] = 0x07;
    frame[7] = 0x12;
    frame[8] = 0x00;
    frame[9..13].copy_from_slice(&already_transferred.to_le_bytes());
    frame[13..17].copy_from_slice(&file_id.to_le_bytes());
    // Stock WiFiWebSocketManager omits the additive checksum and appends literal 0x1B.
    frame[17] = 0x1B;
    frame
}

/// Encodes the `0x1A/0x07` Wi-Fi WebSocket file request as compact uppercase hex text.
#[must_use]
pub fn encode_wifi_file_request_hex(file_id: u32, already_transferred: u32) -> String {
    let bytes = encode_wifi_file_request_bytes(file_id, already_transferred);
    crate::prng::to_hex_upper(&bytes)
}

/// Parses a compact or whitespace-separated hex `0x1A/0x07` Wi-Fi WebSocket file request,
/// returning `(file_id, already_transferred)`.
#[must_use]
pub fn parse_wifi_file_request_hex(text: &str) -> Option<(u32, u32)> {
    let bytes = decode_hex_bytes(text)?;
    if bytes.len() < 18 || bytes[0..5] != TX_MAGIC || bytes[5] != 0x1A || bytes[6] != 0x07 {
        return None;
    }
    let already_transferred = read_u32_le(&bytes, 9);
    let file_id = read_u32_le(&bytes, 13);
    Some((file_id, already_transferred))
}

/// Encodes the `0x1A/0x0A` Wi-Fi WebSocket transfer-complete ACK as compact uppercase hex text.
#[must_use]
pub fn encode_wifi_transfer_complete_hex() -> String {
    let frame = ProtocolFrame::encode(0x1A, 0x0A, &[0x01]);
    crate::prng::to_hex_upper(&frame)
}

/// Parses a 64-character hexadecimal SHA-256 fingerprint (case-insensitive) into 32 bytes.
#[must_use]
pub fn parse_sha256_hex_bytes(hex: &str) -> Option<[u8; 32]> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return None;
    }
    let decoded = decode_hex_bytes(trimmed)?;
    decoded.try_into().ok()
}

/// Parses a single checksum-verified `09 FF` Wi-Fi WebSocket packet, reusing Koe's
/// `TransportSliceProcessor` header opener and 166-byte slice decryptor.
#[must_use]
pub fn parse_wifi_rx_packet(
    packet: &DecodedPacket,
    session_key: Option<&[u8]>,
    decryptor: Option<&AesCtrStreamDecrypt>,
    min_sequence: u32,
    require_contiguous: bool,
) -> WifiBulkFrame {
    match (packet.cmd_type, packet.cmd_id) {
        (0x1A | 0x1B, 0x07) => {
            if let Some(head) = TransportSliceProcessor::open_file_head(&packet.raw, session_key) {
                return WifiBulkFrame::FileHead(head);
            }
            if packet.raw.len() == 18 || packet.raw.len() == 19 {
                let file_id = read_u32_le(&packet.raw, 9);
                let file_size = read_u32_le(&packet.raw, 13);
                let error_code = if packet.raw.len() == 19 {
                    packet.raw[17]
                } else {
                    0
                };
                return WifiBulkFrame::FileHead(OpenedFileHead {
                    secret: AudioFileSecretKey {
                        file_id,
                        file_size,
                        nonce: [0u8; 16],
                        encrypted_file_key: Vec::new(),
                        session_nonce: [0u8; 16],
                        error_code,
                    },
                    unfinished: file_size == UNFINISHED_FILE_SIZE,
                    file_key: None,
                });
            }
            WifiBulkFrame::Other {
                cmd_type: packet.cmd_type,
                cmd_id: packet.cmd_id,
            }
        }
        (0x1A | 0x1B, 0x08 | 0x12) => WifiBulkFrame::Slices(
            TransportSliceProcessor::unpack_frame_from(
                &packet.raw,
                decryptor,
                min_sequence,
                require_contiguous,
            ),
        ),
        (0x1A | 0x1B, 0x0A) => WifiBulkFrame::TransferDone {
            file_id: (packet.payload.len() >= 4).then(|| read_u32_le(&packet.payload, 0)),
        },
        _ => WifiBulkFrame::Other {
            cmd_type: packet.cmd_type,
            cmd_id: packet.cmd_id,
        },
    }
}

pub(crate) fn decode_hex_bytes(text: &str) -> Option<Vec<u8>> {
    let mut nibbles = Vec::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_whitespace() || byte == b':' {
            continue;
        }
        let val = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return None,
        };
        nibbles.push(val);
    }
    if nibbles.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(nibbles.len() / 2);
    for pair in nibbles.as_chunks::<2>().0 {
        out.push((pair[0] << 4) | pair[1]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::DeviceCommands;
    use crate::crypto::{DeviceCrypto, FILE_KEY_MAGIC};
    use crate::frame::{FrameReassembler, RX_MAGIC};
    use crate::transport::OPUS_FRAME_BYTES;

    fn build_rx(status: u8, cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
        let total = (10 + payload.len()) as u16;
        let mut frame = Vec::with_capacity(total as usize);
        frame.extend_from_slice(&RX_MAGIC);
        frame.push(status);
        frame.push(cmd_type);
        frame.push(cmd_id);
        frame.extend_from_slice(&total.to_le_bytes());
        frame.extend_from_slice(payload);
        frame.push(ProtocolFrame::checksum(&frame));
        frame
    }

    #[test]
    fn cert_fingerprint_constant_matches_hex() {
        let parsed = parse_sha256_hex_bytes(D3200_WIFI_CERT_SHA256_HEX).unwrap();
        assert_eq!(parsed, D3200_WIFI_CERT_SHA256);
        assert_eq!(
            D3200_WIFI_UDP_KEEPALIVE_PAYLOAD,
            b"soundcore-keep-alive-unicast"
        );
        assert_eq!(D3200_WIFI_UDP_KEEPALIVE_PORT, 32003);
    }

    #[test]
    fn open_and_close_softap_frames_encode_and_validate_bounds() {
        let (ssid, pwd) = generate_softap_credentials(1_700_000_123_456);
        assert_eq!(ssid, "WiFi-1700000123456");
        assert_eq!(pwd, "1700000123456");

        let open = DeviceCommands::open_wifi_softap(&ssid, &pwd).unwrap();
        assert_eq!(open[5], 0x1A);
        assert_eq!(open[6], 0x05);
        assert!(ProtocolFrame::verify_checksum(&open));
        let payload = &open[9..open.len() - 1];
        assert_eq!(payload[0] as usize, ssid.len());
        assert_eq!(&payload[1..1 + ssid.len()], ssid.as_bytes());
        let pwd_off = 1 + ssid.len();
        assert_eq!(payload[pwd_off] as usize, pwd.len());
        assert_eq!(&payload[pwd_off + 1..], pwd.as_bytes());

        assert_eq!(
            DeviceCommands::open_wifi_softap("", "12345678"),
            Err(WifiProtocolError::EmptySsid)
        );
        assert_eq!(
            DeviceCommands::open_wifi_softap(&"a".repeat(33), "12345678"),
            Err(WifiProtocolError::SsidTooLong(33))
        );
        assert_eq!(
            DeviceCommands::open_wifi_softap("WiFi-1", ""),
            Err(WifiProtocolError::EmptyPassword)
        );
        assert_eq!(
            DeviceCommands::open_wifi_softap("WiFi-1", &"p".repeat(64)),
            Err(WifiProtocolError::PasswordTooLong(64))
        );

        let close = DeviceCommands::close_wifi_softap();
        assert_eq!(close.len(), 10);
        assert_eq!(close[5], 0x1A);
        assert_eq!(close[6], 0x02);
        assert!(ProtocolFrame::verify_checksum(&close));
    }

    #[test]
    fn parse_open_response_reverses_ipv4_reads_le_port_and_checks_status_nibble() {
        let payload = [1u8, 43, 168, 192, 0xBB, 0x01];
        let ok_frame = build_rx(0x11, 0x1A, 0x05, &payload);
        let ep = WifiSoftApEndpoint::parse_open_response(&ok_frame).unwrap();
        assert_eq!(ep.ip, [192, 168, 43, 1]);
        assert_eq!(ep.port, 443);
        assert_eq!(ep.ipv4_string(), "192.168.43.1");
        assert_eq!(ep.wss_url(), "wss://192.168.43.1:443");
        assert_eq!(ep.ws_url(), "ws://192.168.43.1:443");

        let pkt = DecodedPacket::from_bytes(&ok_frame);
        assert_eq!(WifiSoftApEndpoint::parse_open_packet(&pkt).unwrap(), ep);

        let rejected = build_rx(0x10, 0x1A, 0x05, &payload);
        assert_eq!(
            WifiSoftApEndpoint::parse_open_response(&rejected),
            Err(WifiProtocolError::CommandRejected(0x10))
        );

        let zero_port = build_rx(0x01, 0x1A, 0x05, &[1, 43, 168, 192, 0, 0]);
        assert_eq!(
            WifiSoftApEndpoint::parse_open_response(&zero_port),
            Err(WifiProtocolError::InvalidEndpoint)
        );
    }

    #[test]
    fn wifi_fast_transfer_threshold_matches_5min_or_2mib() {
        assert!(!wifi_fast_transfer_eligible(299_999, 2 * 1024 * 1024 - 1));
        assert!(wifi_fast_transfer_eligible(300_000, 0));
        assert!(wifi_fast_transfer_eligible(0, 2 * 1024 * 1024));
    }

    #[test]
    fn websocket_1a07_1a08_1a0a_helpers_roundtrip_and_decrypt() {
        let hex_req = encode_wifi_file_request_hex(1_792_377_669, 16_600);
        assert_eq!(hex_req.len(), 36);
        assert!(hex_req.starts_with("08EE0000001A071200"));
        assert!(hex_req.ends_with("1B"));
        assert_eq!(
            parse_wifi_file_request_hex(&hex_req),
            Some((1_792_377_669, 16_600))
        );

        let ack_hex = encode_wifi_transfer_complete_hex();
        let ack_bytes = decode_hex_bytes(&ack_hex).unwrap();
        assert_eq!(ack_bytes[5], 0x1A);
        assert_eq!(ack_bytes[6], 0x0A);
        assert_eq!(ack_bytes[9], 0x01);
        assert!(ProtocolFrame::verify_checksum(&ack_bytes));

        let session_key = [0x42u8; 32];
        let file_key = [0x99u8; 32];
        let file_nonce = [0x33u8; 16];
        let session_nonce = [0x11u8; 16];
        let mut plain_km = Vec::from(FILE_KEY_MAGIC.as_slice());
        plain_km.extend_from_slice(&file_key);
        let enc_km = DeviceCrypto::aes_ctr_decrypt(&plain_km, &session_key, &session_nonce).unwrap();

        let mut head_payload = Vec::new();
        head_payload.extend_from_slice(&42u32.to_le_bytes());
        head_payload.extend_from_slice(&166u32.to_le_bytes());
        head_payload.extend_from_slice(&file_nonce);
        head_payload.extend_from_slice(&enc_km);
        head_payload.extend_from_slice(&session_nonce);
        head_payload.push(0);
        let head_rx = build_rx(0x01, 0x1A, 0x07, &head_payload);

        let dec = AesCtrStreamDecrypt::new(&file_key, &file_nonce).unwrap();
        let opus_plain = [0x78u8; OPUS_FRAME_BYTES];
        let opus_enc = dec.decrypt_chunk(&opus_plain, 0);
        let mut slice_payload = Vec::new();
        slice_payload.extend_from_slice(&0u32.to_le_bytes());
        slice_payload.push(0x01);
        slice_payload.extend_from_slice(&opus_enc);
        slice_payload.push(0x00);
        let slice_rx = build_rx(0x01, 0x1A, 0x08, &slice_payload);
        let done_rx = build_rx(0x01, 0x1A, 0x0A, &42u32.to_le_bytes());

        let mut reassembler = FrameReassembler::new();
        let mut combined = head_rx;
        combined.extend_from_slice(&slice_rx);
        combined.extend_from_slice(&done_rx);
        let packets = reassembler.ingest(&combined);
        assert_eq!(packets.len(), 3);

        let WifiBulkFrame::FileHead(opened) =
            parse_wifi_rx_packet(&packets[0], Some(&session_key), None, 0, true)
        else {
            panic!("expected FileHead");
        };
        assert_eq!(opened.file_key, Some(file_key));
        let stream_dec =
            AesCtrStreamDecrypt::new(&opened.file_key.unwrap(), &opened.secret.nonce).unwrap();

        let WifiBulkFrame::Slices(batch) =
            parse_wifi_rx_packet(&packets[1], None, Some(&stream_dec), 0, true)
        else {
            panic!("expected Slices");
        };
        assert_eq!(batch.slice_count, 1);
        assert_eq!(batch.marked_sequences, vec![0]);
        assert_eq!(batch.opus_bytes, opus_plain);

        assert_eq!(
            parse_wifi_rx_packet(&packets[2], None, None, 1, true),
            WifiBulkFrame::TransferDone { file_id: Some(42) }
        );
    }
}
