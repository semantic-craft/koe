//! Pure charging-case volume classification and append-only import planning.

use std::collections::BTreeSet;
use std::path::Path;

/// Host-supplied removable volume metadata and relative WAV paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeCandidate {
    volume_id: String,
    label: String,
    is_removable: bool,
    relative_wav_paths: Vec<String>,
}

impl VolumeCandidate {
    /// Constructs a candidate from host-observed metadata, without accessing disk.
    pub fn new(
        volume_id: impl Into<String>,
        label: impl Into<String>,
        is_removable: bool,
        relative_wav_paths: Vec<String>,
    ) -> Self {
        Self {
            volume_id: volume_id.into(),
            label: label.into(),
            is_removable,
            relative_wav_paths,
        }
    }

    fn classify(&self, remembered_volume_ids: &[String]) -> VolumeMatch {
        if !self.is_removable {
            return VolumeMatch::Ignored;
        }
        if !self.volume_id.is_empty() && remembered_volume_ids.iter().any(|id| id == &self.volume_id) {
            return VolumeMatch::RememberedUuid;
        }
        if self
            .label
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("DJI"))
            || self.has_recording_name()
        {
            VolumeMatch::HeuristicMatched
        } else {
            VolumeMatch::Ignored
        }
    }

    /// A staged copy has no trustworthy device label or persistent volume identity.
    pub fn accepts_staged_import(&self) -> bool {
        self.is_removable
            && !self.relative_wav_paths.is_empty()
            && self.relative_wav_paths.iter().all(|path| is_dji_recording_path(path))
    }

    /// Whether the inventory contains a DJI recorder-named WAV.
    pub fn has_recording_name(&self) -> bool {
        self.relative_wav_paths
            .iter()
            .any(|path| is_dji_recording_path(path))
    }
}

/// Matches a relative WAV path against the recorder filename formats.
pub fn is_dji_recording_path(relative: &str) -> bool {
    let path = Path::new(relative);
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(is_dji_recording_stem)
}

/// Result of checking the volume's removable status, identity and weak features.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeMatch {
    /// Removable volume with a previously remembered UUID.
    RememberedUuid,
    /// Removable volume with a DJI label or recording name.
    HeuristicMatched,
    /// Not a candidate for charging-case import.
    Ignored,
}

/// Classifies a removable volume, preferring an explicitly remembered UUID.
pub fn classify_volume(
    candidate: &VolumeCandidate,
    remembered_volume_ids: &[String],
) -> VolumeMatch {
    candidate.classify(remembered_volume_ids)
}

/// Optional `_orig` / `_edit` filename variant suffix on DJI TX recordings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DjiTxVariant {
    /// Original unedited onboard recording (`_orig`).
    Orig,
    /// Edited or trimmed derivative (`_edit`).
    Edit,
    /// Plain unsuffixed filename (`TX01_MIC001_YYYYMMDD_HHMMSS`).
    Plain,
}

/// Parsed DJI transmitter recording metadata from a filename stem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DjiTxFileInfo {
    /// One-based transmitter slot (`1..=4`).
    pub slot: u8,
    /// Numeric `MICxxx` recording index (`0..=999`).
    pub mic_index: u16,
    /// Local recording timestamp parsed from filename.
    pub timestamp: DjiLocalTimestamp,
    /// Variant suffix (`Orig`, `Edit`, or `Plain`).
    pub variant: DjiTxVariant,
}

/// Parses a DJI transmitter recording filename stem (e.g. `TX01_MIC001_20260101_080000_orig`)
/// into structured slot, mic index, local timestamp, and variant metadata.
#[must_use]
pub fn parse_dji_tx_info(stem: &str) -> Option<DjiTxFileInfo> {
    let parts: Vec<_> = stem.split('_').collect();
    let (tx, mic, date, time, variant) = match parts.as_slice() {
        [tx, mic, date, time] => (*tx, *mic, *date, *time, DjiTxVariant::Plain),
        [tx, mic, date, time, kind] if kind.eq_ignore_ascii_case("orig") => {
            (*tx, *mic, *date, *time, DjiTxVariant::Orig)
        }
        [tx, mic, date, time, kind] if kind.eq_ignore_ascii_case("edit") => {
            (*tx, *mic, *date, *time, DjiTxVariant::Edit)
        }
        _ => return None,
    };
    if !tx.is_ascii()
        || tx.len() != 4
        || !tx[..2].eq_ignore_ascii_case("TX")
        || !digits(&tx[2..], 2)
    {
        return None;
    }
    if !mic.is_ascii()
        || mic.len() != 6
        || !mic[..3].eq_ignore_ascii_case("MIC")
        || !digits(&mic[3..], 3)
    {
        return None;
    }
    let slot: u8 = tx[2..].parse().ok()?;
    if !(1..=4).contains(&slot) {
        return None;
    }
    let mic_index: u16 = mic[3..].parse().ok()?;
    Some(DjiTxFileInfo {
        slot,
        mic_index,
        timestamp: compact(date, time)?,
        variant,
    })
}

fn is_dji_recording_stem(stem: &str) -> bool {
    parse_dji_tx_info(stem).is_some()
        || (stem
            .split_once('_')
            .is_some_and(|(prefix, _)| prefix.eq_ignore_ascii_case("DJI"))
            && parse_dji_filename_timestamp(stem).is_some())
}

fn parse_dji_tx_stem(stem: &str) -> Option<(u8, DjiLocalTimestamp)> {
    parse_dji_tx_info(stem).map(|info| (info.slot, info.timestamp))
}

/// Returns a disambiguated display label (e.g. `DJI TX1`) when a DJI transmitter
/// volume mounts with the default FAT32 blank label (`NO NAME`) and all recognized
/// TX recordings on the volume belong to one transmitter slot.
pub fn infer_dji_tx_display_label(label: &str, relative_wav_paths: &[String]) -> Option<String> {
    let trimmed = label.trim();
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("NO NAME") {
        return None;
    }
    let mut slot = None;
    for path in relative_wav_paths {
        let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some((tx, _)) = parse_dji_tx_stem(stem) {
            if let Some(prev) = slot {
                if prev != tx {
                    return None;
                }
            } else {
                slot = Some(tx);
            }
        }
    }
    slot.map(|tx| format!("DJI TX{tx}"))
}

/// Validated, timezone-free recording timestamp from a DJI filename.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DjiLocalTimestamp {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
}

impl DjiLocalTimestamp {
    /// Validates calendar and time values in the supported recording date range.
    pub fn new(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Option<Self> {
        ((2020..=2099).contains(&year) && super::valid_date(year, month, day, hour, minute, second))
            .then_some(Self {
                year,
                month,
                day,
                hour,
                minute,
                second,
            })
    }
    /// Calendar components, in descending significance; no timezone is assumed.
    pub fn components(&self) -> (u16, u8, u8, u8, u8, u8) {
        (
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        )
    }
}

fn digits(s: &str, width: usize) -> bool {
    s.len() == width && s.bytes().all(|b| b.is_ascii_digit())
}

fn compact(date: &str, time: &str) -> Option<DjiLocalTimestamp> {
    if !digits(date, 8) || !digits(time, 6) {
        return None;
    }
    DjiLocalTimestamp::new(
        date[..4].parse().ok()?,
        date[4..6].parse().ok()?,
        date[6..].parse().ok()?,
        time[..2].parse().ok()?,
        time[2..4].parse().ok()?,
        time[4..].parse().ok()?,
    )
}

fn separated(date: &str, time: &str) -> Option<DjiLocalTimestamp> {
    let (y, md) = date.split_once('-')?;
    let (m, d) = md.split_once('-')?;
    let (h, ms) = time.split_once('-')?;
    let (min, s) = ms.split_once('-')?;
    if !digits(y, 4) || [m, d, h, min, s].iter().any(|part| !digits(part, 2)) {
        return None;
    }
    DjiLocalTimestamp::new(
        y.parse().ok()?,
        m.parse().ok()?,
        d.parse().ok()?,
        h.parse().ok()?,
        min.parse().ok()?,
        s.parse().ok()?,
    )
}

/// Parses recognized DJI filename stems, preferring explicit recording timestamps.
/// Unrecognized names or invalid dates return none for the host's file-time fallback.
pub fn parse_dji_filename_timestamp(stem: &str) -> Option<DjiLocalTimestamp> {
    if let Some((_, ts)) = parse_dji_tx_stem(stem) {
        return Some(ts);
    }
    let parts: Vec<_> = stem.split('_').collect();
    match parts.as_slice() {
        [prefix, channel, date, time]
            if prefix.eq_ignore_ascii_case("DJI") && digits(channel, 2) =>
        {
            compact(date, time)
        }
        [prefix, stamp, serial]
            if prefix.eq_ignore_ascii_case("DJI") && digits(stamp, 14) && digits(serial, 4) =>
        {
            compact(&stamp[..8], &stamp[8..])
        }
        [prefix, date, time] if prefix.eq_ignore_ascii_case("DJI") => compact(date, time),
        [date, time] => compact(date, time).or_else(|| separated(date, time)),
        [stamp] if digits(stamp, 14) => compact(&stamp[..8], &stamp[8..]),
        _ => None,
    }
}

/// A host-provided recording path, content hash and optional local timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DjiVolumeFile {
    relative_path: String,
    sha256: String,
    timestamp: Option<DjiLocalTimestamp>,
}

impl DjiVolumeFile {
    /// Creates a read-only import candidate; hashing and I/O belong to the host.
    pub fn new(
        relative_path: impl Into<String>,
        sha256: impl Into<String>,
        timestamp: Option<DjiLocalTimestamp>,
    ) -> Self {
        Self {
            relative_path: relative_path.into(),
            sha256: sha256.into().to_ascii_lowercase(),
            timestamp,
        }
    }
    /// Relative path on the source volume.
    pub fn relative_path(&self) -> &str {
        &self.relative_path
    }
    /// Canonical lowercase content SHA-256.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    /// Parsed recording timestamp, if available.
    pub fn timestamp(&self) -> Option<DjiLocalTimestamp> {
        self.timestamp
    }
}

/// An append-only import plan. There is no delete, overwrite or format action.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VolumeImportPlan {
    to_import: Vec<DjiVolumeFile>,
    already_imported_count: usize,
}

impl VolumeImportPlan {
    /// New unique files to import, ordered by timestamp then path, undated last.
    pub fn to_import(&self) -> &[DjiVolumeFile] {
        &self.to_import
    }
    /// Count of files skipped due to known or duplicated content hashes.
    pub fn already_imported_count(&self) -> usize {
        self.already_imported_count
    }
}

/// Plans incremental imports by content identity without modifying the volume.
/// For duplicate content, the earliest timestamp (then lexical path) wins.
pub fn plan_volume_import(
    files: &[DjiVolumeFile],
    known_sha256s: &BTreeSet<String>,
) -> VolumeImportPlan {
    let mut sorted: Vec<_> = files.iter().collect();
    sorted.sort_by(|a, b| {
        (
            a.timestamp.is_none(),
            a.timestamp,
            &a.relative_path,
            &a.sha256,
        )
            .cmp(&(
                b.timestamp.is_none(),
                b.timestamp,
                &b.relative_path,
                &b.sha256,
            ))
    });
    let mut seen: BTreeSet<_> = known_sha256s
        .iter()
        .map(|hash| hash.to_ascii_lowercase())
        .collect();
    let mut plan = VolumeImportPlan::default();
    for file in sorted {
        if seen.insert(file.sha256.clone()) {
            plan.to_import.push(file.clone());
        } else {
            plan.already_imported_count += 1;
        }
    }
    plan
}

/// Duration threshold (3 minutes = 180,000 ms) separating short DJI charging-case
/// clips (`RecordMode::QuickNote`) from longer continuous segments (`RecordMode::AllDay`).
pub const DJI_IMPORT_ALL_DAY_THRESHOLD_MS: u64 = 3 * 60 * 1000;

/// Clock-skew tolerance (in seconds) when comparing a DJI TX onboard WAV against
/// an existing live desktop recording window.
pub const DJI_OVERLAP_CLOCK_SKEW_SEC: u64 = 15;

/// Minimum percentage of the shorter recording that must overlap before a TX WAV
/// is deduplicated and attached as a `dji_backup` lane.
pub const DJI_OVERLAP_MIN_RATIO_PERCENT: u64 = 35;

/// Minimum extra tail duration (ms) beyond a live desktop recording end to flag
/// out-of-range walk-away tail recovery on the attached `dji_backup` lane.
pub const DJI_TAIL_EXTENSION_THRESHOLD_MS: u64 = 2_000;

/// Extracts the one-based transmitter slot (`1..=4`) from a DJI TX filename stem, if present.
#[must_use]
pub fn parse_dji_tx_slot(stem: &str) -> Option<u8> {
    parse_dji_tx_stem(stem).map(|(slot, _)| slot)
}

/// Routes a newly imported charging-case WAV to `QuickNote` (short clips) or `AllDay`
/// (continuous recordings at or above [`DJI_IMPORT_ALL_DAY_THRESHOLD_MS`]).
#[must_use]
pub const fn route_dji_import_mode(duration_ms: u64) -> crate::product::RecordMode {
    if duration_ms >= DJI_IMPORT_ALL_DAY_THRESHOLD_MS {
        crate::product::RecordMode::AllDay
    } else {
        crate::product::RecordMode::QuickNote
    }
}

/// Existing live desktop recording time window evaluated during charging-case deduplication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRecordingWindow {
    /// Existing Koe record identifier.
    pub record_id: String,
    /// Recording start timestamp in Unix epoch seconds.
    pub start_epoch_sec: u64,
    /// Effective recording duration in milliseconds.
    pub duration_ms: u64,
    /// Whether this desktop recording was captured via DJI RX input (preferred tie-breaker).
    pub is_dji_live: bool,
}

impl LiveRecordingWindow {
    /// The desktop capture interval, excluding any subsequently attached onboard tail.
    pub fn from_capture(record: &crate::product::ProductRecord, marked_dji: bool) -> Self {
        Self::from_fields(
            record.aggregate.recording_id.clone(),
            record.aggregate.created_at_epoch_sec,
            record.aggregate.duration_ms,
            &record.capture_lanes,
            marked_dji,
        )
    }

    /// Builds a desktop capture window directly from lightweight recording metadata fields.
    pub fn from_fields(
        record_id: String,
        start_epoch_sec: u64,
        fallback_duration_ms: u64,
        capture_lanes: &[crate::product::CaptureLaneRecord],
        marked_dji: bool,
    ) -> Self {
        let elapsed = capture_lanes
            .iter()
            .filter(|l| {
                matches!(
                    l.lane.as_str(),
                    "microphone" | "system" | "dji_tx1" | "dji_tx2"
                )
            })
            .map(|l| {
                l.timeline
                    .last()
                    .and_then(|span| span.end_ns(l.sample_rate?))
                    .map_or(l.duration_ms, |ns| ns.div_ceil(1_000_000))
            })
            .max()
            .filter(|&ms| ms > 0)
            .unwrap_or(fallback_duration_ms);
        let has_dji_tx_lanes = capture_lanes
            .iter()
            .any(|l| matches!(l.lane.as_str(), "dji_tx1" | "dji_tx2"));
        Self {
            record_id,
            start_epoch_sec,
            duration_ms: elapsed,
            is_dji_live: marked_dji || has_dji_tx_lanes,
        }
    }
}


/// Match result when a charging-case WAV overlaps an existing live desktop recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlapMatch {
    /// Matched existing Koe record identifier.
    pub record_id: String,
    /// Overlapping interval duration in milliseconds.
    pub overlap_ms: u64,
    /// Additional duration (ms) by which the TX onboard recording extends past the live desktop end.
    pub tail_extension_ms: u64,
}

/// Matches a charging-case WAV's time window `[import_start_sec, +import_duration_ms]`
/// against existing live desktop recordings so simultaneous TX onboard recordings attach
/// as a `dji_backup` lane instead of creating duplicate records.
#[must_use]
pub fn match_overlapping_live_recording(
    import_start_sec: u64,
    import_duration_ms: u64,
    candidates: &[LiveRecordingWindow],
) -> Option<OverlapMatch> {
    if import_duration_ms == 0 {
        return None;
    }
    let imp_start = import_start_sec.saturating_mul(1_000);
    let imp_end = imp_start.saturating_add(import_duration_ms);

    type OverlapScore = (bool, u64, std::cmp::Reverse<u64>);
    let mut best: Option<(OverlapScore, OverlapMatch)> = None;
    for cand in candidates {
        if cand.duration_ms == 0 {
            continue;
        }
        let cand_start = cand.start_epoch_sec.saturating_mul(1_000);
        let cand_end = cand_start.saturating_add(cand.duration_ms);
        let start_diff = imp_start.abs_diff(cand_start);

        let overlap_start = imp_start.max(cand_start);
        let overlap_end = imp_end.min(cand_end);
        let overlap_ms = overlap_end.saturating_sub(overlap_start);
        if overlap_ms == 0 {
            continue;
        }
        // Require either start times within clock-skew tolerance or genuine interval overlap.
        let shorter_ms = import_duration_ms.min(cand.duration_ms);
        if overlap_ms.saturating_mul(100) < shorter_ms.saturating_mul(DJI_OVERLAP_MIN_RATIO_PERCENT)
        {
            continue;
        }
        if start_diff > DJI_OVERLAP_CLOCK_SKEW_SEC.saturating_mul(1_000)
            && overlap_ms < shorter_ms / 2
        {
            continue;
        }

        let tail_extension_ms = imp_end.saturating_sub(cand_end);
        let score = (cand.is_dji_live, overlap_ms, std::cmp::Reverse(start_diff));
        let candidate_match = OverlapMatch {
            record_id: cand.record_id.clone(),
            overlap_ms,
            tail_extension_ms,
        };
        if best.as_ref().is_none_or(|(best_score, _)| score > *best_score) {
            best = Some((score, candidate_match));
        }
    }
    best.map(|(_, matched)| matched)
}

/// Default hardware speaker label for the primary transmitter ("我").
pub const DJI_PRIMARY_SPEAKER_LABEL: &str = "我";

/// Default hardware speaker label for the secondary transmitter ("对方").
pub const DJI_SECONDARY_SPEAKER_LABEL: &str = "对方";

/// Returns the canonical capture lane name (`"dji_tx1"` or `"dji_tx2"`) for a 2TX slot.
#[must_use]
pub const fn dji_tx_lane_name(slot: u8) -> Option<&'static str> {
    match slot {
        1 => Some("dji_tx1"),
        2 => Some("dji_tx2"),
        _ => None,
    }
}

/// Returns the hardware speaker label (`"我"` or `"对方"`) for a 2TX slot given `primary_tx_slot`.
#[must_use]
pub const fn dji_tx_speaker_label(slot: u8, primary_tx_slot: u8) -> &'static str {
    let primary = if primary_tx_slot == 2 { 2 } else { 1 };
    if slot == primary {
        DJI_PRIMARY_SPEAKER_LABEL
    } else {
        DJI_SECONDARY_SPEAKER_LABEL
    }
}

/// Existing offline DJI TX recording candidate evaluated for cross-volume 2TX overlap merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxRecordingWindow {
    /// Existing Koe record identifier.
    pub record_id: String,
    /// One-based transmitter slot (`1..=2`).
    pub slot: u8,
    /// Variant suffix (`Orig`, `Edit`, `Plain`) to prevent same-slot or mismatched-variant pairing.
    pub variant: DjiTxVariant,
    /// Recording start timestamp in Unix epoch seconds.
    pub start_epoch_sec: u64,
    /// Effective recording duration in milliseconds.
    pub duration_ms: u64,
}

/// Match result when a newly imported TX WAV overlaps an existing different-slot TX recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxOverlapMatch {
    /// Matched existing Koe record identifier.
    pub record_id: String,
    /// Matched existing transmitter slot (`1..=2`).
    pub existing_slot: u8,
    /// Overlapping interval duration in milliseconds.
    pub overlap_ms: u64,
    /// Signed coarse start difference in milliseconds (`incoming_start_ms - existing_start_ms`).
    pub coarse_offset_ms: i64,
}

fn tx_variants_compatible(a: DjiTxVariant, b: DjiTxVariant) -> bool {
    matches!(
        (a, b),
        (DjiTxVariant::Edit, DjiTxVariant::Edit)
            | (
                DjiTxVariant::Orig | DjiTxVariant::Plain,
                DjiTxVariant::Orig | DjiTxVariant::Plain
            )
    )
}

/// Matches a newly imported DJI TX recording against existing different-slot TX recordings
/// across volumes so overlapping TX1 + TX2 recordings merge into one dual-track conversation,
/// while non-overlapping recordings remain independent solo-relay records.
#[must_use]
pub fn match_overlapping_tx_recording(
    incoming_slot: u8,
    incoming_variant: DjiTxVariant,
    incoming_start_sec: u64,
    incoming_duration_ms: u64,
    candidates: &[TxRecordingWindow],
) -> Option<TxOverlapMatch> {
    if !(1..=2).contains(&incoming_slot) || incoming_duration_ms == 0 {
        return None;
    }
    let imp_start = incoming_start_sec.saturating_mul(1_000);
    let imp_end = imp_start.saturating_add(incoming_duration_ms);

    type TxOverlapScore = (u64, std::cmp::Reverse<u64>);
    let mut best: Option<(TxOverlapScore, TxOverlapMatch)> = None;
    for cand in candidates {
        if !(1..=2).contains(&cand.slot)
            || cand.slot == incoming_slot
            || cand.duration_ms == 0
            || !tx_variants_compatible(incoming_variant, cand.variant)
        {
            continue;
        }
        let cand_start = cand.start_epoch_sec.saturating_mul(1_000);
        let cand_end = cand_start.saturating_add(cand.duration_ms);
        let overlap_start = imp_start.max(cand_start);
        let overlap_end = imp_end.min(cand_end);
        let overlap_ms = overlap_end.saturating_sub(overlap_start);
        if overlap_ms == 0 {
            continue;
        }
        let shorter_ms = incoming_duration_ms.min(cand.duration_ms);
        if overlap_ms.saturating_mul(100) < shorter_ms.saturating_mul(DJI_OVERLAP_MIN_RATIO_PERCENT)
        {
            continue;
        }
        let coarse_offset_ms = imp_start as i64 - cand_start as i64;
        let score = (overlap_ms, std::cmp::Reverse(coarse_offset_ms.unsigned_abs()));
        let matched = TxOverlapMatch {
            record_id: cand.record_id.clone(),
            existing_slot: cand.slot,
            overlap_ms,
            coarse_offset_ms,
        };
        if best.as_ref().is_none_or(|(best_score, _)| score > *best_score) {
            best = Some((score, matched));
        }
    }
    best.map(|(_, matched)| matched)
}
