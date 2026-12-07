//! Bounded, redacted flight recorder and deterministic replay engine for [`crate::KoeRuntime`].

use crate::{
    credentials::IsolatedCredentials,
    observability::env::{RuntimeEnv, RuntimeEnvMetadata},
    KoeRuntime, MicrophonePcmChunk,
};
use koe_engine::{
    crypto::{AesCtrStreamDecrypt, DeviceCrypto, FILE_KEY_MAGIC},
    frame::{read_u16_le, read_u32_le, DecodedPacket, FrameReassembler, ProtocolFrame, RX_MAGIC},
    hash::sha256,
    session::{TransportSession, REAL_OPUS_20MS_440HZ_PACKET},
    slice_marks::SliceMark,
    VadSegmenterConfig,
    transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashSet, VecDeque},
    path::Path,
};

/// Maximum number of boundary inputs retained in memory by [`FlightRecorder`].
pub const MAX_FLIGHT_RECORDER_ENTRIES: usize = 2048;

/// Maximum serialized byte budget retained by [`FlightRecorder`] so bundles stay within IPC limits.
pub const MAX_FLIGHT_RECORDER_BYTES: usize = 1_200_000;

/// Maximum PCM16 sample count synthesized for a single replayed microphone chunk.
pub const MAX_REPLAY_PCM_SAMPLES: usize = 64_000;

/// Maximum lowercase hex length accepted for a single replayed BLE notification chunk.
pub const MAX_REPLAY_BLE_HEX_BYTES: usize = 2 * 1024 * 1024;

/// Schema version of exported [`DiagnosticsBundle`] JSON documents.
pub const DIAGNOSTICS_BUNDLE_VERSION: u32 = 1;

const MAX_BLE_RUN_SLICES: u64 = 16_384;
const MAX_BLE_CLOCK_SEGMENTS: usize = 128;
// Charge each recorded slice to the ring budget, even if its run takes no extra JSON bytes.
const BLE_SLICE_BUDGET_BYTES: usize = 2;
const BEAN_CHECKPOINT_BUDGET_BYTES: usize = 96;
const MAX_REPLAY_BLE_SLICES: u64 = (MAX_FLIGHT_RECORDER_BYTES / BLE_SLICE_BUDGET_BYTES) as u64;
const MAX_SINGLE_ENTRY_BYTES: usize = 128 * 1024;
const MAX_REPLAY_BLE_FRAMES: u64 = MAX_REPLAY_BLE_SLICES;
const MAX_REPLAY_BLE_OTHER_FRAMES: u64 = 131_072;
const MAX_NOTIFICATION_FRAMES: u64 = (MAX_SINGLE_ENTRY_BYTES / 10) as u64;
const MAX_REPLAY_BLE_HANDSHAKES: u64 = 512;
const MAX_REPLAY_BLE_METADATA_BYTES: usize = MAX_SINGLE_ENTRY_BYTES / 4;
const MAX_REPLAY_TOTAL_METADATA_BYTES: usize = 256 * 1024;
const MAX_REPLAY_PREVIEW_OPUS_BYTES: usize = 8 * MAX_REPLAY_BLE_SLICES as usize * OPUS_FRAME_BYTES;
const MAX_RECORDED_COMMAND_TYPE_BYTES: usize = 128;
const MAX_TZ_OFFSET_SECS: i32 = 86_399;
const INVALID_DISPATCH_SENTINEL: &str = "__invalid_dispatch_json";
const OVERSIZED_ENTRY_SENTINEL: &str = "__oversized_entry_truncated";

/// Unified, redacted boundary input accepted by [`KoeRuntime`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuntimeInput {
    /// Command or adapter event dispatched via `dispatch_json`.
    DispatchJson {
        /// Redacted JSON command payload.
        command: Value,
        /// Wall-clock timestamp in Unix epoch seconds.
        now: u64,
    },
    /// Legacy bundle-v1 BLE input. Live diagnostics do not record raw notifications.
    IngestBleChunk {
        /// Lowercase hex representation of the BLE notification bytes.
        bytes_hex: String,
        /// Wall-clock timestamp in Unix epoch seconds.
        now: u64,
    },
    /// One notification's complete BLE frames, after reassembly and field-level scrubbing.
    IngestScrubbedBle {
        /// Checksum-verified frames in wire order, without private payloads.
        frames: Vec<ScrubbedBleFrame>,
        /// Number of bytes the framer discarded and whose contents were omitted.
        #[serde(default, skip_serializing_if = "is_zero")]
        discarded_bytes: usize,
        /// Published All-Day segment boundaries reached while processing this notification.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        all_day_checkpoints: Vec<BeanCheckpoint>,
        /// Wall-clock timestamp in Unix epoch seconds.
        now: u64,
    },
    /// Consecutive BLE audio notifications with zero mark flags and the same frame layout.
    BleAudioRun {
        /// Packet status, command and subcommand, in wire order.
        packet: [u8; 3],
        /// First 20 ms slice sequence.
        start_sequence: u32,
        /// Number of consecutive slices.
        count: u64,
        /// Slice counts in each frame of a notification, preserving runtime step boundaries.
        slices_per_frame: Vec<u16>,
        /// Piecewise timestamps as (zero-based notification offset, Unix second, seconds per notification).
        timeline: Vec<(u64, u64, u64)>,
    },
    /// Metadata-only record of an ingested microphone/system PCM chunk (never stores raw audio).
    IngestMicrophonePcm {
        /// Active recording identifier.
        record_id: String,
        /// Active capture session identifier.
        session_id: String,
        /// Audio lane name (`"microphone"` or `"system"`).
        lane: String,
        /// Monotonic per-lane chunk sequence number.
        sequence: u64,
        /// Number of PCM16 samples ingested.
        sample_count: usize,
        /// Optional `(epoch, captured_start_ns)` capture timing.
        timing: Option<(u64, u64)>,
        /// Wall-clock timestamp in Unix epoch seconds.
        now: u64,
    },
    /// Native audio playback progress report.
    ReportPlaybackProgress {
        /// Active recording identifier.
        record_id: String,
        /// Playback request identifier.
        request_id: u64,
        /// Playhead position in milliseconds.
        position_ms: u64,
        /// Whether playback is currently active.
        is_playing: bool,
        /// Last projected Unix epoch second cached by host.
        last_projected_now_sec: u64,
        /// Wall-clock timestamp in Unix epoch seconds.
        now: u64,
    },
    /// Periodic protocol and background timer poll.
    PollTimers {
        /// Elapsed milliseconds since previous poll.
        elapsed_ms: u64,
        /// Wall-clock timestamp in Unix epoch seconds.
        now: u64,
    },
}

impl RuntimeInput {
    /// Returns a copy with all secret keys, secret value patterns, and private user free-text scrubbed.
    #[must_use]
    pub fn redacted(&self) -> Self {
        match self {
            Self::DispatchJson { command, now } => Self::DispatchJson {
                command: redact_json_value(command),
                now: *now,
            },
            Self::IngestBleChunk { bytes_hex, now } => Self::IngestScrubbedBle {
                // A legacy entry can start inside a sensitive frame. It has no trusted boundaries.
                frames: Vec::new(),
                discarded_bytes: bytes_hex.len() / 2,
                all_day_checkpoints: Vec::new(),
                now: *now,
            },
            Self::IngestScrubbedBle {
                frames,
                discarded_bytes,
                all_day_checkpoints,
                now,
            } => Self::IngestScrubbedBle {
                frames: frames.iter().map(ScrubbedBleFrame::redacted).collect(),
                discarded_bytes: *discarded_bytes,
                all_day_checkpoints: all_day_checkpoints.clone(),
                now: *now,
            },
            Self::BleAudioRun { .. } => self.clone(),
            Self::IngestMicrophonePcm {
                record_id,
                session_id,
                lane,
                sequence,
                sample_count,
                timing,
                now,
            } => Self::IngestMicrophonePcm {
                record_id: redact_secret_patterns(record_id),
                session_id: redact_secret_patterns(session_id),
                lane: redact_secret_patterns(lane),
                sequence: *sequence,
                sample_count: *sample_count,
                timing: *timing,
                now: *now,
            },
            Self::ReportPlaybackProgress {
                record_id,
                request_id,
                position_ms,
                is_playing,
                last_projected_now_sec,
                now,
            } => Self::ReportPlaybackProgress {
                record_id: redact_secret_patterns(record_id),
                request_id: *request_id,
                position_ms: *position_ms,
                is_playing: *is_playing,
                last_projected_now_sec: *last_projected_now_sec,
                now: *now,
            },
            Self::PollTimers { elapsed_ms, now } => Self::PollTimers {
                elapsed_ms: *elapsed_ms,
                now: *now,
            },
        }
    }

    pub(crate) fn from_dispatch_json(raw_json: &str, now: u64) -> Self {
        let command = if raw_json.len() > crate::MAX_COMMAND_JSON_BYTES {
            json!({
                "type": INVALID_DISPATCH_SENTINEL,
                "byteLen": raw_json.len(),
            })
        } else {
            match serde_json::from_str::<Value>(raw_json) {
                Ok(value) => value,
                Err(_) => json!({
                    "type": INVALID_DISPATCH_SENTINEL,
                    "byteLen": raw_json.len(),
                }),
            }
        };
        Self::DispatchJson { command, now }
    }
}

/// The public duration of one early All-Day segment, anchored to its BLE frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeanCheckpoint {
    file_id: u32,
    wire_end: u32,
    prefix_slices: u32,
}

impl BeanCheckpoint {
    fn is_valid(self) -> bool {
        let duration_ms = SliceMark::position_ms(self.prefix_slices);
        self.file_id != 0
            && self.prefix_slices <= self.wire_end
            && (VadSegmenterConfig::default().soft_min_ms..crate::capture::all_day::SEGMENT_MS)
                .contains(&duration_ms)
    }
}

/// A checksum-verified BLE frame reduced to the fields replay needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrubbedBleFrame {
    status: u8,
    cmd: u8,
    sub: u8,
    payload: BlePayload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum BlePayload {
    Ignored,
    IgnoredRun(u32),
    Metadata(Vec<u8>),
    Handshake {
        accepted: bool,
        #[serde(default)]
        key_epoch: u32,
    },
    FileHead {
        file_id: u32,
        file_size: u32,
        flag: Option<u8>,
        sealed: bool,
        key_available: bool,
    },
    Audio(Vec<(u32, u8)>),
}

#[derive(Default)]
struct SessionKeyEpoch {
    fingerprint: Option<[u8; 32]>,
    epoch: u32,
}

impl SessionKeyEpoch {
    fn accept(&mut self, session_key: &[u8; 32]) -> u32 {
        let fingerprint = sha256(session_key);
        if self.fingerprint.is_some_and(|last| last != fingerprint) {
            self.epoch = self.epoch.saturating_add(1);
        }
        self.fingerprint = Some(fingerprint);
        self.epoch
    }
}

impl ScrubbedBleFrame {
    fn from_packet(
        packet: DecodedPacket,
        session: &TransportSession,
        session_key: &mut Option<[u8; 32]>,
        session_key_epoch: &mut SessionKeyEpoch,
    ) -> Self {
        let payload = &packet.payload;
        let cmd = packet.cmd_type;
        let sub = packet.cmd_id;
        let payload = match (cmd, sub) {
            (0x2E, 0x01) => {
                let shared = session.ecdh_private_key.as_ref().and_then(|private_key| {
                    let public_key = payload.get(..65)?;
                    let expected = payload.get(65..97)?;
                    DeviceCrypto::p256_ecdh_shared_secret(private_key, public_key)
                        .filter(|shared| shared == expected)
                });
                let key_epoch = shared.map_or(0, |shared| {
                    let derived = derive_session_key(&shared);
                    *session_key = Some(derived);
                    session_key_epoch.accept(&derived)
                });
                BlePayload::Handshake {
                    accepted: shared.is_some(),
                    key_epoch,
                }
            }
            (0x1A | 0x1B, 0x07) if matches!(payload.len(), 8 | 9 | 87..) => {
                let sealed = payload.len() >= 87;
                let flag = payload.get(if sealed { 86 } else { 8 }).copied();
                let key_available = sealed
                    && session_key.as_ref().is_some_and(|key| {
                        DeviceCrypto::unwrap_file_key(key, &payload[24..70], &payload[70..86])
                            .is_some()
                    });
                BlePayload::FileHead {
                    file_id: read_u32_le(payload, 0),
                    file_size: read_u32_le(payload, 4),
                    flag,
                    sealed,
                    key_available,
                }
            }
            (0x1A | 0x1B, 0x08 | 0x12) => {
                // Match TransportSliceProcessor's stride and its optional final separator.
                let slices = packet.raw[9..]
                    .chunks(SLICE_RECORD_BYTES)
                    .take_while(|slice| slice.len() >= 5 + OPUS_FRAME_BYTES)
                    .map(|slice| (read_u32_le(slice, 0), slice[4]))
                    .collect();
                BlePayload::Audio(slices)
            }
            _ => scrub_ble_metadata(cmd, sub, payload)
                .map_or(BlePayload::Ignored, BlePayload::Metadata),
        };
        Self {
            status: packet.status_byte,
            cmd,
            sub,
            payload,
        }
    }

    const fn header(&self) -> [u8; 3] {
        [self.status, self.cmd, self.sub]
    }

    pub(crate) fn is_file_head(&self) -> bool {
        matches!(self.payload, BlePayload::FileHead { .. })
    }

    fn audio_slices(&self) -> &[(u32, u8)] {
        match &self.payload {
            BlePayload::Audio(slices) => slices,
            _ => &[],
        }
    }

    fn redacted(&self) -> Self {
        let mut frame = self.clone();
        if let BlePayload::Metadata(bytes) = &self.payload {
            frame.payload = scrub_ble_metadata(self.cmd, self.sub, bytes)
                .map_or(BlePayload::Ignored, BlePayload::Metadata);
        }
        frame
    }
}

fn scrub_ble_metadata(cmd: u8, sub: u8, payload: &[u8]) -> Option<Vec<u8>> {
    let len = match (cmd, sub) {
        (0x01, 0x01) => {
            // DeviceInfoModel layout, PROTOCOL.md §6.1. Keep partial fields the parser accepts.
            let mut telemetry = payload[..payload.len().min(56)].to_vec();
            let serial_present = telemetry.get(8..24).is_some_and(|serial| {
                let end = serial
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(serial.len());
                !serial[..end].iter().all(u8::is_ascii_whitespace)
            });
            if let Some(serial) = telemetry.get_mut(8..) {
                let len = serial.len().min(16);
                serial[..len].fill(0);
            }
            if serial_present {
                telemetry[8..24].copy_from_slice(b"D3200-REDACTED00");
            }
            let len = telemetry.len();
            telemetry[39.min(len)..45.min(len)].fill(0);
            if let Some(mac) = telemetry.get_mut(39..45) {
                mac.copy_from_slice(&[2, 0, 0, 0, 0, 1]);
            }
            for range in [3..8, 33..38, 51..56] {
                let field = &mut telemetry[range.start.min(len)..range.end.min(len)];
                if !is_firmware_version(field) {
                    field.fill(0);
                }
            }
            return Some(telemetry);
        }
        (0x1A, 0x01 | 0x0D | 0x0E) | (0x1B, 0x0E) if payload.len() >= 2 => {
            // OfflineFileList consumes only complete numeric records and an optional numeric trailer.
            let stride = if matches!((cmd, sub), (0x1A, 0x0D) | (0x1B, 0x0E)) {
                12
            } else {
                8
            };
            let count = usize::from(read_u16_le(payload, 0));
            let end = 2 + count.min((payload.len() - 2) / stride) * stride;
            end + 8 * usize::from(payload.len() - end >= 8)
        }
        (0x1A, 0x01 | 0x0D | 0x0E) | (0x1B, 0x0E) => 0,
        (0x18, 0x81) if payload.len() >= 5 && read_u32_le(payload, 0) > 2 && payload[4] <= 2 => 5,
        (0x18, 0x81) if payload.len() == 4 => 4,
        (0x18, 0x81 | 0x82) => payload.len().min(1),
        (0x1A, 0x06) if payload.len() == 5 => 5,
        (0x1A, 0x06) if payload.len() >= 4 => 4,
        (0x1A, 0x06) if payload.len() == 1 => 1,
        (0x1A | 0x1B, 0x10) if payload.len() >= 4 => 4,
        (0x1A, 0x06) | (0x1A | 0x1B, 0x09 | 0x0A | 0x10) => 0,
        _ => return None,
    };
    Some(payload[..len].to_vec())
}

fn is_firmware_version(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|&b| b.is_ascii_digit() || matches!(b, b'.' | b' ' | 0))
}

fn derive_session_key(shared: &[u8; 32]) -> [u8; 32] {
    let mut key = [0; 32];
    key.copy_from_slice(&DeviceCrypto::hkdf_sha256(
        shared,
        &[1, 2, 3],
        &[1, 2, 3],
        32,
    ));
    key
}

/// Single recorded boundary event in a [`FlightRecorder`] ring buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlightRecorderEntry {
    /// 1-based monotonic sequence number across the lifetime of the runtime session.
    pub seq: u64,
    /// Runtime view `generation` immediately after processing `input`.
    pub generation_after: u64,
    /// Mandatory redacted boundary input.
    pub input: RuntimeInput,
}

/// Serializable snapshot of a bounded [`FlightRecorder`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlightRecorderSnapshot {
    /// Configured ring-buffer capacity (`2048`).
    pub max_entries: usize,
    /// Count of entries evicted at capacity or replaced with a truncation marker.
    pub dropped_count: u64,
    /// Total entries recorded before eviction, counting a coalesced run once.
    pub total_recorded: u64,
    /// Retained entries in chronological order.
    pub entries: Vec<FlightRecorderEntry>,
}

/// Bounded in-memory recorder attached to each [`KoeRuntime`] session.
pub(crate) struct FlightRecorder {
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    next_seq: u64,
    dropped_count: u64,
    pending_poll_elapsed_ms: u64,
    entries: VecDeque<(FlightRecorderEntry, usize, bool)>,
    ble_framer: FrameReassembler,
    replay_discarded_bytes: Option<usize>,
    pending_bean_checkpoints: Option<Vec<BeanCheckpoint>>,
    replay_bean_checkpoints: Option<VecDeque<BeanCheckpoint>>,
    replay_bean_streams: HashSet<u32>,
    session_key_epoch: SessionKeyEpoch,
}

impl Default for FlightRecorder {
    fn default() -> Self {
        Self::with_limits(MAX_FLIGHT_RECORDER_ENTRIES, MAX_FLIGHT_RECORDER_BYTES)
    }
}

impl FlightRecorder {
    pub(crate) fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            max_entries: cap,
            max_bytes: max_bytes.max(MAX_SINGLE_ENTRY_BYTES),
            total_bytes: 0,
            next_seq: 1,
            dropped_count: 0,
            pending_poll_elapsed_ms: 0,
            entries: VecDeque::with_capacity(cap.min(64)),
            ble_framer: FrameReassembler::new(),
            replay_discarded_bytes: None,
            pending_bean_checkpoints: None,
            replay_bean_checkpoints: None,
            replay_bean_streams: HashSet::new(),
            session_key_epoch: SessionKeyEpoch::default(),
        }
    }

    pub(crate) fn accumulate_noop_poll(&mut self, elapsed_ms: u64) {
        self.pending_poll_elapsed_ms = self
            .pending_poll_elapsed_ms
            .saturating_add(elapsed_ms)
            .min(60_000);
    }

    pub(crate) fn take_pending_poll_elapsed_ms(&mut self) -> u64 {
        std::mem::take(&mut self.pending_poll_elapsed_ms)
    }

    pub(crate) fn record(&mut self, input: RuntimeInput, generation_after: u64) {
        self.record_redacted(input.redacted(), generation_after);
    }

    pub(crate) fn prepare_ble_chunk(
        &mut self,
        bytes: &[u8],
        session: &TransportSession,
        disconnected: bool,
    ) -> (Vec<ScrubbedBleFrame>, usize) {
        if disconnected {
            self.ble_framer.reset();
            return (Vec::new(), bytes.len());
        }
        // The live session can reset its framer on link transitions between notifications.
        if self.ble_framer.buffered_len() != session.reassembler.buffered_len() {
            self.ble_framer = session.reassembler.clone();
        }
        let incoming = self.ble_framer.buffered_len() + bytes.len();
        let packets = self.ble_framer.ingest(bytes);
        let mut discarded = incoming - self.ble_framer.buffered_len();
        let mut session_key = session.session_key;
        let mut frames: Vec<ScrubbedBleFrame> = Vec::new();
        for packet in packets {
            discarded -= packet.raw.len();
            let frame = ScrubbedBleFrame::from_packet(
                packet,
                session,
                &mut session_key,
                &mut self.session_key_epoch,
            );
            if matches!(frame.payload, BlePayload::Ignored) {
                if let Some(previous) = frames.last_mut() {
                    match &mut previous.payload {
                        BlePayload::Ignored => {
                            previous.payload = BlePayload::IgnoredRun(2);
                            continue;
                        }
                        BlePayload::IgnoredRun(count) => {
                            *count = count.saturating_add(1);
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            frames.push(frame);
        }
        (frames, discarded)
    }

    pub(crate) fn begin_bean_checkpoints(&mut self) {
        self.pending_bean_checkpoints = Some(Vec::new());
    }

    pub(crate) fn record_bean_checkpoint(&mut self, file_id: u32, wire_end: u32, prefix_slices: u32) {
        if let Some(checkpoints) = &mut self.pending_bean_checkpoints {
            checkpoints.push(BeanCheckpoint {
                file_id,
                wire_end,
                prefix_slices,
            });
        }
    }

    // The outer option distinguishes authoritative boundary replay from live/legacy VAD.
    pub(crate) fn replay_bean_cut(
        &mut self,
        file_id: u32,
        wire_end: u32,
        buffered_slices: u32,
        frame_slices: u32,
    ) -> Option<Option<u32>> {
        let checkpoints = self.replay_bean_checkpoints.as_mut()?;
        if !checkpoints.is_empty() {
            // A coalesced notification may open and finish this stream in one step.
            self.replay_bean_streams.insert(file_id);
        }
        let cut = if checkpoints.front().is_some_and(|cut| {
            cut.file_id == file_id
                && cut.wire_end == wire_end
                && cut.prefix_slices > buffered_slices.saturating_sub(frame_slices)
                && cut.prefix_slices <= buffered_slices
        }) {
            checkpoints.pop_front().map(|cut| cut.prefix_slices)
        } else {
            None
        };
        Some(cut)
    }

    pub(crate) fn record_ble_chunk(
        &mut self,
        prepared: (Vec<ScrubbedBleFrame>, usize),
        now: u64,
        generation_before: u64,
        generation_after: u64,
        initializes_clock: bool,
    ) {
        self.pending_poll_elapsed_ms = 0;
        let (frames, discarded) = prepared;
        let all_day_checkpoints = self.pending_bean_checkpoints.take().unwrap_or_default();
        let discarded_bytes = self.replay_discarded_bytes.take().unwrap_or(discarded);
        if frames.is_empty()
            && all_day_checkpoints.is_empty()
            && discarded_bytes == 0
            && generation_before == generation_after
            && !initializes_clock
        {
            return;
        }
        // Break the run at this notification only. Keep every frame in the original batch.
        if discarded_bytes == 0 && all_day_checkpoints.is_empty() {
            if let Some((header, start, count)) = contiguous_audio(&frames) {
                self.record_ble_run(&frames, header, start, count, now, generation_after);
                return;
            }
        }
        self.record_redacted(
            RuntimeInput::IngestScrubbedBle {
                frames,
                discarded_bytes,
                all_day_checkpoints,
                now,
            },
            generation_after,
        );
    }

    fn record_ble_run(
        &mut self,
        frames: &[ScrubbedBleFrame],
        header: [u8; 3],
        start: u32,
        slice_count: u64,
        now: u64,
        generation_after: u64,
    ) {
        if let Some((entry, bytes, _)) = self.entries.back_mut() {
            if let RuntimeInput::BleAudioRun {
                packet,
                start_sequence,
                count,
                slices_per_frame,
                timeline,
            } = &mut entry.input
            {
                let combined = *count + slice_count;
                if *packet == header
                    && combined <= MAX_BLE_RUN_SLICES
                    && u64::from(*start_sequence) + *count == u64::from(start)
                    && slices_per_frame.len() == frames.len()
                    && slices_per_frame
                        .iter()
                        .zip(frames)
                        .all(|(&count, frame)| usize::from(count) == frame.audio_slices().len())
                    && extend_audio_timeline(timeline, *count / slice_count, now)
                {
                    *count = combined;
                    entry.generation_after = generation_after;
                    let size = audio_run_budget(combined, slices_per_frame.len(), timeline.len());
                    self.total_bytes += size - *bytes;
                    *bytes = size;
                    self.evict_to_fit(0, 0);
                    return;
                }
            }
        }
        self.record_redacted(
            RuntimeInput::BleAudioRun {
                packet: header,
                start_sequence: start,
                count: slice_count,
                slices_per_frame: frames
                    .iter()
                    .map(|frame| frame.audio_slices().len() as u16)
                    .collect(),
                timeline: vec![(0, now, 0)],
            },
            generation_after,
        );
    }

    fn record_redacted(&mut self, input: RuntimeInput, generation_after: u64) {
        self.pending_poll_elapsed_ms = 0;
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let mut entry = FlightRecorderEntry {
            seq,
            generation_after,
            input,
        };
        let mut entry_bytes = estimate_entry_bytes(&entry);
        let mut truncated = false;
        if entry_bytes > MAX_SINGLE_ENTRY_BYTES {
            if let Some(marker) = truncate_oversized_input(&entry.input, entry_bytes) {
                entry.input = marker;
                entry_bytes = estimate_entry_bytes(&entry);
                self.dropped_count = self.dropped_count.saturating_add(1);
                truncated = true;
            }
        }
        self.evict_to_fit(1, entry_bytes);
        self.total_bytes += entry_bytes;
        self.entries.push_back((entry, entry_bytes, truncated));
    }

    fn evict_to_fit(&mut self, entries: usize, bytes: usize) {
        while self.entries.len() + entries > self.max_entries
            || self.total_bytes + bytes > self.max_bytes
        {
            let Some((_, dropped_bytes, truncated)) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes -= dropped_bytes;
            if !truncated {
                self.dropped_count = self.dropped_count.saturating_add(1);
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) const fn dropped_count(&self) -> u64 {
        self.dropped_count
    }

    pub(crate) fn snapshot_redacted(&self) -> FlightRecorderSnapshot {
        FlightRecorderSnapshot {
            max_entries: self.max_entries,
            dropped_count: self.dropped_count,
            total_recorded: self.next_seq.saturating_sub(1),
            entries: self
                .entries
                .iter()
                .map(|(entry, _, _)| FlightRecorderEntry {
                    seq: entry.seq,
                    generation_after: entry.generation_after,
                    input: entry.input.redacted(),
                })
                .collect(),
        }
    }
}

fn contiguous_audio(frames: &[ScrubbedBleFrame]) -> Option<([u8; 3], u32, u64)> {
    let first = frames.first()?;
    let header = first.header();
    let &(start, _) = first.audio_slices().first()?;
    let mut next = u64::from(start);
    for frame in frames {
        let slices = frame.audio_slices();
        if frame.header() != header || slices.is_empty() {
            return None;
        }
        for &(sequence, mark) in slices {
            if mark != 0 || u64::from(sequence) != next {
                return None;
            }
            next += 1;
        }
    }
    let count = next - u64::from(start);
    (count <= MAX_BLE_RUN_SLICES).then_some((header, start, count))
}

fn audio_run_budget(count: u64, frames: usize, clock_segments: usize) -> usize {
    // Upper bound on the JSON header, u16 frame sizes and three u64 values per clock segment.
    256 + 6 * frames + 65 * clock_segments + BLE_SLICE_BUDGET_BYTES * count as usize
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn estimate_entry_bytes(entry: &FlightRecorderEntry) -> usize {
    match &entry.input {
        RuntimeInput::BleAudioRun {
            count,
            slices_per_frame,
            timeline,
            ..
        } => audio_run_budget(*count, slices_per_frame.len(), timeline.len()),
        RuntimeInput::IngestScrubbedBle {
            frames,
            discarded_bytes,
            all_day_checkpoints,
            ..
        } => {
            // Keep malformed-input floods subject to the legacy wire-size budget.
            let discarded_budget = discarded_bytes
                .saturating_mul(2)
                .min(MAX_SINGLE_ENTRY_BYTES / 2);
            // Bound integer arrays and fixed field names without serializing on the BLE hot path.
            256 + discarded_budget
                + BEAN_CHECKPOINT_BUDGET_BYTES * all_day_checkpoints.len()
                + frames
                    .iter()
                    .map(|frame| {
                        256 + match &frame.payload {
                            BlePayload::Metadata(bytes) => 4 * bytes.len(),
                            BlePayload::Audio(slices) => 20 * slices.len(),
                            // Charge the replay expansion, even though the count serializes compactly.
                            BlePayload::IgnoredRun(count) => {
                                10_usize.saturating_mul(*count as usize)
                            }
                            _ => 0,
                        }
                    })
                    .sum::<usize>()
        }
        _ => serde_json::to_string(entry).map_or(256, |encoded| encoded.len().saturating_add(1)),
    }
}

fn truncate_oversized_input(input: &RuntimeInput, byte_len: usize) -> Option<RuntimeInput> {
    match input {
        RuntimeInput::DispatchJson { command, now } => {
            let original_type = command
                .get("type")
                .and_then(Value::as_str)
                .filter(|kind| kind.len() <= MAX_RECORDED_COMMAND_TYPE_BYTES);
            Some(RuntimeInput::DispatchJson {
                command: json!({
                    "type": OVERSIZED_ENTRY_SENTINEL,
                    "originalType": original_type,
                    "byteLen": byte_len,
                }),
                now: *now,
            })
        }
        RuntimeInput::IngestScrubbedBle {
            discarded_bytes,
            now,
            ..
        } => Some(RuntimeInput::IngestScrubbedBle {
            frames: Vec::new(),
            discarded_bytes: *discarded_bytes,
            all_day_checkpoints: Vec::new(),
            now: *now,
        }),
        _ => None,
    }
}

/// Publication semantics used by the runtime that recorded these BLE notifications.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BleGenerationPolicy {
    /// Legacy v1 bundles published every recognized notification boundary.
    #[default]
    PerNotification,
    /// Bucket pure progress and replay explicitly recorded All-Day checkpoints.
    ThrottledV1,
}

/// Redacted, replayable runtime diagnostics bundle exported across C ABI, JNI, CLI, and native hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsBundle {
    /// Bundle schema version (`1`).
    pub bundle_version: u32,
    /// Missing in legacy schema-v1 bundles, which use per-notification publication.
    #[serde(default)]
    pub ble_generation_policy: BleGenerationPolicy,
    /// Application semantic version string.
    pub app_version: String,
    /// Unix epoch timestamp in seconds when the bundle was exported.
    pub exported_at_epoch_sec: u64,
    /// Deterministic environment capture (`tzOffsetSecs`, `rngSeed`, `nonceSeed`, `initialNowSec`).
    pub env: RuntimeEnvMetadata,
    /// Expanded doctor snapshot including `runtimeState`.
    pub doctor: Value,
    /// Bounded redacted flight recorder entries.
    pub flight_recorder: FlightRecorderSnapshot,
}

/// Deterministic summary of key observable runtime state after replaying a bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaySnapshotSummary {
    /// Final runtime view generation.
    pub generation: u64,
    /// Final persisted workspace revision.
    pub revision: u64,
    /// Active UI section slug.
    pub section: String,
    /// Live (non-trashed) record count.
    pub record_count: usize,
    /// Trashed record count.
    pub trash_count: usize,
    /// Device connection phase slug.
    pub device_phase: String,
    /// Whether device handshake is complete.
    pub device_connected: bool,
    /// Whether device is currently busy recording or transferring.
    pub device_busy: bool,
    /// Whether runtime is awaiting stop confirmation from device.
    pub device_stopping: bool,
    /// Device transfer phase slug.
    pub transfer_phase: String,
    /// Lifecycle quit phase (`running`, `draining`, `blocked`, `ready`).
    pub quit_phase: String,
    /// Redacted top-level runtime error, if any.
    pub error: Option<String>,
}

/// Result returned by [`KoeRuntime::replay_bundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayReport {
    /// Number of flight-recorder entries replayed.
    pub entries_replayed: usize,
    /// Final view generation after replaying all entries.
    pub final_generation: u64,
    /// Whether earlier entries were evicted or replaced with truncation markers.
    pub truncated: bool,
    /// Count of flight-recorder entries evicted or truncated before export.
    pub dropped_count: u64,
    /// Whether legacy raw BLE inputs were recorded under system entropy without a replayable seed.
    pub non_deterministic_ble_crypto: bool,
    /// Explicit fidelity caveats discovered while preparing replay.
    pub warnings: Vec<String>,
    /// Final doctor projection (with `runtimeState`) after replay.
    pub doctor: Value,
    /// Condensed snapshot summary for quick equality assertions and CLI inspection.
    pub snapshot_summary: ReplaySnapshotSummary,
}

const REPLAY_BEAN_KEY: [u8; 32] = [0x24; 32];
const REPLAY_FILE_KEY: [u8; 32] = [0x42; 32];
const REPLAY_FILE_NONCE: [u8; 16] = [0x19; 16];
const REPLAY_SESSION_NONCE: [u8; 16] = [0x33; 16];

struct BleReplay {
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

    fn drain_outbound(&mut self, runtime: &mut KoeRuntime) {
        if runtime.device.session.ecdh_private_key.is_none() {
            self.client_public_key = None;
        }
        for frame in runtime.drain_outbound_ble_frames() {
            if frame.get(5..7) == Some(&[0x2E, 0x01]) {
                self.client_public_key = frame.get(9..74).and_then(|key| key.try_into().ok());
            }
        }
    }

    fn ingest_notification(
        &mut self,
        runtime: &mut KoeRuntime,
        frames: &[ScrubbedBleFrame],
        discarded_bytes: usize,
        now: u64,
    ) -> Result<(), String> {
        let session = &runtime.device.session;
        // Preview the prefix with the real transport rules, then commit one notification.
        let preview_until = frames
            .iter()
            .rposition(|frame| {
                matches!(
                    frame.payload,
                    BlePayload::Audio(_) | BlePayload::FileHead { sealed: true, .. }
                )
            })
            .filter(|&end| {
                frames[..end].iter().any(|frame| {
                    !matches!(
                        frame.payload,
                        BlePayload::Audio(_) | BlePayload::Ignored | BlePayload::IgnoredRun(_)
                    )
                })
            })
            .unwrap_or(0);
        let mut preview = if preview_until > 0 {
            self.preview_opus_bytes += session.opus_buffer.len();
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
            match &frame.payload {
                BlePayload::Ignored => {
                    append_rx_frame(&mut notification, frame.status, 0, 0, &[])?;
                    continue;
                }
                BlePayload::IgnoredRun(count) => {
                    for _ in 0..*count {
                        append_rx_frame(&mut notification, frame.status, 0, 0, &[])?;
                    }
                    continue;
                }
                BlePayload::Metadata(bytes) => {
                    payload = scrub_ble_metadata(frame.cmd, frame.sub, bytes).unwrap_or_default();
                }
                BlePayload::Handshake {
                    accepted,
                    key_epoch,
                } => {
                    if let Some(client) = self.client_public_key.filter(|_| *accepted) {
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
                }
                BlePayload::FileHead {
                    file_id,
                    file_size,
                    flag,
                    sealed,
                    key_available,
                } => {
                    if *key_available && state.session_key.is_none() {
                        return Err("BLE 文件头需要已建立的回放会话密钥".into());
                    }
                    payload.extend_from_slice(&file_id.to_le_bytes());
                    payload.extend_from_slice(&file_size.to_le_bytes());
                    if *sealed {
                        payload.extend_from_slice(&REPLAY_FILE_NONCE);
                        // Encrypt even the invalid synthetic wrapper so it cannot open successfully.
                        let mut material = [0; 46];
                        if *key_available {
                            material[..14].copy_from_slice(FILE_KEY_MAGIC);
                            material[14..].copy_from_slice(&REPLAY_FILE_KEY);
                        }
                        let wrapped = state.session_key.as_ref().and_then(|key| {
                            DeviceCrypto::aes_ctr_decrypt(&material, key, &REPLAY_SESSION_NONCE)
                        });
                        payload.extend_from_slice(wrapped.as_deref().unwrap_or(&[0; 46]));
                        payload.extend_from_slice(&REPLAY_SESSION_NONCE);
                        payload.push(flag.unwrap_or(0));
                    } else {
                        payload.extend(flag);
                    }
                }
                BlePayload::Audio(slices) => {
                    for &(sequence, mark) in slices {
                        payload.extend_from_slice(&self.audio_payload(
                            sequence,
                            mark,
                            state.active_file_key.is_some() && state.active_nonce.is_some(),
                        ));
                    }
                }
            }
            let start = notification.len();
            append_rx_frame(
                &mut notification,
                frame.status,
                frame.cmd,
                frame.sub,
                &payload,
            )?;
            if index < preview_until {
                if let Some(preview) = &mut preview {
                    let packet = DecodedPacket::from_bytes(&notification[start..]);
                    preview.ingest_ble_frame(&packet, now);
                }
            }
        }
        // Preserve recorder accounting without regenerating malformed wire bytes.
        runtime.flight_recorder.replay_discarded_bytes = Some(discarded_bytes);
        runtime.ingest_ble_chunk(&notification, now);
        Ok(())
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

    fn ingest_audio_run(
        &mut self,
        runtime: &mut KoeRuntime,
        packet: [u8; 3],
        start_sequence: u32,
        count: u64,
        slices_per_frame: &[u16],
        timeline: &[(u64, u64, u64)],
    ) -> Result<(), String> {
        let [status, cmd, sub] = packet;
        let mut notification = Vec::new();
        let mut payload = Vec::new();
        let mut times = timeline.iter().peekable();
        let mut clock = (0, 0, 0);
        let mut sequence = u64::from(start_sequence);
        let mut offset = 0;
        while sequence < u64::from(start_sequence) + count {
            if let Some(next) = times.next_if(|point| point.0 == offset) {
                clock = *next;
            }
            let (start, now, step) = clock;
            let encrypted = runtime.device.session.active_file_key.is_some();
            notification.clear();
            for &slices in slices_per_frame {
                payload.clear();
                for _ in 0..slices {
                    payload.extend_from_slice(&self.audio_payload(sequence as u32, 0, encrypted));
                    sequence += 1;
                }
                append_rx_frame(&mut notification, status, cmd, sub, &payload)?;
            }
            runtime.ingest_ble_chunk(&notification, now + (offset - start) * step);
            self.drain_outbound(runtime);
            offset += 1;
        }
        Ok(())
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

fn extend_audio_timeline(timeline: &mut Vec<(u64, u64, u64)>, offset: u64, now: u64) -> bool {
    let Some((start, first, step)) = timeline.last_mut() else {
        return false;
    };
    let delta = offset - *start;
    if let Some(elapsed) = now.checked_sub(*first) {
        if delta == 1 {
            *step = elapsed;
            return true;
        }
        if step.checked_mul(delta) == Some(elapsed) {
            return true;
        }
    }
    if timeline.len() == MAX_BLE_CLOCK_SEGMENTS {
        return false;
    }
    timeline.push((offset, now, 0));
    true
}

fn validate_audio_run(
    start: u32,
    count: u64,
    slices_per_frame: &[u16],
    timeline: &[(u64, u64, u64)],
) -> Result<u64, String> {
    if !(1..=MAX_BLE_RUN_SLICES).contains(&count)
        || u64::from(start) + count - 1 > u64::from(u32::MAX)
    {
        return Err(format!("无效的 BLE 音频片段计数或序号：{count}"));
    }
    let frame_slice_limit = (usize::from(u16::MAX) - 10) / SLICE_RECORD_BYTES;
    if slices_per_frame.is_empty()
        || slices_per_frame.len() as u64 > count
        || slices_per_frame
            .iter()
            .any(|&slices| !(1..=frame_slice_limit).contains(&usize::from(slices)))
    {
        return Err("无效的 BLE 音频帧布局".into());
    }
    let notification_size = slices_per_frame
        .iter()
        .map(|&slices| u64::from(slices))
        .sum::<u64>();
    if !count.is_multiple_of(notification_size) {
        return Err("BLE 音频帧布局与片段计数不一致".into());
    }
    let notifications = count / notification_size;
    if timeline.len() > MAX_BLE_CLOCK_SEGMENTS || timeline.first().is_none_or(|point| point.0 != 0)
    {
        return Err("无效的 BLE 音频时间轴".into());
    }
    for (index, &(start, now, step)) in timeline.iter().enumerate() {
        let end = timeline
            .get(index + 1)
            .map_or(notifications, |point| point.0);
        if end <= start
            || end > notifications
            || step
                .checked_mul(end - start - 1)
                .and_then(|span| now.checked_add(span))
                .is_none()
        {
            return Err("无效的 BLE 音频时间轴".into());
        }
    }
    Ok(notifications)
}

fn hex_to_bytes(hex: &str) -> Result<Vec<u8>, String> {
    if !hex.len().is_multiple_of(2) {
        return Err("无效的 BLE 十六进制长度".into());
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    for pair in raw.as_chunks::<2>().0 {
        let hi = decode_hex_nibble(pair[0]).ok_or("无效的 BLE 十六进制字符")?;
        let lo = decode_hex_nibble(pair[1]).ok_or("无效的 BLE 十六进制字符")?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

const fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_secret_key(key: &str) -> bool {
    let norm = normalize_key(key);
    matches!(
        norm.as_str(),
        "apikey"
            | "deepseekapikey"
            | "token"
            | "secret"
            | "password"
            | "authorization"
            | "credential"
            | "key"
            | "privatekey"
            | "accesstoken"
            | "refreshtoken"
            | "mcpsynctoken"
    ) || norm.ends_with("apikey")
        || norm.ends_with("token")
        || norm.ends_with("secret")
        || norm.ends_with("password")
        || norm.ends_with("authorization")
        || norm.ends_with("credential")
        || norm.ends_with("privatekey")
}

fn is_private_text_key(key: &str) -> bool {
    let norm = normalize_key(key);
    matches!(
        norm.as_str(),
        "text"
            | "question"
            | "title"
            | "content"
            | "note"
            | "speaker"
            | "fromspeaker"
            | "tospeaker"
            | "path"
            | "directory"
            | "query"
            | "project"
            | "devicename"
            | "message"
            | "minutesvocabulary"
            | "serialnumber"
            | "blemac"
            | "macaddress"
            | "boxmac"
    )
}

fn is_endpoint_key(key: &str) -> bool {
    let norm = normalize_key(key);
    matches!(
        norm.as_str(),
        "asrendpoint"
            | "chatendpoint"
            | "endpoint"
            | "url"
            | "updateendpoint"
            | "downloadurl"
            | "releaseurl"
    ) || norm.ends_with("endpoint")
        || norm.ends_with("url")
}

fn scrub_url_credentials(raw: &str) -> String {
    let cleaned = redact_secret_patterns(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return cleaned;
    }
    let without_query = trimmed
        .find(['?', '#'])
        .map_or(trimmed, |idx| &trimmed[..idx]);
    if let Some(scheme_idx) = without_query.find("://") {
        let scheme = &without_query[..scheme_idx + 3];
        let rest = &without_query[scheme_idx + 3..];
        let (authority, _) = rest
            .find('/')
            .map_or((rest, ""), |slash| (&rest[..slash], &rest[slash..]));
        let clean_authority = authority
            .rfind('@')
            .map_or(authority, |at| &authority[at + 1..]);
        format!("{scheme}{clean_authority}")
    } else {
        let (authority, _) = without_query
            .find('/')
            .map_or((without_query, ""), |slash| {
                (&without_query[..slash], &without_query[slash..])
            });
        let clean_authority = authority
            .rfind('@')
            .map_or(authority, |at| &authority[at + 1..]);
        clean_authority.to_owned()
    }
}

fn is_redacted_text_placeholder(trimmed: &str) -> bool {
    trimmed
        .strip_prefix("[REDACTED_TEXT_")
        .and_then(|rest| rest.strip_suffix(']'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn redact_free_text(value: &str) -> String {
    if value.trim().is_empty() {
        return String::new();
    }
    value
        .split('\n')
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                String::new()
            } else if is_redacted_text_placeholder(trimmed) {
                trimmed.to_owned()
            } else {
                format!("[REDACTED_TEXT_{}]", trimmed.chars().count())
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Scrubs secret token patterns (`sk-*`, `Bearer *`, `Basic *`) from an arbitrary string.
#[must_use]
pub(crate) fn redact_secret_patterns(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return input.to_owned();
    }
    let lower_trimmed = trimmed.to_ascii_lowercase();
    if lower_trimmed.starts_with("bearer ") || lower_trimmed.starts_with("basic ") {
        return "[REDACTED]".to_owned();
    }

    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(next_rest) = match_auth_prefix(rest) {
            result.push_str("[REDACTED]");
            rest = next_rest;
            continue;
        }
        if let Some(mac) = rest.as_bytes().get(..17) {
            let separator = mac[2];
            if matches!(separator, b':' | b'-')
                && mac.iter().enumerate().all(|(i, b)| {
                    if i % 3 == 2 {
                        *b == separator
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
            {
                // Android prefixes its opaque connection ID with the BLE address.
                result.push_str("[REDACTED_MAC]");
                rest = &rest[17..];
                continue;
            }
        }
        if rest.starts_with("sk-") {
            let after_prefix = &rest[3..];
            let token_len = after_prefix
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
                .unwrap_or(after_prefix.len());
            if token_len > 0 {
                result.push_str("[REDACTED]");
                rest = &rest[3 + token_len..];
                continue;
            }
        }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            result.push(ch);
            rest = chars.as_str();
        } else {
            break;
        }
    }
    result
}

fn match_auth_prefix(rest: &str) -> Option<&str> {
    for prefix in ["bearer ", "basic "] {
        let len = prefix.len();
        if rest.len() > len
            && rest.is_char_boundary(len)
            && rest[..len].eq_ignore_ascii_case(prefix)
        {
            let tail = &rest[len..];
            let token_end = tail
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '}' | ']')
                })
                .unwrap_or(tail.len());
            if token_end > 0 {
                return Some(&tail[token_end..]);
            }
        }
    }
    None
}

/// Recursively redacts secret keys, secret value patterns, and private free-text fields in JSON.
#[must_use]
pub fn redact_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let redacted = if is_secret_key(k) {
                    redact_secret_field(v)
                } else if is_endpoint_key(k) {
                    redact_endpoint_field(v)
                } else if is_private_text_key(k) {
                    if matches!(
                        normalize_key(k).as_str(),
                        "serialnumber" | "blemac" | "macaddress" | "boxmac"
                    ) {
                        redact_secret_field(v)
                    } else {
                        redact_private_text_field(v)
                    }
                } else if k == "firmwareVersion"
                    && v.as_str()
                        .is_some_and(|text| !is_firmware_version(text.as_bytes()))
                {
                    Value::String(String::new())
                } else {
                    redact_json_value(v)
                };
                out.insert(k.clone(), redacted);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_json_value).collect()),
        Value::String(s) => Value::String(redact_secret_patterns(s)),
        other => other.clone(),
    }
}

fn redact_secret_field(value: &Value) -> Value {
    match value {
        Value::Null => Value::Null,
        Value::String(s) if s.trim().is_empty() => Value::String(String::new()),
        Value::String(_) => Value::String("[REDACTED]".to_owned()),
        Value::Array(items) => Value::Array(items.iter().map(redact_secret_field).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_secret_field(v)))
                .collect(),
        ),
        _ => Value::String("[REDACTED]".to_owned()),
    }
}

fn redact_endpoint_field(value: &Value) -> Value {
    match value {
        Value::Null => Value::Null,
        Value::String(s) => Value::String(scrub_url_credentials(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_endpoint_field).collect()),
        other => redact_json_value(other),
    }
}

fn redact_private_text_field(value: &Value) -> Value {
    match value {
        Value::Null => Value::Null,
        Value::String(s) => Value::String(redact_free_text(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_private_text_field).collect()),
        other => redact_json_value(other),
    }
}

impl KoeRuntime {
    /// Builds the expanded read-only doctor projection without advancing timers or mutating state.
    #[must_use]
    pub fn doctor_snapshot_readonly(&self) -> Value {
        let device = self.device_json();
        let error = self.error_str().map(redact_secret_patterns);
        let section = serde_json::to_value(self.selection.location.page)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "today".to_owned());
        let quit_blockers = self.quit_blocker_codes();
        let runtime_state = json!({
            "generation": self.generation,
            "section": section,
            "activeCaptureTag": self.active_capture.tag(),
            "devicePhase": device["phase"],
            "transferPhase": device["transferPhase"],
            "deviceBusy": self.is_device_busy(),
            "quitting": self.is_quitting(),
            "quitBlockers": quit_blockers,
            "requiresReopen": self.store.requires_reopen(),
            "pendingWorkCount": self.pending.len(),
            "completedQueueDepth": self.completed.len(),
            "speechSessionCount": self.captures.sessions.len(),
            "captureLaneCount": self.active_capture.microphone().map_or(0, |m| m.lane_count()),
            "flightRecorderEntries": self.flight_recorder.len(),
            "flightRecorderDropped": self.flight_recorder.dropped_count(),
        });
        json!({
            "workspaceReadable": true,
            "version": self.app_update.current_version.to_string(),
            "build": self.app_update.current_build,
            "generation": self.generation,
            "appUpdate": self.app_update_json(),
            "device": device,
            "provider": self.provider_json(),
            "error": error,
            "runtimeState": runtime_state,
        })
    }

    /// Exports a side-effect-free, redacted diagnostics bundle suitable for deterministic replay.
    #[must_use]
    pub fn export_diagnostics_bundle(&self, now: u64) -> DiagnosticsBundle {
        let eff_now = if now > 0 {
            now
        } else if self.last_now_sec > 0 {
            self.last_now_sec
        } else {
            self.env.clock().now_sec()
        };
        let doctor = redact_json_value(&self.doctor_snapshot_readonly());
        DiagnosticsBundle {
            bundle_version: DIAGNOSTICS_BUNDLE_VERSION,
            ble_generation_policy: BleGenerationPolicy::ThrottledV1,
            app_version: self.app_update.current_version.to_string(),
            exported_at_epoch_sec: eff_now,
            env: self.env.metadata(),
            doctor,
            flight_recorder: self.flight_recorder.snapshot_redacted(),
        }
    }

    /// Exports a side-effect-free, redacted diagnostics bundle serialized as UTF-8 JSON.
    #[must_use]
    pub fn export_diagnostics_json(&self, now: u64) -> String {
        let bundle = self.export_diagnostics_bundle(now);
        serde_json::to_string(&bundle).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Deterministically replays a redacted [`DiagnosticsBundle`] into a clean workspace directory.
    pub fn replay_bundle(
        workspace_dir: &Path,
        bundle: &DiagnosticsBundle,
    ) -> Result<ReplayReport, String> {
        if bundle.bundle_version != DIAGNOSTICS_BUNDLE_VERSION {
            return Err(format!(
                "不支持的诊断包版本：{}（当前仅支持版本 {}）",
                bundle.bundle_version, DIAGNOSTICS_BUNDLE_VERSION
            ));
        }
        if bundle.flight_recorder.entries.len() > MAX_FLIGHT_RECORDER_ENTRIES {
            return Err(format!(
                "诊断包事件数 {} 超过上限 {}",
                bundle.flight_recorder.entries.len(),
                MAX_FLIGHT_RECORDER_ENTRIES
            ));
        }
        if let Some(offset) = bundle.env.tz_offset_secs {
            if !(-MAX_TZ_OFFSET_SECS..=MAX_TZ_OFFSET_SECS).contains(&offset)
                || chrono::FixedOffset::east_opt(offset).is_none()
            {
                return Err(format!("无效的时区偏移量：{offset}"));
            }
        }
        let mut ble_slices = 0u64;
        let mut ble_frames = 0u64;
        let mut other_ble_frames = 0u64;
        let mut handshakes = 0u64;
        let mut metadata_bytes = 0usize;
        let mut legacy_hex_bytes = 0usize;
        let mut legacy_tail = Vec::new();
        for entry in &bundle.flight_recorder.entries {
            match &entry.input {
                RuntimeInput::IngestMicrophonePcm { sample_count, .. }
                    if *sample_count > MAX_REPLAY_PCM_SAMPLES =>
                {
                    return Err(format!(
                        "音频片段采样数 {sample_count} 超过回放上限 {MAX_REPLAY_PCM_SAMPLES}"
                    ));
                }
                RuntimeInput::IngestBleChunk { bytes_hex, .. } => {
                    if bytes_hex.len() > MAX_REPLAY_BLE_HEX_BYTES {
                        return Err(format!(
                            "BLE 十六进制长度 {} 超过回放上限 {MAX_REPLAY_BLE_HEX_BYTES}",
                            bytes_hex.len(),
                        ));
                    }
                    legacy_hex_bytes = legacy_hex_bytes.saturating_add(bytes_hex.len());
                    if legacy_hex_bytes > 2 * MAX_REPLAY_BLE_HEX_BYTES {
                        return Err("诊断包的旧版 BLE 数据超过回放上限".into());
                    }
                    // Count candidate headers even across MTU boundaries and resyncs.
                    legacy_tail.extend(hex_to_bytes(bytes_hex)?);
                    for header in legacy_tail
                        .windows(7)
                        .filter(|header| header.starts_with(&RX_MAGIC))
                    {
                        ble_frames += 1;
                        other_ble_frames += u64::from(!matches!(
                            (header[5], header[6]),
                            (0x1A | 0x1B, 0x08 | 0x12)
                        ));
                        handshakes += u64::from(header[5..7] == [0x2E, 0x01]);
                    }
                    legacy_tail.drain(..legacy_tail.len().saturating_sub(6));
                }
                RuntimeInput::IngestScrubbedBle {
                    frames,
                    all_day_checkpoints,
                    ..
                } => {
                    if frames.len() as u64 > MAX_NOTIFICATION_FRAMES {
                        return Err("单条 BLE 通知的帧数超过回放上限".into());
                    }
                    let mut notification_frames = 0u64;
                    let mut audio_frames = 0;
                    for frame in frames {
                        let (count, audio) = match &frame.payload {
                            BlePayload::Audio(slices) => {
                                if !matches!((frame.cmd, frame.sub), (0x1A | 0x1B, 0x08 | 0x12)) {
                                    return Err("无效的 BLE 音频命令".into());
                                }
                                if slices.len() > (usize::from(u16::MAX) - 10) / SLICE_RECORD_BYTES
                                {
                                    return Err("单个 BLE 帧的音频片段数超过回放上限".into());
                                }
                                ble_slices += slices.len() as u64;
                                (1, !slices.is_empty())
                            }
                            BlePayload::IgnoredRun(count) if *count > 0 => {
                                (u64::from(*count), false)
                            }
                            BlePayload::IgnoredRun(_) => return Err("无效的 BLE 忽略帧计数".into()),
                            BlePayload::Metadata(bytes) => {
                                if bytes.len() > MAX_REPLAY_BLE_METADATA_BYTES {
                                    return Err("单个 BLE 帧的元数据超过回放上限".into());
                                }
                                metadata_bytes += bytes.len();
                                if metadata_bytes > MAX_REPLAY_TOTAL_METADATA_BYTES {
                                    return Err("诊断包的 BLE 元数据总量超过回放上限".into());
                                }
                                (1, false)
                            }
                            BlePayload::Handshake { accepted, .. } => {
                                if (frame.cmd, frame.sub) != (0x2E, 0x01) {
                                    return Err("无效的 BLE 握手命令".into());
                                }
                                handshakes += u64::from(*accepted);
                                (1, false)
                            }
                            _ => (1, false),
                        };
                        notification_frames += count;
                        if notification_frames > MAX_NOTIFICATION_FRAMES {
                            return Err("单条 BLE 通知的帧数超过回放上限".into());
                        }
                        if audio {
                            audio_frames += 1;
                        } else {
                            other_ble_frames += count;
                        }
                    }
                    if !all_day_checkpoints.is_empty()
                        && (bundle.ble_generation_policy != BleGenerationPolicy::ThrottledV1
                            || all_day_checkpoints.len() > audio_frames
                            || all_day_checkpoints.iter().any(|cut| !cut.is_valid()))
                    {
                        return Err("无效的全天听记录音豆封段边界".into());
                    }
                    metadata_bytes += BEAN_CHECKPOINT_BUDGET_BYTES * all_day_checkpoints.len();
                    if metadata_bytes > MAX_REPLAY_TOTAL_METADATA_BYTES {
                        return Err("诊断包的 BLE 元数据总量超过回放上限".into());
                    }
                    ble_frames += notification_frames;
                }
                RuntimeInput::BleAudioRun {
                    packet,
                    start_sequence,
                    count,
                    slices_per_frame,
                    timeline,
                } => {
                    if !matches!(packet, [_, 0x1A | 0x1B, 0x08 | 0x12]) {
                        return Err("无效的 BLE 音频命令".into());
                    }
                    let notifications =
                        validate_audio_run(*start_sequence, *count, slices_per_frame, timeline)?;
                    ble_slices += *count;
                    ble_frames += notifications * slices_per_frame.len() as u64;
                }
                _ => {}
            }
            if ble_slices > MAX_REPLAY_BLE_SLICES {
                return Err("诊断包的 BLE 音频片段总数超过回放上限".into());
            }
            if ble_frames > MAX_REPLAY_BLE_FRAMES || other_ble_frames > MAX_REPLAY_BLE_OTHER_FRAMES
            {
                return Err("诊断包的 BLE 帧数超过回放上限".into());
            }
            if handshakes > MAX_REPLAY_BLE_HANDSHAKES {
                return Err("诊断包的 BLE 握手帧数超过回放上限".into());
            }
        }

        let env = RuntimeEnv::for_replay(&bundle.env);
        let credentials = Box::new(IsolatedCredentials::deterministic(bundle.env.replay_seed()));
        let mut runtime = Self::open_with_env(workspace_dir, credentials, env)?;
        runtime.device.throttle_ble_progress =
            bundle.ble_generation_policy == BleGenerationPolicy::ThrottledV1;
        if runtime.device.throttle_ble_progress {
            runtime.flight_recorder.replay_bean_checkpoints = Some(VecDeque::new());
        }
        let mut ble = BleReplay::new()?;

        for entry in &bundle.flight_recorder.entries {
            match &entry.input {
                RuntimeInput::DispatchJson { command, now } => {
                    let kind = command.get("type").and_then(Value::as_str);
                    if kind == Some(OVERSIZED_ENTRY_SENTINEL) {
                        continue;
                    }
                    let payload = if kind == Some(INVALID_DISPATCH_SENTINEL) {
                        "{invalid".to_owned()
                    } else {
                        command.to_string()
                    };
                    let _ = runtime.dispatch_json(&payload, *now);
                }
                RuntimeInput::IngestBleChunk { bytes_hex, now } => {
                    let bytes = hex_to_bytes(bytes_hex)?;
                    runtime.ingest_ble_chunk(&bytes, *now);
                }
                RuntimeInput::IngestScrubbedBle {
                    frames,
                    discarded_bytes,
                    all_day_checkpoints,
                    now,
                } => {
                    let active_bean_file = |runtime: &Self| {
                        let session = &runtime.device.session;
                        session.active_file_id.filter(|_| {
                            runtime.active_capture.all_day_is_bean() && session.active_is_realtime
                        })
                    };
                    let file_before = active_bean_file(&runtime);
                    if let Some(queue) = &mut runtime.flight_recorder.replay_bean_checkpoints {
                        queue.extend(all_day_checkpoints);
                    }
                    ble.ingest_notification(&mut runtime, frames, *discarded_bytes, *now)?;
                    let file_after = active_bean_file(&runtime);
                    let recorder = &mut runtime.flight_recorder;
                    if let Some(queue) = &mut recorder.replay_bean_checkpoints {
                        if queue.iter().any(|cut| {
                            bundle.flight_recorder.dropped_count == 0
                                || Some(cut.file_id) == file_before
                                || Some(cut.file_id) == file_after
                                || recorder.replay_bean_streams.contains(&cut.file_id)
                        }) {
                            return Err("全天听记录音豆封段与通知边界不一致".into());
                        }
                        queue.clear();
                        recorder.replay_bean_streams.clear();
                    }
                }
                RuntimeInput::BleAudioRun {
                    packet,
                    start_sequence,
                    count,
                    slices_per_frame,
                    timeline,
                } => {
                    ble.ingest_audio_run(
                        &mut runtime,
                        *packet,
                        *start_sequence,
                        *count,
                        slices_per_frame,
                        timeline,
                    )?;
                }
                RuntimeInput::IngestMicrophonePcm {
                    record_id,
                    session_id,
                    lane,
                    sequence,
                    sample_count,
                    timing,
                    now,
                } => {
                    let synthesized: Vec<i16> = (0..*sample_count)
                        .map(|idx| ((idx % 64) as i16).wrapping_mul(16))
                        .collect();
                    let _ = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
                        record_id,
                        session_id,
                        lane,
                        sequence: *sequence,
                        samples: &synthesized,
                        timing: *timing,
                        last_projected_now_sec: 0,
                        now: *now,
                    });
                }
                RuntimeInput::ReportPlaybackProgress {
                    record_id,
                    request_id,
                    position_ms,
                    is_playing,
                    last_projected_now_sec,
                    now,
                } => {
                    let _ = runtime.report_playback_progress(
                        record_id,
                        *request_id,
                        *position_ms,
                        *is_playing,
                        *last_projected_now_sec,
                        *now,
                    );
                }
                RuntimeInput::PollTimers { elapsed_ms, now } => {
                    runtime.poll_timers(*elapsed_ms, *now);
                }
            }
            ble.drain_outbound(&mut runtime);
            let _ = runtime.drain_local_asr_effects();
        }

        let dropped_count = bundle.flight_recorder.dropped_count;
        let truncated = dropped_count > 0;
        let non_deterministic_ble_crypto = bundle.env.rng_seed.is_none()
            && bundle
                .flight_recorder
                .entries
                .iter()
                .any(|entry| matches!(entry.input, RuntimeInput::IngestBleChunk { .. }));
        let mut warnings = Vec::new();
        if truncated {
            warnings.push(format!(
                "flight_recorder_truncated: {dropped_count} entries were evicted or truncated before export"
            ));
        }
        if non_deterministic_ble_crypto {
            warnings.push(
                "non_deterministic_ble_crypto: bundle captured under system entropy without rngSeed"
                    .to_owned(),
            );
        }

        let doctor = redact_json_value(&runtime.doctor_snapshot_readonly());
        let snapshot_summary = runtime.replay_snapshot_summary(bundle.exported_at_epoch_sec);
        Ok(ReplayReport {
            entries_replayed: bundle.flight_recorder.entries.len(),
            final_generation: runtime.generation(),
            truncated,
            dropped_count,
            non_deterministic_ble_crypto,
            warnings,
            doctor,
            snapshot_summary,
        })
    }

    fn replay_snapshot_summary(&self, now: u64) -> ReplaySnapshotSummary {
        let snap = self.snapshot(now);
        ReplaySnapshotSummary {
            generation: self.generation,
            revision: self.workspace().revision(),
            section: snap["section"].as_str().unwrap_or("today").to_owned(),
            record_count: snap["records"].as_array().map_or(0, Vec::len),
            trash_count: snap["trashRecords"].as_array().map_or(0, Vec::len),
            device_phase: snap["device"]["phase"]
                .as_str()
                .unwrap_or("disconnected")
                .to_owned(),
            device_connected: snap["device"]["connected"].as_bool().unwrap_or(false),
            device_busy: snap["device"]["busy"].as_bool().unwrap_or(false),
            device_stopping: snap["device"]["stopping"].as_bool().unwrap_or(false),
            transfer_phase: snap["device"]["transferPhase"]
                .as_str()
                .unwrap_or("idle")
                .to_owned(),
            quit_phase: snap["lifecycle"]["quitPhase"]
                .as_str()
                .unwrap_or("running")
                .to_owned(),
            error: self.error_str().map(redact_secret_patterns),
        }
    }
}
