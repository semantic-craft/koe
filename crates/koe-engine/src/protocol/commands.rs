//! High-level D3200 BLE TX command builders and RX command identifiers (`PROTOCOL.md` §5).

use crate::frame::{u16_le, u32_le, ProtocolFrame};
use crate::protocol::binding::{
    encode_account_string_frame, encode_authenticate_binding_frame, encode_bind_key_frame,
    BindingCredentials, BindingError,
};
use crate::protocol::wifi::{encode_open_wifi_softap_payload, WifiProtocolError};

/// Earliest valid UTC Unix timestamp (`2023-11-14T22:13:20Z`) recognized as a clock-synced
/// D3200 `file_id`; lower values indicate an unsynced post-reboot device counter.
pub const MIN_SYNCED_EPOCH_FILE_ID: u32 = 1_700_000_000;

/// Returns `true` when `file_id` is at or above [`MIN_SYNCED_EPOCH_FILE_ID`].
#[must_use]
pub const fn is_synced_epoch_file_id(file_id: u32) -> bool {
    file_id >= MIN_SYNCED_EPOCH_FILE_ID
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

/// Stateless packet builders for D3200 BLE TX commands.
pub struct DeviceCommands;

impl DeviceCommands {
    /// Requests the full device telemetry and identity report (`0x01 0x01`).
    #[must_use]
    pub fn get_device_info() -> Vec<u8> {
        ProtocolFrame::encode(0x01, 0x01, &[])
    }

    /// Enables realtime recording notification mode on the device (`0x18 0x81`, payload `[0x01]`).
    #[must_use]
    pub fn start_realtime_record_81() -> Vec<u8> {
        ProtocolFrame::encode(0x18, 0x81, &[0x01])
    }

    /// Starts app-initiated recording on the device (`0x18 0x82`, payload `[0x01]`).
    #[must_use]
    pub fn start_app_recording() -> Vec<u8> {
        ProtocolFrame::encode(0x18, 0x82, &[0x01])
    }

    /// Pauses recording on the device (`0x18 0x82`, payload `[0x02]`).
    #[must_use]
    pub fn pause_record() -> Vec<u8> {
        ProtocolFrame::encode(0x18, 0x82, &[0x02])
    }

    /// Requests a page of offline files with end timestamps (`0x1B 0x0E`).
    #[must_use]
    pub fn list_files_with_end_time(page: u16) -> Vec<u8> {
        ProtocolFrame::encode(0x1B, 0x0E, &u16_le(page))
    }

    /// Requests a page of offline files in legacy 8-byte format without end timestamps (`0x1A 0x0E`).
    #[must_use]
    pub fn list_files_legacy(page: u16) -> Vec<u8> {
        ProtocolFrame::encode(0x1A, 0x0E, &u16_le(page))
    }

    /// Opens the D3200 Wi-Fi SoftAP with caller-supplied SSID and password (`0x1A 0x05`).
    pub fn open_wifi_softap(ssid: &str, password: &str) -> Result<Vec<u8>, WifiProtocolError> {
        let payload = encode_open_wifi_softap_payload(ssid, password)?;
        Ok(ProtocolFrame::encode(
            RxCmd::TRANSPORT_TYPE,
            RxCmd::WIFI_CONFIG_ID,
            &payload,
        ))
    }

    /// Closes the D3200 Wi-Fi SoftAP mode (`0x1A 0x02`, empty payload).
    #[must_use]
    pub fn close_wifi_softap() -> Vec<u8> {
        ProtocolFrame::encode(RxCmd::TRANSPORT_TYPE, RxCmd::WIFI_CLOSE_ID, &[])
    }

    /// Sends the length-prefixed account identifier required by `03.56+` binding auth (`0x0B 0x03`).
    pub fn send_account_string(account: &str) -> Result<Vec<u8>, BindingError> {
        encode_account_string_frame(account)
    }

    /// Binds a host P-256 public key and account identifier on `03.56+` firmware (`0x0B 0x87`).
    pub fn bind_key(
        account_id: &str,
        unix_ts: u32,
        host_pubkey_65: &[u8; 65],
    ) -> Result<Vec<u8>, BindingError> {
        encode_bind_key_frame(account_id, unix_ts, host_pubkey_65)
    }

    /// Authenticates an existing `03.56+` / `03.68` binding key via AES-256-CTR (`0x0B 0x8B`).
    pub fn authenticate_binding(
        creds: &BindingCredentials,
        unix_ts: u32,
        nonce: [u8; 16],
    ) -> Result<Vec<u8>, BindingError> {
        encode_authenticate_binding_frame(creds, unix_ts, nonce)
    }

    /// Deletes a stored recording (`0x1A 0x10`) authorized by a verified disk `fsync` receipt.
    ///
    /// Raw file IDs and forged [`VerifiedCustodyReceipt`] construction are rejected at compile time:
    ///
    /// ```compile_fail,E0308
    /// use koe_engine::commands::DeviceCommands;
    ///
    /// let _ = DeviceCommands::delete_file(42);
    /// ```
    ///
    /// ```compile_fail,E0423
    /// use koe_engine::commands::DeviceCommands;
    /// use koe_engine::session::{CustodyReceipt, VerifiedCustodyReceipt};
    ///
    /// let raw = CustodyReceipt {
    ///     file_id: 42,
    ///     byte_count: 1024,
    ///     sha256_hex: "a".repeat(64),
    ///     fsynced_at_epoch_sec: 1_700_000_000,
    /// };
    /// let forged = VerifiedCustodyReceipt(raw);
    /// let _ = DeviceCommands::delete_file(&forged);
    /// ```
    ///
    /// ```
    /// use koe_engine::commands::DeviceCommands;
    /// use koe_engine::session::CustodyReceipt;
    ///
    /// let verified = CustodyReceipt {
    ///     file_id: 42,
    ///     byte_count: 1024,
    ///     sha256_hex: "a".repeat(64),
    ///     fsynced_at_epoch_sec: 1_700_000_000,
    /// }
    /// .verify()
    /// .unwrap();
    /// let frame = DeviceCommands::delete_file(&verified);
    /// assert_eq!(&frame[9..13], &42u32.to_le_bytes());
    /// ```
    #[must_use]
    pub fn delete_file(receipt: &VerifiedCustodyReceipt) -> Vec<u8> {
        ProtocolFrame::encode(0x1A, 0x10, &u32_le(receipt.file_id()))
    }

    /// Starts streaming or resuming an offline audio file (`0x1A 0x07`).
    #[must_use]
    pub fn start_transport_audio_file(
        file_id: u32,
        already_transferred: u32,
        realtime_flag: u8,
    ) -> Vec<u8> {
        let mut payload = Vec::with_capacity(9);
        payload.extend_from_slice(&u32_le(already_transferred));
        payload.extend_from_slice(&u32_le(file_id));
        payload.push(realtime_flag);
        ProtocolFrame::encode(0x1A, 0x07, &payload)
    }

    /// Sends the app's uncompressed P-256 ECDH public key (`0x2E 0x01`).
    #[must_use]
    pub fn notify_encrypt_public_key(public_key_bytes: &[u8]) -> Vec<u8> {
        ProtocolFrame::encode(0x2E, 0x01, public_key_bytes)
    }

    /// Synchronizes the D3200 hardware RTC (`0x01 0xA6`): 4-byte little-endian UTC timestamp
    /// in seconds followed by a 1-byte half-hour offset from UTC-12 (`(12 + tz_offset_hours) * 2`,
    /// clamped to `[-12, 14]`, e.g. `0x28` for UTC+8, `0x18` for UTC+0, `0x0E` for UTC-5).
    #[must_use]
    pub fn sync_time(utc_epoch_sec: u32, tz_offset_hours: i8) -> Vec<u8> {
        let ts = u32_le(utc_epoch_sec);
        let tz_byte = ((12 + i16::from(tz_offset_hours.clamp(-12, 14))) * 2) as u8;
        ProtocolFrame::encode(
            0x01,
            RxCmd::SYNC_TIME_ID,
            &[ts[0], ts[1], ts[2], ts[3], tz_byte],
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_commands_encode_valid_frames() {
        let info = DeviceCommands::get_device_info();
        assert_eq!(info[0], 0x08);
        assert_eq!(info[1], 0xEE);
        assert_eq!(info[5], 0x01);
        assert_eq!(info[6], 0x01);
        assert!(ProtocolFrame::verify_checksum(&info));

        let start = DeviceCommands::start_app_recording();
        assert_eq!(start[5], 0x18);
        assert_eq!(start[6], 0x82);
        assert_eq!(start[9], 0x01);
        assert!(ProtocolFrame::verify_checksum(&start));

        let list = DeviceCommands::list_files_with_end_time(2);
        assert_eq!(list[5], 0x1B);
        assert_eq!(list[6], 0x0E);
        assert_eq!(&list[9..11], &[0x02, 0x00]);
        assert!(ProtocolFrame::verify_checksum(&list));

        let pull = DeviceCommands::start_transport_audio_file(0x0102_0304, 332, 0);
        assert_eq!(pull[5], 0x1A);
        assert_eq!(pull[6], 0x07);
        assert_eq!(&pull[9..13], &332u32.to_le_bytes());
        assert_eq!(&pull[13..17], &0x0102_0304u32.to_le_bytes());
        assert_eq!(pull[17], 0);
        assert!(ProtocolFrame::verify_checksum(&pull));

        let receipt = crate::session::CustodyReceipt {
            file_id: 42,
            byte_count: 1024,
            sha256_hex: "a".repeat(64),
            fsynced_at_epoch_sec: 1_700_000_000,
        }
        .verify()
        .expect("valid custody receipt must verify");
        let del = DeviceCommands::delete_file(&receipt);
        assert_eq!(del[5], 0x1A);
        assert_eq!(del[6], 0x10);
        assert_eq!(&del[9..13], &42u32.to_le_bytes());
        assert!(ProtocolFrame::verify_checksum(&del));
    }

    #[test]
    fn sync_time_encodes_utc_epoch_and_half_hour_tz_offset_with_valid_checksum() {
        let utc = 1_800_000_123u32;
        for (tz, expected_tz_byte) in [
            (8i8, 0x28u8),
            (0i8, 0x18u8),
            (-5i8, 0x0Eu8),
            (-12i8, 0x00u8),
            (14i8, 0x34u8),
            (-20i8, 0x00u8),
            (20i8, 0x34u8),
        ] {
            let frame = DeviceCommands::sync_time(utc, tz);
            assert_eq!(frame.len(), 15);
            assert_eq!(&frame[0..5], &[0x08, 0xEE, 0x00, 0x00, 0x00]);
            assert_eq!(frame[5], 0x01);
            assert_eq!(frame[6], 0xA6);
            assert_eq!(&frame[7..9], &15u16.to_le_bytes());
            assert_eq!(&frame[9..13], &utc.to_le_bytes());
            assert_eq!(frame[13], expected_tz_byte, "tz={tz}");
            assert!(ProtocolFrame::verify_checksum(&frame));
        }

        assert!(!is_synced_epoch_file_id(0));
        assert!(!is_synced_epoch_file_id(950));
        assert!(!is_synced_epoch_file_id(MIN_SYNCED_EPOCH_FILE_ID - 1));
        assert!(is_synced_epoch_file_id(MIN_SYNCED_EPOCH_FILE_ID));
        assert!(is_synced_epoch_file_id(1_800_000_000));
    }
}
