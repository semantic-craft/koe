use super::DeviceHub;
use crate::observability::flight_recorder::{
    scrub_ble_metadata, ReplayBlePayload, ScrubbedBleFrame, MAX_REPLAY_PREVIEW_OPUS_BYTES,
};
use koe_engine::{
    crypto::{AesCtrStreamDecrypt, DeviceCrypto, FILE_KEY_MAGIC},
    frame::{DecodedPacket, ProtocolFrame, RX_MAGIC},
    session::{TransportSession, REAL_OPUS_20MS_440HZ_PACKET},
    transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES},
};

const REPLAY_BEAN_KEY: [u8; 32] = [0x24; 32];
const REPLAY_FILE_KEY: [u8; 32] = [0x42; 32];
const REPLAY_FILE_NONCE: [u8; 16] = [0x19; 16];
const REPLAY_SESSION_NONCE: [u8; 16] = [0x33; 16];

/// Opaque BLE replay synthesizer state driven by diagnostics bundle replay.
pub(crate) struct BleReplay {
    client_public_key: Option<[u8; 65]>,
    audio_cipher: AesCtrStreamDecrypt,
    preview_opus_bytes: usize,
}

impl BleReplay {
    fn new() -> Result<Self, String> {
        Ok(Self {
            client_public_key: None,
            audio_cipher: AesCtrStreamDecrypt::new(&REPLAY_FILE_KEY, &REPLAY_FILE_NONCE)
                .ok_or("无法初始化回放音频密码")?,
            preview_opus_bytes: 0,
        })
    }

    fn observe_outbound(
        &mut self,
        handshake_keypair_active: bool,
        frames: impl IntoIterator<Item = Vec<u8>>,
    ) {
        if !handshake_keypair_active {
            self.client_public_key = None;
        }
        for frame in frames {
            if frame.get(5..7) == Some(&[0x2E, 0x01]) {
                self.client_public_key = frame.get(9..74).and_then(|key| key.try_into().ok());
            }
        }
    }

    fn build_notification(
        &mut self,
        session: &TransportSession,
        frames: &[ScrubbedBleFrame],
        now: u64,
    ) -> Result<Vec<u8>, String> {
        // Preview the prefix with the real transport rules, then commit one notification.
        let preview_until = frames
            .iter()
            .rposition(ScrubbedBleFrame::is_mixed_notification_end)
            .filter(|&end| frames[..end].iter().any(ScrubbedBleFrame::is_control_frame))
            .unwrap_or(0);
        let mut preview = if preview_until > 0 {
            self.preview_opus_bytes +=
                usize::try_from(session.received_slice_count()).unwrap_or(0) * OPUS_FRAME_BYTES;
            if self.preview_opus_bytes > MAX_REPLAY_PREVIEW_OPUS_BYTES {
                return Err("诊断包的 BLE 混合通知预演超过回放上限".into());
            }
            Some(session.clone())
        } else {
            None
        };
        let mut notification = Vec::new();
        for (index, frame) in frames.iter().enumerate() {
            let state = preview.as_ref().unwrap_or(session);
            let mut payload = Vec::new();
            let (status, cmd, sub) = match frame.replay_payload() {
                ReplayBlePayload::Ignored { status, count } => {
                    for _ in 0..count {
                        append_rx_frame(&mut notification, status, 0, 0, &[])?;
                    }
                    continue;
                }
                ReplayBlePayload::Metadata {
                    status,
                    cmd,
                    sub,
                    bytes,
                } => {
                    payload = scrub_ble_metadata(cmd, sub, bytes).unwrap_or_default();
                    (status, cmd, sub)
                }
                ReplayBlePayload::Handshake {
                    status,
                    accepted,
                    key_epoch,
                } => {
                    if let Some(client) = self.client_public_key.filter(|_| accepted) {
                        // Give each epoch a distinct valid scalar while keeping the v1 default.
                        let mut private = REPLAY_BEAN_KEY;
                        for (byte, epoch_byte) in
                            private[28..].iter_mut().zip(key_epoch.to_le_bytes())
                        {
                            *byte ^= epoch_byte;
                        }
                        let public = DeviceCrypto::p256_public_key(&private)
                            .ok_or("无法生成回放设备公钥")?;
                        let shared = DeviceCrypto::p256_ecdh_shared_secret(&private, &client)
                            .ok_or("无法建立回放设备会话密钥")?;
                        payload.extend_from_slice(&public);
                        payload.extend_from_slice(&shared);
                    }
                    (status, 0x2E, 0x01)
                }
                ReplayBlePayload::FileHead {
                    status,
                    cmd,
                    sub,
                    file_id,
                    file_size,
                    flag,
                    sealed,
                    key_available,
                } => {
                    payload.extend_from_slice(&file_id.to_le_bytes());
                    payload.extend_from_slice(&file_size.to_le_bytes());
                    if sealed {
                        payload.extend_from_slice(&REPLAY_FILE_NONCE);
                        let mut material = [0; 46];
                        if key_available {
                            material[..14].copy_from_slice(FILE_KEY_MAGIC);
                            material[14..].copy_from_slice(&REPLAY_FILE_KEY);
                        }
                        let wrapped = state.wrap_replay_file_key(&material, &REPLAY_SESSION_NONCE);
                        if key_available && wrapped.is_none() {
                            return Err("BLE 文件头需要已建立的回放会话密钥".into());
                        }
                        payload.extend_from_slice(wrapped.as_deref().unwrap_or(&[0; 46]));
                        payload.extend_from_slice(&REPLAY_SESSION_NONCE);
                        payload.push(flag.unwrap_or(0));
                    } else {
                        payload.extend(flag);
                    }
                    (status, cmd, sub)
                }
                ReplayBlePayload::Audio {
                    status,
                    cmd,
                    sub,
                    slices,
                } => {
                    for &(sequence, mark) in slices {
                        payload.extend_from_slice(&self.audio_payload(
                            sequence,
                            mark,
                            state.status().decrypt_ready,
                        ));
                    }
                    (status, cmd, sub)
                }
            };
            let start = notification.len();
            append_rx_frame(&mut notification, status, cmd, sub, &payload)?;
            if index < preview_until {
                if let Some(preview) = &mut preview {
                    let packet = DecodedPacket::from_bytes(&notification[start..]);
                    preview.ingest_ble_frame(&packet, now);
                }
            }
        }
        Ok(notification)
    }

    fn build_audio_run_notification(
        &self,
        packet: [u8; 3],
        mut sequence: u64,
        slices_per_frame: &[u16],
        encrypted: bool,
        notification: &mut Vec<u8>,
        payload: &mut Vec<u8>,
    ) -> Result<u64, String> {
        let [status, cmd, sub] = packet;
        notification.clear();
        for &slices in slices_per_frame {
            payload.clear();
            for _ in 0..slices {
                payload.extend_from_slice(&self.audio_payload(sequence as u32, 0, encrypted));
                sequence += 1;
            }
            append_rx_frame(notification, status, cmd, sub, payload)?;
        }
        Ok(sequence)
    }

    fn audio_payload(&self, sequence: u32, mark: u8, encrypted: bool) -> [u8; SLICE_RECORD_BYTES] {
        let mut payload = [0; SLICE_RECORD_BYTES];
        payload[..4].copy_from_slice(&sequence.to_le_bytes());
        payload[4] = mark;
        let opus = &mut payload[5..5 + OPUS_FRAME_BYTES];
        opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        if encrypted {
            self.audio_cipher
                .decrypt_contiguous_in_place(opus, sequence);
        }
        payload
    }
}

fn append_rx_frame(
    out: &mut Vec<u8>,
    status: u8,
    cmd: u8,
    sub: u8,
    payload: &[u8],
) -> Result<(), String> {
    let len = u16::try_from(10 + payload.len()).map_err(|_| "BLE 回放帧过长")?;
    let start = out.len();
    out.extend_from_slice(&RX_MAGIC);
    out.extend_from_slice(&[status, cmd, sub]);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    out.push(ProtocolFrame::checksum(&out[start..]));
    Ok(())
}

impl DeviceHub {
    pub(crate) fn new_ble_replay() -> Result<BleReplay, String> {
        BleReplay::new()
    }

    pub(crate) fn sync_ble_replay_outbound(&mut self, replay: &mut BleReplay) {
        let active = self.session.status().handshake_keypair_active;
        replay.observe_outbound(active, self.outbound.drain(..));
    }

    pub(crate) fn build_ble_replay_notification(
        &self,
        replay: &mut BleReplay,
        frames: &[ScrubbedBleFrame],
        now: u64,
    ) -> Result<Vec<u8>, String> {
        replay.build_notification(&self.session, frames, now)
    }

    pub(crate) fn build_ble_audio_run_notification(
        &self,
        replay: &BleReplay,
        packet: [u8; 3],
        sequence: u64,
        slices_per_frame: &[u16],
        notification: &mut Vec<u8>,
        payload: &mut Vec<u8>,
    ) -> Result<u64, String> {
        let encrypted = self.session.status().decrypt_ready;
        replay.build_audio_run_notification(
            packet,
            sequence,
            slices_per_frame,
            encrypted,
            notification,
            payload,
        )
    }
}
