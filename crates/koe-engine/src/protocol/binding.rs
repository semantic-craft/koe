//! Pure-Rust D3200 `03.56+` / `03.68` binding-key authentication (`0x0B/0x03`,
//! `0x0B/0x87`, `0x0B/0x88`, `0x0B/0x8B`), firmware gating, and Android
//! `btsnoop_hci.log` binding-credential extraction.

use core::fmt;

use crate::commands::RxCmd;
use crate::crypto::DeviceCrypto;
use crate::frame::{read_u16_le, DecodedPacket, FrameReassembler, ProtocolFrame, TX_MAGIC};
use crate::protocol::wifi::decode_hex_bytes;

/// Maximum UTF-8 byte length for a D3200 binding `account_id` (leaves room for 4-byte timestamp in a u8 length prefix).
pub const MAX_BINDING_ACCOUNT_ID_BYTES: usize = 250;

/// RFC 1761 `btsnoop_hci.log` 8-byte magic header.
pub const BTSNOOP_MAGIC: &[u8; 8] = b"btsnoop\0";

/// Errors returned while constructing binding commands or parsing `btsnoop_hci.log` captures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingError {
    /// Binding account identifier was empty.
    EmptyAccountId,
    /// Binding account identifier exceeded [`MAX_BINDING_ACCOUNT_ID_BYTES`].
    AccountIdTooLong(usize),
    /// Binding key hex string was not 64 valid hex characters.
    InvalidBindingKeyHex,
    /// Binding key was all zeroes.
    ZeroBindingKey,
    /// Uncompressed NIST P-256 host public key did not begin with `0x04`.
    InvalidPublicKey,
    /// AES-256-CTR cipher initialization failed unexpectedly.
    CryptoFailed,
    /// Input was not a valid RFC 1761 `btsnoop_hci.log` file.
    InvalidBtsnoop(&'static str),
}

impl fmt::Display for BindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyAccountId => write!(f, "binding account_id must not be empty"),
            Self::AccountIdTooLong(n) => {
                write!(
                    f,
                    "binding account_id length {n} exceeds {MAX_BINDING_ACCOUNT_ID_BYTES} bytes"
                )
            }
            Self::InvalidBindingKeyHex => {
                write!(f, "binding_key hex must decode to exactly 32 bytes")
            }
            Self::ZeroBindingKey => write!(f, "binding_key must not be all zeroes"),
            Self::InvalidPublicKey => {
                write!(f, "host P-256 public key must be 65-byte uncompressed (0x04 prefix)")
            }
            Self::CryptoFailed => write!(f, "AES-256-CTR binding authentication encryption failed"),
            Self::InvalidBtsnoop(reason) => write!(f, "invalid btsnoop_hci.log: {reason}"),
        }
    }
}

impl std::error::Error for BindingError {}

/// Account identifier and 32-byte AES-256 binding key used by D3200 `03.56+` / `03.68`
/// per-connection `0x0B/0x8B` authentication.
///
/// The raw `binding_key` is redacted in [`fmt::Debug`] and zeroized on [`Drop`].
#[derive(Clone)]
pub struct BindingCredentials {
    account_id: String,
    binding_key: [u8; 32],
}

impl BindingCredentials {
    /// Validates and constructs [`BindingCredentials`].
    pub fn new(
        account_id: impl Into<String>,
        binding_key: [u8; 32],
    ) -> Result<Self, BindingError> {
        let account_id = account_id.into();
        validate_account_id(&account_id)?;
        if binding_key.iter().all(|&b| b == 0) {
            return Err(BindingError::ZeroBindingKey);
        }
        Ok(Self {
            account_id,
            binding_key,
        })
    }

    /// Parses a 64-character hex `binding_key` alongside `account_id`.
    pub fn from_hex(
        account_id: impl Into<String>,
        binding_key_hex: &str,
    ) -> Result<Self, BindingError> {
        let bytes = decode_hex_bytes(binding_key_hex).ok_or(BindingError::InvalidBindingKeyHex)?;
        let key: [u8; 32] = bytes
            .try_into()
            .map_err(|_| BindingError::InvalidBindingKeyHex)?;
        Self::new(account_id, key)
    }

    /// Returns the account identifier string.
    #[must_use]
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    /// Borrows the 32-byte AES-256 binding key.
    #[must_use]
    pub const fn binding_key(&self) -> &[u8; 32] {
        &self.binding_key
    }

    fn zeroize(&mut self) {
        self.binding_key.fill(0);
        core::hint::black_box(&self.binding_key);
    }
}

impl Drop for BindingCredentials {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl fmt::Debug for BindingCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BindingCredentials")
            .field("account_id", &self.account_id)
            .field("binding_key", &"[REDACTED]")
            .finish()
    }
}

impl PartialEq for BindingCredentials {
    fn eq(&self, other: &Self) -> bool {
        let mut diff = 0u8;
        for (a, b) in self.binding_key.iter().zip(other.binding_key.iter()) {
            diff |= a ^ b;
        }
        self.account_id == other.account_id && diff == 0
    }
}

impl Eq for BindingCredentials {}

/// Device response status for a `0x0B/0x8B` binding-key authentication packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingAuthResult {
    /// Device accepted the binding authentication proof (`0x00`).
    Ok,
    /// Device rejected the proof because the key or account did not match (`0xFF`).
    Rejected,
    /// Device reported no binding key stored in flash (`0xFD`).
    NoKeyOnDevice,
    /// Any other status code returned by firmware.
    Other(u8),
}

impl BindingAuthResult {
    /// Maps a single D3200 `0x0B/0x8B` status byte to [`BindingAuthResult`].
    #[must_use]
    pub const fn from_byte(byte: u8) -> Self {
        match byte {
            0x00 => Self::Ok,
            0xFF => Self::Rejected,
            0xFD => Self::NoKeyOnDevice,
            other => Self::Other(other),
        }
    }

    /// Parses a `0x0B/0x8B` RX [`DecodedPacket`] into [`BindingAuthResult`].
    #[must_use]
    pub fn parse_packet(packet: &DecodedPacket) -> Option<Self> {
        if packet.cmd_type != RxCmd::BINDING_TYPE || packet.cmd_id != RxCmd::BINDING_AUTH_ID {
            return None;
        }
        if let Some(&code) = packet.payload.first() {
            return Some(Self::from_byte(code));
        }
        if packet.status_byte == 0xFF || packet.status_byte == 0xFD {
            return Some(Self::from_byte(packet.status_byte));
        }
        if packet.is_success() {
            Some(Self::Ok)
        } else {
            Some(Self::Other(packet.status_byte))
        }
    }

    /// Returns `true` when authentication succeeded (`0x00`).
    #[must_use]
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }

    /// Returns a concise actionable error description when authentication failed.
    #[must_use]
    pub const fn user_message(self) -> Option<&'static str> {
        match self {
            Self::Ok => None,
            Self::Rejected => {
                Some("设备拒绝了 03.56+ 绑定密钥（0xFF），请核对账号 ID 与 32 字节绑定密钥后重试")
            }
            Self::NoKeyOnDevice => {
                Some("设备未写入绑定密钥（0xFD），请先完成官方 App 绑定或通过 0B/87 写入密钥")
            }
            Self::Other(_) => Some("设备返回了未知的 0B/8B 绑定认证错误码"),
        }
    }
}

/// Terminal failure reasons for `03.56+` / `03.68` binding authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingAuthError {
    /// Device requires `0B/8B` binding authentication, but no [`BindingCredentials`] were supplied.
    MissingCredentials,
    /// Device explicitly rejected the credentials (`0xFF`).
    Rejected,
    /// Device has no binding key stored (`0xFD`).
    NoKeyOnDevice,
    /// Device returned an unrecognized error byte.
    DeviceError(u8),
}

impl BindingAuthError {
    /// Returns a user-actionable diagnostic message for UI and CLI reporting.
    #[must_use]
    pub fn user_message(self) -> String {
        match self {
            Self::MissingCredentials => {
                "检测到 03.56+ 固件需要绑定密钥认证（0B/8B），请先导入绑定凭据或从 btsnoop_hci.log 提取"
                    .to_string()
            }
            Self::Rejected => BindingAuthResult::Rejected
                .user_message()
                .unwrap_or("绑定密钥认证被拒绝（0xFF）")
                .to_string(),
            Self::NoKeyOnDevice => BindingAuthResult::NoKeyOnDevice
                .user_message()
                .unwrap_or("设备尚未写入绑定密钥（0xFD）")
                .to_string(),
            Self::DeviceError(code) => {
                format!("设备返回未知 0B/8B 绑定认证错误码（0x{code:02X}）")
            }
        }
    }
}

/// Per-connection binding-authentication lifecycle state for `TransportSession`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BindingAuthState {
    /// Firmware does not require `0B/8B` binding authentication (for example `04.92`).
    #[default]
    NotRequired,
    /// `0B/03` + `0B/8B` were dispatched and the session is awaiting the `0B/8B` reply.
    Authenticating,
    /// Device confirmed `0B/8B` authentication with `0x00`.
    Authenticated,
    /// Binding authentication failed; session will not retry in an infinite loop.
    Failed(BindingAuthError),
}

/// Returns `true` when `firmware` requires `03.56+` / `03.68` `0x0B/0x8B` binding authentication.
///
/// Always returns `false` for `04.*` firmware (such as `04.92` and `04.82`) to prevent
/// emitting any `0x0B/*` frames on domestic/Feishu hardware.
#[must_use]
pub fn requires_binding_auth(firmware: &str) -> bool {
    let trimmed = firmware.trim();
    let mut parts = trimmed.split('.');
    let Some(major_str) = parts.next() else {
        return false;
    };
    let Some(minor_str) = parts.next() else {
        return false;
    };
    let Ok(major) = major_str.parse::<u16>() else {
        return false;
    };
    let minor_digits: String = minor_str
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let Ok(minor) = minor_digits.parse::<u16>() else {
        return false;
    };
    if major == 4 {
        return false;
    }
    major == 3 && minor >= 50
}

fn validate_account_id(account: &str) -> Result<(), BindingError> {
    if account.is_empty() {
        return Err(BindingError::EmptyAccountId);
    }
    if account.len() > MAX_BINDING_ACCOUNT_ID_BYTES {
        return Err(BindingError::AccountIdTooLong(account.len()));
    }
    Ok(())
}

/// Encodes `0x0B/0x03` (`[len u8][account utf8]`).
pub fn encode_account_string_frame(account: &str) -> Result<Vec<u8>, BindingError> {
    validate_account_id(account)?;
    let mut payload = Vec::with_capacity(1 + account.len());
    payload.push(account.len() as u8);
    payload.extend_from_slice(account.as_bytes());
    Ok(ProtocolFrame::encode(
        RxCmd::BINDING_TYPE,
        RxCmd::BINDING_ACCOUNT_ID,
        &payload,
    ))
}

/// Encodes `0x0B/0x87` (`0x01 || account_id || unix_ts_le || host_pubkey_65`).
pub fn encode_bind_key_frame(
    account_id: &str,
    unix_ts: u32,
    host_pubkey_65: &[u8; 65],
) -> Result<Vec<u8>, BindingError> {
    validate_account_id(account_id)?;
    if host_pubkey_65[0] != 0x04 {
        return Err(BindingError::InvalidPublicKey);
    }
    let mut payload = Vec::with_capacity(1 + account_id.len() + 4 + 65);
    payload.push(0x01);
    payload.extend_from_slice(account_id.as_bytes());
    payload.extend_from_slice(&unix_ts.to_le_bytes());
    payload.extend_from_slice(host_pubkey_65);
    Ok(ProtocolFrame::encode(
        RxCmd::BINDING_TYPE,
        RxCmd::BINDING_KEY_ID,
        &payload,
    ))
}

/// Encodes `0x0B/0x8B` (`[ct_len u8] || AES-256-CTR(binding_key, nonce, account_id || ts_le) || [16] || nonce`).
///
/// For a 40-byte hex `account_id`, the plaintext is 44 bytes (`0x2C`) and the payload is 62 bytes:
/// `0x2C || ct(44) || 0x10 || nonce(16)`.
pub fn encode_authenticate_binding_frame(
    creds: &BindingCredentials,
    unix_ts: u32,
    nonce: [u8; 16],
) -> Result<Vec<u8>, BindingError> {
    validate_account_id(creds.account_id())?;
    let mut plaintext = Vec::with_capacity(creds.account_id().len() + 4);
    plaintext.extend_from_slice(creds.account_id().as_bytes());
    plaintext.extend_from_slice(&unix_ts.to_le_bytes());
    let ciphertext = DeviceCrypto::aes_ctr_decrypt(&plaintext, creds.binding_key(), &nonce)
        .ok_or(BindingError::CryptoFailed)?;
    let mut payload = Vec::with_capacity(1 + ciphertext.len() + 1 + 16);
    payload.push(ciphertext.len() as u8);
    payload.extend_from_slice(&ciphertext);
    payload.push(16u8);
    payload.extend_from_slice(&nonce);
    Ok(ProtocolFrame::encode(
        RxCmd::BINDING_TYPE,
        RxCmd::BINDING_AUTH_ID,
        &payload,
    ))
}

/// Verifies a `0x0B/0x8B` payload against `creds`, returning the decrypted `unix_ts` on match.
#[must_use]
pub fn verify_authenticate_binding_payload(
    payload: &[u8],
    creds: &BindingCredentials,
) -> Option<u32> {
    let ct_len = usize::from(*payload.first()?);
    let nonce_len_idx = 1usize.checked_add(ct_len)?;
    let nonce_len = usize::from(*payload.get(nonce_len_idx)?);
    if nonce_len != 16 {
        return None;
    }
    let nonce_start = nonce_len_idx.checked_add(1)?;
    let nonce_end = nonce_start.checked_add(16)?;
    let ct = payload.get(1..nonce_len_idx)?;
    let nonce = payload.get(nonce_start..nonce_end)?;
    let plain = DeviceCrypto::aes_ctr_decrypt(ct, creds.binding_key(), nonce)?;
    let account_bytes = creds.account_id().as_bytes();
    if plain.len() != account_bytes.len() + 4 || &plain[..account_bytes.len()] != account_bytes {
        return None;
    }
    let ts_bytes: [u8; 4] = plain[account_bytes.len()..].try_into().ok()?;
    Some(u32::from_le_bytes(ts_bytes))
}

/// Parses an Android RFC 1761 `btsnoop_hci.log` capture and extracts D3200 `03.56+`
/// [`BindingCredentials`] (`account_id` + 32-byte `binding_key`) when a binding exchange
/// (`0B/03`, `0B/87`, `0B/88`, `0B/8B`, or `2E/01`) is present.
pub fn parse_btsnoop_binding_credentials(
    btsnoop_bytes: &[u8],
) -> Result<Option<BindingCredentials>, BindingError> {
    if btsnoop_bytes.len() < 16 {
        return Err(BindingError::InvalidBtsnoop("header shorter than 16 bytes"));
    }
    if &btsnoop_bytes[0..8] != BTSNOOP_MAGIC {
        return Err(BindingError::InvalidBtsnoop("missing btsnoop magic"));
    }
    let version = u32::from_be_bytes([
        btsnoop_bytes[8],
        btsnoop_bytes[9],
        btsnoop_bytes[10],
        btsnoop_bytes[11],
    ]);
    if version != 1 {
        return Err(BindingError::InvalidBtsnoop("unsupported btsnoop version"));
    }

    let mut tx_stream = Vec::new();
    let mut rx_reassembler = FrameReassembler::new();
    let mut rx_packets = Vec::new();

    let mut offset = 16usize;
    while offset < btsnoop_bytes.len() {
        let header_end = offset
            .checked_add(24)
            .ok_or(BindingError::InvalidBtsnoop("record offset overflow"))?;
        let header = btsnoop_bytes
            .get(offset..header_end)
            .ok_or(BindingError::InvalidBtsnoop("truncated record header"))?;
        let incl_len = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let flags = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let data_end = header_end
            .checked_add(incl_len)
            .ok_or(BindingError::InvalidBtsnoop("record length overflow"))?;
        let packet_data = btsnoop_bytes
            .get(header_end..data_end)
            .ok_or(BindingError::InvalidBtsnoop("truncated record payload"))?;
        offset = data_end;

        let is_received = (flags & 0x01) != 0;
        let payload = extract_att_or_raw_d3200_slice(packet_data);
        if is_received {
            rx_packets.extend(rx_reassembler.ingest(payload));
        } else {
            tx_stream.extend_from_slice(payload);
        }
    }

    let tx_frames = extract_tx_frames(&tx_stream);

    let mut account_id: Option<String> = None;
    let mut auth_payloads: Vec<Vec<u8>> = Vec::new();
    for (cmd_type, cmd_id, payload) in &tx_frames {
        if *cmd_type != RxCmd::BINDING_TYPE {
            continue;
        }
        match *cmd_id {
            RxCmd::BINDING_KEY_ID if payload.len() > 70 && payload[0] == 0x01 => {
                let acct_end = payload.len() - 69;
                if let Ok(s) = core::str::from_utf8(&payload[1..acct_end]) {
                    if validate_account_id(s).is_ok() {
                        account_id = Some(s.to_owned());
                    }
                }
            }
            RxCmd::BINDING_ACCOUNT_ID if payload.len() >= 2 => {
                let len = usize::from(payload[0]);
                if let Some(slice) = payload.get(1..1 + len) {
                    if let Ok(s) = core::str::from_utf8(slice) {
                        if validate_account_id(s).is_ok() && account_id.is_none() {
                            account_id = Some(s.to_owned());
                        }
                    }
                }
            }
            RxCmd::BINDING_AUTH_ID if payload.len() >= 22 => {
                auth_payloads.push(payload.clone());
            }
            _ => {}
        }
    }

    let mut primary_keys: Vec<[u8; 32]> = Vec::new();
    let mut fallback_keys: Vec<[u8; 32]> = Vec::new();

    for pkt in &rx_packets {
        if pkt.cmd_type == RxCmd::BINDING_TYPE && pkt.cmd_id == RxCmd::BINDING_CONFIRM_ID {
            collect_0b88_candidate_keys(&pkt.payload, &mut primary_keys, &mut fallback_keys);
        } else if pkt.cmd_type == RxCmd::ENCRYPT_TYPE
            && pkt.cmd_id == RxCmd::ENCRYPT_HANDSHAKE_ID
            && pkt.payload.len() >= 97
            && pkt.payload[0] == 0x04
        {
            if let Ok(shared) = <[u8; 32]>::try_from(&pkt.payload[65..97]) {
                let derived = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
                if let Ok(key) = <[u8; 32]>::try_from(derived.as_slice()) {
                    fallback_keys.push(key);
                }
                fallback_keys.push(shared);
            }
        }
    }

    let Some(account_id) = account_id else {
        return Ok(None);
    };

    if !auth_payloads.is_empty() {
        for key in primary_keys.iter().chain(fallback_keys.iter()) {
            if let Ok(creds) = BindingCredentials::new(account_id.clone(), *key) {
                if auth_payloads
                    .iter()
                    .any(|p| verify_authenticate_binding_payload(p, &creds).is_some())
                {
                    return Ok(Some(creds));
                }
            }
        }
    }

    for key in primary_keys {
        if let Ok(creds) = BindingCredentials::new(account_id.clone(), key) {
            return Ok(Some(creds));
        }
    }

    Ok(None)
}

fn collect_0b88_candidate_keys(
    payload: &[u8],
    primary: &mut Vec<[u8; 32]>,
    fallback: &mut Vec<[u8; 32]>,
) {
    let push_ecdh_candidates = |shared_slice: &[u8], primary: &mut Vec<[u8; 32]>, fallback: &mut Vec<[u8; 32]>| {
        if let Ok(shared) = <[u8; 32]>::try_from(shared_slice) {
            let derived = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
            if let Ok(hkdf_key) = <[u8; 32]>::try_from(derived.as_slice()) {
                primary.push(hkdf_key);
            }
            fallback.push(shared);
        }
    };

    if payload.len() >= 97 && payload[0] == 0x04 {
        push_ecdh_candidates(&payload[65..97], primary, fallback);
    } else if payload.len() >= 98 && payload[1] == 0x04 {
        push_ecdh_candidates(&payload[66..98], primary, fallback);
    } else if payload.len() == 32 {
        if let Ok(key) = <[u8; 32]>::try_from(payload) {
            primary.push(key);
        }
    } else if payload.len() == 33 && (payload[0] == 0x20 || payload[0] <= 0x01) {
        if let Ok(key) = <[u8; 32]>::try_from(&payload[1..33]) {
            primary.push(key);
        }
    }
}

fn extract_att_or_raw_d3200_slice(packet: &[u8]) -> &[u8] {
    // H4 ACL packet: [0x02][handle 2B][acl_len 2B][l2cap_len 2B][cid=0x0004 2B][att_op 1B][att_handle 2B][val...]
    if packet.len() >= 12 && packet[0] == 0x02 && packet[7] == 0x04 && packet[8] == 0x00 {
        let att_opcode = packet[9];
        if matches!(att_opcode, 0x12 | 0x52 | 0x1B | 0x1D) {
            return &packet[12..];
        }
    }
    packet
}

fn extract_tx_frames(stream: &[u8]) -> Vec<(u8, u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + TX_MAGIC.len() <= stream.len() {
        let Some(rel) = stream[i..]
            .windows(TX_MAGIC.len())
            .position(|w| w == TX_MAGIC)
        else {
            break;
        };
        i += rel;
        if i + 10 > stream.len() {
            break;
        }
        let total_len = read_u16_le(stream, i + 7) as usize;
        if total_len < 10 || i + total_len > stream.len() {
            i += 1;
            continue;
        }
        let frame = &stream[i..i + total_len];
        if ProtocolFrame::verify_checksum(frame) {
            let payload = if total_len > 10 {
                frame[9..total_len - 1].to_vec()
            } else {
                Vec::new()
            };
            out.push((frame[5], frame[6], payload));
            i += total_len;
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::DeviceCommands;
    use crate::frame::RX_MAGIC;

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

    fn build_btsnoop(records: &[(bool, Vec<u8>)]) -> Vec<u8> {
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
            out.extend_from_slice(&(u32::from(*is_rx)).to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&((idx as u64 + 1) * 1_000).to_be_bytes());
            out.extend_from_slice(&hci);
        }
        out
    }

    #[test]
    fn firmware_gate_enables_035x_036x_and_never_04xx() {
        assert!(requires_binding_auth("03.56"));
        assert!(requires_binding_auth("3.56"));
        assert!(requires_binding_auth("03.66"));
        assert!(requires_binding_auth("03.68"));
        assert!(requires_binding_auth("03.70.1"));
        assert!(!requires_binding_auth("04.92"));
        assert!(!requires_binding_auth("4.92.3.06"));
        assert!(!requires_binding_auth("04.82"));
        assert!(!requires_binding_auth("01.48"));
        assert!(!requires_binding_auth(""));
    }

    #[test]
    fn binding_commands_encode_exact_0b03_0b87_and_62_byte_0b8b_vectors() {
        let account_40 = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(account_40.len(), 40);
        let key = [0xABu8; 32];
        let nonce = [0x5Au8; 16];
        let ts = 1_760_000_000u32;
        let creds = BindingCredentials::new(account_40, key).unwrap();

        let debug_text = format!("{creds:?}");
        assert!(debug_text.contains("[REDACTED]"));
        assert!(!debug_text.contains("abab"));

        let acct_frame = DeviceCommands::send_account_string(account_40).unwrap();
        assert_eq!(acct_frame[5], 0x0B);
        assert_eq!(acct_frame[6], 0x03);
        assert_eq!(acct_frame[9], 40);
        assert_eq!(&acct_frame[10..50], account_40.as_bytes());
        assert!(ProtocolFrame::verify_checksum(&acct_frame));

        let mut priv_k = [0u8; 32];
        priv_k[31] = 7;
        let pub_k = DeviceCrypto::p256_public_key(&priv_k).unwrap();
        let bind_frame = DeviceCommands::bind_key(account_40, ts, &pub_k).unwrap();
        assert_eq!(bind_frame[5], 0x0B);
        assert_eq!(bind_frame[6], 0x87);
        assert_eq!(bind_frame[9], 0x01);
        assert_eq!(&bind_frame[10..50], account_40.as_bytes());
        assert_eq!(&bind_frame[50..54], &ts.to_le_bytes());
        assert_eq!(&bind_frame[54..119], &pub_k);
        assert!(ProtocolFrame::verify_checksum(&bind_frame));

        let auth_frame = DeviceCommands::authenticate_binding(&creds, ts, nonce).unwrap();
        assert_eq!(auth_frame[5], 0x0B);
        assert_eq!(auth_frame[6], 0x8B);
        assert!(ProtocolFrame::verify_checksum(&auth_frame));
        let auth_payload = &auth_frame[9..auth_frame.len() - 1];
        assert_eq!(auth_payload.len(), 62);
        assert_eq!(auth_payload[0], 0x2C);
        assert_eq!(auth_payload[45], 0x10);
        assert_eq!(&auth_payload[46..62], &nonce);

        assert_eq!(verify_authenticate_binding_payload(auth_payload, &creds), Some(ts));

        let wrong_creds = BindingCredentials::new(account_40, [0xCDu8; 32]).unwrap();
        assert_eq!(verify_authenticate_binding_payload(auth_payload, &wrong_creds), None);
    }

    #[test]
    fn binding_auth_result_maps_ok_rejected_unbound_and_other() {
        assert_eq!(BindingAuthResult::from_byte(0x00), BindingAuthResult::Ok);
        assert_eq!(BindingAuthResult::from_byte(0xFF), BindingAuthResult::Rejected);
        assert_eq!(
            BindingAuthResult::from_byte(0xFD),
            BindingAuthResult::NoKeyOnDevice
        );
        assert_eq!(BindingAuthResult::from_byte(0x42), BindingAuthResult::Other(0x42));

        let ok_pkt = DecodedPacket::from_bytes(&build_rx(0x01, 0x0B, 0x8B, &[0x00]));
        assert_eq!(BindingAuthResult::parse_packet(&ok_pkt), Some(BindingAuthResult::Ok));

        let rej_pkt = DecodedPacket::from_bytes(&build_rx(0x01, 0x0B, 0x8B, &[0xFF]));
        assert_eq!(
            BindingAuthResult::parse_packet(&rej_pkt),
            Some(BindingAuthResult::Rejected)
        );
        assert!(BindingAuthResult::Rejected.user_message().is_some());

        let unbound_pkt = DecodedPacket::from_bytes(&build_rx(0x01, 0x0B, 0x8B, &[0xFD]));
        assert_eq!(
            BindingAuthResult::parse_packet(&unbound_pkt),
            Some(BindingAuthResult::NoKeyOnDevice)
        );
    }

    #[test]
    fn btsnoop_extractor_recovers_credentials_from_0b87_0b88_and_verifies_with_0b8b() {
        let account_40 = "fedcba9876543210fedcba9876543210fedcba98";
        let mut host_priv = [0u8; 32];
        host_priv[31] = 3;
        let mut dev_priv = [0u8; 32];
        dev_priv[31] = 5;
        let host_pub = DeviceCrypto::p256_public_key(&host_priv).unwrap();
        let dev_pub = DeviceCrypto::p256_public_key(&dev_priv).unwrap();
        let shared = DeviceCrypto::p256_ecdh_shared_secret(&dev_priv, &host_pub).unwrap();
        let expected_key: [u8; 32] = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32)
            .try_into()
            .unwrap();
        let expected_creds = BindingCredentials::new(account_40, expected_key).unwrap();

        let tx_0b87 = DeviceCommands::bind_key(account_40, 1_760_000_000, &host_pub).unwrap();
        let mut rx_0b88_payload = Vec::with_capacity(97);
        rx_0b88_payload.extend_from_slice(&dev_pub);
        rx_0b88_payload.extend_from_slice(&shared);
        let rx_0b88 = build_rx(0x01, 0x0B, 0x88, &rx_0b88_payload);
        let tx_0b8b =
            DeviceCommands::authenticate_binding(&expected_creds, 1_760_000_123, [0x77; 16])
                .unwrap();

        let log = build_btsnoop(&[
            (false, tx_0b87[..30].to_vec()),
            (false, tx_0b87[30..].to_vec()),
            (true, rx_0b88[..40].to_vec()),
            (true, rx_0b88[40..].to_vec()),
            (false, tx_0b8b),
        ]);

        let extracted = parse_btsnoop_binding_credentials(&log)
            .unwrap()
            .expect("must extract binding credentials");
        assert_eq!(extracted, expected_creds);

        assert!(parse_btsnoop_binding_credentials(b"not-a-btsnoop").is_err());
        let empty_log = build_btsnoop(&[]);
        assert_eq!(parse_btsnoop_binding_credentials(&empty_log).unwrap(), None);
    }
}
