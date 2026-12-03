use super::*;
use crate::commands::{DeviceCommands, RxCmd};
use crate::frame::{read_u32_le, DecodedPacket};
use crate::slice_marks::SliceMark;
use crate::transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES, TransportSliceProcessor};
use crate::wav::OpusWave;

impl TransportSession {
    /// Extracts verified BLE frames in order and retains any incomplete notification tail.
    pub fn reassemble_ble_frames(&mut self, chunk: &[u8]) -> Vec<DecodedPacket> {
        self.reassembler.ingest(chunk)
    }

    /// Applies one frame returned by `reassemble_ble_frames`.
    /// Callers can checkpoint a capture before applying the next frame.
    pub fn ingest_ble_frame(
        &mut self,
        packet: &DecodedPacket,
        now_epoch_sec: u64,
    ) -> SessionIngestOutcome {
        let mut outcome = SessionIngestOutcome {
            frames_decoded: 1,
            ..SessionIngestOutcome::default()
        };
        self.handle_ble_frame(packet, now_epoch_sec, &mut outcome);
        outcome
    }

    pub(super) fn handle_ble_frame(
        &mut self,
        pkt: &DecodedPacket,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
        match (pkt.cmd_type, pkt.cmd_id) {
            (RxCmd::ENCRYPT_TYPE, RxCmd::ENCRYPT_HANDSHAKE_ID) => {
                self.handle_handshake_packet(pkt, outcome);
            }
            (RxCmd::DEVICE_INFO_TYPE, RxCmd::DEVICE_INFO_ID) => {
                self.handle_device_info_packet(pkt, now_epoch_sec, outcome);
            }
            (RxCmd::AUDIO_TYPE, RxCmd::AUDIO_REALTIME_START_ID)
            | (RxCmd::AUDIO_TYPE, RxCmd::AUDIO_CONTROL_ID) => {
                self.handle_audio_control_packet(pkt, now_epoch_sec, outcome);
            }
            (RxCmd::TRANSPORT_TYPE, RxCmd::FILE_LIST_LEGACY_ID)
            | (RxCmd::TRANSPORT_TYPE, RxCmd::FILE_LIST_NO_END_ID)
            | (RxCmd::TRANSPORT_TYPE, RxCmd::FILE_LIST_ID)
            | (RxCmd::TRANSPORT_TYPE_ALT, RxCmd::FILE_LIST_ID) => {
                self.handle_catalog_page_packet(pkt, now_epoch_sec, outcome);
            }
            (RxCmd::TRANSPORT_TYPE, RxCmd::RECORD_STATUS_ID) => {
                self.handle_record_status_packet(pkt, now_epoch_sec, outcome);
            }
            (RxCmd::TRANSPORT_TYPE, RxCmd::FILE_HEAD_ID)
            | (RxCmd::TRANSPORT_TYPE_ALT, RxCmd::FILE_HEAD_ID) => {
                self.handle_file_head_packet(pkt, now_epoch_sec, outcome);
            }
            (RxCmd::TRANSPORT_TYPE, RxCmd::FILE_SLICE_ID)
            | (RxCmd::TRANSPORT_TYPE, RxCmd::FILE_SLICE_MARK_ID)
            | (RxCmd::TRANSPORT_TYPE_ALT, RxCmd::FILE_SLICE_ID)
            | (RxCmd::TRANSPORT_TYPE_ALT, RxCmd::FILE_SLICE_MARK_ID) => {
                self.handle_file_slice_packet(pkt, outcome);
            }
            (RxCmd::TRANSPORT_TYPE, RxCmd::FILE_DONE_ID)
            | (RxCmd::TRANSPORT_TYPE_ALT, RxCmd::FILE_DONE_ID) => {
                self.handle_file_done_packet(now_epoch_sec, outcome);
            }
            (RxCmd::TRANSPORT_TYPE, RxCmd::DELETE_ID)
            | (RxCmd::TRANSPORT_TYPE_ALT, RxCmd::DELETE_ID) => {
                self.handle_delete_packet(pkt, outcome);
            }
            _ => {}
        }
    }

    pub(super) fn handle_audio_control_packet(
        &mut self,
        pkt: &DecodedPacket,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
            if !pkt.payload.is_empty() {
                let (fid, state) = if pkt.cmd_id == RxCmd::AUDIO_REALTIME_START_ID
                    && pkt.payload.len() >= 5
                    && read_u32_le(&pkt.payload, 0) > 2
                    && pkt.payload[4] <= 2
                {
                    (read_u32_le(&pkt.payload, 0), pkt.payload[4])
                } else if pkt.cmd_id == RxCmd::AUDIO_REALTIME_START_ID
                    && pkt.payload.len() == 4
                {
                    (read_u32_le(&pkt.payload, 0), 1)
                } else {
                    (0, pkt.payload[0])
                };
                if self.observe_realtime_pause(state, (fid > 0).then_some(fid), now_epoch_sec, outcome) {
                    return;
                }
                if state == 1 {
                    self.device_recording_active = true;
                    if fid > 0 {
                        if let Some(tx) = self.enter_or_resume_realtime_stream_at(
                            fid,
                            0,
                            now_epoch_sec,
                        ) {
                            outcome.outbound_tx_frames.push(tx);
                            outcome.transfer_updated = true;
                        }
                    } else if let Some(active_fid) = self
                        .active_file_id
                        .filter(|&id| id > 0 && self.active_is_realtime)
                    {
                        if self.is_realtime_quiet_draining() {
                            if let Some(tx) = self.enter_or_resume_realtime_stream_at(
                                active_fid,
                                0,
                                now_epoch_sec,
                            ) {
                                outcome.outbound_tx_frames.push(tx);
                                outcome.transfer_updated = true;
                            }
                        }
                    } else {
                        self.pending_realtime_subscribe = true;
                        if self.is_catalog_loading() {
                            if !self.catalog_started_for_subscribe {
                                self.catalog_refresh_queued = true;
                            }
                        } else {
                            self.catalog_started_for_subscribe = true;
                            let tx = self.request_full_catalog();
                            if !tx.is_empty() {
                                outcome.outbound_tx_frames.push(tx);
                            }
                        }
                        outcome.transfer_updated = true;
                    }
                } else if state == 0 || state == 2 {
                    self.device_recording_active = false;
                    outcome.recording_stopped = true;
                    self.pending_realtime_subscribe = false;
                    if self.active_is_realtime {
                        if let Some(active_fid) = self.active_file_id.filter(|&id| id > 0) {
                            self.runtime_state = TransferRuntimeState::StreamingRealtime {
                                file_id: active_fid,
                                quiet_drain_elapsed_ms: Some(0),
                            };
                            self.transfer.quiet_draining = true;
                        }
                    }
                    if state == 0 {
                        if self.is_catalog_loading() {
                            self.catalog_refresh_queued = true;
                        } else {
                            outcome
                                .outbound_tx_frames
                                .push(DeviceCommands::list_files_with_end_time(0));
                        }
                    }
                    outcome.transfer_updated = true;
                }
            }

    }

    pub(super) fn handle_record_status_packet(
        &mut self,
        pkt: &DecodedPacket,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
            if pkt.payload.len() >= 4 {
                let fid = read_u32_le(&pkt.payload, 0);
                let state = if pkt.payload.len() == 5 && pkt.payload[4] <= 2 {
                    pkt.payload[4]
                } else if fid > 0 {
                    1
                } else {
                    0
                };
                if self.observe_realtime_pause(state, (fid > 0).then_some(fid), now_epoch_sec, outcome) {
                    return;
                }
                if state == 1 {
                    self.device_recording_active = true;
                    if fid > 0 {
                        if let Some(tx) = self.enter_or_resume_realtime_stream_at(
                            fid,
                            0,
                            now_epoch_sec,
                        ) {
                            outcome.outbound_tx_frames.push(tx);
                            outcome.transfer_updated = true;
                        }
                    } else if let Some(active_fid) = self
                        .active_file_id
                        .filter(|&id| id > 0 && self.active_is_realtime)
                    {
                        if let Some(tx) = self.enter_or_resume_realtime_stream_at(
                            active_fid,
                            0,
                            now_epoch_sec,
                        ) {
                            outcome.outbound_tx_frames.push(tx);
                            outcome.transfer_updated = true;
                        }
                    } else {
                        self.pending_realtime_subscribe = true;
                        if self.is_catalog_loading() {
                            if !self.catalog_started_for_subscribe {
                                self.catalog_refresh_queued = true;
                            }
                        } else {
                            self.catalog_started_for_subscribe = true;
                            let tx = self.request_full_catalog();
                            if !tx.is_empty() {
                                outcome.outbound_tx_frames.push(tx);
                            }
                        }
                        outcome.transfer_updated = true;
                    }
                } else if state == 0 || state == 2 {
                    self.device_recording_active = false;
                    outcome.recording_stopped = true;
                    self.pending_realtime_subscribe = false;
                    if self.active_is_realtime {
                        if let Some(active_fid) =
                            self.active_file_id.or_else(|| (fid > 0).then_some(fid))
                        {
                            self.runtime_state = TransferRuntimeState::StreamingRealtime {
                                file_id: active_fid,
                                quiet_drain_elapsed_ms: Some(0),
                            };
                            self.transfer.quiet_draining = true;
                        }
                    }
                    if state == 0 {
                        if self.is_catalog_loading() {
                            self.catalog_refresh_queued = true;
                        } else {
                            outcome
                                .outbound_tx_frames
                                .push(DeviceCommands::list_files_with_end_time(0));
                        }
                    }
                    outcome.transfer_updated = true;
                }
            } else if pkt.payload.len() == 1 {
                let state = pkt.payload[0];
                if self.observe_realtime_pause(state, None, now_epoch_sec, outcome) {
                    return;
                }
                if state == 1 {
                    self.device_recording_active = true;
                    if let Some(fid) = self
                        .active_file_id
                        .filter(|&id| id > 0 && self.active_is_realtime)
                    {
                        if let Some(tx) =
                            self.enter_or_resume_realtime_stream_at(fid, 0, now_epoch_sec)
                        {
                            outcome.outbound_tx_frames.push(tx);
                            outcome.transfer_updated = true;
                        }
                    } else {
                        self.pending_realtime_subscribe = true;
                        if self.is_catalog_loading() {
                            if !self.catalog_started_for_subscribe {
                                self.catalog_refresh_queued = true;
                            }
                        } else {
                            self.catalog_started_for_subscribe = true;
                            let frame = self.request_full_catalog();
                            if !frame.is_empty() {
                                outcome.outbound_tx_frames.push(frame);
                            }
                        }
                        outcome.transfer_updated = true;
                    }
                } else if state == 0 || state == 2 {
                    self.device_recording_active = false;
                    outcome.recording_stopped = true;
                    self.pending_realtime_subscribe = false;
                    if self.active_is_realtime {
                        if let Some(fid) = self.active_file_id {
                            self.runtime_state = TransferRuntimeState::StreamingRealtime {
                                file_id: fid,
                                quiet_drain_elapsed_ms: Some(0),
                            };
                            self.transfer.quiet_draining = true;
                        }
                    }
                    if state == 0 {
                        let frame = self.request_full_catalog();
                        if !frame.is_empty() {
                            outcome.outbound_tx_frames.push(frame);
                        }
                    }
                    outcome.transfer_updated = true;
                }
            }

    }

    pub(super) fn handle_file_head_packet(
        &mut self,
        pkt: &DecodedPacket,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
            if let Some(head) = self.parse_any_file_head(&pkt.raw) {
                let err = head.secret.error_code;
                if self.active_is_realtime && err != 0 && err != 0xFF {
                    self.transfer.error_code = err;
                    outcome.transfer_updated = true;
                    return;
                }
                if err != 0 && err != 0xFF {
                    self.runtime_state = TransferRuntimeState::Failed {
                        file_id: head.secret.file_id,
                        error_code: err,
                    };
                    self.active_file_id = None;
                    self.active_is_realtime = false;
                    self.active_file_key = None;
                    self.active_nonce = None;
                    self.clear_active_file_decryptor();
                    self.opus_buffer.clear();
                    self.marks_ms.clear();
                    self.stream_base_slices = 0;
                    self.transfer.phase = TransferPhaseTag::Failed;
                    self.transfer.error_code = err;
                    outcome.transfer_updated = true;
                    return;
                }

                let was_realtime_for_file = self.active_is_realtime
                    && self.active_file_id == Some(head.secret.file_id);
                let starting_realtime_for_file = self.device_recording_active
                    && (self.active_file_id == Some(head.secret.file_id)
                        || self.pending_realtime_subscribe);
                let is_offline_pull =
                    matches!(self.transfer.phase, TransferPhaseTag::PullingOffline)
                        || (self.active_file_id.is_some() && !self.active_is_realtime);
                if is_offline_pull && head.unfinished {
                    self.reset_active_transfer();
                    outcome.transfer_updated = true;
                    return;
                }

                let is_resuming_same_file = self.active_file_id
                    == Some(head.secret.file_id)
                    && !self.opus_buffer.is_empty();
                if !is_resuming_same_file
                    && self.active_file_id != Some(head.secret.file_id)
                {
                    self.stream_base_slices = 0;
                }
                let retries_used = if self.active_file_id == Some(head.secret.file_id) {
                    match self.runtime_state {
                        TransferRuntimeState::PullingOffline { retries_used, .. }
                        | TransferRuntimeState::Suspended { retries_used, .. } => {
                            retries_used
                        }
                        _ => self.transfer.retry_count,
                    }
                } else {
                    0
                };
                if !is_resuming_same_file {
                    if self.active_is_realtime
                        && self.active_file_id.is_some()
                        && self.active_file_id != Some(head.secret.file_id)
                    {
                        if let Some(file_id) = self.finalize_active_transfer(now_epoch_sec) {
                            outcome.finalized_file_id = Some(file_id);
                        }
                    }
                    self.opus_buffer.clear();
                    self.marks_ms.clear();
                    if let Some(dec) = self.live_decoder_16k.as_mut() {
                        dec.reset();
                    }
                }
                let is_realtime =
                    head.unfinished || was_realtime_for_file || starting_realtime_for_file;
                if is_realtime && !was_realtime_for_file {
                    if self.catalog_started_for_subscribe {
                        self.catalog_load_phase = CatalogLoadPhase::Idle;
                        self.catalog_started_for_subscribe = false;
                        self.catalog_refresh_queued = false;
                    }
                    self.capture_events.push_back(CaptureEvent::Started {
                        file_id: head.secret.file_id,
                    });
                }
                self.active_file_id = Some(head.secret.file_id);
                if !self.file_decryption.contains_key(&head.secret.file_id)
                    && self.file_decryption.len() >= MAX_FILE_DECRYPTION_ENTRIES
                {
                    if let Some(&evict_id) = self
                        .file_decryption
                        .keys()
                        .find(|&&id| Some(id) != self.active_file_id)
                    {
                        self.file_decryption.remove(&evict_id);
                    }
                }
                if let Some(key) = head.file_key {
                    self.file_decryption.insert(
                        head.secret.file_id,
                        FileDecryption::Ready {
                            key,
                            nonce: head.secret.nonce,
                        },
                    );
                } else if !head.secret.encrypted_file_key.is_empty() {
                    self.file_decryption
                        .entry(head.secret.file_id)
                        .or_insert(FileDecryption::AwaitingKey);
                }
                self.bind_file_decryption(head.secret.file_id);
                self.active_is_realtime = is_realtime;
                let received_wire = if is_realtime {
                    self.total_slice_offset()
                        .saturating_mul(SLICE_RECORD_BYTES as u32)
                } else {
                    self.received_slice_count()
                        .saturating_mul(SLICE_RECORD_BYTES as u32)
                };
                if is_realtime {
                    self.pending_realtime_subscribe = false;
                    self.runtime_state = TransferRuntimeState::StreamingRealtime {
                        file_id: head.secret.file_id,
                        quiet_drain_elapsed_ms: None,
                    };
                    self.transfer = TransferProgress {
                        phase: TransferPhaseTag::StreamingRealtime,
                        file_id: head.secret.file_id,
                        received_wire_bytes: received_wire,
                        expected_wire_bytes: 0,
                        mark_count: self.marks_ms.len() as u32,
                        error_code: 0,
                        retry_count: 0,
                        quiet_draining: false,
                    };
                } else {
                    let expected = head.secret.file_size.max(received_wire);
                    self.runtime_state = TransferRuntimeState::PullingOffline {
                        file_id: head.secret.file_id,
                        expected_wire_bytes: expected,
                        inactivity_ms: 0,
                        retries_used,
                    };
                    self.transfer = TransferProgress {
                        phase: TransferPhaseTag::PullingOffline,
                        file_id: head.secret.file_id,
                        received_wire_bytes: received_wire,
                        expected_wire_bytes: expected,
                        mark_count: self.marks_ms.len() as u32,
                        error_code: 0,
                        retry_count: retries_used,
                        quiet_draining: false,
                    };
                }
                if matches!(
                    self.file_decryption.get(&head.secret.file_id),
                    Some(FileDecryption::AwaitingKey)
                ) {
                    self.transfer.error_code = TRANSFER_ERR_FILE_DECRYPTION;
                    if !is_realtime {
                        self.runtime_state = TransferRuntimeState::Failed {
                            file_id: head.secret.file_id,
                            error_code: TRANSFER_ERR_FILE_DECRYPTION,
                        };
                        self.transfer.phase = TransferPhaseTag::Failed;
                    }
                }
                outcome.transfer_updated = true;
            }

    }

    pub(super) fn handle_file_slice_packet(
        &mut self,
        pkt: &DecodedPacket,
        outcome: &mut SessionIngestOutcome,
    ) {
            let Some(fid) = self.active_file_id else {
                return;
            };
            if matches!(
                self.file_decryption.get(&fid),
                Some(FileDecryption::AwaitingKey)
            ) {
                return;
            }
            if let TransferRuntimeState::StreamingRealtime {
                quiet_drain_elapsed_ms: Some(waited),
                ..
            } = &mut self.runtime_state
            {
                *waited = 0;
            }
            let min_seq = if self.active_is_realtime {
                self.total_slice_offset()
            } else {
                self.received_slice_count()
            };
            let require_contiguous = !self.active_is_realtime;
            let dec = self.resolve_active_file_decryptor();
            let batch = TransportSliceProcessor::unpack_frame_from(
                &pkt.raw,
                dec,
                min_seq,
                require_contiguous,
            );
            if batch.slice_count > 0 {
                if self
                    .opus_buffer
                    .len()
                    .saturating_add(batch.opus_bytes.len())
                    > MAX_OPUS_BUFFER_BYTES
                {
                    let was_realtime = self.active_is_realtime;
                    self.runtime_state = TransferRuntimeState::Failed {
                        file_id: fid,
                        error_code: TRANSFER_ERR_BUFFER_LIMIT,
                    };
                    self.active_file_id = None;
                    self.active_is_realtime = false;
                    self.active_file_key = None;
                    self.active_nonce = None;
                    self.clear_active_file_decryptor();
                    self.opus_buffer = Vec::new();
                    self.marks_ms.clear();
                    self.stream_base_slices = 0;
                    self.transfer.phase = TransferPhaseTag::Failed;
                    self.transfer.error_code = TRANSFER_ERR_BUFFER_LIMIT;
                    self.transfer.quiet_draining = false;
                    if was_realtime {
                        self.capture_events.push_back(CaptureEvent::Finished {
                            file_id: fid,
                            saved: false,
                        });
                    }
                    outcome.transfer_updated = true;
                    return;
                }
                self.opus_buffer.extend_from_slice(&batch.opus_bytes);
                for seq in batch.marked_sequences {
                    let rel_seq = seq.saturating_sub(if self.active_is_realtime {
                        self.stream_base_slices
                    } else {
                        0
                    });
                    let ms = SliceMark::position_ms(rel_seq);
                    if self.marks_ms.len() < MAX_MARKS_PER_FILE && !self.marks_ms.contains(&ms) {
                        self.marks_ms.push(ms);
                        outcome.new_marks_ms.push(ms);
                    }
                }
                self.marks_ms.sort_unstable();
                if self.active_is_realtime {
                    if self.live_decoder_16k.is_none() {
                        if let Some(factory) = self.decoder_factory {
                            self.live_decoder_16k = factory(ASR_SAMPLE_RATE);
                        }
                    }
                    if let Some(live_dec) = self.live_decoder_16k.as_mut() {
                        let mut pcm16 = Vec::new();
                        for frame in batch.opus_bytes.as_chunks::<OPUS_FRAME_BYTES>().0 {
                            let _ = OpusWave::decode_frame_into(
                                live_dec.as_mut(),
                                frame,
                                &mut pcm16,
                            );
                        }
                        if !pcm16.is_empty() {
                            self.capture_events.push_back(CaptureEvent::Audio {
                                file_id: fid,
                                pcm16,
                            });
                        }
                    }
                }
                let new_received = if self.active_is_realtime {
                    self.total_slice_offset()
                        .saturating_mul(SLICE_RECORD_BYTES as u32)
                } else {
                    self.received_slice_count()
                        .saturating_mul(SLICE_RECORD_BYTES as u32)
                };
                if self.active_is_realtime {
                    let drain = if self.is_realtime_quiet_draining() {
                        Some(0)
                    } else {
                        None
                    };
                    self.runtime_state = TransferRuntimeState::StreamingRealtime {
                        file_id: fid,
                        quiet_drain_elapsed_ms: drain,
                    };
                    self.transfer = TransferProgress {
                        phase: TransferPhaseTag::StreamingRealtime,
                        file_id: fid,
                        received_wire_bytes: new_received,
                        expected_wire_bytes: 0,
                        mark_count: self.marks_ms.len() as u32,
                        error_code: 0,
                        retry_count: 0,
                        quiet_draining: drain.is_some(),
                    };
                } else {
                    let expected = self.transfer.expected_wire_bytes.max(new_received);
                    self.runtime_state = TransferRuntimeState::PullingOffline {
                        file_id: fid,
                        expected_wire_bytes: expected,
                        inactivity_ms: 0,
                        retries_used: 0,
                    };
                    self.transfer = TransferProgress {
                        phase: TransferPhaseTag::PullingOffline,
                        file_id: fid,
                        received_wire_bytes: new_received,
                        expected_wire_bytes: expected,
                        mark_count: self.marks_ms.len() as u32,
                        error_code: 0,
                        retry_count: 0,
                        quiet_draining: false,
                    };
                }
                outcome.slices_unpacked_count = outcome
                    .slices_unpacked_count
                    .saturating_add(batch.slice_count as u32);
                outcome.transfer_updated = true;
            }

    }

    pub(super) fn handle_file_done_packet(
        &mut self,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
            if !self.active_is_realtime
                && self.transfer.expected_wire_bytes > 0
                && self.transfer.received_wire_bytes < self.transfer.expected_wire_bytes
            {
                return;
            }
            if let Some(file_id) = self.finalize_active_transfer(now_epoch_sec) {
                outcome.finalized_file_id = Some(file_id);
                outcome.transfer_updated = true;
            }

    }

    pub(super) fn handle_delete_packet(
        &mut self,
        pkt: &DecodedPacket,
        outcome: &mut SessionIngestOutcome,
    ) {
            let success = pkt.is_success();
            let deleted_fid = if pkt.payload.len() >= 4 {
                read_u32_le(&pkt.payload, 0)
            } else {
                0
            };
            if success {
                if deleted_fid > 0 {
                    self.remove_catalog_entry(deleted_fid);
                    outcome.catalog_updated = true;
                } else if !self.device_recording_active
                    && self.active_file_id.is_none()
                    && !self.is_catalog_loading()
                {
                    let tx = self.request_full_catalog();
                    if !tx.is_empty() {
                        outcome.outbound_tx_frames.push(tx);
                    }
                    outcome.transfer_updated = true;
                }
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::DeviceCrypto;
    use crate::transport::UNFINISHED_FILE_SIZE;

    fn build_head_frame(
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
        let mut head_payload = Vec::with_capacity(87);
        head_payload.extend_from_slice(&file_id.to_le_bytes());
        head_payload.extend_from_slice(&file_size.to_le_bytes());
        head_payload.extend_from_slice(file_nonce);
        head_payload.extend_from_slice(&enc_file_key);
        head_payload.extend_from_slice(&session_nonce);
        head_payload.push(0);
        TransportSession::build_rx_frame(0x1A, 0x07, &head_payload)
    }

    fn build_encrypted_slice_frame(
        file_key: &[u8; 32],
        file_nonce: &[u8; 16],
        seq: u32,
        plain_frame: &[u8; OPUS_FRAME_BYTES],
    ) -> Vec<u8> {
        let decryptor = AesCtrStreamDecrypt::new(file_key, file_nonce).unwrap();
        let mut payload = Vec::with_capacity(SLICE_RECORD_BYTES);
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(0x00);
        let mut cipher = *plain_frame;
        decryptor.decrypt_contiguous_in_place(&mut cipher, seq);
        payload.extend_from_slice(&cipher);
        payload.push(0x00);
        TransportSession::build_rx_frame(0x1A, 0x08, &payload)
    }

    fn make_plain_frame(seed: u8) -> [u8; OPUS_FRAME_BYTES] {
        let mut frame = [0u8; OPUS_FRAME_BYTES];
        frame[..REAL_OPUS_20MS_440HZ_PACKET.len()]
            .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        frame[1] ^= seed;
        frame
    }

    #[test]
    fn encrypted_slice_stream_reuses_cached_decryptor_across_packets_retransmits_and_key_switches() {
        let session_key = [0x11u8; 32];
        let file_key_a = [0x22u8; 32];
        let file_nonce_a = [0x33u8; 16];
        let file_key_b = [0x44u8; 32];
        let file_nonce_b = [0x55u8; 16];

        let mut session = TransportSession::new();
        session.set_session_key(session_key);
        let head_a = build_head_frame(&session_key, 101, 6 * SLICE_RECORD_BYTES as u32, &file_key_a, &file_nonce_a);
        session.ingest_ble_chunk(&head_a, 1_000);
        assert_eq!(session.decryptor_builds, 0);

        let mut expected_a = Vec::with_capacity(6 * OPUS_FRAME_BYTES);
        for seq in 0..6u32 {
            let plain = make_plain_frame(seq as u8 + 1);
            expected_a.extend_from_slice(&plain);
            let pkt = build_encrypted_slice_frame(&file_key_a, &file_nonce_a, seq, &plain);
            let out = session.ingest_ble_chunk(&pkt, 1_000 + u64::from(seq));
            assert_eq!(out.slices_unpacked_count, 1);
        }
        assert_eq!(session.opus_buffer, expected_a);
        assert_eq!(
            session.decryptor_builds, 1,
            "6 consecutive encrypted BLE packets must construct AesCtrStreamDecrypt only once"
        );

        let dup_pkt = build_encrypted_slice_frame(&file_key_a, &file_nonce_a, 2, &make_plain_frame(3));
        let dup_out = session.ingest_ble_chunk(&dup_pkt, 1_010);
        assert_eq!(dup_out.slices_unpacked_count, 0);
        assert_eq!(session.opus_buffer, expected_a);
        assert_eq!(session.decryptor_builds, 1);

        let head_b = build_head_frame(&session_key, 102, 2 * SLICE_RECORD_BYTES as u32, &file_key_b, &file_nonce_b);
        session.ingest_ble_chunk(&head_b, 1_020);
        let plain_b0 = make_plain_frame(99);
        let pkt_b0 = build_encrypted_slice_frame(&file_key_b, &file_nonce_b, 0, &plain_b0);
        let out_b = session.ingest_ble_chunk(&pkt_b0, 1_021);
        assert_eq!(out_b.slices_unpacked_count, 1);
        assert_eq!(session.opus_buffer, plain_b0.as_slice());
        assert_eq!(
            session.decryptor_builds, 2,
            "switching to a different file key must rebuild AesCtrStreamDecrypt once"
        );
        assert!(session.active_file_decryptor.is_some());

        let cloned = session.clone();
        assert!(
            cloned.active_file_decryptor.is_none(),
            "Clone must skip active_file_decryptor cache"
        );
    }

    #[test]
    fn lifecycle_transitions_clear_active_file_decryptor_and_zeroize_buffers() {
        let session_key = [0x11u8; 32];
        let file_key = [0x22u8; 32];
        let file_nonce = [0x33u8; 16];
        let plain = make_plain_frame(7);

        let seed_active = |realtime: bool| -> TransportSession {
            let mut session = TransportSession::new();
            session.set_session_key(session_key);
            let file_size = if realtime {
                UNFINISHED_FILE_SIZE
            } else {
                4 * SLICE_RECORD_BYTES as u32
            };
            let head = build_head_frame(&session_key, 200, file_size, &file_key, &file_nonce);
            session.ingest_ble_chunk(&head, 2_000);
            assert!(session.active_file_decryptor.is_none());
            let pkt = build_encrypted_slice_frame(&file_key, &file_nonce, 0, &plain);
            let out = session.ingest_ble_chunk(&pkt, 2_001);
            assert_eq!(out.slices_unpacked_count, 1);
            assert!(session.active_file_decryptor.is_some());
            session
        };

        let mut s_reset = seed_active(false);
        s_reset.reset_active_transfer();
        assert!(s_reset.active_file_decryptor.is_none());

        let mut s_clear = seed_active(false);
        s_clear.clear_file_decryption();
        assert!(s_clear.active_file_decryptor.is_none());

        let mut s_rebind = seed_active(false);
        s_rebind.bind_file_decryption(200);
        assert!(s_rebind.active_file_decryptor.is_none());

        let mut s_fin = seed_active(false);
        assert!(s_fin.finalize_active_transfer(2_010).is_some());
        assert!(s_fin.active_file_decryptor.is_none());

        let mut s_disc = seed_active(false);
        s_disc.on_disconnected();
        assert!(s_disc.active_file_decryptor.is_none());

        let mut s_intr = seed_active(false);
        s_intr.on_transport_interrupted();
        assert!(s_intr.active_file_decryptor.is_none());

        let mut s_watchdog = seed_active(false);
        for _ in 0..=OFFLINE_MAX_RETRIES {
            s_watchdog.poll_timers(OFFLINE_WATCHDOG_TIMEOUT_MS, 2_100);
        }
        assert_eq!(s_watchdog.transfer.phase, TransferPhaseTag::Failed);
        assert!(s_watchdog.active_file_decryptor.is_none());

        let mut s_quiet = seed_active(true);
        s_quiet.stop_realtime_recording();
        assert!(s_quiet.is_realtime_quiet_draining());
        let drain_out = s_quiet.poll_timers(REALTIME_QUIET_DRAIN_MS, 2_200);
        assert!(drain_out.finalized_file_id.is_some());
        assert!(s_quiet.active_file_decryptor.is_none());

        let mut cached = CachedStreamDecryptor::new(file_key, file_nonce).unwrap();
        assert_eq!(cached.key, file_key);
        assert_eq!(cached.nonce, file_nonce);
        cached.zeroize();
        assert_eq!(cached.key, [0u8; 32]);
        assert_eq!(cached.nonce, [0u8; 16]);
    }

    #[test]
    fn custody_receipts_enforces_upper_bound_under_flood() {
        let mut session = TransportSession::new();
        let digest = "a".repeat(64);
        for fid in 1..=5_000u32 {
            assert!(session.confirm_disk_custody(CustodyReceipt {
                file_id: fid,
                byte_count: 160,
                sha256_hex: digest.clone(),
                fsynced_at_epoch_sec: u64::from(fid),
            }));
        }
        assert!(
            session.custody_receipts.len() <= 4_096,
            "custody_receipts grew unboundedly to {}",
            session.custody_receipts.len()
        );
        assert!(session.has_disk_custody(5_000));
    }

    #[test]
    fn opus_buffer_accepts_recording_beyond_previous_64_mib_limit() {
        let mut session = TransportSession::new();
        let _ = session.begin_offline_pull(300, 10_000_000);
        let old_cap_slices = (64 * 1024 * 1024) / OPUS_FRAME_BYTES;
        session.opus_buffer = vec![0; old_cap_slices * OPUS_FRAME_BYTES];
        let mut payload = (old_cap_slices as u32).to_le_bytes().to_vec();
        payload.push(0);
        payload.extend_from_slice(&make_plain_frame(5));
        payload.push(0);
        let pkt = TransportSession::build_rx_frame(0x1A, 0x08, &payload);
        let out = session.ingest_ble_chunk(&pkt, 3_001);
        assert_eq!(out.slices_unpacked_count, 1);
        assert_eq!(session.transfer.phase, TransferPhaseTag::PullingOffline);
        assert_eq!(session.received_slice_count(), old_cap_slices as u32 + 1);
    }

    #[test]
    fn opus_buffer_enforces_upper_bound_and_fails_transfer_on_overflow() {
        let session_key = [0x11u8; 32];
        let file_key = [0x22u8; 32];
        let file_nonce = [0x33u8; 16];
        let mut session = TransportSession::new();
        session.set_session_key(session_key);
        let head = build_head_frame(
            &session_key,
            300,
            u32::MAX,
            &file_key,
            &file_nonce,
        );
        session.ingest_ble_chunk(&head, 3_000);
        let cap_slices = (256 * 1024 * 1024) / OPUS_FRAME_BYTES;
        session.opus_buffer = vec![0u8; cap_slices * OPUS_FRAME_BYTES];
        session.opus_buffer.truncate((cap_slices - 1) * OPUS_FRAME_BYTES);
        let last_fitting = build_encrypted_slice_frame(
            &file_key,
            &file_nonce,
            cap_slices as u32 - 1,
            &make_plain_frame(4),
        );
        let accepted = session.ingest_ble_chunk(&last_fitting, 3_001);
        assert_eq!(accepted.slices_unpacked_count, 1);
        assert_eq!(session.received_slice_count(), cap_slices as u32);
        let pkt = build_encrypted_slice_frame(
            &file_key,
            &file_nonce,
            cap_slices as u32,
            &make_plain_frame(5),
        );
        let out = session.ingest_ble_chunk(&pkt, 3_001);
        assert_eq!(out.slices_unpacked_count, 0);
        assert!(session.opus_buffer.len() <= 256 * 1024 * 1024);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
    }

    #[test]
    fn catalog_refresh_after_buffer_limit_overflow_does_not_resubscribe_live_file() {
        let session_key = [0x11u8; 32];
        let file_key = [0x22u8; 32];
        let file_nonce = [0x33u8; 16];
        let mut session = TransportSession::new();
        session.set_session_key(session_key);
        session.device_recording_active = true;
        let head = build_head_frame(&session_key, 880, u32::MAX, &file_key, &file_nonce);
        session.ingest_ble_chunk(&head, 3_000);
        let cap_slices = MAX_OPUS_BUFFER_BYTES / OPUS_FRAME_BYTES;
        session.opus_buffer = vec![0u8; cap_slices * OPUS_FRAME_BYTES];
        let overflow_pkt = build_encrypted_slice_frame(
            &file_key,
            &file_nonce,
            cap_slices as u32,
            &make_plain_frame(5),
        );
        session.ingest_ble_chunk(&overflow_pkt, 3_001);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
        assert_eq!(session.transfer.error_code, TRANSFER_ERR_BUFFER_LIMIT);
        assert_eq!(session.active_file_id, None);
        assert!(session.device_recording_active);

        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_le_bytes());
        payload.extend_from_slice(&880u32.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        let catalog_rx = TransportSession::build_rx_frame(0x1B, 0x0E, &payload);
        let refresh_out = session.ingest_ble_chunk(&catalog_rx, 3_002);

        assert!(
            refresh_out.outbound_tx_frames.is_empty(),
            "catalog refresh after buffer-limit failure must not re-subscribe: {:?}",
            refresh_out.outbound_tx_frames
        );
        assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
        assert_eq!(session.transfer.error_code, TRANSFER_ERR_BUFFER_LIMIT);
        assert_eq!(session.active_file_id, None);
    }
}
