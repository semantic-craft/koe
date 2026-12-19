use super::*;
use crate::commands::DeviceCommands;
use crate::crypto::DeviceCrypto;
use crate::frame::DecodedPacket;
use crate::hash::Sha256;
use crate::models::DeviceInfoModel;
use crate::protocol::binding::{
    requires_binding_auth, BindingAuthError, BindingAuthResult, BindingAuthState,
};
use crate::transport::SLICE_RECORD_BYTES;

impl TransportSession {
    /// Inspects a `2E/01` handshake reply or sealed `1A/07` file head for flight-recorder scrubbing
    /// without exposing raw private or session keys.
    #[must_use]
    pub fn inspect_ble_crypto_frame(
        &self,
        cmd_type: u8,
        cmd_id: u8,
        payload: &[u8],
        override_session_key: Option<&[u8; 32]>,
    ) -> Option<BleCryptoInspection> {
        match (cmd_type, cmd_id) {
            (0x2E, 0x01) => {
                let derived = self.ecdh_private_key.as_ref().and_then(|private_key| {
                    let public_key = payload.get(..65)?;
                    let expected = payload.get(65..97)?;
                    let shared = DeviceCrypto::p256_ecdh_shared_secret(private_key, public_key)
                        .filter(|shared| shared.as_slice() == expected)?;
                    DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32)
                        .try_into()
                        .ok()
                });
                Some(BleCryptoInspection::Handshake {
                    derived_session_key: derived,
                })
            }
            (0x1A | 0x1B, 0x07) if payload.len() >= 87 => {
                let key = override_session_key.or(self.session_key.as_ref());
                let available = key.is_some_and(|session_key| {
                    DeviceCrypto::unwrap_file_key(session_key, &payload[24..70], &payload[70..86])
                        .is_some()
                });
                Some(BleCryptoInspection::FileHeadKey { available })
            }
            _ => None,
        }
    }

    /// Builds handshake retry frames for any missing `2E/01` or `01/01` response while handshaking.
    #[must_use]
    pub fn handshake_retry_frames(&self) -> Vec<Vec<u8>> {
        if self.connection_phase != ConnectionPhaseTag::Handshaking {
            return Vec::new();
        }
        let mut frames = Vec::new();
        if self.session_key.is_none() {
            if let Some(priv_key) = self.ecdh_private_key {
                if let Some(pub_key) = DeviceCrypto::p256_public_key(&priv_key) {
                    frames.push(DeviceCommands::notify_encrypt_public_key(&pub_key));
                }
            }
        }
        if self.telemetry.is_none() {
            frames.push(DeviceCommands::get_device_info());
        }
        frames
    }

    /// Builds `01/01` telemetry and `1B/0E` catalog refresh frames when a session key is active.
    pub fn refresh_frames(&mut self) -> Vec<Vec<u8>> {
        self.refresh_frames_at(0)
    }

    /// Builds `01/01` telemetry and `1B/0E` catalog refresh frames stamped with `now_epoch_sec`.
    pub fn refresh_frames_at(&mut self, now_epoch_sec: u64) -> Vec<Vec<u8>> {
        if self.session_key.is_none() {
            return Vec::new();
        }
        let mut frames = vec![DeviceCommands::get_device_info()];
        let catalog_frame = self.request_full_catalog_at(now_epoch_sec);
        if !catalog_frame.is_empty() {
            frames.push(catalog_frame);
        }
        frames
    }

    /// Wraps synthetic replay file-key material under the active session key, if established.
    #[must_use]
    pub fn wrap_replay_file_key(&self, material: &[u8], session_nonce: &[u8]) -> Option<Vec<u8>> {
        self.session_key
            .as_ref()
            .and_then(|key| DeviceCrypto::aes_ctr_decrypt(material, key, session_nonce))
    }

    fn reset_connection_state(&mut self) {
        self.reassembler.reset();
        self.ecdh_private_key = None;
        self.session_key = None;
        self.binding_auth_state = BindingAuthState::NotRequired;
        self.binding_auth_required_by_device = false;
        self.catalog_legacy_fallback_attempted = false;
        self.wifi_softap_endpoint = None;
        self.sync_telemetry_recording_status(0);
        self.clear_file_decryption();
        self.realtime_pause = RealtimePause::Running;
        self.device_recording_active = false;
        self.pending_realtime_subscribe = false;
        self.pre_start_entries.clear();
        self.catalog_load_phase = CatalogLoadPhase::Idle;
        self.reset_staged_catalog();
        self.staged_with_end_time = false;
        self.has_complete_catalog = false;
        self.catalog_timed_out = false;
        self.catalog_timeout_retries = 0;
        self.catalog_refresh_queued = false;
        self.catalog_started_for_subscribe = false;
        self.time_synced_in_connection = false;
    }

    fn flush_active_offline_staging_checkpoint(&self) {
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

    pub(super) fn maybe_emit_sync_time(
        &mut self,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
        if self.time_synced_in_connection {
            return;
        }
        let SyncTimePolicy::VerifiedFirmware0492 { tz_offset_hours } = self.sync_time_policy else {
            return;
        };
        if self.session_key.is_none() {
            return;
        }
        if !self
            .telemetry
            .as_ref()
            .is_some_and(|t| t.firmware_version.trim() == "04.92")
        {
            return;
        }
        let Ok(utc_sec) = u32::try_from(now_epoch_sec) else {
            return;
        };
        if !crate::commands::is_synced_epoch_file_id(utc_sec) {
            return;
        }
        self.time_synced_in_connection = true;
        self.last_synced_utc_sec = Some(utc_sec);
        outcome
            .outbound_tx_frames
            .push(DeviceCommands::sync_time(utc_sec, tz_offset_hours));
    }

    /// Transitions the transport session into `Scanning` for D3200 BLE advertisements.
    pub fn on_scanning(&mut self) {
        self.connection_phase = ConnectionPhaseTag::Scanning;
    }

    /// Transitions the transport session into `Connecting` to a discovered D3200 peripheral.
    pub fn on_connecting(&mut self) {
        self.connection_phase = ConnectionPhaseTag::Connecting;
    }

    /// Starts the `2E/01` ECDH + `01/01` device telemetry handshake once GATT characteristics
    /// `0x7777` (write) and `0x8888` (notify) are ready, returning the outbound TX frames.
    pub fn on_gatt_ready(&mut self, private_key: [u8; 32]) -> Option<Vec<Vec<u8>>> {
        let pub_key = DeviceCrypto::p256_public_key(&private_key)?;
        self.reassembler.reset();
        self.ecdh_private_key = Some(private_key);
        self.session_key = None;
        self.binding_auth_state = BindingAuthState::NotRequired;
        self.binding_auth_required_by_device = false;
        self.catalog_legacy_fallback_attempted = false;
        self.wifi_softap_endpoint = None;
        self.time_synced_in_connection = false;
        self.clear_file_decryption();
        self.connection_phase = ConnectionPhaseTag::Handshaking;
        Some(vec![
            DeviceCommands::notify_encrypt_public_key(&pub_key),
            DeviceCommands::get_device_info(),
        ])
    }


    /// Handles explicit GATT disconnection by resetting transfer state and entering `Disconnected`.
    pub fn on_disconnected(&mut self) {
        self.flush_active_offline_staging_checkpoint();
        self.reset_connection_state();
        if self.active_is_realtime {
            let _ = self.finalize_transfer(0, false);
        } else {
            self.reset_active_transfer();
        }
        self.connection_phase = ConnectionPhaseTag::Disconnected;
    }

    /// Handles an unexpected BLE link interruption: suspends an in-flight offline pull so it can
    /// resume from `received_slice_count() * 166` upon reconnect, or salvages buffered realtime
    /// Opus slices into `finalized_queue`.
    pub fn on_transport_interrupted(&mut self) {
        self.flush_active_offline_staging_checkpoint();
        self.reset_connection_state();
        self.connection_phase = ConnectionPhaseTag::Disconnected;
        match self.runtime_state {
            TransferRuntimeState::PullingOffline {
                file_id,
                expected_wire_bytes,
                retries_used,
                ..
            }
            | TransferRuntimeState::Suspended {
                file_id,
                expected_wire_bytes,
                retries_used,
            } => {
                self.runtime_state = TransferRuntimeState::Suspended {
                    file_id,
                    expected_wire_bytes,
                    retries_used,
                };
                self.transfer.received_wire_bytes = self
                    .received_slice_count()
                    .saturating_mul(SLICE_RECORD_BYTES as u32);
                self.transfer.quiet_draining = false;
                self.transfer.error_code = 0;
            }
            TransferRuntimeState::Failed { .. } => {
                self.transfer.quiet_draining = false;
            }
            _ if self.active_is_realtime => {
                let _ = self.finalize_transfer(0, false);
            }
            _ => {
                self.reset_active_transfer();
            }
        }
    }

    /// Returns remaining milliseconds until the next transport session deadline, or `None` when idle.
    #[must_use]
    pub fn next_timer_delay_ms(&self) -> Option<u64> {
        let mut delay = self.is_catalog_loading().then(|| {
            remaining_timer_delay_ms(
                3_000,
                self.catalog_page_elapsed_ms,
                self.catalog_activity_epoch_sec,
            )
        });
        let transfer_delay = match self.runtime_state {
            TransferRuntimeState::PullingOffline {
                inactivity_ms,
                activity_epoch_sec,
                ..
            } => Some(remaining_timer_delay_ms(
                OFFLINE_WATCHDOG_TIMEOUT_MS,
                inactivity_ms,
                activity_epoch_sec,
            )),
            TransferRuntimeState::StreamingRealtime {
                quiet_drain_elapsed_ms: Some(waited),
                activity_epoch_sec,
                ..
            } => Some(remaining_timer_delay_ms(
                REALTIME_QUIET_DRAIN_MS,
                waited,
                activity_epoch_sec,
            )),
            _ => None,
        };
        if let Some(ms) = transfer_delay {
            delay = Some(delay.map_or(ms, |cur| cur.min(ms)));
        }
        delay
    }

    /// Advances the 5,000 ms offline pull watchdog (up to 2 retries per file) and the 2,000 ms
    /// realtime post-stop quiet-drain timer by `elapsed_ms`.
    pub fn poll_timers(&mut self, elapsed_ms: u64, now_epoch_sec: u64) -> SessionIngestOutcome {
        let mut outcome = SessionIngestOutcome::default();
        if self.is_catalog_loading() {
            self.catalog_page_elapsed_ms = clamp_elapsed_since_activity(
                self.catalog_page_elapsed_ms,
                elapsed_ms,
                &mut self.catalog_activity_epoch_sec,
                now_epoch_sec,
            );
            if self.catalog_page_elapsed_ms >= 3_000 {
                self.catalog_load_phase = CatalogLoadPhase::Idle;
                self.catalog_page_elapsed_ms = 0;
                self.catalog_activity_epoch_sec = None;
                self.catalog_timed_out = true;
                for entry in std::mem::take(&mut self.staged_catalog_entries) {
                    if let Some(existing) = self
                        .raw_catalog
                        .iter_mut()
                        .find(|f| f.file_id == entry.file_id)
                    {
                        *existing = entry;
                    } else {
                        self.raw_catalog.push(entry);
                    }
                }
                self.catalog = self
                    .raw_catalog
                    .iter()
                    .filter(|f| f.has_duration())
                    .cloned()
                    .collect();
                outcome.catalog_updated = true;

                if !self.has_complete_catalog && self.catalog_timeout_retries < 2 {
                    self.catalog_timeout_retries += 1;
                    let retry_tx = self.request_full_catalog_at(now_epoch_sec);
                    if !retry_tx.is_empty() {
                        outcome.outbound_tx_frames.push(retry_tx);
                    }
                }
            }
        }
        let offset = self
            .received_slice_count()
            .saturating_mul(SLICE_RECORD_BYTES as u32);
        match &mut self.runtime_state {
            TransferRuntimeState::PullingOffline {
                file_id,
                inactivity_ms,
                retries_used,
                activity_epoch_sec,
                ..
            } => {
                *inactivity_ms = clamp_elapsed_since_activity(
                    *inactivity_ms,
                    elapsed_ms,
                    activity_epoch_sec,
                    now_epoch_sec,
                );
                if *inactivity_ms >= OFFLINE_WATCHDOG_TIMEOUT_MS {
                    let fid = *file_id;
                    if *retries_used < OFFLINE_MAX_RETRIES {
                        *retries_used += 1;
                        *inactivity_ms = 0;
                        *activity_epoch_sec = None;
                        let retries = *retries_used;
                        self.transfer.received_wire_bytes = offset;
                        self.transfer.retry_count = retries;
                        outcome
                            .outbound_tx_frames
                            .push(DeviceCommands::start_transport_audio_file(fid, offset, 0));
                        outcome.transfer_updated = true;
                    } else {
                        let retries = *retries_used;
                        self.fail_active_transfer(fid, TRANSFER_ERR_WATCHDOG_TIMEOUT, retries);
                        outcome.transfer_updated = true;
                    }
                }
            }
            TransferRuntimeState::StreamingRealtime {
                quiet_drain_elapsed_ms: Some(waited),
                activity_epoch_sec,
                ..
            } => {
                *waited = clamp_elapsed_since_activity(
                    *waited,
                    elapsed_ms,
                    activity_epoch_sec,
                    now_epoch_sec,
                );
                if *waited >= REALTIME_QUIET_DRAIN_MS {
                    let is_complete =
                        matches!(self.realtime_stop_kind, RealtimeStopKind::Sealed);
                    if let Some(file_id) = self.finalize_transfer(now_epoch_sec, is_complete) {
                        outcome.finalized_file_id = Some(file_id);
                    }
                    outcome.transfer_updated = true;
                    outcome
                        .outbound_tx_frames
                        .push(DeviceCommands::list_files_with_end_time(0));
                }
            }
            _ => {}
        }
        outcome
    }


    /// Verifies the device's `2E/01` ECDH reply (`payload[65..97] == computed_shared_secret`)
    /// and derives the 32-byte session key via `DeviceCrypto::hkdf_sha256`.
    fn accept_ecdh_reply(
        &mut self,
        ecdh_reply_payload: &[u8],
        computed_shared_secret: &[u8],
    ) -> bool {
        if ecdh_reply_payload.len() < 97 || computed_shared_secret.len() != 32 {
            return false;
        }
        if &ecdh_reply_payload[65..97] != computed_shared_secret {
            return false;
        }
        let derived = DeviceCrypto::hkdf_sha256(computed_shared_secret, &[1, 2, 3], &[1, 2, 3], 32);
        let mut sk = [0u8; 32];
        sk.copy_from_slice(&derived);
        self.set_session_key(sk);
        true
    }


    fn derive_binding_nonce(&self, now_epoch_sec: u64) -> [u8; 16] {
        let mut hasher = Sha256::new();
        if let Some(priv_key) = self.ecdh_private_key.as_ref() {
            hasher.update(priv_key);
        } else if let Some(sk) = self.session_key.as_ref() {
            hasher.update(sk);
        }
        hasher.update(b"koe-d3200-binding-nonce");
        hasher.update(&now_epoch_sec.to_le_bytes());
        let digest = hasher.finalize();
        let mut nonce = [0u8; 16];
        nonce.copy_from_slice(&digest[..16]);
        nonce
    }

    pub(super) fn maybe_trigger_binding_auth(
        &mut self,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
        force_from_rejection: bool,
    ) -> bool {
        if force_from_rejection {
            self.binding_auth_required_by_device = true;
        }
        match self.binding_auth_state {
            BindingAuthState::Authenticated => return false,
            BindingAuthState::Authenticating | BindingAuthState::Failed(_) => return true,
            BindingAuthState::NotRequired => {}
        }
        let needs_auth = self.binding_auth_required_by_device
            || self
                .telemetry
                .as_ref()
                .is_some_and(|t| requires_binding_auth(&t.firmware_version));
        if !needs_auth {
            return false;
        }
        if self.session_key.is_none() && !self.binding_auth_required_by_device {
            return true;
        }
        let Some(creds) = self.binding_credentials.clone() else {
            self.binding_auth_state =
                BindingAuthState::Failed(BindingAuthError::MissingCredentials);
            outcome.binding_auth_updated = true;
            return true;
        };
        let unix_ts = u32::try_from(now_epoch_sec).unwrap_or(u32::MAX);
        let nonce = self
            .binding_nonce_override
            .unwrap_or_else(|| self.derive_binding_nonce(now_epoch_sec));
        let Ok(acct_frame) = DeviceCommands::send_account_string(creds.account_id()) else {
            self.binding_auth_state =
                BindingAuthState::Failed(BindingAuthError::MissingCredentials);
            outcome.binding_auth_updated = true;
            return true;
        };
        let Ok(auth_frame) = DeviceCommands::authenticate_binding(&creds, unix_ts, nonce) else {
            self.binding_auth_state =
                BindingAuthState::Failed(BindingAuthError::MissingCredentials);
            outcome.binding_auth_updated = true;
            return true;
        };
        self.binding_auth_state = BindingAuthState::Authenticating;
        outcome.binding_auth_updated = true;
        outcome.outbound_tx_frames.push(acct_frame);
        outcome.outbound_tx_frames.push(auth_frame);
        true
    }

    pub(super) fn handle_binding_auth_packet(
        &mut self,
        pkt: &DecodedPacket,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
        let Some(result) = BindingAuthResult::parse_packet(pkt) else {
            return;
        };
        match result {
            BindingAuthResult::Ok => {
                self.binding_auth_state = BindingAuthState::Authenticated;
                outcome.binding_auth_updated = true;
                let tx = self.request_full_catalog_at(now_epoch_sec);
                if !tx.is_empty() {
                    outcome.outbound_tx_frames.push(tx);
                }
                if self.is_offline_pull_suspended()
                    && self.connection_phase == ConnectionPhaseTag::Connected
                {
                    if let Some(resume_tx) = self.resume_offline_pull() {
                        outcome.outbound_tx_frames.push(resume_tx);
                        outcome.transfer_updated = true;
                    }
                }
            }
            BindingAuthResult::Rejected => {
                self.binding_auth_state = BindingAuthState::Failed(BindingAuthError::Rejected);
                outcome.binding_auth_updated = true;
            }
            BindingAuthResult::NoKeyOnDevice => {
                self.binding_auth_state =
                    BindingAuthState::Failed(BindingAuthError::NoKeyOnDevice);
                outcome.binding_auth_updated = true;
            }
            BindingAuthResult::Other(code) => {
                self.binding_auth_state =
                    BindingAuthState::Failed(BindingAuthError::DeviceError(code));
                outcome.binding_auth_updated = true;
            }
        }
    }

    pub(super) fn handle_handshake_packet(
        &mut self,
        pkt: &DecodedPacket,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
        if pkt.payload.len() >= 97 {
            if let Some(priv_key) = self.ecdh_private_key {
                if let Some(shared) = DeviceCrypto::p256_ecdh_shared_secret(
                    &priv_key,
                    &pkt.payload[0..65],
                ) {
                    if self.accept_ecdh_reply(&pkt.payload, &shared) {
                        outcome.session_key_established = true;
                        if self.telemetry.is_some()
                            && self.connection_phase == ConnectionPhaseTag::Handshaking
                        {
                            self.connection_phase = ConnectionPhaseTag::Connected;
                        } else if self.telemetry.is_none() {
                            outcome
                                .outbound_tx_frames
                                .push(DeviceCommands::get_device_info());
                        }
                        self.maybe_emit_sync_time(now_epoch_sec, outcome);
                        let gated = self.maybe_trigger_binding_auth(now_epoch_sec, outcome, false);
                        if !gated
                            && self.is_offline_pull_suspended()
                            && self.connection_phase == ConnectionPhaseTag::Connected
                        {
                            if let Some(resume_tx) = self.resume_offline_pull() {
                                outcome.outbound_tx_frames.push(resume_tx);
                                outcome.transfer_updated = true;
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) fn handle_device_info_packet(
        &mut self,
        pkt: &DecodedPacket,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
            let info = DeviceInfoModel::parse_packet(&pkt.raw);
            let continuing = self.observe_realtime_pause(info.recording_status, None, now_epoch_sec, outcome);
            if !continuing && info.recording_status == 2 {
                self.note_realtime_stop_state(2, self.active_file_id);
            }
            let is_rec = info.recording() || continuing;
            self.device_recording_active = is_rec;
            if is_rec {
                if !self.active_is_realtime || self.active_file_id.is_none() {
                    self.pending_realtime_subscribe = true;
                }
            } else {
                self.pending_realtime_subscribe = false;
                if self.active_is_realtime {
                    if let Some(fid) = self.active_file_id.filter(|&id| id > 0) {
                        self.runtime_state = TransferRuntimeState::StreamingRealtime {
                            file_id: fid,
                            quiet_drain_elapsed_ms: Some(0),
                            activity_epoch_sec: (now_epoch_sec > 0).then_some(now_epoch_sec),
                        };
                        self.transfer.quiet_draining = true;
                        outcome.transfer_updated = true;
                    }
                }
            }
            self.telemetry = Some(info);
            if self.ecdh_private_key.is_some() && self.session_key.is_none() {
                self.connection_phase = ConnectionPhaseTag::Handshaking;
            } else {
                self.connection_phase = ConnectionPhaseTag::Connected;
            }
            outcome.telemetry_updated = true;
            self.maybe_emit_sync_time(now_epoch_sec, outcome);
            let gated = self.maybe_trigger_binding_auth(now_epoch_sec, outcome, false);
            if !gated {
                let tx = self.request_full_catalog_at(now_epoch_sec);
                if !tx.is_empty() {
                    outcome.outbound_tx_frames.push(tx);
                }
                if self.is_offline_pull_suspended() && self.session_key.is_some() {
                    if let Some(resume_tx) = self.resume_offline_pull() {
                        outcome.outbound_tx_frames.push(resume_tx);
                        outcome.transfer_updated = true;
                    }
                }
            }
    }
}

fn remaining_timer_delay_ms(
    threshold_ms: u64,
    elapsed_ms: u64,
    activity_epoch_sec: Option<u64>,
) -> u64 {
    let remaining = threshold_ms.saturating_sub(elapsed_ms);
    if activity_epoch_sec.is_some() && remaining > 0 && remaining < 250 {
        250
    } else {
        remaining
    }
}

fn clamp_elapsed_since_activity(
    current_ms: u64,
    elapsed_ms: u64,
    activity_epoch_sec: &mut Option<u64>,
    now_epoch_sec: u64,
) -> u64 {
    if elapsed_ms == 0 {
        return current_ms;
    }
    let next = current_ms.saturating_add(elapsed_ms);
    match *activity_epoch_sec {
        Some(active_sec) if active_sec > 0 && now_epoch_sec > 0 => {
            if now_epoch_sec < active_sec {
                *activity_epoch_sec = None;
                current_ms
            } else {
                let wall_bound_ms = now_epoch_sec
                    .saturating_sub(active_sec)
                    .saturating_mul(1_000)
                    .saturating_add(999);
                next.min(wall_bound_ms)
            }
        }
        _ => next,
    }
}
