use super::*;
use crate::commands::{DeviceCommands, RxCmd};
use crate::crypto::AudioFileSecretKey;
use crate::frame::{read_u32_le, DecodedPacket};
use crate::models::OfflineFileList;
use crate::transport::{OpenedFileHead, TransportSliceProcessor, UNFINISHED_FILE_SIZE};

impl TransportSession {
    /// Iterates over valid non-zero-duration offline catalog entries.
    pub fn iter_catalog(&self) -> impl Iterator<Item = &crate::models::OfflineFileEntry> {
        self.catalog.iter()
    }

    /// Staged pages are merged by file ID on ingest. Never mix them with the prior listing.
    pub fn iter_visible_catalog(&self) -> impl Iterator<Item = &crate::models::OfflineFileEntry> {
        let staged = self.is_catalog_loading() && !self.staged_catalog_entries.is_empty();
        let mut seen = std::collections::BTreeSet::new();
        let entries = if staged {
            &self.staged_catalog_entries
        } else {
            &self.catalog
        };
        entries
            .iter()
            .filter(move |file| file.has_duration() && (!staged || seen.insert(file.file_id)))
    }

    pub(super) fn finalize_staged_catalog(
        &mut self,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
        self.catalog_load_phase = CatalogLoadPhase::Idle;
        self.catalog_page_elapsed_ms = 0;
        self.catalog_activity_epoch_sec = None;
        self.catalog_timed_out = false;
        self.timed_out_catalog_head = None;
        self.catalog_timeout_retries = 0;
        if !self.staged_listing_incomplete
            && (self.staged_with_end_time || self.catalog_legacy_fallback_attempted)
        {
            self.has_complete_catalog = true;
            outcome.completed_catalog = Some(self.staged_seen_wire_ids.iter().copied().collect());
        }
        self.raw_catalog = std::mem::take(&mut self.staged_catalog_entries);
        self.catalog = self
            .raw_catalog
            .iter()
            .filter(|f| f.has_duration())
            .cloned()
            .collect();
        let telemetry_paused = self
            .telemetry
            .as_ref()
            .is_some_and(|t| t.recording_status == 2);
        if !telemetry_paused {
            let sealed_fids: Vec<u32> = self
                .raw_catalog
                .iter()
                .filter(|f| {
                    f.file_id > 0
                        && f.end_time.is_some_and(|et| et > 0)
                        && self.active_file_id != Some(f.file_id)
                })
                .map(|f| f.file_id)
                .collect();
            for sealed_fid in sealed_fids {
                self.clear_paused_on_device(sealed_fid);
            }
        }
        outcome.catalog_updated = true;

        if self.pending_realtime_subscribe
            || (self.device_recording_active
                && self.active_file_id.is_none()
                && !matches!(self.transfer.phase, TransferPhaseTag::Failed))
        {
            let candidate_fid = if self.staged_with_end_time {
                let open_new = self
                    .raw_catalog
                    .iter()
                    .filter(|f| {
                        f.file_id > 0
                            && f.end_time == Some(0)
                            && !self.pre_start_entries.contains_key(&f.file_id)
                    })
                    .map(|f| f.file_id)
                    .max();
                let open_any = open_new.or_else(|| {
                    self.raw_catalog
                        .iter()
                        .filter(|f| f.file_id > 0 && f.end_time == Some(0))
                        .map(|f| f.file_id)
                        .max()
                });
                open_any.or_else(|| {
                    self.staged_transport_timestamp.filter(|&ts| {
                        ts > 0
                            && !self
                                .raw_catalog
                                .iter()
                                .any(|f| f.file_id == ts && f.end_time.is_some_and(|et| et > 0))
                    })
                })
            } else {
                let unstarted = self
                    .raw_catalog
                    .iter()
                    .filter(|f| f.file_id > 0 && !self.pre_start_entries.contains_key(&f.file_id))
                    .map(|f| f.file_id)
                    .max();
                unstarted
                    .or_else(|| self.staged_transport_timestamp.filter(|&id| id > 0))
                    .or_else(|| {
                        self.raw_catalog
                            .iter()
                            .map(|f| f.file_id)
                            .max()
                            .filter(|&id| id > 0)
                    })
            };

            let has_fresh_open_candidate = candidate_fid.is_some_and(|fid| {
                !self.pre_start_entries.contains_key(&fid)
                    && self
                        .raw_catalog
                        .iter()
                        .any(|f| f.file_id == fid && f.end_time == Some(0))
            });

            if self.catalog_refresh_queued && !has_fresh_open_candidate {
                self.catalog_refresh_queued = false;
                self.catalog_started_for_subscribe = self.pending_realtime_subscribe;
                let tx = self.request_full_catalog_at(now_epoch_sec);
                if !tx.is_empty() {
                    outcome.outbound_tx_frames.push(tx);
                }
                return;
            }
            self.catalog_refresh_queued = false;

            if let Some(fid) = candidate_fid {
                let resume_slices = self.paused_slices_for(fid);
                if let Some(tx) =
                    self.enter_or_resume_realtime_stream_at(fid, resume_slices, now_epoch_sec)
                {
                    outcome.outbound_tx_frames.push(tx);
                    outcome.transfer_updated = true;
                }
            } else if self.active_file_id.is_none()
                && !matches!(self.transfer.phase, TransferPhaseTag::Failed)
            {
                self.runtime_state = TransferRuntimeState::Idle;
                self.transfer.phase = TransferPhaseTag::Idle;
            }
            self.pre_start_entries.clear();
        } else {
            if self.catalog_refresh_queued {
                self.catalog_refresh_queued = false;
                let tx = self.request_full_catalog_at(now_epoch_sec);
                if !tx.is_empty() {
                    outcome.outbound_tx_frames.push(tx);
                }
            }
            if self.active_file_id.is_none()
                && !matches!(self.transfer.phase, TransferPhaseTag::Failed)
            {
                self.runtime_state = TransferRuntimeState::Idle;
                self.transfer.phase = TransferPhaseTag::Idle;
            }
            self.pre_start_entries.clear();
        }
    }


    pub(super) fn parse_any_file_head(&self, raw: &[u8]) -> Option<OpenedFileHead> {
        let sk_slice = self.session_key.as_ref().map(|k| k.as_slice());
        if let Some(head) = TransportSliceProcessor::open_file_head(raw, sk_slice) {
            return Some(head);
        }
        let error_code = match raw.len() {
            18 => 0,
            19 => raw[17],
            _ => return None,
        };
        let file_id = read_u32_le(raw, 9);
        let file_size = read_u32_le(raw, 13);
        Some(OpenedFileHead {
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
        })
    }


    pub(super) fn handle_catalog_page_packet(
        &mut self,
        pkt: &DecodedPacket,
        now_epoch_sec: u64,
        outcome: &mut SessionIngestOutcome,
    ) {
            let is_1b_0e = pkt.cmd_type == RxCmd::TRANSPORT_TYPE_ALT
                && pkt.cmd_id == RxCmd::FILE_LIST_ID;
            if is_1b_0e
                && (pkt.payload.as_slice() == [0xFF]
                    || (pkt.payload.is_empty() && pkt.status_byte == 0xFF))
            {
                self.catalog_load_phase = CatalogLoadPhase::Idle;
                self.reset_staged_catalog();
                let _ = self.maybe_trigger_binding_auth(now_epoch_sec, outcome, true);
                return;
            }
            let with_end_time = pkt.cmd_id == RxCmd::FILE_LIST_NO_END_ID || is_1b_0e;
            if self.catalog_load_phase == CatalogLoadPhase::Idle
                && self.last_catalog_tail.as_ref() == Some(&pkt.payload)
            {
                return;
            }
            let page = OfflineFileList::parse(&pkt.payload, with_end_time);
            // Replies carry no page number. After a continuation times out,
            // accept the first reply only if it repeats a full page zero.
            // Otherwise wait for the actual reply or the next retry.
            if self.catalog_load_phase == CatalogLoadPhase::AwaitingFirstPage
                && self.timed_out_catalog_head.take().is_some_and(|head| {
                    page.wire_ids.len() < 10 || page.wire_ids.first() != Some(&head)
                })
            {
                return;
            }
            let is_0356_plus = self.binding_auth_required_by_device
                || self.telemetry.as_ref().is_some_and(|t| {
                    crate::protocol::binding::requires_binding_auth(&t.firmware_version)
                })
                || self.binding_auth_state
                    == crate::protocol::binding::BindingAuthState::Authenticated;
            let zero_count_first_page = is_0356_plus
                && pkt.payload.len() >= 2
                && crate::frame::read_u16_le(&pkt.payload, 0) == 0;
            if is_1b_0e
                && (pkt.payload.len() < 2 || zero_count_first_page)
                && !self.catalog_legacy_fallback_attempted
                && matches!(
                    self.catalog_load_phase,
                    CatalogLoadPhase::AwaitingFirstPage | CatalogLoadPhase::Idle
                )
            {
                self.catalog_legacy_fallback_attempted = true;
                self.catalog_load_phase = CatalogLoadPhase::AwaitingFirstPage;
                self.reset_staged_catalog();
                self.catalog_activity_epoch_sec = (now_epoch_sec > 0).then_some(now_epoch_sec);
                self.staged_with_end_time = false;
                outcome
                    .outbound_tx_frames
                    .push(DeviceCommands::list_files_legacy(0));
                return;
            }
            match self.catalog_load_phase {
                CatalogLoadPhase::Idle => {
                    self.staged_listing_incomplete = self.catalog_timed_out;
                    if self.catalog_timed_out {
                        self.staged_catalog_entries = self.raw_catalog.clone();
                        self.staged_seen_wire_ids =
                            self.raw_catalog.iter().map(|f| f.file_id).collect();
                        self.staged_first_page_head =
                            self.raw_catalog.first().map(|f| f.file_id);
                    } else {
                        self.staged_catalog_entries.clear();
                        self.staged_seen_wire_ids.clear();
                        self.staged_first_page_head = page.wire_ids.first().copied();
                    }
                    self.staged_transport_timestamp = None;
                    self.staged_with_end_time = with_end_time;
                    self.catalog_page_elapsed_ms = 0;
                    self.catalog_activity_epoch_sec = (now_epoch_sec > 0).then_some(now_epoch_sec);
                }
                CatalogLoadPhase::AwaitingFirstPage => {
                    self.reset_staged_catalog();
                    self.staged_first_page_head = page.wire_ids.first().copied();
                    self.staged_with_end_time = with_end_time;
                    self.catalog_activity_epoch_sec = (now_epoch_sec > 0).then_some(now_epoch_sec);
                }
                CatalogLoadPhase::Paginating { .. } => {
                    if !page.wire_ids.is_empty()
                        && page
                            .wire_ids
                            .iter()
                            .all(|id| self.staged_seen_wire_ids.contains(id))
                        && self.staged_first_page_head == page.wire_ids.first().copied()
                        && page.file_count as usize == page.wire_ids.len()
                    {
                        return;
                    }
                }
            }

            self.staged_listing_incomplete |= pkt.payload.len() < 2
                || page.file_count as usize != page.wire_ids.len()
                || self.staged_with_end_time != with_end_time;
            let mut new_wire_id_seen = false;
            for &wid in &page.wire_ids {
                if self.staged_seen_wire_ids.insert(wid) {
                    new_wire_id_seen = true;
                }
            }
            let mut visible_changed = false;
            for file in page.files {
                if let Some(existing) = self
                    .staged_catalog_entries
                    .iter_mut()
                    .find(|f| f.file_id == file.file_id)
                {
                    visible_changed |= existing.has_duration() != file.has_duration()
                        || (file.has_duration() && existing.duration_ms != file.duration_ms);
                    *existing = file;
                } else {
                    visible_changed |= file.has_duration();
                    self.staged_catalog_entries.push(file);
                }
            }
            if let Some(ts) = page.current_transport_timestamp.filter(|&id| id > 0) {
                self.staged_transport_timestamp = Some(ts);
            }

            let current_page = match self.catalog_load_phase {
                CatalogLoadPhase::Idle | CatalogLoadPhase::AwaitingFirstPage => 0,
                CatalogLoadPhase::Paginating { next_page } => next_page.saturating_sub(1),
            };
            let next_page = current_page + 1;
            let is_1a_0e = pkt.cmd_type == RxCmd::TRANSPORT_TYPE
                && pkt.cmd_id == RxCmd::FILE_LIST_ID;
            if (with_end_time || is_1a_0e)
                && page.file_count >= 10
                && new_wire_id_seen
                && next_page < 128
            {
                outcome.visible_catalog_progressed |= visible_changed;
                self.catalog_load_phase = CatalogLoadPhase::Paginating {
                    next_page: next_page + 1,
                };
                self.catalog_page_elapsed_ms = 0;
                self.catalog_activity_epoch_sec = (now_epoch_sec > 0).then_some(now_epoch_sec);
                let next_tx = if with_end_time {
                    DeviceCommands::list_files_with_end_time(next_page)
                } else {
                    DeviceCommands::list_files_legacy(next_page)
                };
                outcome.outbound_tx_frames.push(next_tx);
            } else {
                // A full page at the cap or with no progress is not proof of absence.
                self.staged_listing_incomplete |= page.file_count >= 10;
                self.last_catalog_tail = (current_page > 0 && !self.staged_listing_incomplete)
                    .then(|| pkt.payload.clone());
                self.finalize_staged_catalog(now_epoch_sec, outcome);
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::binding::{
        verify_authenticate_binding_payload, BindingAuthError, BindingAuthState,
        BindingCredentials,
    };
    use crate::protocol::wifi::WifiSoftApEndpoint;

    fn build_telemetry(fw: &[u8; 5]) -> Vec<u8> {
        let mut p = vec![1u8, 8, 0];
        p.extend_from_slice(fw);
        p.extend_from_slice(b"D3200NATIVE639D0");
        p.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
        p.extend_from_slice(&(58u32 * 1024 * 1024).to_le_bytes());
        p.push(0);
        p.extend_from_slice(b"2.1.0");
        p.push(9);
        p.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
        TransportSession::build_rx_frame(0x01, 0x01, &p)
    }

    #[test]
    fn firmware_0368_authenticates_0b8b_and_falls_back_from_empty_1b0e_to_1a0e() {
        let account = "0123456789abcdef0123456789abcdef01234567";
        let creds = BindingCredentials::new(account, [0x7Bu8; 32]).unwrap();
        let mut session = TransportSession::new();
        session.set_binding_credentials(Some(creds.clone()));
        session.set_binding_auth_nonce_override(Some([0x19u8; 16]));

        let mut host_priv = [0u8; 32];
        host_priv[31] = 11;
        let mut dev_priv = [0u8; 32];
        dev_priv[31] = 13;
        let init_frames = session.on_gatt_ready(host_priv).unwrap();
        let host_pub = &init_frames[0][9..74];
        let dev_pub = crate::crypto::DeviceCrypto::p256_public_key(&dev_priv).unwrap();
        let shared =
            crate::crypto::DeviceCrypto::p256_ecdh_shared_secret(&dev_priv, host_pub).unwrap();
        let mut ecdh_payload = Vec::with_capacity(97);
        ecdh_payload.extend_from_slice(&dev_pub);
        ecdh_payload.extend_from_slice(&shared);
        let ecdh_rx = TransportSession::build_rx_frame(0x2E, 0x01, &ecdh_payload);

        let out_ecdh = session.ingest_ble_chunk(&ecdh_rx, 1_800_000_000);
        assert!(out_ecdh.session_key_established);

        let out_tel = session.ingest_ble_chunk(&build_telemetry(b"03.68"), 1_800_000_000);
        assert!(out_tel.binding_auth_updated);
        assert_eq!(session.binding_auth_state(), BindingAuthState::Authenticating);
        assert!(!session.status().authenticated);
        assert_eq!(out_tel.outbound_tx_frames.len(), 2);
        assert_eq!(&out_tel.outbound_tx_frames[0][5..7], &[0x0B, 0x03]);
        assert_eq!(&out_tel.outbound_tx_frames[1][5..7], &[0x0B, 0x8B]);
        let auth_payload = &out_tel.outbound_tx_frames[1][9..out_tel.outbound_tx_frames[1].len() - 1];
        assert_eq!(
            verify_authenticate_binding_payload(auth_payload, &creds),
            Some(1_800_000_000)
        );

        let auth_ok = TransportSession::build_rx_frame(0x0B, 0x8B, &[0x00]);
        let out_auth = session.ingest_ble_chunk(&auth_ok, 1_800_000_001);
        assert_eq!(session.binding_auth_state(), BindingAuthState::Authenticated);
        assert!(session.status().authenticated);
        assert_eq!(
            out_auth.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(0)]
        );

        let empty_1b0e = TransportSession::build_rx_frame(0x1B, 0x0E, &[]);
        let out_fallback = session.ingest_ble_chunk(&empty_1b0e, 1_800_000_002);
        assert_eq!(
            out_fallback.outbound_tx_frames,
            vec![DeviceCommands::list_files_legacy(0)]
        );
        assert!(session.is_catalog_loading());

        let mut legacy_payload = Vec::new();
        legacy_payload.extend_from_slice(&1u16.to_le_bytes());
        legacy_payload.extend_from_slice(&1_792_000_001u32.to_le_bytes());
        legacy_payload.extend_from_slice(&45_000u32.to_le_bytes());
        legacy_payload.extend_from_slice(&0u32.to_le_bytes());
        legacy_payload.extend_from_slice(&0u32.to_le_bytes());
        let rx_1a0e = TransportSession::build_rx_frame(0x1A, 0x0E, &legacy_payload);
        let out_cat = session.ingest_ble_chunk(&rx_1a0e, 1_800_000_003);
        assert!(out_cat.catalog_updated);
        assert!(session.has_complete_catalog());
        let files: Vec<_> = session.iter_catalog().collect();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_id, 1_792_000_001);
        assert_eq!(files[0].duration_ms, 45_000);
        assert_eq!(files[0].end_time, None);
    }

    #[test]
    fn firmware_0368_auth_rejection_and_unbound_do_not_retry_loop() {
        for (code, expected_err) in [
            (0xFFu8, BindingAuthError::Rejected),
            (0xFDu8, BindingAuthError::NoKeyOnDevice),
        ] {
            let creds = BindingCredentials::new(
                "0123456789abcdef0123456789abcdef01234567",
                [0x33u8; 32],
            )
            .unwrap();
            let mut session = TransportSession::new();
            session.set_binding_credentials(Some(creds));
            session.set_session_key([0x55; 32]);
            let out_tel = session.ingest_ble_chunk(&build_telemetry(b"03.68"), 1_800_000_000);
            assert_eq!(out_tel.outbound_tx_frames.len(), 2);

            let rx_err = TransportSession::build_rx_frame(0x0B, 0x8B, &[code]);
            let out_err = session.ingest_ble_chunk(&rx_err, 1_800_000_001);
            assert_eq!(
                session.binding_auth_state(),
                BindingAuthState::Failed(expected_err)
            );
            assert_eq!(session.binding_auth_error(), Some(expected_err));
            assert!(out_err.outbound_tx_frames.is_empty());
            assert!(!session.status().authenticated);

            let out_again = session.ingest_ble_chunk(&build_telemetry(b"03.68"), 1_800_000_005);
            assert!(
                out_again.outbound_tx_frames.is_empty(),
                "failed binding auth must not enter an infinite retry loop"
            );
        }
    }

    #[test]
    fn firmware_0492_emits_zero_binding_and_zero_automatic_wifi_frames() {
        let creds = BindingCredentials::new(
            "0123456789abcdef0123456789abcdef01234567",
            [0x44u8; 32],
        )
        .unwrap();
        let mut session = TransportSession::new();
        session.set_binding_credentials(Some(creds));
        session.set_session_key([0x55; 32]);

        let out_tel = session.ingest_ble_chunk(&build_telemetry(b"04.92"), 1_800_000_000);
        assert_eq!(session.binding_auth_state(), BindingAuthState::NotRequired);
        assert!(session.status().authenticated);
        assert!(
            !out_tel
                .outbound_tx_frames
                .iter()
                .any(|f| f.len() >= 7 && f[5] == 0x0B),
            "04.92 must emit zero 0B/* frames"
        );
        assert!(
            !out_tel
                .outbound_tx_frames
                .iter()
                .any(|f| f.len() >= 7 && f[5] == 0x1A && f[6] == 0x05),
            "04.92 must never automatically emit 1A/05 SoftAP open"
        );

        let open_tx = session
            .request_open_wifi_softap("WiFi-1700000000000", "1700000000000")
            .unwrap();
        assert_eq!(&open_tx[5..7], &[0x1A, 0x05]);
        let wifi_rx = TransportSession::build_rx_frame(0x1A, 0x05, &[1, 43, 168, 192, 0xBB, 0x01]);
        let out_wifi = session.ingest_ble_chunk(&wifi_rx, 1_800_000_001);
        assert!(out_wifi.wifi_endpoint_updated);
        assert_eq!(
            session.wifi_softap_endpoint(),
            Some(WifiSoftApEndpoint {
                ip: [192, 168, 43, 1],
                port: 443,
            })
        );
        let close_tx = session.request_close_wifi_softap();
        assert_eq!(&close_tx[5..7], &[0x1A, 0x02]);
        assert_eq!(session.wifi_softap_endpoint(), None);
    }

    #[test]
    fn firmware_0368_zero_count_1b0e_falls_back_to_1a0e_and_new_credentials_recover_missing() {
        let mut session = TransportSession::new();
        session.set_session_key([0x55; 32]);
        let out_missing = session.ingest_ble_chunk(&build_telemetry(b"03.68"), 1_800_000_000);
        assert_eq!(
            session.binding_auth_state(),
            BindingAuthState::Failed(BindingAuthError::MissingCredentials)
        );
        assert!(out_missing.outbound_tx_frames.is_empty());

        let creds = BindingCredentials::new(
            "0123456789abcdef0123456789abcdef01234567",
            [0x66u8; 32],
        )
        .unwrap();
        session.set_binding_credentials(Some(creds));
        assert_eq!(session.binding_auth_state(), BindingAuthState::NotRequired);
        let out_retry = session.retry_binding_auth(1_800_000_001);
        assert_eq!(session.binding_auth_state(), BindingAuthState::Authenticating);
        assert_eq!(out_retry.outbound_tx_frames.len(), 2);
        assert_eq!(&out_retry.outbound_tx_frames[1][5..7], &[0x0B, 0x8B]);

        let out_ok = session.ingest_ble_chunk(
            &TransportSession::build_rx_frame(0x0B, 0x8B, &[0x00]),
            1_800_000_002,
        );
        assert_eq!(
            out_ok.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(0)]
        );

        let zero_count_1b0e =
            TransportSession::build_rx_frame(0x1B, 0x0E, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let out_fallback = session.ingest_ble_chunk(&zero_count_1b0e, 1_800_000_003);
        assert_eq!(
            out_fallback.outbound_tx_frames,
            vec![DeviceCommands::list_files_legacy(0)]
        );

        let mut legacy_payload = Vec::new();
        legacy_payload.extend_from_slice(&1u16.to_le_bytes());
        legacy_payload.extend_from_slice(&1_792_000_099u32.to_le_bytes());
        legacy_payload.extend_from_slice(&30_000u32.to_le_bytes());
        legacy_payload.extend_from_slice(&0u32.to_le_bytes());
        legacy_payload.extend_from_slice(&0u32.to_le_bytes());
        let out_cat = session.ingest_ble_chunk(
            &TransportSession::build_rx_frame(0x1A, 0x0E, &legacy_payload),
            1_800_000_004,
        );
        assert!(out_cat.catalog_updated);
        assert_eq!(session.iter_catalog().count(), 1);
    }

    #[test]
    fn binding_auth_same_rejected_creds_stay_blocked_and_1b0e_rejection_recovers() {
        let mut session = TransportSession::new();
        session.set_session_key([0x55; 32]);
        let bad_creds = BindingCredentials::new(
            "0123456789abcdef0123456789abcdef01234567",
            [0x11u8; 32],
        )
        .unwrap();
        let good_creds = BindingCredentials::new(
            "0123456789abcdef0123456789abcdef01234567",
            [0x22u8; 32],
        )
        .unwrap();

        let out_rej = session.ingest_ble_chunk(
            &TransportSession::build_rx_frame(0x1B, 0x0E, &[0xFF]),
            1_800_000_000,
        );
        assert_eq!(
            session.binding_auth_state(),
            BindingAuthState::Failed(BindingAuthError::MissingCredentials)
        );
        assert!(out_rej.outbound_tx_frames.is_empty());

        session.set_binding_credentials(Some(bad_creds.clone()));
        assert_eq!(session.binding_auth_state(), BindingAuthState::NotRequired);
        let out_first = session.retry_binding_auth(1_800_000_001);
        assert_eq!(out_first.outbound_tx_frames.len(), 2);
        assert_eq!(&out_first.outbound_tx_frames[1][5..7], &[0x0B, 0x8B]);

        let _ = session.ingest_ble_chunk(
            &TransportSession::build_rx_frame(0x0B, 0x8B, &[0xFF]),
            1_800_000_002,
        );
        assert_eq!(
            session.binding_auth_state(),
            BindingAuthState::Failed(BindingAuthError::Rejected)
        );

        session.set_binding_credentials(Some(bad_creds));
        assert_eq!(
            session.binding_auth_state(),
            BindingAuthState::Failed(BindingAuthError::Rejected)
        );
        assert!(session.retry_binding_auth(1_800_000_003).outbound_tx_frames.is_empty());

        session.set_binding_credentials(Some(good_creds));
        assert_eq!(session.binding_auth_state(), BindingAuthState::NotRequired);
        let out_second = session.retry_binding_auth(1_800_000_004);
        assert_eq!(out_second.outbound_tx_frames.len(), 2);
        assert_eq!(session.binding_auth_state(), BindingAuthState::Authenticating);
    }
}
