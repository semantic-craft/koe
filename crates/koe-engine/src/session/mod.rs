//! Stateful D3200 transport session state machine (`01/01` telemetry, `2E/01` ECDH
//! handshake verification, `1A/01`–`1B/0E` offline catalog, `1A/07` encrypted file
//! head, `1A/08` 166-byte slice decryptor & mark accumulator, and `1A/0A` Ogg Opus/WAV
//! finalizer).

mod catalog;
mod handshake;
mod ingest;
mod transfer;
mod types;
#[cfg(test)]
mod tests;

pub use crate::commands::{CustodyReceipt, VerifiedCustodyReceipt};
pub use types::*;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::commands::DeviceCommands;
use crate::crypto::AesCtrStreamDecrypt;
use crate::frame::FrameReassembler;
use crate::models::{DeviceInfoModel, OfflineFileEntry};
use crate::protocol::binding::{BindingAuthError, BindingAuthState, BindingCredentials};
use crate::protocol::wifi::{WifiProtocolError, WifiSoftApEndpoint};
use crate::transport::OPUS_FRAME_BYTES;
use crate::wav::{ASR_SAMPLE_RATE, OpusDecoderFactory, OpusStreamDecoder};

pub(in crate::session) struct CachedStreamDecryptor {
    key: [u8; 32],
    nonce: [u8; 16],
    decryptor: AesCtrStreamDecrypt,
}

impl CachedStreamDecryptor {
    pub(in crate::session) fn new(key: [u8; 32], nonce: [u8; 16]) -> Option<Self> {
        let decryptor = AesCtrStreamDecrypt::new(&key, &nonce)?;
        Some(Self {
            key,
            nonce,
            decryptor,
        })
    }

    pub(in crate::session) fn matches(&self, key: &[u8; 32], nonce: &[u8; 16]) -> bool {
        self.key == *key && self.nonce == *nonce
    }

    pub(in crate::session) fn decryptor(&self) -> &AesCtrStreamDecrypt {
        &self.decryptor
    }

    fn zeroize(&mut self) {
        self.key.fill(0);
        self.nonce.fill(0);
        core::hint::black_box(&self.key);
        core::hint::black_box(&self.nonce);
    }
}

impl Drop for CachedStreamDecryptor {
    fn drop(&mut self) {
        self.zeroize();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RealtimePause {
    #[default]
    Running,
    Requested,
    Paused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::session) enum RealtimeStopKind {
    #[default]
    None,
    Paused,
    Sealed,
}

/// Stateful D3200 transport session engine.
pub struct TransportSession {
    pub(in crate::session) capture_events: VecDeque<CaptureEvent>,
    pub(in crate::session) file_decryption: BTreeMap<u32, FileDecryption>,
    pub(in crate::session) reassembler: FrameReassembler,
    /// Current connection phase.
    pub connection_phase: ConnectionPhaseTag,
    /// The host can reset its BLE link to resume a rejected offline pull.
    pub reconnect_on_busy: bool,
    defer_auto_resume: bool,
    pub(in crate::session) telemetry: Option<DeviceInfoModel>,
    pub(in crate::session) ecdh_private_key: Option<[u8; 32]>,
    pub(in crate::session) session_key: Option<[u8; 32]>,
    pub(in crate::session) binding_credentials: Option<BindingCredentials>,
    pub(in crate::session) binding_auth_state: BindingAuthState,
    pub(in crate::session) binding_auth_required_by_device: bool,
    pub(in crate::session) binding_nonce_override: Option<[u8; 16]>,
    pub(in crate::session) catalog_legacy_fallback_attempted: bool,
    pub(in crate::session) wifi_softap_endpoint: Option<WifiSoftApEndpoint>,
    pub(in crate::session) catalog: Vec<OfflineFileEntry>,
    /// All deduplicated offline file entries from the most recent completed listing, including zero-duration entries.
    pub raw_catalog: Vec<OfflineFileEntry>,
    /// Snapshot of raw catalog entries captured at realtime recording start.
    pub pre_start_entries: BTreeMap<u32, OfflineFileEntry>,
    /// Current phase of multi-page offline catalog retrieval (`0x1B 0x0E`).
    pub catalog_load_phase: CatalogLoadPhase,
    /// Elapsed milliseconds since the current catalog page request was dispatched.
    pub catalog_page_elapsed_ms: u64,
    /// Epoch second of the latest catalog request or page arrival (unset when `None`).
    pub(in crate::session) catalog_activity_epoch_sec: Option<u64>,
    /// In-flight catalog entries accumulated across pages before pagination completes.
    pub staged_catalog_entries: Vec<OfflineFileEntry>,
    /// Active transport timestamp announced in a catalog page header, if present.
    pub staged_transport_timestamp: Option<u32>,
    /// Whether the in-flight catalog listing was queried with end-time metadata (`0x1B 0x0E`).
    pub staged_with_end_time: bool,
    staged_listing_incomplete: bool,
    /// A delayed repeat of a multi-page tail cannot stand in for a new full listing.
    last_catalog_tail: Option<Vec<u8>>,
    /// Whether at least one full catalog listing with end-time metadata (`0x1B 0x0E`) has completed.
    pub has_complete_catalog: bool,
    /// Whether the most recent catalog query timed out before all pages were received.
    pub catalog_timed_out: bool,
    /// Page zero's first ID while a timed-out continuation may still arrive.
    timed_out_catalog_head: Option<u32>,
    /// Number of consecutive 3-second timeout retries attempted for the initial catalog.
    pub catalog_timeout_retries: u8,
    /// Whether a catalog refresh request was deferred while a previous catalog query was in flight.
    pub catalog_refresh_queued: bool,
    /// Whether the active catalog listing was triggered to resolve a pending realtime stream subscription.
    pub catalog_started_for_subscribe: bool,
    /// Raw wire file IDs encountered across pages during the current catalog pagination.
    pub staged_seen_wire_ids: BTreeSet<u32>,
    /// The first wire file ID observed on page 0 of the current catalog pagination.
    pub staged_first_page_head: Option<u32>,
    /// Base slice offset when resuming an open stream mid-file.
    pub stream_base_slices: u32,
    /// Current transfer progress snapshot.
    pub transfer: TransferProgress,
    /// Algebraic runtime state governing transfer supervision, retries, and suspension.
    pub runtime_state: TransferRuntimeState,
    pub(in crate::session) active_file_id: Option<u32>,
    pub(in crate::session) active_file_key: Option<[u8; 32]>,
    pub(in crate::session) active_nonce: Option<[u8; 16]>,
    /// Whether the active transfer is a live stream (`unfinished == true`).
    pub active_is_realtime: bool,
    /// Whether the recording bean hardware is currently recording (`01/01`, `18/81`, `18/82`, or `1A/06` state `1`).
    pub device_recording_active: bool,
    realtime_pause: RealtimePause,
    pub(in crate::session) realtime_stop_kind: RealtimeStopKind,
    paused_on_device: Option<PausedOnDevice>,
    paused_slices: BTreeMap<u32, u32>,
    /// Whether the session is awaiting the next `1A/0E` or `1B/0E` catalog response to subscribe to the newest active file in realtime mode.
    pub pending_realtime_subscribe: bool,
    pub(in crate::session) opus_buffer: Vec<u8>,
    offline_staging: std::sync::RwLock<Option<std::sync::Arc<dyn OfflinePullStaging>>>,
    pub(in crate::session) staged_offline_slices: u32,
    pub(in crate::session) sync_time_policy: SyncTimePolicy,
    pub(in crate::session) time_synced_in_connection: bool,
    pub(in crate::session) last_synced_utc_sec: Option<u32>,
    /// Sorted, deduplicated double-tap mark positions in milliseconds.
    pub marks_ms: Vec<u64>,
    /// FIFO queue of finalized recordings produced during multi-file batches.
    pub finalized_queue: VecDeque<FinalizedRecording>,
    custody_receipts: BTreeMap<u32, VerifiedCustodyReceipt>,
    pub(super) decoder_factory: Option<OpusDecoderFactory>,
    pub(super) live_decoder_16k: Option<Box<dyn OpusStreamDecoder>>,
    active_file_decryptor: Option<CachedStreamDecryptor>,
    #[cfg(test)]
    pub(super) decryptor_builds: usize,
}

impl Default for TransportSession {
    fn default() -> Self {
        Self::with_decoder_factory(None)
    }
}

impl Clone for TransportSession {
    fn clone(&self) -> Self {
        Self {
            capture_events: self.capture_events.clone(),
            file_decryption: self.file_decryption.clone(),
            reassembler: self.reassembler.clone(),
            connection_phase: self.connection_phase,
            reconnect_on_busy: self.reconnect_on_busy,
            defer_auto_resume: self.defer_auto_resume,
            telemetry: self.telemetry.clone(),
            ecdh_private_key: self.ecdh_private_key,
            session_key: self.session_key,
            binding_credentials: self.binding_credentials.clone(),
            binding_auth_state: self.binding_auth_state,
            binding_auth_required_by_device: self.binding_auth_required_by_device,
            binding_nonce_override: self.binding_nonce_override,
            catalog_legacy_fallback_attempted: self.catalog_legacy_fallback_attempted,
            wifi_softap_endpoint: self.wifi_softap_endpoint,
            catalog: self.catalog.clone(),
            raw_catalog: self.raw_catalog.clone(),
            pre_start_entries: self.pre_start_entries.clone(),
            catalog_load_phase: self.catalog_load_phase,
            catalog_page_elapsed_ms: self.catalog_page_elapsed_ms,
            catalog_activity_epoch_sec: self.catalog_activity_epoch_sec,
            staged_catalog_entries: self.staged_catalog_entries.clone(),
            staged_transport_timestamp: self.staged_transport_timestamp,
            staged_with_end_time: self.staged_with_end_time,
            staged_listing_incomplete: self.staged_listing_incomplete,
            last_catalog_tail: self.last_catalog_tail.clone(),
            has_complete_catalog: self.has_complete_catalog,
            catalog_timed_out: self.catalog_timed_out,
            timed_out_catalog_head: self.timed_out_catalog_head,
            catalog_timeout_retries: self.catalog_timeout_retries,
            catalog_refresh_queued: self.catalog_refresh_queued,
            catalog_started_for_subscribe: self.catalog_started_for_subscribe,
            staged_seen_wire_ids: self.staged_seen_wire_ids.clone(),
            staged_first_page_head: self.staged_first_page_head,
            stream_base_slices: self.stream_base_slices,
            transfer: self.transfer,
            runtime_state: self.runtime_state.clone(),
            active_file_id: self.active_file_id,
            active_file_key: self.active_file_key,
            active_nonce: self.active_nonce,
            active_is_realtime: self.active_is_realtime,
            device_recording_active: self.device_recording_active,
            realtime_pause: self.realtime_pause,
            realtime_stop_kind: self.realtime_stop_kind,
            paused_on_device: self.paused_on_device,
            paused_slices: self.paused_slices.clone(),
            pending_realtime_subscribe: self.pending_realtime_subscribe,
            opus_buffer: self.opus_buffer.clone(),
            offline_staging: std::sync::RwLock::new(self.offline_staging()),
            staged_offline_slices: self.staged_offline_slices,
            sync_time_policy: self.sync_time_policy,
            time_synced_in_connection: self.time_synced_in_connection,
            last_synced_utc_sec: self.last_synced_utc_sec,
            marks_ms: self.marks_ms.clone(),
            finalized_queue: self.finalized_queue.clone(),
            custody_receipts: self.custody_receipts.clone(),
            decoder_factory: self.decoder_factory,
            live_decoder_16k: None,
            active_file_decryptor: None,
            #[cfg(test)]
            decryptor_builds: 0,
        }
    }
}

impl core::fmt::Debug for TransportSession {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TransportSession")
            .field("reassembler", &self.reassembler)
            .field("connection_phase", &self.connection_phase)
            .field("telemetry", &self.telemetry)
            .field("has_ecdh_private_key", &self.ecdh_private_key.is_some())
            .field("has_session_key", &self.session_key.is_some())
            .field("has_binding_credentials", &self.binding_credentials.is_some())
            .field("binding_auth_state", &self.binding_auth_state)
            .field("wifi_softap_endpoint", &self.wifi_softap_endpoint)
            .field("catalog", &self.catalog)
            .field("raw_catalog_len", &self.raw_catalog.len())
            .field("catalog_load_phase", &self.catalog_load_phase)
            .field("has_complete_catalog", &self.has_complete_catalog)
            .field("catalog_timed_out", &self.catalog_timed_out)
            .field("catalog_refresh_queued", &self.catalog_refresh_queued)
            .field("stream_base_slices", &self.stream_base_slices)
            .field("transfer", &self.transfer)
            .field("runtime_state", &self.runtime_state)
            .field("active_file_id", &self.active_file_id)
            .field("has_active_file_key", &self.active_file_key.is_some())
            .field("active_nonce", &self.active_nonce)
            .field("active_is_realtime", &self.active_is_realtime)
            .field("device_recording_active", &self.device_recording_active)
            .field("paused_on_device", &self.paused_on_device)
            .field(
                "pending_realtime_subscribe",
                &self.pending_realtime_subscribe,
            )
            .field("opus_buffer_len", &self.opus_buffer.len())
            .field("has_offline_staging", &self.offline_staging().is_some())
            .field("staged_offline_slices", &self.staged_offline_slices)
            .field("sync_time_policy", &self.sync_time_policy)
            .field("last_synced_utc_sec", &self.last_synced_utc_sec)
            .field("marks_ms", &self.marks_ms)
            .field("finalized_queue_len", &self.finalized_queue.len())
            .field("has_decoder_factory", &self.decoder_factory.is_some())
            .field("has_live_decoder_16k", &self.live_decoder_16k.is_some())
            .field(
                "has_active_file_decryptor",
                &self.active_file_decryptor.is_some(),
            )
            .finish()
    }
}


impl TransportSession {
    /// Creates an idle transport session without an Opus decoder factory.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an idle transport session with an explicit `OpusDecoderFactory`.
    #[must_use]
    pub fn with_decoder_factory(factory: Option<OpusDecoderFactory>) -> Self {
        Self {
            capture_events: VecDeque::new(),
            file_decryption: BTreeMap::new(),
            reassembler: FrameReassembler::default(),
            connection_phase: ConnectionPhaseTag::Disconnected,
            reconnect_on_busy: false,
            defer_auto_resume: false,
            telemetry: None,
            ecdh_private_key: None,
            session_key: None,
            binding_credentials: None,
            binding_auth_state: BindingAuthState::NotRequired,
            binding_auth_required_by_device: false,
            binding_nonce_override: None,
            catalog_legacy_fallback_attempted: false,
            wifi_softap_endpoint: None,
            catalog: Vec::new(),
            raw_catalog: Vec::new(),
            pre_start_entries: BTreeMap::new(),
            catalog_load_phase: CatalogLoadPhase::Idle,
            catalog_page_elapsed_ms: 0,
            catalog_activity_epoch_sec: None,
            staged_catalog_entries: Vec::new(),
            staged_transport_timestamp: None,
            staged_with_end_time: false,
            staged_listing_incomplete: false,
            last_catalog_tail: None,
            has_complete_catalog: false,
            catalog_timed_out: false,
            timed_out_catalog_head: None,
            catalog_timeout_retries: 0,
            catalog_refresh_queued: false,
            catalog_started_for_subscribe: false,
            staged_seen_wire_ids: BTreeSet::new(),
            staged_first_page_head: None,
            stream_base_slices: 0,
            transfer: TransferProgress::default(),
            runtime_state: TransferRuntimeState::Idle,
            active_file_id: None,
            active_file_key: None,
            active_nonce: None,
            active_is_realtime: false,
            device_recording_active: false,
            realtime_pause: RealtimePause::Running,
            realtime_stop_kind: RealtimeStopKind::None,
            paused_on_device: None,
            paused_slices: BTreeMap::new(),
            pending_realtime_subscribe: false,
            opus_buffer: Vec::new(),
            offline_staging: std::sync::RwLock::new(None),
            staged_offline_slices: 0,
            sync_time_policy: SyncTimePolicy::DisabledUntilVerified0492,
            time_synced_in_connection: false,
            last_synced_utc_sec: None,
            marks_ms: Vec::new(),
            finalized_queue: VecDeque::new(),
            custody_receipts: BTreeMap::new(),
            decoder_factory: factory,
            live_decoder_16k: None,
            active_file_decryptor: None,
            #[cfg(test)]
            decryptor_builds: 0,
        }
    }

    /// Records a verified disk `fsync` [`CustodyReceipt`] for `receipt.file_id`.
    /// Returns `false` if `file_id == 0`, `byte_count == 0`, or `sha256_hex` is not a valid 64-hex SHA-256 digest.
    pub fn confirm_disk_custody(&mut self, receipt: CustodyReceipt) -> bool {
        let Some(verified) = receipt.verify() else {
            return false;
        };
        if !self.custody_receipts.contains_key(&verified.file_id())
            && self.custody_receipts.len() >= MAX_CUSTODY_RECEIPTS
        {
            if let Some(&evict_id) = self
                .custody_receipts
                .iter()
                .min_by_key(|(&fid, r)| (r.receipt().fsynced_at_epoch_sec, fid))
                .map(|(fid, _)| fid)
            {
                self.custody_receipts.remove(&evict_id);
            }
        }
        self.custody_receipts.insert(verified.file_id(), verified);
        true
    }

    /// Returns the verified disk `fsync` [`VerifiedCustodyReceipt`] for `file_id`, if recorded.
    #[must_use]
    pub fn custody_receipt(&self, file_id: u32) -> Option<&VerifiedCustodyReceipt> {
        self.custody_receipts.get(&file_id)
    }

    /// Drops verified custody receipts that fail `keep` without permitting unverified insertion.
    pub fn retain_custody_receipts(&mut self, mut keep: impl FnMut(u32) -> bool) {
        self.custody_receipts.retain(|&file_id, _| keep(file_id));
    }

    /// Returns `true` if a verified disk `fsync` [`CustodyReceipt`] has been recorded for `file_id`.
    #[must_use]
    pub fn has_disk_custody(&self, file_id: u32) -> bool {
        self.custody_receipts.contains_key(&file_id)
    }

    /// Active D3200 unclosed-file pause cursor (`18/82 [02]` / status `2`).
    #[must_use]
    pub const fn paused_on_device(&self) -> Option<PausedOnDevice> {
        self.paused_on_device
    }

    #[must_use]
    pub(in crate::session) fn paused_slices_for(&self, file_id: u32) -> u32 {
        self.paused_slices.get(&file_id).copied().unwrap_or(0)
    }

    /// Whether latest telemetry reports D3200 `recording_status == 2`.
    #[must_use]
    pub fn is_device_recording_paused(&self) -> bool {
        self.telemetry
            .as_ref()
            .is_some_and(|t| t.recording_status == 2)
    }

    /// Whether `file_id` is unclosed on device flash.
    #[must_use]
    pub fn is_file_paused_on_device(&self, file_id: u32) -> bool {
        self.paused_slices.contains_key(&file_id)
            || self.paused_on_device.is_some_and(|p| p.file_id == file_id)
            || self.telemetry.as_ref().is_some_and(|t| {
                t.recording_status == 2
                    && (self.active_file_id == Some(file_id)
                        || self
                            .raw_catalog
                            .iter()
                            .any(|f| f.file_id == file_id && f.end_time == Some(0)))
            })
    }

    pub(in crate::session) fn record_paused_on_device(
        &mut self,
        file_id: u32,
        start_slice: u32,
        captured_slices: u32,
    ) {
        if file_id == 0 {
            return;
        }
        let prior = self.paused_slices_for(file_id);
        let next_captured = captured_slices.max(prior);
        self.paused_slices.insert(file_id, next_captured);
        self.paused_on_device = Some(PausedOnDevice {
            file_id,
            captured_slices: next_captured,
            slice_range: SliceRange::new(start_slice, next_captured),
        });
    }

    pub(in crate::session) fn clear_paused_on_device(&mut self, file_id: u32) {
        self.paused_slices.remove(&file_id);
        if self.paused_on_device.is_some_and(|p| p.file_id == file_id) {
            self.paused_on_device = None;
        }
    }

    /// Builds a D3200 `0x1A/0x10` hardware file deletion command ONLY if a verified
    /// disk `fsync` [`CustodyReceipt`] exists for `file_id` (enforcing Omi's `PendantRingCustody` invariant).
    pub fn request_reclaim_bean_file(&self, file_id: u32) -> Result<Vec<u8>, &'static str> {
        let Some(receipt) = self.custody_receipt(file_id) else {
            return Err(
                "refusing to delete D3200 hardware file 0x1A/0x10 before disk fsync custody receipt",
            );
        };
        Ok(DeviceCommands::delete_file(receipt))
    }

    /// Pops and returns the next finalized recording from the FIFO queue.
    pub fn take_next_finalized(&mut self) -> Option<FinalizedRecording> {
        self.finalized_queue.pop_front()
    }

    /// Drains queued capture events into `out`, returning `true` when any stream started or finished.
    pub fn drain_capture_events(&mut self, out: &mut VecDeque<CaptureEvent>) -> bool {
        let mut lifecycle_changed = false;
        while let Some(event) = self.capture_events.pop_front() {
            lifecycle_changed |= matches!(
                event,
                CaptureEvent::Started { .. } | CaptureEvent::Finished { .. }
            );
            out.push_back(event);
        }
        lifecycle_changed
    }

    /// Synchronizes `target` with this session's BLE frame reassembler if their buffered lengths diverge.
    pub fn sync_reassembler(&self, target: &mut FrameReassembler) {
        if target.buffered_len() != self.reassembler.buffered_len() {
            *target = self.reassembler.clone();
        }
    }

    pub(in crate::session) fn telemetry_summary(&self) -> Option<DeviceTelemetrySummary> {
        let telemetry = self.telemetry.as_ref()?;
        let storage_used_ratio = telemetry
            .total_memory_kb
            .zip(telemetry.free_memory_kb)
            .and_then(|(total_kb, free_kb)| {
                let total = u64::from(total_kb);
                let free = u64::from(free_kb).min(total);
                (total > 0).then_some(((total - free) as f64 / total as f64).clamp(0.0, 1.0))
            });
        Some(DeviceTelemetrySummary {
            battery_percent: telemetry.battery,
            charging: telemetry.charging,
            box_battery_percent: telemetry.box_battery,
            box_charging: telemetry.box_charging,
            serial_number: telemetry.serial_number.clone(),
            firmware_version: telemetry.firmware_version.clone(),
            storage_label: telemetry.storage_label(),
            storage_used_ratio,
        })
    }

    /// Attaches or clears the durable [`OfflinePullStaging`] backend used for offline pulls.
    pub fn set_offline_staging(&self, staging: Option<std::sync::Arc<dyn OfflinePullStaging>>) {
        let mut slot = self
            .offline_staging
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = staging;
    }

    /// Returns a clone of the attached [`OfflinePullStaging`] backend, if any.
    #[must_use]
    pub fn offline_staging(&self) -> Option<std::sync::Arc<dyn OfflinePullStaging>> {
        self.offline_staging
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Configures the `0x01 / 0xA6` RTC time-sync guard policy for subsequent connections.
    pub fn set_sync_time_policy(&mut self, policy: SyncTimePolicy) {
        self.sync_time_policy = policy;
    }

    /// Returns the active `0x01 / 0xA6` RTC time-sync guard policy.
    #[must_use]
    pub const fn sync_time_policy(&self) -> SyncTimePolicy {
        self.sync_time_policy
    }

    /// Returns the last UTC epoch timestamp (in seconds) sent via `0x01 / 0xA6`, if any.
    #[must_use]
    pub const fn last_synced_utc_sec(&self) -> Option<u32> {
        self.last_synced_utc_sec
    }

    /// Returns the number of complete 160-byte Opus slices currently buffered or staged for the active file.
    #[must_use]
    pub fn received_slice_count(&self) -> u32 {
        if !self.active_is_realtime && self.offline_staging().is_some() {
            self.staged_offline_slices
        } else {
            (self.opus_buffer.len() / OPUS_FRAME_BYTES) as u32
        }
    }

    /// Returns the total slice offset for the active realtime stream (`base + received`).
    #[must_use]
    pub fn total_slice_offset(&self) -> u32 {
        self.stream_base_slices
            .saturating_add(self.received_slice_count())
    }

    pub(in crate::session) fn reset_staged_catalog(&mut self) {
        self.staged_listing_incomplete = false;
        self.last_catalog_tail = None;
        self.catalog_page_elapsed_ms = 0;
        self.catalog_activity_epoch_sec = None;
        self.staged_catalog_entries.clear();
        self.staged_seen_wire_ids.clear();
        self.staged_first_page_head = None;
        self.staged_transport_timestamp = None;
    }

    pub(in crate::session) fn request_full_catalog_at(&mut self, now_epoch_sec: u64) -> Vec<u8> {
        let tx = self.request_full_catalog();
        if !tx.is_empty() && now_epoch_sec > 0 {
            self.catalog_activity_epoch_sec = Some(now_epoch_sec);
        }
        tx
    }

    /// Resets catalog pagination state and returns a `0x1B 0x0E` page-0 query frame.
    pub fn request_full_catalog(&mut self) -> Vec<u8> {
        if matches!(
            self.binding_auth_state,
            BindingAuthState::Authenticating | BindingAuthState::Failed(_)
        ) {
            return Vec::new();
        }
        if self.is_catalog_loading() {
            self.catalog_refresh_queued = true;
            return Vec::new();
        }
        self.catalog_load_phase = CatalogLoadPhase::AwaitingFirstPage;
        self.catalog_legacy_fallback_attempted = false;
        self.reset_staged_catalog();
        self.staged_with_end_time = true;
        DeviceCommands::list_files_with_end_time(0)
    }

    /// Configures optional `03.56+` / `03.68` binding credentials for per-connection `0B/8B` auth.
    ///
    /// Supplying new credentials clears a prior `MissingCredentials` or `Rejected` failure so the
    /// live connection can authenticate without reconnecting, while keeping unchanged rejected
    /// credentials blocked from automatic retries.
    pub fn set_binding_credentials(&mut self, credentials: Option<BindingCredentials>) {
        let changed = self.binding_credentials != credentials;
        self.binding_credentials = credentials;
        if changed
            && self.binding_credentials.is_some()
            && matches!(
                self.binding_auth_state,
                BindingAuthState::Failed(
                    BindingAuthError::MissingCredentials | BindingAuthError::Rejected
                )
            )
        {
            self.binding_auth_state = BindingAuthState::NotRequired;
        }
    }

    /// Triggers `0B/03` + `0B/8B` authentication on an already-connected `03.56+` session after
    /// credentials were supplied or updated.
    pub fn retry_binding_auth(&mut self, now_epoch_sec: u64) -> SessionIngestOutcome {
        let mut outcome = SessionIngestOutcome::default();
        let _ = self.maybe_trigger_binding_auth(now_epoch_sec, &mut outcome, false);
        outcome
    }

    /// Overrides the 16-byte `0B/8B` AES-CTR nonce for deterministic protocol vector testing.
    pub fn set_binding_auth_nonce_override(&mut self, nonce: Option<[u8; 16]>) {
        self.binding_nonce_override = nonce;
    }

    /// Returns the current per-connection `03.56+` binding authentication state.
    #[must_use]
    pub const fn binding_auth_state(&self) -> BindingAuthState {
        self.binding_auth_state
    }

    /// Returns the terminal binding authentication error, if `0B/8B` authentication failed.
    #[must_use]
    pub const fn binding_auth_error(&self) -> Option<BindingAuthError> {
        match self.binding_auth_state {
            BindingAuthState::Failed(err) => Some(err),
            _ => None,
        }
    }

    /// Returns the latest D3200 Wi-Fi SoftAP endpoint parsed from a `0x1A/0x05` response.
    #[must_use]
    pub const fn wifi_softap_endpoint(&self) -> Option<WifiSoftApEndpoint> {
        self.wifi_softap_endpoint
    }

    /// Explicitly builds a `0x1A/0x05` Wi-Fi SoftAP open command (strictly opt-in).
    pub fn request_open_wifi_softap(
        &mut self,
        ssid: &str,
        password: &str,
    ) -> Result<Vec<u8>, WifiProtocolError> {
        self.wifi_softap_endpoint = None;
        DeviceCommands::open_wifi_softap(ssid, password)
    }

    /// Explicitly builds a `0x1A/0x02` Wi-Fi SoftAP close command and clears the cached endpoint.
    #[must_use]
    pub fn request_close_wifi_softap(&mut self) -> Vec<u8> {
        self.wifi_softap_endpoint = None;
        DeviceCommands::close_wifi_softap()
    }

    /// Returns `true` if catalog retrieval (first page or subsequent pages) is actively in flight.
    #[must_use]
    pub fn is_catalog_loading(&self) -> bool {
        self.catalog_load_phase != CatalogLoadPhase::Idle
    }

    /// Returns `true` if at least one complete multi-page catalog listing with end-time metadata has finished.
    #[must_use]
    pub fn has_complete_catalog(&self) -> bool {
        self.has_complete_catalog
    }

    /// Returns the set of all known file IDs in the raw catalog, including zero-duration entries.
    #[must_use]
    pub fn raw_catalog_file_ids(&self) -> std::collections::BTreeSet<u32> {
        self.raw_catalog.iter().map(|f| f.file_id).collect()
    }

    /// Removes a file entry from both the public catalog and raw catalog by `file_id`.
    pub(in crate::session) fn remove_catalog_entry(&mut self, fid: u32) {
        if fid == 0 {
            return;
        }
        self.catalog.retain(|f| f.file_id != fid);
        self.raw_catalog.retain(|f| f.file_id != fid);
    }


    /// Returns `true` when the active realtime stream is in its post-stop 2-second quiet-drain window.
    #[must_use]
    pub(in crate::session) fn is_realtime_quiet_draining(&self) -> bool {
        matches!(
            self.runtime_state,
            TransferRuntimeState::StreamingRealtime {
                quiet_drain_elapsed_ms: Some(_),
                ..
            }
        )
    }

    /// Returns `true` when an offline file pull is suspended across a BLE disconnect and ready to resume.
    #[must_use]
    pub fn is_offline_pull_suspended(&self) -> bool {
        matches!(self.runtime_state, TransferRuntimeState::Suspended { .. })
    }

    /// Returns the active 32-byte ECDH session key, if established.
    #[must_use]
    pub const fn session_key(&self) -> Option<[u8; 32]> {
        self.session_key
    }

    /// Sets the 32-byte session key explicitly.
    pub fn set_session_key(&mut self, key: [u8; 32]) {
        if self.session_key != Some(key) {
            self.clear_file_decryption();
        }
        self.session_key = Some(key);
    }

    fn clear_file_decryption(&mut self) {
        self.file_decryption.clear();
        self.active_file_key = None;
        self.active_nonce = None;
        self.active_file_decryptor = None;
    }

    fn bind_file_decryption(&mut self, file_id: u32) {
        let context = self.file_decryption.get(&file_id).copied();
        let (key, nonce) = match context {
            Some(FileDecryption::Ready { key, nonce }) => (Some(key), Some(nonce)),
            _ => (None, None),
        };
        self.active_file_key = key;
        self.active_nonce = nonce;
        self.active_file_decryptor = None;
    }

    pub(in crate::session) fn clear_active_file_decryptor(&mut self) {
        self.active_file_decryptor = None;
    }

    pub(in crate::session) fn resolve_active_file_decryptor(
        &mut self,
    ) -> Option<&AesCtrStreamDecrypt> {
        let (Some(key), Some(nonce)) = (self.active_file_key, self.active_nonce) else {
            self.active_file_decryptor = None;
            return None;
        };
        let needs_rebuild = !self
            .active_file_decryptor
            .as_ref()
            .is_some_and(|cached| cached.matches(&key, &nonce));
        if needs_rebuild {
            self.active_file_decryptor = CachedStreamDecryptor::new(key, nonce);
            #[cfg(test)]
            {
                self.decryptor_builds += 1;
            }
        }
        self.active_file_decryptor
            .as_ref()
            .map(CachedStreamDecryptor::decryptor)
    }


    #[cfg(test)]
    fn build_rx_frame(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
        let total_len = (9 + payload.len() + 1) as u16;
        let mut frame = Vec::with_capacity(total_len as usize);
        frame.extend_from_slice(&crate::frame::RX_MAGIC);
        frame.push(0x01);
        frame.push(cmd_type);
        frame.push(cmd_id);
        frame.push((total_len & 0xFF) as u8);
        frame.push(((total_len >> 8) & 0xFF) as u8);
        frame.extend_from_slice(payload);
        let csum = crate::frame::ProtocolFrame::checksum(&frame);
        frame.push(csum);
        frame
    }

    /// Ingests a raw BLE notification chunk, reassembles verified frames, and advances
    /// the `01/01`, `1A/01`–`1B/0E`, `1A/06`, `1A/07`, `1A/08`, and `1A/0A` state machines.
    pub fn ingest_ble_chunk(&mut self, chunk: &[u8], now_epoch_sec: u64) -> SessionIngestOutcome {
        let packets = self.reassemble_ble_frames(chunk);
        let mut outcome = SessionIngestOutcome {
            frames_decoded: packets.len() as u32,
            ..SessionIngestOutcome::default()
        };
        for packet in &packets {
            self.handle_ble_frame(packet, now_epoch_sec, &mut outcome);
        }

        outcome
    }

}
