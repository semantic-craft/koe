use super::*;

/// Factual outcome for one expected native source. No asset means no fabricated silence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureLaneRecord {
    /// Stable lane name: microphone or system.
    pub lane: String,
    /// Owned immutable WAV identity, absent when no samples were captured.
    pub asset_id: Option<String>,
    /// Confirmed native PCM sample rate, absent if startup failed.
    pub sample_rate: Option<u32>,
    /// Actual accepted audio duration, not a shared session timeline.
    pub duration_ms: u64,
    /// Explicit partial-result reason; survives reopening the record.
    pub interruption: Option<String>,
    /// Sparse common-clock mapping; empty for older untimed recordings.
    pub timeline: Vec<CaptureSpan>,
}
/// Returns `true` when `id` is a canonical content-addressed `import-<64-hex>` asset identifier.
fn is_valid_import_asset_id(id: &str) -> bool {
    id.strip_prefix("import-")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl CaptureLaneRecord {
    /// Primary and auxiliary assets can each be a WAV, compacted Opus, or both.
    #[must_use]
    pub fn owned_audio_filenames(record_id: &str, lanes: &[Self]) -> BTreeSet<String> {
        std::iter::once(record_id)
            .chain(lanes.iter().filter_map(|lane| lane.asset_id.as_deref()))
            .flat_map(|id| [format!("{id}.wav"), format!("{id}.opus")])
            .collect()
    }

    /// True for both historical slotless backups and explicitly keyed backups.
    pub fn is_dji_backup(&self) -> bool {
        matches!(self.lane.as_str(), "dji_backup" | "dji_backup_tx1" | "dji_backup_tx2")
    }

    /// Whether this lane keeps a charging-case WAV under workspace custody.
    pub fn references_dji_asset(&self, id: &str) -> bool {
        (self.is_dji_backup() || matches!(self.lane.as_str(), "dji_tx1" | "dji_tx2"))
            && self.asset_id.as_deref() == Some(id)
    }

    /// Validates restored capture lane metadata for a recording identifier.
    pub fn validate_lanes(
        record_id: &str,
        lanes: &[CaptureLaneRecord],
    ) -> Result<(), ProductError> {
        let mut names = BTreeSet::new();
        for l in lanes {
            let allow_initial_offset = matches!(l.lane.as_str(), "dji_tx1" | "dji_tx2");
            super::capture_timeline::validate_timeline(
                &l.timeline,
                l.sample_rate,
                l.duration_ms,
                l.asset_id.is_some(),
                allow_initial_offset,
            )?;
            let valid_asset = match l.lane.as_str() {
                "microphone" => l.asset_id.as_deref().is_none_or(|id| id == record_id),
                "system" => {
                    let expected = format!("{record_id}-system");
                    l.asset_id.as_deref().is_none_or(|id| id == expected)
                }
                _ if l.is_dji_backup() => l.asset_id.as_deref().is_some_and(is_valid_import_asset_id),
                "dji_tx1" => {
                    let expected_live = format!("{record_id}-dji-tx1");
                    l.asset_id.as_deref().is_none_or(|id| {
                        id == record_id || id == expected_live || is_valid_import_asset_id(id)
                    })
                }
                "dji_tx2" => {
                    let expected_live = format!("{record_id}-dji-tx2");
                    l.asset_id.as_deref().is_none_or(|id| {
                        id == record_id || id == expected_live || is_valid_import_asset_id(id)
                    })
                }
                _ => return Err(ProductError::InvalidPersistedState),
            };
            if !names.insert(&l.lane)
                || !valid_asset
                || l.sample_rate.is_some_and(|r| !(8000..=96000).contains(&r))
                || (l.asset_id.is_some() && l.sample_rate.is_none())
                || (l.asset_id.is_none() && (l.duration_ms != 0 || l.interruption.is_none()))
                || l.interruption
                    .as_ref()
                    .is_some_and(|s| s.trim().is_empty() || s.chars().count() > 500)
            {
                return Err(ProductError::InvalidPersistedState);
            }
        }
        Ok(())
    }
}

impl ProductRecord {
    /// Whether this recording contains a dedicated transmitter channel.
    pub fn has_dji_tx_lanes(&self) -> bool {
        self.capture_lanes.iter().any(|l| matches!(l.lane.as_str(), "dji_tx1" | "dji_tx2"))
    }

    /// Validates restored capture outcomes before they enter the product workspace.
    pub fn restore_capture_lanes(
        &mut self,
        lanes: Vec<CaptureLaneRecord>,
    ) -> Result<(), ProductError> {
        CaptureLaneRecord::validate_lanes(&self.aggregate.recording_id, &lanes)?;
        self.capture_lanes = lanes;
        Ok(())
    }

    /// Returns all candidate audio basenames owned by this recording.
    #[must_use]
    pub fn owned_audio_filenames(&self) -> BTreeSet<String> {
        CaptureLaneRecord::owned_audio_filenames(&self.aggregate.recording_id, &self.capture_lanes)
    }
}
impl ProductWorkspace {
    /// Attaches durable per-lane outcomes within the same transaction as record creation.
    pub fn set_capture_lanes(
        &mut self,
        id: &str,
        lanes: Vec<CaptureLaneRecord>,
    ) -> Result<(), ProductError> {
        let record = self
            .records
            .get_mut(id)
            .ok_or(ProductError::UnknownRecord)?;
        record.ensure_live()?;
        record.restore_capture_lanes(lanes)?;
        self.changed();
        Ok(())
    }
}
