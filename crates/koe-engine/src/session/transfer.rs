use super::*;
use crate::commands::DeviceCommands;
use crate::ogg_opus::OggOpus;
use crate::transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES};
use crate::wav::OpusWave;

impl TransportSession {
    pub(super) fn flush_active_offline_staging_checkpoint(&self) {
        if !self.active_is_realtime {
            if let (Some(fid), Some(staging)) = (self.active_file_id, self.offline_staging()) {
                let _ = staging.flush_checkpoint(
                    fid,
                    self.transfer.expected_wire_bytes,
                    &self.marks_ms,
                );
            }
        }
    }

    /// Resets any active file transfer and clears partial buffers.
    pub fn reset_active_transfer(&mut self) {
        self.realtime_pause = RealtimePause::Running;
        self.active_file_id = None;
        self.active_file_key = None;
        self.active_nonce = None;
        self.clear_active_file_decryptor();
        self.active_is_realtime = false;
        self.realtime_stop_kind = RealtimeStopKind::None;
        self.stream_base_slices = 0;
        self.opus_buffer.clear();
        self.staged_offline_slices = 0;
        self.marks_ms.clear();
        if let Some(dec) = self.live_decoder_16k.as_mut() {
            dec.reset();
        }
        self.runtime_state = TransferRuntimeState::Idle;
        self.transfer = TransferProgress::default();
    }


    /// Whether an offline request is awaiting its head or receiving slices.
    #[must_use]
    pub fn is_pulling_offline(&self) -> bool {
        !self.active_is_realtime
            && matches!(self.runtime_state, TransferRuntimeState::PullingOffline { .. })
    }

    /// The offline file being pulled or held for a reconnect decision.
    #[must_use]
    pub fn active_offline_file_id(&self) -> Option<u32> {
        match self.runtime_state {
            TransferRuntimeState::PullingOffline { file_id, .. }
            | TransferRuntimeState::Suspended { file_id, .. } if !self.active_is_realtime => {
                Some(file_id)
            }
            _ => None,
        }
    }

    /// Leave suspended pulls to the host after reconnect. Explicit resume remains available.
    pub fn set_defer_auto_resume(&mut self, defer: bool) {
        self.defer_auto_resume = defer;
    }

    /// Checkpoint the current download and request a link reset before switching files.
    pub fn suspend_offline_pull_for_preemption(&mut self) -> Option<u32> {
        let TransferRuntimeState::PullingOffline {
            file_id, expected_wire_bytes, ..
        } = self.runtime_state else {
            return None;
        };
        if self.active_is_realtime || self.device_recording_active || self.pending_realtime_subscribe {
            return None;
        }
        self.flush_active_offline_staging_checkpoint();
        self.runtime_state = TransferRuntimeState::Suspended {
            file_id,
            expected_wire_bytes,
            retries_used: 1,
        };
        self.transfer.received_wire_bytes = self
            .received_slice_count()
            .saturating_mul(SLICE_RECORD_BYTES as u32);
        self.transfer.error_code = 4;
        self.transfer.retry_count = 1;
        self.transfer.quiet_draining = false;
        Some(file_id)
    }

    /// Release a suspended download while retaining its staged slices for a later pull.
    pub fn clear_suspended_offline_pull(&mut self) -> Option<u32> {
        let TransferRuntimeState::Suspended { file_id, .. } = self.runtime_state else {
            return None;
        };
        if self.active_is_realtime {
            return None;
        }
        self.flush_active_offline_staging_checkpoint();
        self.reset_active_transfer();
        Some(file_id)
    }

    /// Detach the last recorder's transfer and catalog while retaining its
    /// on-disk prefix. Keep the new link's in-flight page request intact.
    pub fn detach_previous_recorder(&mut self, received_catalog: bool) {
        if self.active_offline_file_id().is_some()
            || (!self.active_is_realtime && self.transfer.phase == TransferPhaseTag::Failed)
        {
            self.flush_active_offline_staging_checkpoint();
            self.reset_active_transfer();
        }
        if !received_catalog {
            self.catalog.clear();
            self.raw_catalog.clear();
            self.reset_staged_catalog();
            self.has_complete_catalog = false;
        }
        self.custody_receipts.clear();
        self.paused_on_device = None;
        self.paused_slices.clear();
        self.pre_start_entries.clear();
    }

    // The D3200 can stay busy after realtime capture until the BLE link resets.
    // Only a single unconfirmed request can own an error head with no file ID.
    pub(super) fn suspend_busy_offline_pull(&mut self, response_id: u32) -> bool {
        let TransferRuntimeState::PullingOffline {
            file_id, expected_wire_bytes, head_confirmed: false, retries_used: 0, ..
        } = self.runtime_state else {
            return false;
        };
        if !self.reconnect_on_busy
            || self.connection_phase != ConnectionPhaseTag::Connected
            || self.device_recording_active
            || self.pending_realtime_subscribe
            || (response_id != 0 && response_id != file_id)
        {
            return false;
        }
        self.runtime_state = TransferRuntimeState::Suspended {
            file_id, expected_wire_bytes, retries_used: 1,
        };
        self.transfer.retry_count = 1;
        self.transfer.error_code = 4;
        true
    }

    /// A busy or preempted pull is waiting for a link reset.
    pub fn offline_reconnect_pending(&self) -> bool {
        self.is_offline_pull_suspended() && self.transfer.error_code == 4
    }

    /// Resumes a suspended or active offline pull from `received_slice_count() * 166` wire bytes,
    /// returning the `1A/07` TX frame when an offline file is active.
    pub fn resume_offline_pull(&mut self) -> Option<Vec<u8>> {
        if self.active_is_realtime || self.offline_reconnect_pending() {
            return None;
        }
        let (file_id, expected_wire_bytes, retries_used) = match self.runtime_state {
            TransferRuntimeState::Suspended {
                file_id,
                expected_wire_bytes,
                retries_used,
            }
            | TransferRuntimeState::PullingOffline {
                file_id,
                expected_wire_bytes,
                retries_used,
                ..
            } => (file_id, expected_wire_bytes, retries_used),
            _ => {
                let fid = self.active_file_id?;
                (
                    fid,
                    self.transfer.expected_wire_bytes,
                    self.transfer.retry_count,
                )
            }
        };
        let offset = self
            .received_slice_count()
            .saturating_mul(SLICE_RECORD_BYTES as u32);
        let expected = expected_wire_bytes.max(offset);
        self.active_file_id = Some(file_id);
        self.runtime_state = TransferRuntimeState::PullingOffline {
            file_id,
            expected_wire_bytes: expected,
            inactivity_ms: 0,
            retries_used,
            head_confirmed: false,
            activity_epoch_sec: None,
        };
        self.transfer = TransferProgress {
            phase: TransferPhaseTag::PullingOffline,
            file_id,
            received_wire_bytes: offset,
            expected_wire_bytes: expected,
            mark_count: self.marks_ms.len() as u32,
            error_code: 0,
            retry_count: retries_used,
            quiet_draining: false,
        };
        Some(DeviceCommands::start_transport_audio_file(
            file_id, offset, 0,
        ))
    }


    /// Resumes a realtime stream at an explicit slice offset, returning the `1A/07` TX frame.
    pub fn enter_or_resume_realtime_stream_at(
        &mut self,
        file_id: u32,
        base_slices: u32,
        now_epoch_sec: u64,
    ) -> Option<Vec<u8>> {
        if file_id == 0 {
            return None;
        }
        let is_new_stream = self.active_file_id != Some(file_id) || !self.active_is_realtime;
        if self.active_file_id != Some(file_id) {
            let prev_complete = matches!(self.realtime_stop_kind, RealtimeStopKind::Sealed);
            self.realtime_pause = RealtimePause::Running;
            if self.active_is_realtime && self.active_file_id.is_some() {
                let _ = self.finalize_transfer(now_epoch_sec, prev_complete);
            }
            self.bind_file_decryption(file_id);
            self.opus_buffer.clear();
            self.staged_offline_slices = 0;
            self.marks_ms.clear();
            if let Some(dec) = self.live_decoder_16k.as_mut() {
                dec.reset();
            }
            self.stream_base_slices = base_slices;
        } else if self.opus_buffer.is_empty() && base_slices > self.stream_base_slices {
            self.stream_base_slices = base_slices;
        }
        self.realtime_stop_kind = RealtimeStopKind::None;
        if is_new_stream {
            self.capture_events
                .push_back(CaptureEvent::Started { file_id });
        }
        let offset = self
            .total_slice_offset()
            .saturating_mul(SLICE_RECORD_BYTES as u32);
        self.active_file_id = Some(file_id);
        self.active_is_realtime = true;
        self.device_recording_active = true;
        self.pending_realtime_subscribe = false;
        self.runtime_state = TransferRuntimeState::StreamingRealtime {
            file_id,
            quiet_drain_elapsed_ms: None,
            activity_epoch_sec: None,
        };
        self.transfer = TransferProgress {
            phase: TransferPhaseTag::StreamingRealtime,
            file_id,
            received_wire_bytes: offset,
            expected_wire_bytes: 0,
            mark_count: self.marks_ms.len() as u32,
            error_code: 0,
            retry_count: 0,
            quiet_draining: false,
        };
        Some(DeviceCommands::start_transport_audio_file(
            file_id, offset, 1,
        ))
    }

    /// Starts an app-initiated realtime bean recording (`0x18 0x81 [0x01]` + `0x18 0x82 [0x01]`).
    ///
    /// When `file_id` is `Some(fid)` (`fid > 0`), immediately subscribes to `1A/07` (`realtime_flag = 1`);
    /// otherwise queues `1B/0E` (`list_files_with_end_time(0)`) and sets `pending_realtime_subscribe = true`
    /// so the session subscribes as soon as the catalog or `1A/06` reports the active `file_id`.
    pub fn start_realtime_recording(
        &mut self,
        file_id: Option<u32>,
        now_epoch_ms: u64,
    ) -> SessionIngestOutcome {
        let mut outcome = SessionIngestOutcome::default();
        let now_epoch_sec = (now_epoch_ms / 1_000).max(1);
        self.device_recording_active = true;
        outcome
            .outbound_tx_frames
            .push(DeviceCommands::start_realtime_record_81());
        outcome
            .outbound_tx_frames
            .push(DeviceCommands::start_app_recording());
        if let Some(fid) = file_id.filter(|&id| id > 0) {
            self.clear_paused_on_device(fid);
            if let Some(tx) =
                self.enter_or_resume_realtime_stream_at(fid, 0, now_epoch_sec)
            {
                outcome.outbound_tx_frames.push(tx);
                outcome.transfer_updated = true;
            }
        } else {
            if !self.active_is_realtime {
                self.realtime_stop_kind = RealtimeStopKind::None;
            }
            self.pre_start_entries = self
                .raw_catalog
                .iter()
                .map(|f| (f.file_id, f.clone()))
                .collect();
            self.pending_realtime_subscribe = true;
            if self.is_catalog_loading() {
                self.catalog_refresh_queued = true;
                self.catalog_started_for_subscribe = false;
            } else {
                self.catalog_started_for_subscribe = true;
                let tx = self.request_full_catalog_at(now_epoch_sec);
                if !tx.is_empty() {
                    outcome.outbound_tx_frames.push(tx);
                }
            }
            outcome.transfer_updated = true;
        }
        outcome
    }

    /// Whether the device acknowledged a pause of the current app-controlled stream.
    pub fn realtime_paused(&self) -> bool {
        self.realtime_pause == RealtimePause::Paused
    }

    /// Toggle recording while retaining the current file, decoder, and slice offset.
    pub fn set_realtime_paused(&mut self, pause: bool) -> Option<Vec<u8>> {
        if !self.active_is_realtime || self.active_file_id.is_none() || self.transfer.quiet_draining
        {
            return None;
        }
        match (pause, self.realtime_pause) {
            (true, RealtimePause::Running | RealtimePause::Requested) => {
                self.realtime_pause = RealtimePause::Requested;
                Some(DeviceCommands::pause_record())
            }
            (false, RealtimePause::Paused) => Some(DeviceCommands::start_app_recording()),
            _ => None,
        }
    }

    // Ending a session also sends 18/82 [2]. Only a requested in-session pause
    // keeps the stream open after its acknowledgement.
    pub(super) fn observe_realtime_pause(
        &mut self,
        state: u8,
        file_id: Option<u32>,
        now: u64,
        outcome: &mut SessionIngestOutcome,
    ) -> bool {
        if self.realtime_pause == RealtimePause::Running {
            return false;
        }
        if state == 0 || file_id.is_some_and(|id| Some(id) != self.active_file_id) {
            self.realtime_pause = RealtimePause::Running;
            return false;
        }
        if state == 2 {
            self.realtime_pause = RealtimePause::Paused;
            self.sync_telemetry_recording_status(2);
            if let Some(fid) = file_id.filter(|&id| id > 0).or(self.active_file_id) {
                self.record_paused_on_device(fid, self.stream_base_slices, self.total_slice_offset());
            }
            outcome.transfer_updated = true;
            return true;
        }
        if state == 1 && self.realtime_paused() {
            self.realtime_pause = RealtimePause::Running;
            self.sync_telemetry_recording_status(1);
            if let Some(frame) = self.active_file_id.and_then(|id| {
                self.enter_or_resume_realtime_stream_at(id, self.paused_slices_for(id), now)
            }) {
                outcome.outbound_tx_frames.push(frame);
                outcome.transfer_updated = true;
                return true;
            }
        }
        false
    }

    /// Stops/pauses an active realtime bean recording (`0x18 0x82 [0x02]`) and enters the
    /// 2,000 ms quiet-drain window before finalization.
    pub fn stop_realtime_recording(&mut self) -> SessionIngestOutcome {
        self.realtime_pause = RealtimePause::Running;
        let mut outcome = SessionIngestOutcome::default();
        self.device_recording_active = false;
        self.pending_realtime_subscribe = false;
        self.pre_start_entries.clear();
        if self.realtime_stop_kind != RealtimeStopKind::Sealed {
            self.note_realtime_stop_state(2, self.active_file_id);
        }
        outcome
            .outbound_tx_frames
            .push(DeviceCommands::pause_record());
        if self.active_is_realtime {
            if let Some(fid) = self.active_file_id {
                self.runtime_state = TransferRuntimeState::StreamingRealtime {
                    file_id: fid,
                    quiet_drain_elapsed_ms: Some(0),
                    activity_epoch_sec: None,
                };
                self.transfer.quiet_draining = true;
                outcome.transfer_updated = true;
            }
        }
        outcome
    }

    pub(in crate::session) fn sync_telemetry_recording_status(&mut self, state: u8) {
        if state <= 2 {
            if let Some(t) = self.telemetry.as_mut() {
                t.recording_status = state;
            }
        }
    }

    pub(in crate::session) fn note_realtime_stop_state(
        &mut self,
        state: u8,
        explicit_fid: Option<u32>,
    ) {
        self.sync_telemetry_recording_status(state);
        match state {
            0 => {
                if self.active_file_id.is_some() {
                    self.realtime_stop_kind = RealtimeStopKind::Sealed;
                } else {
                    self.realtime_stop_kind = RealtimeStopKind::None;
                }
                if !self.active_is_realtime {
                    if let Some(fid) = explicit_fid.filter(|&id| id > 0) {
                        self.clear_paused_on_device(fid);
                    }
                }
            }
            2 => {
                self.realtime_stop_kind = RealtimeStopKind::Paused;
                if let Some(fid) = explicit_fid.filter(|&id| id > 0).or(self.active_file_id) {
                    let captured = if self.active_file_id == Some(fid) {
                        self.total_slice_offset()
                    } else {
                        self.paused_slices_for(fid)
                    };
                    let start = if self.active_file_id == Some(fid) {
                        self.stream_base_slices
                    } else {
                        captured
                    };
                    self.record_paused_on_device(fid, start, captured);
                }
            }
            _ => {}
        }
    }


    /// Prepares an offline file pull for `file_id` and returns the encoded `1A/07` TX frame.
    pub fn begin_offline_pull(&mut self, file_id: u32, duration_ms: u32) -> Vec<u8> {
        self.begin_offline_pull_at(file_id, duration_ms, 0)
    }

    /// Anchor the first watchdog deadline to request time. A coarse host tick
    /// can include seconds of idle time from before the user tapped Download.
    pub fn begin_offline_pull_at(&mut self, file_id: u32, duration_ms: u32, now: u64) -> Vec<u8> {
        if !self.active_is_realtime {
            if let (Some(prev_fid), Some(staging)) = (self.active_file_id, self.offline_staging()) {
                if prev_fid != file_id && self.staged_offline_slices > 0 {
                    let _ = staging.flush_checkpoint(
                        prev_fid,
                        self.transfer.expected_wire_bytes,
                        &self.marks_ms,
                    );
                }
            }
        }
        let staged = self
            .offline_staging()
            .and_then(|s| s.load(file_id).ok().flatten());
        let (resumed_slices, resumed_marks, staged_expected) = match staged {
            Some(meta) if meta.received_slices > 0 => {
                (meta.received_slices, meta.marks_ms, meta.expected_wire_bytes)
            }
            _ => (0, Vec::new(), 0),
        };
        let already_transferred = resumed_slices.saturating_mul(SLICE_RECORD_BYTES as u32);
        let estimated_wire = ((duration_ms / 20).max(1))
            .saturating_mul(SLICE_RECORD_BYTES as u32)
            .max(staged_expected)
            .max(already_transferred);
        self.active_file_id = Some(file_id);
        self.bind_file_decryption(file_id);
        self.active_is_realtime = false;
        self.realtime_stop_kind = RealtimeStopKind::None;
        self.stream_base_slices = 0;
        self.opus_buffer.clear();
        self.staged_offline_slices = resumed_slices;
        self.marks_ms = resumed_marks;
        if let Some(dec) = self.live_decoder_16k.as_mut() {
            dec.reset();
        }
        self.runtime_state = TransferRuntimeState::PullingOffline {
            file_id,
            expected_wire_bytes: estimated_wire,
            inactivity_ms: 0,
            retries_used: 0,
            head_confirmed: false,
            activity_epoch_sec: (now > 0).then_some(now),
        };
        self.transfer = TransferProgress {
            phase: TransferPhaseTag::PullingOffline,
            file_id,
            received_wire_bytes: already_transferred,
            expected_wire_bytes: estimated_wire,
            mark_count: self.marks_ms.len() as u32,
            error_code: 0,
            retry_count: 0,
            quiet_draining: false,
        };
        DeviceCommands::start_transport_audio_file(file_id, already_transferred, 0)
    }


    /// Seals the buffered part of a realtime stream without stopping its producer.
    /// Subsequent slices retain their absolute transfer sequence and start a new bounded part.
    pub fn checkpoint_realtime_segment(
        &mut self,
        now_epoch_sec: u64,
    ) -> Option<FinalizedRecording> {
        self.checkpoint_realtime_prefix(self.received_slice_count(), now_epoch_sec)
    }

    /// Returns the decoded PCM byte count of a buffered realtime suffix.
    /// Unreadable slices contribute no PCM; the live decoder remains untouched.
    pub fn realtime_suffix_pcm_bytes(&self, slices: u32) -> usize {
        let start = self.received_slice_count().saturating_sub(slices) as usize;
        OpusWave::decode_raw_frames_to_pcm16(
            &self.opus_buffer[start * OPUS_FRAME_BYTES..],
            ASR_SAMPLE_RATE,
            self.decoder_factory,
        )
        .map_or(0, |pcm| pcm.len())
    }

    /// Decoder factory for previewing this session's finalized recordings.
    #[must_use]
    pub const fn decoder_factory(&self) -> Option<OpusDecoderFactory> {
        self.decoder_factory
    }

    /// Seals exactly the requested number of buffered realtime slices.
    /// Retains the decoder and the remaining slices, rebasing their bookmarks.
    pub fn checkpoint_realtime_prefix(
        &mut self,
        slices: u32,
        now_epoch_sec: u64,
    ) -> Option<FinalizedRecording> {
        if !self.active_is_realtime || slices == 0 || slices > self.received_slice_count() {
            return None;
        }
        let file_id = self.active_file_id?;
        let duration_ms = crate::slice_marks::SliceMark::position_ms(slices);
        let suffix = self.opus_buffer.split_off(slices as usize * OPUS_FRAME_BYTES);
        let raw_opus_frames = std::mem::replace(&mut self.opus_buffer, suffix);
        let mark_boundary = self.marks_ms.partition_point(|&mark| mark < duration_ms);
        let suffix_marks = self.marks_ms.split_off(mark_boundary);
        let marks_ms = std::mem::replace(&mut self.marks_ms, suffix_marks);
        for mark in &mut self.marks_ms {
            *mark -= duration_ms;
        }
        self.transfer.mark_count = self.marks_ms.len() as u32;
        let ogg_opus_bytes = OggOpus::mux_raw_frames(&raw_opus_frames);
        let recording = FinalizedRecording {
            entry: RecordingEntry {
                id: file_id,
                bean_file_id: file_id,
                created_at_epoch_sec: now_epoch_sec,
                duration_ms,
                byte_count: ogg_opus_bytes.len() as u32,
                marks_ms,
            },
            ogg_opus_bytes,
            raw_opus_frames,
            is_realtime: true,
            is_complete: false,
            base_slice_offset: self.stream_base_slices,
        };
        self.stream_base_slices = self.stream_base_slices.saturating_add(slices);
        Some(recording)
    }

    /// Queues the active Opus stream for disk custody, resets the transfer to
    /// `Idle`, and returns the file ID when there was audio to queue.
    pub fn finalize_active_transfer(&mut self, now_epoch_sec: u64) -> Option<u32> {
        self.finalize_transfer(now_epoch_sec, true)
    }

    pub(super) fn finalize_transfer(&mut self, now_epoch_sec: u64, is_complete: bool) -> Option<u32> {
        let fid = self.active_file_id?;
        self.clear_active_file_decryptor();
        let slice_count = self.received_slice_count();
        let base_slice_offset = self.stream_base_slices;
        if self.active_is_realtime && !is_complete {
            let end_slice = base_slice_offset.saturating_add(slice_count);
            self.record_paused_on_device(fid, base_slice_offset, end_slice);
        } else if is_complete {
            self.clear_paused_on_device(fid);
        }
        if !self.active_is_realtime {
            if let Some(staging) = self.offline_staging() {
                if slice_count == 0 {
                    self.capture_events.push_back(CaptureEvent::Finished {
                        file_id: fid,
                        saved: false,
                    });
                    self.reset_active_transfer();
                    return None;
                }
                let _ = staging.flush_checkpoint(
                    fid,
                    self.transfer.expected_wire_bytes,
                    &self.marks_ms,
                );
                let pcm_duration_ms = u64::from(slice_count) * 20;
                let duration_ms = pcm_duration_ms.max(400);
                let mut marks_ms: Vec<u64> = self
                    .marks_ms
                    .iter()
                    .map(|&m| m.min(pcm_duration_ms))
                    .collect();
                marks_ms.sort_unstable();
                marks_ms.dedup();
                let entry = RecordingEntry {
                    id: fid,
                    bean_file_id: fid,
                    created_at_epoch_sec: now_epoch_sec,
                    duration_ms,
                    byte_count: slice_count.saturating_mul(OPUS_FRAME_BYTES as u32),
                    marks_ms,
                };
                self.finalized_queue.push_back(FinalizedRecording {
                    entry,
                    ogg_opus_bytes: Vec::new(),
                    raw_opus_frames: Vec::new(),
                    is_realtime: false,
                    is_complete,
                    base_slice_offset: self.stream_base_slices,
                });
                self.capture_events.push_back(CaptureEvent::Finished {
                    file_id: fid,
                    saved: true,
                });
                self.reset_active_transfer();
                return Some(fid);
            }
        }
        if self.opus_buffer.is_empty() {
            self.capture_events.push_back(CaptureEvent::Finished {
                file_id: fid,
                saved: false,
            });
            self.reset_active_transfer();
            return None;
        }
        let raw_opus_frames = std::mem::take(&mut self.opus_buffer);
        let ogg_opus_bytes = OggOpus::mux_raw_frames(&raw_opus_frames);
        let pcm_duration_ms = u64::from(slice_count) * 20;
        let duration_ms = pcm_duration_ms.max(400);
        let mut marks_ms: Vec<u64> = self
            .marks_ms
            .iter()
            .map(|&m| m.min(pcm_duration_ms))
            .collect();
        marks_ms.sort_unstable();
        marks_ms.dedup();
        let entry = RecordingEntry {
            id: fid,
            bean_file_id: fid,
            created_at_epoch_sec: now_epoch_sec,
            duration_ms,
            byte_count: ogg_opus_bytes.len() as u32,
            marks_ms,
        };
        self.finalized_queue.push_back(FinalizedRecording {
            entry,
            ogg_opus_bytes,
            raw_opus_frames,
            is_realtime: self.active_is_realtime,
            is_complete,
            base_slice_offset: self.stream_base_slices,
        });
        self.capture_events.push_back(CaptureEvent::Finished {
            file_id: fid,
            saved: true,
        });
        self.reset_active_transfer();
        Some(fid)
    }

    /// Returns `true` when `file_id` is currently active, suspended, or streaming in this session.
    #[must_use]
    pub fn is_file_in_flight(&self, file_id: u32) -> bool {
        self.active_file_id == Some(file_id)
            || matches!(
                self.runtime_state,
                TransferRuntimeState::PullingOffline { file_id: fid, .. }
                    | TransferRuntimeState::Suspended { file_id: fid, .. }
                    | TransferRuntimeState::StreamingRealtime { file_id: fid, .. }
                    if fid == file_id
            )
            || (matches!(
                self.transfer.phase,
                TransferPhaseTag::PullingOffline | TransferPhaseTag::StreamingRealtime
            ) && self.transfer.file_id == file_id)
    }

    pub(super) fn fail_active_transfer(&mut self, file_id: u32, error_code: u8, retry_count: u8) {
        self.runtime_state = TransferRuntimeState::Failed {
            file_id,
            error_code,
        };
        self.active_file_id = None;
        self.active_is_realtime = false;
        self.active_file_key = None;
        self.active_nonce = None;
        self.clear_active_file_decryptor();
        self.opus_buffer.clear();
        self.staged_offline_slices = 0;
        self.marks_ms.clear();
        self.stream_base_slices = 0;
        self.transfer.phase = TransferPhaseTag::Failed;
        self.transfer.error_code = error_code;
        self.transfer.retry_count = retry_count;
        self.transfer.quiet_draining = false;
    }

    /// Returns a composite status summary of connection, transfer, and decryption readiness.
    #[must_use]
    pub fn status(&self) -> SessionStatus {
        let binding_ready = matches!(
            self.binding_auth_state,
            crate::protocol::binding::BindingAuthState::NotRequired
                | crate::protocol::binding::BindingAuthState::Authenticated
        );
        let authenticated = self.session_key.is_some()
            && self.connection_phase != ConnectionPhaseTag::Handshaking
            && binding_ready;
        let decrypt_ready = self.active_file_key.is_some() && self.active_nonce.is_some();
        SessionStatus {
            authenticated,
            handshake_complete: authenticated && self.telemetry.is_some(),
            handshake_keypair_active: self.ecdh_private_key.is_some(),
            can_poll_device_info: authenticated
                && !self.pending_realtime_subscribe
                && !self.is_catalog_loading()
                && self.active_file_id.is_none()
                && matches!(
                    self.transfer.phase,
                    TransferPhaseTag::Idle | TransferPhaseTag::Failed
                ),
            awaiting_realtime_start: self.pending_realtime_subscribe
                && self.active_file_id.is_none(),
            has_pending_transfer_or_subscribe: self.active_file_id.is_some()
                || self.pending_realtime_subscribe,
            has_active_file: self.active_file_id.is_some(),
            realtime_file_id: self.active_file_id.filter(|_| self.active_is_realtime),
            downloading_file_id: self
                .active_file_id
                .filter(|_| self.transfer.phase == TransferPhaseTag::PullingOffline),
            decrypt_ready,
            telemetry: self.telemetry_summary(),
        }
    }

    /// Captures a comparable snapshot of transfer and connection state for BLE progress throttling.
    #[must_use]
    pub fn transfer_snapshot(&self) -> TransferSnapshot {
        TransferSnapshot {
            connection: self.connection_phase,
            transfer: self.transfer,
            active_file_id: self.active_file_id,
            suspended: self.is_offline_pull_suspended(),
            recording: self.device_recording_active,
            paused: self.realtime_paused(),
            pending_subscribe: self.pending_realtime_subscribe,
            decrypt_ready: self.active_file_key.is_some() && self.active_nonce.is_some(),
        }
    }

    /// Returns `true` when `before` and the current transfer state cross a BLE progress boundary.
    #[must_use]
    pub fn ble_progress_changed(
        &self,
        before: &TransferSnapshot,
        changed: bool,
        file_head_parsed: bool,
    ) -> bool {
        let after = self.transfer_snapshot();
        before.progress_changed_to(&after, changed, file_head_parsed)
    }
}
