//! DJI DUML v2 framing, privacy-safe diagnostics, deterministic session and writes.
//!
//! Protocol offsets and write layouts independently implemented against the
//! Helios vectors and usokawa/dji-mic-mo (dji-mic-mo.py, scan/send/send_time).

use std::{collections::VecDeque, fmt};

const MIN_FRAME: usize = 13;
const MAX_FRAME: usize = 512;
const HEADER: usize = 11;
const MAX_OUTBOUND: usize = 64;

/// Delay before reporting all transmitters unavailable during recording.
pub const ALL_TX_UNAVAILABLE_DEBOUNCE_MS: u64 = 3_000;
/// Minimum elapsed time between successive outbound writes.
pub const OUTBOUND_WRITE_COOLDOWN_MS: u64 = 250;

/// DUML reflected CRC-8 with initial value 0x77.
pub fn crc8_duml(bytes: &[u8]) -> u8 {
    let mut crc = 0x77;
    for &byte in bytes {
        crc ^= byte;
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0x8c } else { 0 };
        }
    }
    crc
}

/// DUML reflected CRC-16 with initial value 0x3692.
pub fn crc16_duml(bytes: &[u8]) -> u16 {
    let mut crc = 0x3692;
    for &byte in bytes {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0x8408 } else { 0 };
        }
    }
    crc
}

fn frame_length(header: &[u8]) -> Option<usize> {
    if header.len() < 4 || header[0] != 0x55 || crc8_duml(&header[..3]) != header[3] {
        return None;
    }
    let word = u16::from_le_bytes([header[1], header[2]]);
    let len = usize::from(word & 0x3ff);
    (word >> 10 == 1 && (MIN_FRAME..=MAX_FRAME).contains(&len)).then_some(len)
}

fn valid_frame(raw: &[u8]) -> bool {
    frame_length(raw) == Some(raw.len())
        && crc16_duml(&raw[..raw.len() - 2])
            == u16::from_le_bytes([raw[raw.len() - 2], raw[raw.len() - 1]])
}

fn finish_frame(raw: &mut [u8]) {
    raw[3] = crc8_duml(&raw[..3]);
    let end = raw.len() - 2;
    let crc = crc16_duml(&raw[..end]);
    raw[end..].copy_from_slice(&crc.to_le_bytes());
}

/// A checksum-validated frame. Raw bytes and payload may contain identifiers;
/// use [redact_frame] instead for all diagnostic output.
#[derive(Clone, PartialEq, Eq)]
pub struct DumlFrame {
    raw: Vec<u8>,
}

impl DumlFrame {
    /// Source address.
    pub fn src(&self) -> u8 {
        self.raw[4]
    }
    /// Destination address.
    pub fn dst(&self) -> u8 {
        self.raw[5]
    }
    /// Sequence number.
    pub fn seq(&self) -> u16 {
        u16::from_le_bytes([self.raw[6], self.raw[7]])
    }
    /// Packet type and flags.
    pub fn packet_type(&self) -> u8 {
        self.raw[8]
    }
    /// Command set.
    pub fn cmd_set(&self) -> u8 {
        self.raw[9]
    }
    /// Command identifier.
    pub fn cmd_id(&self) -> u8 {
        self.raw[10]
    }
    /// Sensitive protocol payload, excluding checksums.
    pub fn payload(&self) -> &[u8] {
        &self.raw[HEADER..self.raw.len() - 2]
    }
    /// Sensitive original bytes; not suitable for logs or diagnostics.
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }
}

impl fmt::Debug for DumlFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DumlFrame")
            .field("cmd_set", &self.cmd_set())
            .field("cmd_id", &self.cmd_id())
            .field("len", &self.raw.len())
            .finish()
    }
}

/// Incremental USB/BLE stream decoder. Retains no more than one maximum-size
/// frame (512 bytes), regardless of chunk size.
#[derive(Default)]
pub struct DumlFramer {
    pending: Vec<u8>,
}

impl DumlFramer {
    /// Consumes a chunk and returns all complete, checksum-verified frames in order.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<DumlFrame> {
        let mut result = Vec::new();
        for &byte in chunk {
            if self.pending.is_empty() && byte != 0x55 {
                continue;
            }
            self.pending.push(byte);
            loop {
                if self.pending.len() < 4 {
                    break;
                }
                if let Some(len) = frame_length(&self.pending) {
                    if self.pending.len() < len {
                        break;
                    }
                    if valid_frame(&self.pending[..len]) {
                        result.push(DumlFrame {
                            raw: self.pending.drain(..len).collect(),
                        });
                        self.align_sof();
                        continue;
                    }
                }
                self.pending.remove(0);
                self.align_sof();
            }
        }
        result
    }

    fn align_sof(&mut self) {
        let start = self
            .pending
            .iter()
            .position(|&b| b == 0x55)
            .unwrap_or(self.pending.len());
        self.pending.drain(..start);
    }

    /// Discards any incomplete frame after a link reset.
    pub fn reset(&mut self) {
        self.pending.clear();
    }
}

impl fmt::Debug for DumlFramer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DumlFramer")
            .field("buffered_len", &self.pending.len())
            .finish()
    }
}

/// Diagnostics-safe frame or metadata-only summary when payload is suppressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactedDumlFrame {
    cmd_set: u8,
    cmd_id: u8,
    len: usize,
    bytes: Option<Vec<u8>>,
}

impl RedactedDumlFrame {
    /// Command set.
    pub fn cmd_set(&self) -> u8 {
        self.cmd_set
    }
    /// Command identifier.
    pub fn cmd_id(&self) -> u8 {
        self.cmd_id
    }
    /// Original wire length.
    pub fn len(&self) -> usize {
        self.len
    }
    /// Whether the original wire length is zero (never true for valid frames).
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// Sanitized, CRC-valid bytes, or none if the payload was suppressed.
    pub fn bytes(&self) -> Option<&[u8]> {
        self.bytes.as_deref()
    }
}

fn slot_index(mask: u8) -> Option<usize> {
    match mask {
        1 => Some(0),
        2 => Some(1),
        4 => Some(2),
        8 => Some(3),
        _ => None,
    }
}

// Validate the entire identity layout before exposing any portion of it.
// Unknown/truncated slots are not safe to include in diagnostic bytes.
fn identity_slots(payload: &[u8]) -> Option<Vec<(usize, usize)>> {
    let mut start = 45 + usize::from(*payload.get(44)?);
    if start > payload.len() {
        return None;
    }
    let mut slots = Vec::new();
    let mut seen = [false; 4];
    while start < payload.len() {
        let block = payload.get(start..start + 42)?;
        let index = slot_index(block[1])?;
        if block[0] != 1 || seen[index] {
            return None;
        }
        let end = start + 42 + usize::from(block[41]);
        if end > payload.len() {
            return None;
        }
        seen[index] = true;
        slots.push((index, start));
        start = end;
    }
    Some(slots)
}

/// Redacts device serial broadcasts and RX/TX identifiers in identity frames.
/// Malformed identities are suppressed wholesale; invalid wire frames return none.
pub fn redact_frame(raw: &[u8]) -> Option<RedactedDumlFrame> {
    if !valid_frame(raw) {
        return None;
    }
    let mut result = RedactedDumlFrame {
        cmd_set: raw[9],
        cmd_id: raw[10],
        len: raw.len(),
        bytes: None,
    };
    if (raw[9], raw[10]) == (0, 0x32) {
        return Some(result);
    }
    let mut safe = raw.to_vec();
    let payload = &mut safe[HEADER..raw.len() - 2];
    if (raw[9], raw[10]) == (0x5b, 3) && payload.get(3) == Some(&1) {
        let Some(slots) = identity_slots(payload) else {
            return Some(result);
        };
        payload[13..27].fill(b'X');
        payload[33..39].fill(b'X');
        for (_, start) in slots {
            payload[start + 10..start + 24].fill(b'X');
            payload[start + 30..start + 36].fill(b'X');
        }
        finish_frame(&mut safe);
    }
    result.bytes = Some(safe);
    Some(result)
}

/// Device identity projection containing only firmware and name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DjiIdentity {
    firmware_version: String,
    device_name: String,
}

impl DjiIdentity {
    fn parse(version: &[u8], name: &[u8]) -> Self {
        let firmware_version = version
            .iter()
            .rev()
            .map(|b| format!("{b:02}"))
            .collect::<Vec<_>>()
            .join(".");
        Self {
            firmware_version,
            device_name: String::from_utf8_lossy(name).into_owned(),
        }
    }
    /// Firmware version in wire-reversed dotted decimal format.
    pub fn firmware_version(&self) -> &str {
        &self.firmware_version
    }
    /// Device model name.
    pub fn device_name(&self) -> &str {
        &self.device_name
    }
}

/// Latest receiver status (no serial or address identifiers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DjiRxStatus {
    battery_level: u8,
    flags: u8,
    camera_power: bool,
    gain_db: i8,
    audio_flags: u8,
}

impl DjiRxStatus {
    fn parse(payload: &[u8]) -> Self {
        Self {
            battery_level: (payload[10] >> 5) & 7,
            flags: payload[10] & 0x1d,
            camera_power: payload[9] & 0x80 != 0,
            gain_db: payload[11] as i8,
            audio_flags: payload[37] & 0x52,
        }
    }
    /// Battery level (1 full, 7 empty).
    pub fn battery_level(&self) -> u8 {
        self.battery_level
    }
    /// Receiver charging.
    pub fn charging(&self) -> bool {
        self.flags & 0x10 != 0
    }
    /// Stereo channel mode.
    pub fn stereo(&self) -> bool {
        self.flags & 4 != 0
    }
    /// Quadraphonic channel mode.
    pub fn quadraphonic(&self) -> bool {
        self.flags & 8 != 0
    }
    /// Automatic power-off enabled.
    pub fn auto_off(&self) -> bool {
        self.flags & 1 != 0
    }
    /// Camera-controlled receiver power enabled.
    pub fn camera_power(&self) -> bool {
        self.camera_power
    }
    /// Receiver gain in dB.
    pub fn gain_db(&self) -> i8 {
        self.gain_db
    }
    /// Clipping control enabled.
    pub fn clipping_control(&self) -> bool {
        self.audio_flags & 0x10 != 0
    }
    /// Safety track enabled.
    pub fn safety_track(&self) -> bool {
        self.audio_flags & 0x40 != 0
    }
    /// Plug-free external speaker enabled.
    pub fn plug_free_external_speaker(&self) -> bool {
        self.audio_flags & 2 != 0
    }
}

/// Latest status of one online transmitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DjiTxStatus {
    battery_level: u8,
    charging: bool,
    recording_flags: u8,
    transmitter_gain_db: i8,
    recording_time_total_tenths: u16,
    recording_time_remaining_tenths: u16,
}

impl DjiTxStatus {
    fn parse(slot: &[u8]) -> Self {
        Self {
            battery_level: (slot[7] >> 2) & 7,
            charging: slot[7] & 2 != 0,
            recording_flags: slot[9] & 0x38,
            transmitter_gain_db: slot[13] as i8,
            recording_time_total_tenths: u16::from_le_bytes([slot[14], slot[15]]),
            recording_time_remaining_tenths: u16::from_le_bytes([slot[16], slot[17]]),
        }
    }
    /// Battery level (1 full, 7 empty).
    pub fn battery_level(&self) -> u8 {
        self.battery_level
    }
    /// Charging (in case).
    pub fn charging(&self) -> bool {
        self.charging
    }
    /// On-transmitter recording active.
    pub fn internal_recording(&self) -> bool {
        self.recording_flags & 0x10 != 0
    }
    /// 32-bit float recording enabled.
    pub fn float32_recording(&self) -> bool {
        self.recording_flags & 8 != 0
    }
    /// Low-cut filter enabled.
    pub fn low_cut(&self) -> bool {
        self.recording_flags & 0x20 != 0
    }
    /// Transmitter gain in dB.
    pub fn transmitter_gain_db(&self) -> i8 {
        self.transmitter_gain_db
    }
    /// Total recording time in protocol tenths units.
    pub fn recording_time_total_tenths(&self) -> u16 {
        self.recording_time_total_tenths
    }
    /// Remaining recording time in protocol tenths units.
    pub fn recording_time_remaining_tenths(&self) -> u16 {
        self.recording_time_remaining_tenths
    }
}

/// Session transitions relevant to recording orchestration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DjiEvent {
    /// There has been no usable transmitter for the full debounce interval.
    AllTransmittersUnavailable,
    /// An already-observed transmitter changed its local recording state.
    TxInternalRecordingChanged {
        /// Zero-based transmitter slot (0 = TX1, 3 = TX4).
        slot: usize,
        /// New internal recording status.
        active: bool,
    },
}

/// Result of ingesting one frame. Level-only frames never change the projection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DjiUpdate {
    projection_changed: bool,
    events: Vec<DjiEvent>,
}

impl DjiUpdate {
    /// Whether persistent receiver/transmitter projection fields changed.
    pub fn projection_changed(&self) -> bool {
        self.projection_changed
    }
    /// Recording events caused by this frame.
    pub fn events(&self) -> &[DjiEvent] {
        &self.events
    }
}

/// Logical target address in a parameter write payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum DjiNodeAddr {
    /// Receiver.
    Rx = 0,
    /// Transmitter 1.
    Tx1 = 1,
    /// Transmitter 2.
    Tx2 = 2,
    /// Transmitter 3.
    Tx3 = 4,
    /// Transmitter 4.
    Tx4 = 8,
    /// All transmitters.
    AllTx = 0xffff,
}

/// Validated local time for DJI clock synchronization (2000 through 2099).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DjiClockTime {
    bytes: [u8; 6],
}

impl DjiClockTime {
    /// Validates the Gregorian calendar and clock fields before encoding.
    pub fn new(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Option<Self> {
        ((2000..=2099).contains(&year) && super::valid_date(year, month, day, hour, minute, second))
            .then_some(Self {
                bytes: [(year % 100) as u8, month, day, hour, minute, second],
            })
    }
}

/// Encodes a validated local clock time into the 29-byte clock write.
pub fn encode_set_time(seq: u16, dt: DjiClockTime) -> [u8; 29] {
    let mut raw = [0; 29];
    raw[..20].copy_from_slice(&[
        0x55, 0x1d, 4, 0, 2, 0x5a, 0, 0, 0x40, 0x5b, 1, 2, 0, 0, 0, 0, 0x33, 0, 8, 9,
    ]);
    raw[6..8].copy_from_slice(&seq.to_le_bytes());
    raw[20..26].copy_from_slice(&dt.bytes);
    finish_frame(&mut raw);
    raw
}

/// Encodes a 22-byte parameter write to a logical RX/TX target.
pub fn encode_set_param(seq: u16, target: DjiNodeAddr, cmd: u8, value: u8) -> [u8; 22] {
    let mut raw = [
        0x55, 0x16, 4, 0, 2, 0x5a, 0, 0, 0x40, 0x5b, 1, 2, 0, 0, 0, 0, cmd, 0, 1, value, 0, 0,
    ];
    raw[6..8].copy_from_slice(&seq.to_le_bytes());
    raw[12..14].copy_from_slice(&(target as u16).to_le_bytes());
    finish_frame(&mut raw);
    raw
}

/// Deterministic per-link RX/TX1–4 session. Time is supplied by the caller as
/// elapsed intervals, never read from a clock.
#[derive(Default, Debug)]
pub struct DjiSession {
    connected: bool,
    rx: Option<DjiRxStatus>,
    tx: [Option<DjiTxStatus>; 4],
    rx_identity: Option<DjiIdentity>,
    tx_identity: [Option<DjiIdentity>; 4],
    levels: [Option<u8>; 4],
    recording_active: bool,
    unavailable_ms: u64,
    unavailable_reported: bool,
    outbound: VecDeque<DumlFrame>,
    cooldown_ms: u64,
}

impl DjiSession {
    /// Sets transport connection state and clears link data and pending writes
    /// on disconnect. Caller-owned recording activity remains active until stopped.
    /// Returns true if connection state changed.
    pub fn set_connected(&mut self, connected: bool) -> bool {
        if self.connected == connected {
            return false;
        }
        self.connected = connected;
        if !connected {
            self.rx = None;
            self.tx = [None; 4];
            self.rx_identity = None;
            self.tx_identity = Default::default();
            self.levels = [None; 4];
            self.outbound.clear();
            self.cooldown_ms = 0;
        }
        self.reset_debounce_if_ready();
        true
    }

    /// Whether the link is currently connected.
    pub fn connected(&self) -> bool {
        self.connected
    }
    /// Latest RX status, absent until a valid status packet is observed.
    pub fn rx(&self) -> Option<&DjiRxStatus> {
        self.rx.as_ref()
    }
    /// Receiver telemetry and identity together for host projection.
    pub fn receiver(&self) -> (Option<&DjiRxStatus>, Option<&DjiIdentity>) {
        (self.rx.as_ref(), self.rx_identity.as_ref())
    }
    /// Status of an online zero-based TX slot.
    pub fn tx(&self, slot: usize) -> Option<&DjiTxStatus> {
        self.tx.get(slot)?.as_ref()
    }
    /// Number of online transmitters in the latest status snapshot.
    pub fn tx_count(&self) -> usize {
        self.tx.iter().flatten().count()
    }
    /// Latest receiver identity (never contains a serial or address).
    pub fn rx_identity(&self) -> Option<&DjiIdentity> {
        self.rx_identity.as_ref()
    }
    /// Latest transmitter identity for a zero-based slot.
    pub fn tx_identity(&self, slot: usize) -> Option<&DjiIdentity> {
        self.tx_identity.get(slot)?.as_ref()
    }
    /// Instantaneous input level for a zero-based transmitter slot.
    pub fn tx_level(&self, slot: usize) -> Option<u8> {
        self.levels.get(slot).copied().flatten()
    }
    /// True only with a live link, RX status, and an online transmitter out of case.
    pub fn is_audio_ready(&self) -> bool {
        self.connected && self.rx.is_some() && self.tx.iter().flatten().any(|tx| !tx.charging())
    }
    /// Notifies the session of caller-owned recording activity.
    pub fn set_recording_active(&mut self, active: bool) {
        self.recording_active = active;
        self.reset_debounce_if_ready();
    }

    fn reset_debounce_if_ready(&mut self) {
        if !self.recording_active || self.is_audio_ready() {
            self.unavailable_ms = 0;
            self.unavailable_reported = false;
        }
    }

    /// Advances debounce time since the previous poll. A continuous unavailable
    /// period emits exactly one event until audio returns or recording stops.
    pub fn poll_elapsed_ms(&mut self, elapsed_ms: u64) -> Vec<DjiEvent> {
        self.reset_debounce_if_ready();
        if !self.recording_active || self.is_audio_ready() || self.unavailable_reported {
            return Vec::new();
        }
        self.unavailable_ms = self.unavailable_ms.saturating_add(elapsed_ms);
        if self.unavailable_ms < ALL_TX_UNAVAILABLE_DEBOUNCE_MS {
            return Vec::new();
        }
        self.unavailable_reported = true;
        vec![DjiEvent::AllTransmittersUnavailable]
    }

    /// Ingests a validated incoming frame. Frames on a disconnected link are ignored.
    pub fn ingest(&mut self, frame: &DumlFrame) -> DjiUpdate {
        let mut update = DjiUpdate::default();
        if !self.connected || (frame.cmd_set(), frame.cmd_id()) != (0x5b, 3) {
            return update;
        }
        let payload = frame.payload();
        match payload.get(3) {
            Some(1) => self.ingest_identity(payload, &mut update),
            Some(3) if payload.len() >= 41 => self.ingest_status(payload, &mut update),
            Some(5) => self.ingest_levels(payload),
            _ => {}
        }
        self.reset_debounce_if_ready();
        update
    }

    fn ingest_identity(&mut self, payload: &[u8], update: &mut DjiUpdate) {
        let Some(slots) = identity_slots(payload) else {
            return;
        };
        let rx = Some(DjiIdentity::parse(
            &payload[9..13],
            &payload[45..45 + usize::from(payload[44])],
        ));
        let mut tx = std::array::from_fn(|_| None);
        for (index, start) in slots {
            let end = start + 42 + usize::from(payload[start + 41]);
            tx[index] = Some(DjiIdentity::parse(
                &payload[start + 6..start + 10],
                &payload[start + 42..end],
            ));
        }
        update.projection_changed = self.rx_identity != rx || self.tx_identity != tx;
        self.rx_identity = rx;
        self.tx_identity = tx;
    }

    fn ingest_status(&mut self, payload: &[u8], update: &mut DjiUpdate) {
        let (slots, trailing) = payload[41..].as_chunks::<32>();
        if !trailing.is_empty() || slots.len() > self.tx.len() {
            return;
        }
        let rx = Some(DjiRxStatus::parse(payload));
        let mut tx = [None; 4];
        for block in slots {
            let Some(index) = slot_index(block[1]) else {
                return;
            };
            if block[0] != 2 || tx[index].is_some() {
                return;
            }
            tx[index] = Some(DjiTxStatus::parse(block));
        }
        update.projection_changed = self.rx != rx || self.tx != tx;
        for (slot, next) in tx.iter().enumerate() {
            if let (Some(prev), Some(next)) = (self.tx[slot], next) {
                if prev.internal_recording() != next.internal_recording() {
                    update.events.push(DjiEvent::TxInternalRecordingChanged {
                        slot,
                        active: next.internal_recording(),
                    });
                }
            }
            if next.is_none() {
                update.projection_changed |= self.tx_identity[slot].take().is_some();
                self.levels[slot] = None;
            }
        }
        self.rx = rx;
        self.tx = tx;
    }

    fn ingest_levels(&mut self, payload: &[u8]) {
        for block in payload[3..].as_chunks::<7>().0 {
            if block[0] == 5 {
                if let Some(index) = slot_index(block[1]) {
                    self.levels[index] = Some(block[6]);
                }
            }
        }
    }

    /// Enqueues a valid outbound write, returning false if disconnected, malformed,
    /// or the bounded queue is full.
    pub fn queue_command(&mut self, command: &[u8]) -> bool {
        if !self.connected
            || self.outbound.len() >= MAX_OUTBOUND
            || !valid_frame(command)
            || command[4..6] != [2, 0x5a]
            || command[8..11] != [0x40, 0x5b, 1]
        {
            return false;
        }
        self.outbound.push_back(DumlFrame {
            raw: command.to_vec(),
        });
        true
    }

    /// Advances the write cooldown by an elapsed interval and releases at most
    /// one packet. Excess time is not banked to permit subsequent burst writes.
    pub fn drain_ready_outbound(&mut self, elapsed_ms: u64) -> Option<Vec<u8>> {
        self.cooldown_ms = self.cooldown_ms.saturating_sub(elapsed_ms);
        if !self.connected || self.cooldown_ms != 0 {
            return None;
        }
        let command = self.outbound.pop_front()?;
        self.cooldown_ms = OUTBOUND_WRITE_COOLDOWN_MS;
        Some(command.raw)
    }
}
