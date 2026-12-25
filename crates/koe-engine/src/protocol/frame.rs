//! Binary framing and packet reassembly for the soundcore Work / D3200 recorder.
//!
//! Matches `lib/protocol/frame.dart` and `PROTOCOL.md` section 4:
//! - TX frame layout: `08 EE 00 00 00 | cmd_type | cmd_id | len_lo | len_hi | payload | checksum`
//! - RX frame layout: `09 FF 00 00 | status | cmd_type | cmd_id | len_lo | len_hi | payload | checksum`
//!
//! # Examples
//!
//! ```
//! use koe_engine::frame::ProtocolFrame;
//!
//! let tx = ProtocolFrame::encode(0x18, 0x82, &[0x01]);
//! assert_eq!(tx[0..2], [0x08, 0xEE]);
//! assert!(ProtocolFrame::verify_checksum(&tx));
//! ```

/// Magic prefix for outbound commands sent from the host to the D3200 device.
pub const TX_MAGIC: [u8; 5] = [0x08, 0xEE, 0x00, 0x00, 0x00];

/// Magic prefix for inbound packets received from the D3200 device.
pub const RX_MAGIC: [u8; 4] = [0x09, 0xFF, 0x00, 0x00];

/// Upper bound on buffered bytes retained by `FrameReassembler` between chunks.
pub const MAX_REASSEMBLER_BUFFER_BYTES: usize = 128 * 1024;

/// Stateless framing encoder, checksum verifier, and streaming RX reassembler.
#[derive(Debug, Clone, Copy)]
pub struct ProtocolFrame;

impl ProtocolFrame {
    /// Encodes a host-to-device command frame with trailing 8-bit additive checksum.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::frame::ProtocolFrame;
    ///
    /// let frame = ProtocolFrame::encode(0x01, 0x01, &[]);
    /// assert_eq!(frame.len(), 10);
    /// assert!(ProtocolFrame::verify_checksum(&frame));
    /// ```
    #[inline]
    #[must_use]
    pub fn encode(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        Self::encode_into(cmd_type, cmd_id, payload, &mut out);
        out
    }

    /// Encodes a host-to-device command frame directly into `out`, reusing its allocation.
    #[inline]
    pub fn encode_into(cmd_type: u8, cmd_id: u8, payload: &[u8], out: &mut Vec<u8>) {
        out.clear();
        let body_len = 5 + 2 + 2 + payload.len() + 1;
        out.reserve(body_len);
        out.extend_from_slice(&TX_MAGIC);
        out.push(cmd_type);
        out.push(cmd_id);
        out.push((body_len & 0xFF) as u8);
        out.push(((body_len >> 8) & 0xFF) as u8);
        out.extend_from_slice(payload);
        let csum = Self::checksum(out);
        out.push(csum);
    }

    /// Computes the 8-bit wrapping sum over `data`.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::frame::ProtocolFrame;
    ///
    /// assert_eq!(ProtocolFrame::checksum(&[0x10, 0x20, 0xD5]), 0x05);
    /// ```
    #[inline(always)]
    #[must_use]
    pub fn checksum(data: &[u8]) -> u8 {
        data.iter().copied().fold(0u8, u8::wrapping_add)
    }

    /// Verifies that `packet` has at least 2 bytes and its final byte matches
    /// the additive checksum of the preceding slice without allocating.
    #[inline(always)]
    #[must_use]
    pub fn verify_checksum(packet: &[u8]) -> bool {
        if packet.len() < 2 {
            return false;
        }
        let last_idx = packet.len() - 1;
        Self::checksum(&packet[..last_idx]) == packet[last_idx]
    }

    /// Checks whether `data[offset..]` starts with the 4-byte `RX_MAGIC` header.
    #[inline(always)]
    #[must_use]
    pub fn is_rx_header(data: &[u8], offset: usize) -> bool {
        data.len() >= offset.saturating_add(4) && data[offset..offset + 4] == RX_MAGIC
    }

    /// Scans `buffer` for complete RX packets, removes consumed bytes from the front
    /// of `buffer`, and returns all checksum-verified packets in arrival order.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::frame::ProtocolFrame;
    ///
    /// let body = [0x09u8, 0xFF, 0x00, 0x00, 0x01, 0x01, 0x01, 0x0A, 0x00];
    /// let csum = ProtocolFrame::checksum(&body);
    /// let mut buf = vec![0xAA];
    /// buf.extend_from_slice(&body);
    /// buf.push(csum);
    ///
    /// let packets = ProtocolFrame::process_buffer(&mut buf);
    /// assert_eq!(packets.len(), 1);
    /// assert!(packets[0].is_success());
    /// assert!(buf.is_empty());
    /// ```
    #[inline]
    pub fn process_buffer(buffer: &mut Vec<u8>) -> Vec<DecodedPacket> {
        let cap = if buffer.len() >= 10 {
            (buffer.len() / 32).min(1024)
        } else {
            0
        };
        let mut results = Vec::with_capacity(cap);
        Self::process_buffer_with(buffer, |slice| {
            results.push(DecodedPacket::from_bytes(slice));
        });
        results
    }

    /// Scans `buffer` for complete RX packets, invokes `on_packet` with each verified
    /// packet slice without allocating per-packet buffers, and drains consumed bytes.
    #[inline]
    pub fn process_buffer_with(buffer: &mut Vec<u8>, mut on_packet: impl FnMut(&[u8])) {
        let mut i = 0usize;
        while i + RX_MAGIC.len() <= buffer.len() {
            let search = &buffer[i..=buffer.len() - RX_MAGIC.len()];
            let mut offset = 0usize;
            let mut found = None;
            while let Some(rel) = search[offset..].iter().position(|&b| b == RX_MAGIC[0]) {
                let candidate = i + offset + rel;
                if Self::is_rx_header(buffer, candidate) {
                    found = Some(candidate);
                    break;
                }
                offset += rel + 1;
            }
            let Some(header_pos) = found else {
                i = buffer.len().saturating_sub(RX_MAGIC.len() - 1);
                break;
            };
            i = header_pos;
            if i + 10 > buffer.len() {
                break;
            }
            let total_len = read_u16_le(buffer, i + 7) as usize;
            if total_len < 10 {
                i += 1;
                continue;
            }
            if i + total_len > buffer.len() {
                break;
            }
            let slice = &buffer[i..i + total_len];
            if Self::verify_checksum(slice) {
                on_packet(slice);
            }
            i += total_len;
        }
        if i > 0 && i <= buffer.len() {
            buffer.drain(0..i);
        }
    }
}

/// Stateful streaming RX frame reassembler for arbitrary BLE and Wi-Fi byte chunks.
///
/// # Examples
///
/// ```
/// use koe_engine::frame::{FrameReassembler, ProtocolFrame};
///
/// let body = [0x09u8, 0xFF, 0x00, 0x00, 0x01, 0x01, 0x01, 0x0A, 0x00];
/// let csum = ProtocolFrame::checksum(&body);
/// let mut pkt = vec![0xDE, 0xAD];
/// pkt.extend_from_slice(&body);
/// pkt.push(csum);
///
/// let mut reassembler = FrameReassembler::new();
/// assert!(reassembler.ingest(&pkt[..6]).is_empty());
/// let decoded = reassembler.ingest(&pkt[6..]);
/// assert_eq!(decoded.len(), 1);
/// assert_eq!(decoded[0].cmd_type, 0x01);
/// assert_eq!(decoded[0].cmd_id, 0x01);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrameReassembler {
    buffer: Vec<u8>,
}

impl FrameReassembler {
    /// Creates an empty reassembler.
    #[must_use]
    pub const fn new() -> Self {
        Self { buffer: Vec::new() }
    }

    /// Appends `chunk` to the internal stream buffer, extracts all complete
    /// checksum-verified `09 FF 00 00` packets in arrival order, and compacts
    /// consumed prefix bytes.
    pub fn ingest(&mut self, chunk: &[u8]) -> Vec<DecodedPacket> {
        if chunk.is_empty() {
            let packets = ProtocolFrame::process_buffer(&mut self.buffer);
            self.enforce_buffer_cap();
            return packets;
        }
        let mut packets = Vec::new();
        for piece in chunk.chunks(MAX_REASSEMBLER_BUFFER_BYTES) {
            self.buffer.extend_from_slice(piece);
            packets.extend(ProtocolFrame::process_buffer(&mut self.buffer));
            self.enforce_buffer_cap();
        }
        packets
    }

    fn enforce_buffer_cap(&mut self) {
        if self.buffer.len() > MAX_REASSEMBLER_BUFFER_BYTES {
            let keep_from = self.buffer.len() - (RX_MAGIC.len() - 1);
            self.buffer.drain(0..keep_from);
        }
    }

    /// Returns the number of unconsumed partial bytes currently buffered.
    #[must_use]
    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    /// Clears any partial trailing bytes.
    pub fn reset(&mut self) {
        self.buffer.clear();
    }
}

/// Decoded inbound RX packet from the D3200 device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPacket {
    /// Complete wire bytes of the packet including header and checksum.
    pub raw: Vec<u8>,
    /// Status byte at offset 4.
    pub status_byte: u8,
    /// Command group identifier at offset 5.
    pub cmd_type: u8,
    /// Sub-command identifier at offset 6.
    pub cmd_id: u8,
    /// Packet payload slice (`raw[9..raw.len() - 1]`).
    pub payload: Vec<u8>,
}

impl DecodedPacket {
    /// Parses a verified RX packet slice (`len >= 10`) into a `DecodedPacket`.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let payload = if bytes.len() > 10 {
            bytes[9..bytes.len() - 1].to_vec()
        } else {
            Vec::new()
        };
        Self {
            raw: bytes.to_vec(),
            status_byte: bytes[4],
            cmd_type: bytes[5],
            cmd_id: bytes[6],
            payload,
        }
    }

    /// Low nibble of `status_byte`.
    #[must_use]
    pub const fn success_flag(&self) -> u8 {
        self.status_byte & 0x0F
    }

    /// High nibble of `status_byte`.
    #[must_use]
    pub const fn high_nibble(&self) -> u8 {
        (self.status_byte & 0xF0) >> 4
    }

    /// Whether the status byte indicates command success (`low_nibble == 1`).
    #[must_use]
    pub const fn is_success(&self) -> bool {
        self.success_flag() == 1 || self.status_byte == 1
    }
}

/// Reads a 16-bit little-endian unsigned integer from `b[offset..offset + 2]`.
#[must_use]
pub const fn read_u16_le(b: &[u8], offset: usize) -> u16 {
    (b[offset] as u16) | ((b[offset + 1] as u16) << 8)
}

/// Reads a 32-bit little-endian unsigned integer from `b[offset..offset + 4]`.
#[must_use]
pub const fn read_u32_le(b: &[u8], offset: usize) -> u32 {
    (b[offset] as u32)
        | ((b[offset + 1] as u32) << 8)
        | ((b[offset + 2] as u32) << 16)
        | ((b[offset + 3] as u32) << 24)
}

/// Encodes `v` as a 2-byte little-endian array.
#[must_use]
pub const fn u16_le(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}

/// Encodes `v` as a 4-byte little-endian array.
#[must_use]
pub const fn u32_le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

/// Formats `bytes` as uppercase space-separated two-digit hex bytes (`"08 EE 00"`).
#[must_use]
pub fn to_hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(bytes.len() * 3 - 1);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let hi = char::from_digit(u32::from(b >> 4), 16)
            .unwrap_or('0')
            .to_ascii_uppercase();
        let lo = char::from_digit(u32::from(b & 0x0F), 16)
            .unwrap_or('0')
            .to_ascii_uppercase();
        out.push(hi);
        out.push(lo);
    }
    out
}

/// Durable disk `fsync` custody receipt required before hardware file deletion (`0x1A/0x10`),
/// modeled after `BasedHardware/omi` `PENDANT_RING_CUSTODY.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustodyReceipt {
    /// D3200 hardware file identifier (`file_id`).
    pub file_id: u32,
    /// Verified `.opus` byte count flushed to local storage.
    pub byte_count: u32,
    /// Lowercase 64-character hex SHA-256 digest of the persisted `.opus` container.
    pub sha256_hex: String,
    /// Unix epoch timestamp (seconds) when `fsync` completed.
    pub fsynced_at_epoch_sec: u64,
}

/// Verified disk `fsync` custody proof authorizing D3200 `0x1A/0x10` hardware deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCustodyReceipt(CustodyReceipt);

impl CustodyReceipt {
    /// Validates `file_id != 0`, `byte_count > 0`, and 64-character hex SHA-256 format.
    #[must_use]
    pub fn verify(self) -> Option<VerifiedCustodyReceipt> {
        if self.file_id == 0
            || self.byte_count == 0
            || !crate::hash::is_valid_sha256_hex(&self.sha256_hex)
        {
            return None;
        }
        Some(VerifiedCustodyReceipt(self))
    }
}

impl VerifiedCustodyReceipt {
    /// Returns the verified D3200 hardware file identifier.
    #[must_use]
    pub const fn file_id(&self) -> u32 {
        self.0.file_id
    }

    /// Returns the verified `.opus` byte count flushed to local storage.
    #[must_use]
    pub const fn byte_count(&self) -> usize {
        self.0.byte_count as usize
    }

    /// Returns the validated 64-character hex SHA-256 digest.
    #[must_use]
    pub fn sha256_hex(&self) -> &str {
        &self.0.sha256_hex
    }

    /// Borrows the underlying validated [`CustodyReceipt`].
    #[must_use]
    pub const fn receipt(&self) -> &CustodyReceipt {
        &self.0
    }
}

/// Known RX command types and identifiers used for packet dispatch.
pub struct RxCmd;

impl RxCmd {
    /// Device info command family (`0x01`).
    pub const DEVICE_INFO_TYPE: u8 = 0x01;
    /// Device info report (`0x01`).
    pub const DEVICE_INFO_ID: u8 = 0x01;
    /// Device RTC time synchronization command/response (`0xA6`).
    pub const SYNC_TIME_ID: u8 = 0xA6;

    /// Audio control command family (`0x18`).
    pub const AUDIO_TYPE: u8 = 0x18;
    /// Realtime recording status / start notification id (`0x81`).
    pub const AUDIO_REALTIME_START_ID: u8 = 0x81;
    /// Start/pause recording command id (`0x82`).
    pub const AUDIO_CONTROL_ID: u8 = 0x82;

    /// Primary file transport command family (`0x1A`).
    pub const TRANSPORT_TYPE: u8 = 0x1A;
    /// Alternate file transport command family with end timestamps (`0x1B`).
    pub const TRANSPORT_TYPE_ALT: u8 = 0x1B;
    /// Legacy offline file list response (`0x01`).
    pub const FILE_LIST_LEGACY_ID: u8 = 0x01;
    /// Wi-Fi SoftAP close command (`0x02`).
    pub const WIFI_CLOSE_ID: u8 = 0x02;
    /// Wi-Fi SoftAP open/config command and IP/port response (`0x05`).
    pub const WIFI_CONFIG_ID: u8 = 0x05;
    /// Realtime recording status notification (`0x06`).
    pub const RECORD_STATUS_ID: u8 = 0x06;
    /// File stream header (`0x07`).
    pub const FILE_HEAD_ID: u8 = 0x07;
    /// Encrypted Opus audio slice (`0x08`).
    pub const FILE_SLICE_ID: u8 = 0x08;
    /// File transfer completed notification (`0x0A`).
    pub const FILE_DONE_ID: u8 = 0x0A;
    /// File list page response without explicit page tag (`0x0D`).
    pub const FILE_LIST_NO_END_ID: u8 = 0x0D;
    /// File list page response (`0x0E`).
    pub const FILE_LIST_ID: u8 = 0x0E;
    /// File deletion response (`0x10`).
    pub const DELETE_ID: u8 = 0x10;
    /// Marked audio slice notification (`0x12`).
    pub const FILE_SLICE_MARK_ID: u8 = 0x12;

    /// Encryption handshake command family (`0x2E`).
    pub const ENCRYPT_TYPE: u8 = 0x2E;
    /// Encryption ECDH handshake id (`0x01`).
    pub const ENCRYPT_HANDSHAKE_ID: u8 = 0x01;

    /// Device binding and `03.56+` authentication command family (`0x0B`).
    pub const BINDING_TYPE: u8 = 0x0B;
    /// Binding account string command id (`0x03`).
    pub const BINDING_ACCOUNT_ID: u8 = 0x03;
    /// Binding key registration command id (`0x87`).
    pub const BINDING_KEY_ID: u8 = 0x87;
    /// Device-side binding confirmation response id (`0x88`).
    pub const BINDING_CONFIRM_ID: u8 = 0x88;
    /// Per-connection binding-key authentication command/response id (`0x8B`).
    pub const BINDING_AUTH_ID: u8 = 0x8B;
}

#[inline]
pub(crate) fn decode_hex_bytes(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 2);
    let mut high: Option<u8> = None;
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
        match high.take() {
            None => high = Some(val),
            Some(hi) => out.push((hi << 4) | val),
        }
    }
    if high.is_some() {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prng::SplitMix64;

    #[test]
    fn encode_and_verify_roundtrip() {
        let mut rng = SplitMix64::new(99);
        for _ in 0..100 {
            let cmd_type = rng.next_byte();
            let cmd_id = rng.next_byte();
            let len = (rng.next_byte() as usize) % 128;
            let payload = rng.next_bytes(len);
            let frame = ProtocolFrame::encode(cmd_type, cmd_id, &payload);
            assert!(ProtocolFrame::verify_checksum(&frame));
            assert_eq!(read_u16_le(&frame, 7) as usize, frame.len());
        }
    }

    #[test]
    fn process_buffer_skips_garbage_and_preserves_partial_tail() {
        let body = [
            0x09u8, 0xFF, 0x00, 0x00, 0x01, 0x1A, 0x05, 0x0C, 0x00, 0x42, 0x43,
        ];
        let csum = ProtocolFrame::checksum(&body);
        let mut stream = vec![0xDE, 0xAD, 0xBE, 0xEF];
        stream.extend_from_slice(&body);
        stream.push(csum);
        stream.extend_from_slice(&[0x09, 0xFF, 0x00]);
        let pkts = ProtocolFrame::process_buffer(&mut stream);
        assert_eq!(pkts.len(), 1);
        assert_eq!(pkts[0].payload, vec![0x42, 0x43]);
        assert_eq!(stream, vec![0x09, 0xFF, 0x00]);
    }

    #[test]
    fn reassembler_decodes_split_magic_after_noise() {
        let body = [
            0x09u8, 0xFF, 0x00, 0x00, 0x01, 0x1A, 0x05, 0x0C, 0x00, 0x42, 0x43,
        ];
        let csum = ProtocolFrame::checksum(&body);
        let mut first_chunk = vec![0xAA; 64];
        first_chunk.extend_from_slice(&body[..2]);
        let mut second_chunk = body[2..].to_vec();
        second_chunk.push(csum);

        let mut reassembler = FrameReassembler::new();
        assert!(reassembler.ingest(&first_chunk).is_empty());
        assert!(reassembler.buffered_len() <= 3);

        let decoded = reassembler.ingest(&second_chunk);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].payload, vec![0x42, 0x43]);
        assert_eq!(reassembler.buffered_len(), 0);
    }

    #[test]
    fn reassembler_bounds_continuous_non_header_noise() {
        let mut reassembler = FrameReassembler::new();
        let noise = vec![0x5Au8; 4096];
        for _ in 0..8 {
            assert!(reassembler.ingest(&noise).is_empty());
            assert!(
                reassembler.buffered_len() <= 3,
                "noise accumulated to {} bytes",
                reassembler.buffered_len()
            );
        }
    }

    #[test]
    fn reassembler_bounds_truncated_huge_header_plus_noise() {
        let mut reassembler = FrameReassembler::new();
        let huge_header = [0x09u8, 0xFF, 0x00, 0x00, 0x01, 0x01, 0x01, 0xFF, 0xFF];
        assert!(reassembler.ingest(&huge_header).is_empty());

        let noise_chunk = vec![0xCCu8; 8 * 1024];
        for _ in 0..24 {
            let _ = reassembler.ingest(&noise_chunk);
            assert!(
                reassembler.buffered_len() <= 128 * 1024,
                "buffer exceeded 128 KiB cap: {} bytes",
                reassembler.buffered_len()
            );
        }
        assert!(
            reassembler.buffered_len() <= 3,
            "trailing noise after malformed frame was not drained: {} bytes",
            reassembler.buffered_len()
        );
    }
}
