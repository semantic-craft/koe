/// Canonical 20 ms mono Opus packet (`libopus` 1.5.2, 440 Hz sine, 24 kbps VoIP, 94 bytes).
///
/// Decodes to 320 samples (640 bytes) at 16 kHz with sample 130 equal to `-4130` (`±16`),
/// and 960 samples (1920 bytes) at 48 kHz.
pub const REAL_OPUS_20MS_440HZ_PACKET: [u8; 94] = [
    0x78, 0x81, 0xa7, 0x5d, 0x6c, 0x9e, 0x99, 0xac, 0x00, 0x00, 0x06, 0x7e, 0x56, 0x39, 0xf7, 0x3b,
    0x1e, 0xa2, 0xdc, 0x31, 0x0f, 0x52, 0x38, 0x39, 0x39, 0x3e, 0xa3, 0xd0, 0x84, 0x47, 0xcb, 0xe1,
    0xb6, 0xb8, 0xff, 0x44, 0x14, 0x3d, 0x76, 0x21, 0xaf, 0x07, 0x34, 0xdd, 0x07, 0x87, 0xec, 0x99,
    0xfe, 0xc0, 0xf5, 0x44, 0x18, 0x9d, 0x5f, 0x48, 0x29, 0x42, 0xde, 0xd8, 0x2f, 0x85, 0xb6, 0x18,
    0xf4, 0x3b, 0x64, 0x92, 0xde, 0x94, 0x70, 0x50, 0xe0, 0x97, 0x68, 0x7d, 0x6c, 0x10, 0xd0, 0xaf,
    0x63, 0x85, 0x53, 0xa2, 0x71, 0x65, 0xe7, 0x91, 0x29, 0x01, 0x80, 0x53, 0x15, 0x04,
];

/// Per-frame inactivity timeout in milliseconds before the offline pull watchdog retries.
pub const OFFLINE_WATCHDOG_TIMEOUT_MS: u64 = 5_000;

/// Maximum number of watchdog retries allowed per offline file transfer.
pub const OFFLINE_MAX_RETRIES: u8 = 2;

/// Post-stop quiet-drain window in milliseconds before finalizing a realtime stream.
pub const REALTIME_QUIET_DRAIN_MS: u64 = 2_000;

/// Synthetic error code reported when an offline pull exhausts its watchdog retries.
pub const TRANSFER_ERR_WATCHDOG_TIMEOUT: u8 = 0xFE;

/// Synthetic error code when an encrypted file has no validated decryption context.
pub const TRANSFER_ERR_FILE_DECRYPTION: u8 = 0xFD;

/// Synthetic error code when an active transfer exceeds [`MAX_OPUS_BUFFER_BYTES`].
pub const TRANSFER_ERR_BUFFER_LIMIT: u8 = 0xFC;

/// Maximum raw 160-byte Opus frame bytes buffered in memory for a single transfer (`256 MiB`).
pub const MAX_OPUS_BUFFER_BYTES: usize = 256 * 1024 * 1024;

/// Maximum verified disk custody receipts retained in memory per transport session.
pub const MAX_CUSTODY_RECEIPTS: usize = 4_096;

/// Maximum hardware double-tap marks retained per active file transfer.
pub const MAX_MARKS_PER_FILE: usize = 4_096;

/// Maximum per-file decryption contexts retained in memory per transport session.
pub const MAX_FILE_DECRYPTION_ENTRIES: usize = 1_024;

/// Durable checkpoint metadata for an in-progress disk-staged offline D3200 file pull.
///
/// Contains zero cryptographic keys or nonces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedOfflineMeta {
    /// Originating D3200 hardware file identifier.
    pub file_id: u32,
    /// Expected wire transfer byte length reported by `1A/07` (`0` before `1A/07`).
    pub expected_wire_bytes: u32,
    /// Number of complete 160-byte decrypted Opus slices persisted in `<file_id>.part`.
    pub received_slices: u32,
    /// Sorted, deduplicated double-tap mark positions in milliseconds.
    pub marks_ms: Vec<u64>,
}

/// Pure engine seam for streaming decrypted 160-byte offline Opus frames to durable staging
/// without buffering multi-hour transfers in memory or coupling `koe-engine` to filesystem I/O.
pub trait OfflinePullStaging: Send + Sync {
    /// Loads any existing staged metadata and truncated complete-slice count for `file_id`.
    fn load(&self, file_id: u32) -> Result<Option<StagedOfflineMeta>, String>;

    /// Reconciles `1A/07` `expected_wire_bytes` against existing staged data, resetting `.part`
    /// to 0 only when both stored and incoming `expected_wire_bytes` are non-zero and differ.
    fn reconcile_head(
        &self,
        file_id: u32,
        expected_wire_bytes: u32,
    ) -> Result<StagedOfflineMeta, String>;

    /// Appends `raw_opus_frames` (`160 * K` decrypted bytes) to `file_id`'s staged stream,
    /// persisting `marks_ms` atomically before slice bytes whenever `marks_changed` is true.
    fn append_slices(
        &self,
        file_id: u32,
        expected_wire_bytes: u32,
        raw_opus_frames: &[u8],
        marks_ms: &[u64],
        marks_changed: bool,
    ) -> Result<u32, String>;

    /// Flushes buffered slice bytes and checkpoints `expected_wire_bytes` and `marks_ms`.
    fn flush_checkpoint(
        &self,
        file_id: u32,
        expected_wire_bytes: u32,
        marks_ms: &[u64],
    ) -> Result<(), String>;

    /// Removes staged `.part` and `.part.meta` artifacts for `file_id`.
    fn discard(&self, file_id: u32) -> Result<(), String>;
}

/// Guard policy controlling whether `0x01 / 0xA6` (`DeviceCommands::sync_time`) is emitted
/// upon authenticated connection to a D3200 peripheral.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncTimePolicy {
    /// Do not emit `0x01 / 0xA6` until hardware vectors on firmware `04.92` are verified.
    #[default]
    DisabledUntilVerified0492,
    /// Emit `0x01 / 0xA6` once per authenticated connection when telemetry reports firmware `"04.92"`.
    VerifiedFirmware0492 {
        /// Signed local timezone offset in hours from UTC (for example `+8` or `-5`).
        tz_offset_hours: i8,
    },
}

/// Connection phase of the D3200 transport session.
#[repr(u8)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConnectionPhaseTag {
    /// Not connected to a recording bean.
    #[default]
    Disconnected = 0,
    /// Scanning for D3200 advertisements.
    Scanning = 1,
    /// Connecting to a discovered peripheral.
    Connecting = 2,
    /// Performing `2E/01` ECDH + `01/01` handshake.
    Handshaking = 3,
    /// Connected with device telemetry.
    Connected = 4,
}

/// Active file transfer phase on the D3200 transport session.
#[repr(u8)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TransferPhaseTag {
    /// No active transfer.
    #[default]
    Idle = 0,
    /// Querying offline file catalog (`1A/01`).
    QueryingCatalog = 1,
    /// Pulling an offline recording from the bean.
    PullingOffline = 2,
    /// Receiving a live recording stream (`file_size == 0xFFFFFFFF`).
    StreamingRealtime = 3,
    /// Transfer failed.
    Failed = 4,
}

/// Algebraic internal state machine governing transfer timers, retries, and suspension.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TransferRuntimeState {
    /// No transfer in flight.
    #[default]
    Idle,
    /// Waiting for an offline catalog response (`1A/01`–`1B/0E`).
    QueryingCatalog,
    /// Actively pulling an offline recording with watchdog supervision.
    PullingOffline {
        /// Active D3200 file identifier.
        file_id: u32,
        /// Expected wire bytes (`slices * 166`).
        expected_wire_bytes: u32,
        /// Elapsed milliseconds since the last received slice packet.
        inactivity_ms: u64,
        /// Number of watchdog retries used (`0..=2`).
        retries_used: u8,
        /// Whether a matching success head has been received for this pull attempt.
        head_confirmed: bool,
        /// Epoch second of the latest inbound `file_head` or unpacked slice (unset when `None`).
        activity_epoch_sec: Option<u64>,
    },
    /// Offline pull paused across a transient BLE link drop, preserving partial slices.
    Suspended {
        /// Active D3200 file identifier.
        file_id: u32,
        /// Expected wire bytes (`slices * 166`).
        expected_wire_bytes: u32,
        /// Number of watchdog retries used prior to suspension.
        retries_used: u8,
    },
    /// Receiving a live recording stream (`file_size == 0xFFFFFFFF`).
    StreamingRealtime {
        /// Active D3200 file identifier.
        file_id: u32,
        /// `Some(elapsed_ms)` once stop/pause enters the 2,000 ms quiet-drain window.
        quiet_drain_elapsed_ms: Option<u64>,
        /// Epoch second of the latest inbound late slice since the previous poll.
        activity_epoch_sec: Option<u64>,
    },
    /// Transfer failed with a device or watchdog error code.
    Failed {
        /// D3200 file identifier that failed.
        file_id: u32,
        /// Device or watchdog error code (`0xFE` on timeout).
        error_code: u8,
    },
}

/// Snapshot of active transfer progress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferProgress {
    /// Current transfer phase tag.
    pub phase: TransferPhaseTag,
    /// Active D3200 file ID (`0` when idle).
    pub file_id: u32,
    /// Wire record bytes received (`slices * 166`).
    pub received_wire_bytes: u32,
    /// Expected wire bytes (`0` for live stream).
    pub expected_wire_bytes: u32,
    /// Number of unique hardware double-tap marks accumulated.
    pub mark_count: u32,
    /// Device error code when `phase == Failed`.
    pub error_code: u8,
    /// Number of watchdog retries used (`0..=2`) for the active offline file.
    pub retry_count: u8,
    /// Whether the realtime stream is in its 2,000 ms post-stop quiet-drain window.
    pub quiet_draining: bool,
}

/// Metadata and hardware double-tap mark list for a saved local recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingEntry {
    /// Numeric recording identifier.
    pub id: u32,
    /// Originating D3200 device file ID (`0` if local-only).
    pub bean_file_id: u32,
    /// Creation timestamp in Unix epoch seconds.
    pub created_at_epoch_sec: u64,
    /// Playback duration in milliseconds.
    pub duration_ms: u64,
    /// Size of the `.opus` container on disk in bytes.
    pub byte_count: u32,
    /// Sorted, deduplicated double-tap mark positions in milliseconds.
    pub marks_ms: Vec<u64>,
}

/// Half-open `[start, end)` range of 20 ms D3200 slices.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SliceRange {
    /// Inclusive start slice index.
    pub start: u32,
    /// Exclusive end slice index.
    pub end: u32,
}

impl SliceRange {
    /// Constructs `[start, end)`.
    #[must_use]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

/// Unclosed D3200 file cursor (`18/82 [02]` / `recording_status == 2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PausedOnDevice {
    /// Open D3200 file ID.
    pub file_id: u32,
    /// Captured slice count (`next_offset = captured_slices * 166`).
    pub captured_slices: u32,
    /// Range of the latest paused segment.
    pub slice_range: SliceRange,
}

/// Complete finalized recording artifacts produced when `1A/0A` or explicit
/// finalization completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizedRecording {
    /// Recording metadata and sorted mark positions in milliseconds.
    pub entry: RecordingEntry,
    /// Complete Ogg Opus container bytes (`OggS...`).
    pub ogg_opus_bytes: Vec<u8>,
    /// Raw D3200 Opus slices for incremental WAV decoding with the recording's marks.
    pub raw_opus_frames: Vec<u8>,
    /// Whether the transfer was a realtime stream (`true`) or an offline pull (`false`).
    pub is_realtime: bool,
    /// Whether this is a completed transfer rather than an interrupted prefix or checkpoint.
    pub is_complete: bool,
    /// Base slice offset when resuming an open stream mid-file.
    pub base_slice_offset: u32,
}

impl FinalizedRecording {
    /// Returns `true` when this offline recording's raw 160-byte Opus frames were streamed into
    /// [`OfflinePullStaging`] rather than buffered in `raw_opus_frames` / `ogg_opus_bytes`.
    #[must_use]
    pub const fn is_disk_staged(&self) -> bool {
        !self.is_realtime
            && self.raw_opus_frames.is_empty()
            && self.ogg_opus_bytes.is_empty()
            && self.entry.byte_count > 0
    }

    /// Slice range covered by this recording.
    #[must_use]
    pub fn slice_range(&self) -> SliceRange {
        let count = if self.is_disk_staged() {
            self.entry.byte_count / (crate::transport::OPUS_FRAME_BYTES as u32)
        } else {
            (self.raw_opus_frames.len() / crate::transport::OPUS_FRAME_BYTES) as u32
        };
        SliceRange::new(
            self.base_slice_offset,
            self.base_slice_offset.saturating_add(count),
        )
    }
}

/// Coarse batch outcome of ingesting a BLE notification chunk into `TransportSession`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionIngestOutcome {
    /// Number of complete checksum-verified RX frames decoded from the chunk.
    pub frames_decoded: u32,
    /// Whether `01/01` telemetry was updated during this step.
    pub telemetry_updated: bool,
    /// Whether `2E/01` session key was established during this step.
    pub session_key_established: bool,
    /// The device explicitly reported that recording stopped.
    pub recording_stopped: bool,
    /// Whether `1A/01`/`1A/0D`/`1B/0E` catalog was updated during this step.
    pub catalog_updated: bool,
    /// A partial page changed the displayable listing, without publishing a catalog.
    pub visible_catalog_progressed: bool,
    /// Wire IDs from a fully parsed, terminal catalog page sequence only.
    /// Timeouts and single-file changes also set catalog_updated, but never set this.
    pub completed_catalog: Option<Vec<u32>>,
    /// Whether active transfer progress changed during this step.
    pub transfer_updated: bool,
    /// Number of 160-byte Opus slices unpacked during this step.
    pub slices_unpacked_count: u32,
    /// Newly observed mark positions in milliseconds during this step.
    pub new_marks_ms: Vec<u64>,
    /// File ID of the last recording queued for custody during this step.
    pub finalized_file_id: Option<u32>,
    /// Whether `03.56+` binding-key authentication state changed during this step.
    pub binding_auth_updated: bool,
    /// Whether the D3200 Wi-Fi SoftAP endpoint (`0x1A/0x05`) updated during this step.
    pub wifi_endpoint_updated: bool,
    /// Outbound TX command frames queued by protocol transitions.
    pub outbound_tx_frames: Vec<Vec<u8>>,
}

/// Ordered capture events keep audio attached to its device file across batched notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureEvent {
    /// A realtime stream has started or switched to `file_id`.
    Started {
        /// Device file identity at stream start.
        file_id: u32,
    },
    /// Decoded realtime audio, before a possible file switch in the same notification.
    Audio {
        /// Device file identity at decode time.
        file_id: u32,
        /// 16 kHz mono PCM16 little-endian samples.
        pcm16: Vec<u8>,
    },
    /// A stream transfer ended, indicating whether a finalized artifact entered the queue.
    Finished {
        /// Device file identity at finalization time.
        file_id: u32,
        /// Whether non-empty audio was pushed to `finalized_queue`.
        saved: bool,
    },
}

/// Current phase of multi-page offline file catalog retrieval (`0x1B 0x0E`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CatalogLoadPhase {
    /// No catalog listing in flight.
    #[default]
    Idle,
    /// Page 0 request dispatched, awaiting initial batch of file entries.
    AwaitingFirstPage,
    /// Chaining sequential catalog pages (`page 1+`).
    Paginating {
        /// Next 0-based page index to query.
        next_page: u16,
    },
}

#[derive(Clone, Copy)]
pub(in crate::session) enum FileDecryption {
    AwaitingKey,
    Ready { key: [u8; 32], nonce: [u8; 16] },
}

/// User-facing device telemetry snapshot derived from `01/01` packets.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceTelemetrySummary {
    /// Microphone / bean battery percentage (`0..=100`).
    pub battery_percent: Option<u8>,
    /// Whether the microphone bean is currently charging.
    pub charging: bool,
    /// Charging case battery percentage (`0..=100`).
    pub box_battery_percent: Option<u8>,
    /// Whether the charging case is currently charging.
    pub box_charging: bool,
    /// Lowercase device serial number string.
    pub serial_number: String,
    /// Microphone bean firmware version string.
    pub firmware_version: String,
    /// Human-readable storage summary (`used / total` or `"—"`).
    pub storage_label: String,
    /// Storage usage ratio in `0.0..=1.0` when capacity counters are present.
    pub storage_used_ratio: Option<f64>,
}

/// High-level readiness, transfer, and decryption state snapshot for host orchestration.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionStatus {
    /// Whether a `2E/01` session key is active and handshaking has finished.
    pub authenticated: bool,
    /// Whether both `2E/01` authentication and initial `01/01` telemetry completed.
    pub handshake_complete: bool,
    /// Whether an ephemeral ECDH handshake keypair is active on this link.
    pub handshake_keypair_active: bool,
    /// Whether periodic `01/01` telemetry polling is safe for the current state.
    pub can_poll_device_info: bool,
    /// Whether a realtime recording start is awaiting its initial `file_id`.
    pub awaiting_realtime_start: bool,
    /// Whether an active file transfer or pending realtime subscription is in flight.
    pub has_pending_transfer_or_subscribe: bool,
    /// Whether any file transfer or realtime stream is currently bound.
    pub has_active_file: bool,
    /// Active file identifier when a realtime stream is in progress.
    pub realtime_file_id: Option<u32>,
    /// Active file identifier when an offline file pull is in progress.
    pub downloading_file_id: Option<u32>,
    /// Whether both the per-file AES key and nonce are ready for decryption.
    pub decrypt_ready: bool,
    /// Latest parsed device telemetry summary, if `01/01` has been received.
    pub telemetry: Option<DeviceTelemetrySummary>,
}

/// Cryptographic scrub result for a `2E/01` handshake or `1A/07` file-head packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleCryptoInspection {
    /// `2E/01` handshake reply with optional freshly derived 32-byte session key.
    Handshake {
        /// Derived session key when the ECDH proof verified cleanly.
        derived_session_key: Option<[u8; 32]>,
    },
    /// Sealed `1A/07` file-head packet indicating whether its wrapped key can be unwrapped.
    FileHeadKey {
        /// Whether an active or chunk-derived session key unwrapped the file key.
        available: bool,
    },
}

/// Snapshot of transport connection and transfer state across a BLE processing step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSnapshot {
    pub(in crate::session) connection: ConnectionPhaseTag,
    pub(in crate::session) transfer: TransferProgress,
    pub(in crate::session) active_file_id: Option<u32>,
    pub(in crate::session) suspended: bool,
    pub(in crate::session) recording: bool,
    pub(in crate::session) paused: bool,
    pub(in crate::session) pending_subscribe: bool,
    pub(in crate::session) decrypt_ready: bool,
}

const REALTIME_PROGRESS_BUCKET_SLICES: u64 = 25;

impl TransferSnapshot {
    fn offline_size_extended_to_received(&self, other: &Self) -> bool {
        self.transfer.phase == TransferPhaseTag::PullingOffline
            && other.transfer.phase == TransferPhaseTag::PullingOffline
            && self.transfer.expected_wire_bytes > 0
            && other.transfer.expected_wire_bytes > self.transfer.expected_wire_bytes
            && other.transfer.expected_wire_bytes == other.transfer.received_wire_bytes
    }

    pub(in crate::session) fn same_phase(&self, other: &Self) -> bool {
        let offline_size_grew = self.offline_size_extended_to_received(other);
        self.connection == other.connection
            && self.active_file_id == other.active_file_id
            && self.suspended == other.suspended
            && self.recording == other.recording
            && self.paused == other.paused
            && self.pending_subscribe == other.pending_subscribe
            && self.decrypt_ready == other.decrypt_ready
            && self.transfer
                == TransferProgress {
                    received_wire_bytes: self.transfer.received_wire_bytes,
                    expected_wire_bytes: if offline_size_grew {
                        self.transfer.expected_wire_bytes
                    } else {
                        other.transfer.expected_wire_bytes
                    },
                    ..other.transfer
                }
    }

    pub(in crate::session) fn progress_changed_to(
        &self,
        after: &Self,
        changed: bool,
        file_head_parsed: bool,
    ) -> bool {
        if !self.same_phase(after) || file_head_parsed {
            return true;
        }
        let previous_bytes = u64::from(self.transfer.received_wire_bytes);
        let bytes = u64::from(after.transfer.received_wire_bytes);
        if !changed || previous_bytes == bytes {
            return changed;
        }
        let (previous_bucket, bucket) = match after.transfer.phase {
            TransferPhaseTag::PullingOffline if after.transfer.expected_wire_bytes > 0 => (
                previous_bytes * 100 / u64::from(self.transfer.expected_wire_bytes),
                bytes * 100 / u64::from(after.transfer.expected_wire_bytes),
            ),
            TransferPhaseTag::StreamingRealtime => {
                let bucket_bytes =
                    (crate::transport::SLICE_RECORD_BYTES as u64) * REALTIME_PROGRESS_BUCKET_SLICES;
                (previous_bytes / bucket_bytes, bytes / bucket_bytes)
            }
            _ => return changed,
        };
        previous_bytes == 0 || previous_bucket != bucket
    }
}
