//! Portable `.koepack v1/v2` material pack codec.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::fmt;

use crate::domain::UtteranceSpine;
use crate::hash::{is_valid_sha256_hex, sha256_hex};
use crate::minutes::{parse_meeting_minutes_json, JsonValue};

/// First-line ASCII magic header for every `.koepack` archive (`"KOEPACK1"`).
pub const KOEPACK_MAGIC: &str = "KOEPACK1";

/// Required manifest `format` identifier for Koe material packs (`"koe-material-pack"`).
pub const KOEPACK_FORMAT_NAME: &str = "koe-material-pack";

/// Maximum manifest UTF-8 byte length permitted in a `.koepack` header (`32 MiB`).
pub const KOEPACK_MAX_MANIFEST_BYTES: usize = 32 * 1024 * 1024;

/// Maximum portable minutes history snapshots carried in a `.koepack v2` archive (`10`).
pub const KOEPACK_MAX_MINUTES_HISTORY: usize = 10;

const MAX_EXACT_JSON_UINT: u64 = 1u64 << 53;

/// Portable timed or untimed transcript segment carried inside a `.koepack v2` manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableSegment {
    /// Utterance text content.
    pub text: String,
    /// Segment start offset in milliseconds.
    pub start_ms: u64,
    /// Segment end offset in milliseconds (`>= start_ms`).
    pub end_ms: u64,
    /// Optional speaker attribution label.
    pub speaker: Option<String>,
}

/// Portable structured minutes snapshot carried inside a `.koepack v2` manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableMinutesEntry {
    /// Validated `MeetingMinutes` JSON string.
    pub text: String,
    /// Lowercase 64-hex SHA-256 of `sources.join("\n")`.
    pub source_hash: String,
    /// Model identifier used to generate the minutes.
    pub model: String,
    /// Prompt instruction used to generate the minutes.
    pub instruction: String,
    /// Source blocks (`S1..Sn`) backing the minutes citations.
    pub sources: Vec<String>,
    /// ISO-8601 creation timestamp.
    pub created_at_iso: String,
    /// Optional ISO-8601 manual edit timestamp.
    pub edited_at_iso: Option<String>,
    /// Optional template identifier.
    pub template_id: Option<String>,
    /// Template version (`>= 1`).
    pub template_version: u32,
    /// Whether this entry is a live/rolling draft (`true`) or formal post-meeting minutes (`false`).
    pub is_draft: bool,
}

fn contains_disallowed_control_chars(s: &str) -> bool {
    s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

fn validate_minutes_against_segments(
    segments: &[PortableSegment],
    minutes: Option<&PackMinutes>,
) -> Result<(), MaterialPackError> {
    let Some(mins) = minutes else {
        return Ok(());
    };
    if segments.is_empty() {
        return Ok(());
    }
    if mins.current.sources.len() != segments.len() {
        return Err(MaterialPackError::InvalidMinutesEvidence(
            "minutes sources length does not match segments".to_string(),
        ));
    }
    for (src, seg) in mins.current.sources.iter().zip(segments.iter()) {
        if src.trim() != seg.text.trim() {
            return Err(MaterialPackError::InvalidMinutesEvidence(
                "minutes sources do not match segments".to_string(),
            ));
        }
    }
    Ok(())
}

impl PortableMinutesEntry {
    /// Validates `source_hash`, metadata fields, and `S1..Sn` grounding of `text` against `sources`.
    pub fn validate(&self) -> Result<(), MaterialPackError> {
        if !is_valid_sha256_hex(&self.source_hash) {
            return Err(MaterialPackError::InvalidMinutesEvidence(
                "invalid sourceHash hex".to_string(),
            ));
        }
        let expected_hash = sha256_hex(self.sources.join("\n").as_bytes());
        if self.source_hash != expected_hash {
            return Err(MaterialPackError::InvalidMinutesEvidence(
                "sourceHash does not match sources".to_string(),
            ));
        }
        if self.model.trim().is_empty()
            || self.created_at_iso.trim().is_empty()
            || self.template_version < 1
        {
            return Err(MaterialPackError::InvalidMinutesEvidence(
                "missing model, createdAt, or templateVersion".to_string(),
            ));
        }
        if self
            .sources
            .iter()
            .any(|src| src.trim().is_empty() || contains_disallowed_control_chars(src))
        {
            return Err(MaterialPackError::InvalidMinutesEvidence(
                "empty or invalid control character in minutes sources".to_string(),
            ));
        }
        if let Some(ref edited) = self.edited_at_iso {
            if edited.trim().is_empty() {
                return Err(MaterialPackError::InvalidMinutesEvidence(
                    "empty editedAt".to_string(),
                ));
            }
        }
        let mut spine = UtteranceSpine::new("koepack-minutes-check");
        for (idx, src) in self.sources.iter().enumerate() {
            let start_ms = (idx as u64) * 1_000;
            let _ = spine.append_segment(src.as_str(), start_ms, start_ms + 900, "zh", "qwen");
        }
        parse_meeting_minutes_json(&self.text, &spine).map_err(|_| {
            MaterialPackError::InvalidMinutesEvidence("纪要结构或原文依据无效".to_string())
        })?;
        Ok(())
    }

    /// Decodes and validates a [`PortableMinutesEntry`] from a JSON value.
    pub fn from_json_value(value: &JsonValue) -> Result<Self, MaterialPackError> {
        let obj = value.as_object().ok_or_else(|| {
            MaterialPackError::InvalidMinutesEvidence("entry is not an object".to_string())
        })?;
        let text = obj
            .get("text")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| MaterialPackError::InvalidMinutesEvidence("missing text".to_string()))?
            .to_string();
        let source_hash = obj
            .get("sourceHash")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                MaterialPackError::InvalidMinutesEvidence("missing sourceHash".to_string())
            })?
            .to_string();
        let model = obj
            .get("model")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| MaterialPackError::InvalidMinutesEvidence("missing model".to_string()))?
            .to_string();
        let instruction = obj
            .get("instruction")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                MaterialPackError::InvalidMinutesEvidence("missing instruction".to_string())
            })?
            .to_string();
        let raw_sources = obj
            .get("sources")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                MaterialPackError::InvalidMinutesEvidence("missing sources array".to_string())
            })?;
        let mut sources = Vec::with_capacity(raw_sources.len());
        for item in raw_sources {
            let s = item.as_str().ok_or_else(|| {
                MaterialPackError::InvalidMinutesEvidence("non-string source".to_string())
            })?;
            sources.push(s.to_string());
        }
        let created_at_iso = obj
            .get("createdAt")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                MaterialPackError::InvalidMinutesEvidence("missing createdAt".to_string())
            })?
            .to_string();
        let edited_at_iso = match obj.get("editedAt") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            _ => {
                return Err(MaterialPackError::InvalidMinutesEvidence(
                    "invalid editedAt".to_string(),
                ))
            }
        };
        let template_id = match obj.get("templateId") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) => Some(s.clone()),
            _ => {
                return Err(MaterialPackError::InvalidMinutesEvidence(
                    "invalid templateId".to_string(),
                ))
            }
        };
        let template_version_i64 = obj
            .get("templateVersion")
            .and_then(JsonValue::as_i64)
            .ok_or_else(|| {
                MaterialPackError::InvalidMinutesEvidence("missing templateVersion".to_string())
            })?;
        let template_version = u32::try_from(template_version_i64).ok().filter(|&v| v >= 1).ok_or_else(|| {
            MaterialPackError::InvalidMinutesEvidence("invalid templateVersion".to_string())
        })?;
        let is_draft = obj
            .get("isDraft")
            .and_then(JsonValue::as_bool)
            .ok_or_else(|| {
                MaterialPackError::InvalidMinutesEvidence("missing isDraft".to_string())
            })?;

        let entry = Self {
            text,
            source_hash,
            model,
            instruction,
            sources,
            created_at_iso,
            edited_at_iso,
            template_id,
            template_version,
            is_draft,
        };
        entry.validate()?;
        Ok(entry)
    }

    fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "createdAt".to_string(),
            JsonValue::String(self.created_at_iso.clone()),
        );
        if let Some(ref edited) = self.edited_at_iso {
            map.insert("editedAt".to_string(), JsonValue::String(edited.clone()));
        }
        map.insert(
            "instruction".to_string(),
            JsonValue::String(self.instruction.clone()),
        );
        map.insert("isDraft".to_string(), JsonValue::Bool(self.is_draft));
        map.insert("model".to_string(), JsonValue::String(self.model.clone()));
        map.insert(
            "sourceHash".to_string(),
            JsonValue::String(self.source_hash.clone()),
        );
        map.insert(
            "sources".to_string(),
            JsonValue::Array(
                self.sources
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        );
        if let Some(ref tpl) = self.template_id {
            map.insert("templateId".to_string(), JsonValue::String(tpl.clone()));
        }
        map.insert(
            "templateVersion".to_string(),
            JsonValue::Number(f64::from(self.template_version)),
        );
        map.insert("text".to_string(), JsonValue::String(self.text.clone()));
        JsonValue::Object(map)
    }
}

/// Material identity metadata inside a `.koepack` manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackMaterialMeta {
    /// Lowercase 64-hex SHA-256 digest of the original recording audio or canonical transcript (`contentHash`).
    pub content_hash: String,
    /// Human-readable material title.
    pub title: String,
    /// Recording source kind (such as `"device"`, `"bean"`, `"phone"`, or `"localImport"`).
    pub source: String,
    /// Optional recorder hardware file number.
    pub device_file_id: Option<u32>,
    /// Optional ISO-8601 recording timestamp.
    pub recorded_at_iso: Option<String>,
    /// Optional lowercase file extension (such as `".wav"` or `".opus"`).
    pub audio_extension: Option<String>,
    /// Optional recording duration in milliseconds (`"durationMs"`).
    pub duration_ms: Option<u64>,
    /// Optional workspace recording mode slug (`"quick_note"`, `"all_day"`, or `"meeting"`).
    pub mode: Option<String>,
    /// Optional deterministic recording identifier (`"recordId"`), preserving split Bean segment parity.
    pub record_id: Option<String>,
    /// Optional All-Day run identifier (`"allDayRunId"`) paired with [`Self::all_day_ordinal`].
    pub all_day_run_id: Option<String>,
    /// Optional All-Day 1-based segment ordinal (`"allDayOrdinal"`) paired with [`Self::all_day_run_id`].
    pub all_day_ordinal: Option<u64>,
}

/// Structured minutes section of a `.koepack v2` manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackMinutes {
    /// Current active minutes entry.
    pub current: PortableMinutesEntry,
    /// Bounded history of previous or conflicting versions (`<= 10` entries).
    pub history: Vec<PortableMinutesEntry>,
}

/// Audio-less `.koepack` (`v1`/`v2`) manifest model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialPack {
    /// Pack schema version (`1` or `2`).
    pub version: u32,
    /// ISO-8601 export timestamp.
    pub exported_at_iso: String,
    /// Material identity metadata.
    pub material: PackMaterialMeta,
    /// Optional portable transcript segments (`"segments"`).
    pub segments: Vec<PortableSegment>,
    /// Optional bookmark timestamps in milliseconds (`"bookmarksMs"`).
    pub bookmarks_ms: Vec<u64>,
    /// Optional 1-based highlighted segment ordinals (`"highlightedOrdinals"`).
    pub highlighted_ordinals: Vec<u32>,
    /// Optional structured minutes and bounded version history (`v2`).
    pub minutes: Option<PackMinutes>,
}

/// Errors returned by [`decode_koepack`] and [`encode_text_koepack_v2`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaterialPackError {
    /// First line is not `KOEPACK1` or `format != "koe-material-pack"`.
    NotAKoePack,
    /// Second line is not a valid positive byte length `<= 32 MiB`.
    CorruptHeader,
    /// File ends before the declared manifest byte length.
    TruncatedManifest,
    /// Extra bytes follow an audio-less (`audio.included == false`) manifest.
    TrailingBytes,
    /// Manifest is not valid UTF-8 or valid JSON.
    InvalidManifest,
    /// Manifest `version` is outside `1..=2`.
    UnsupportedVersion(i64),
    /// A `version: 1` manifest illegally contains a `minutes` field.
    MinutesInV1Pack,
    /// `exportedAt` or `material` (`contentHash` / `title`) is missing or invalid.
    MissingIdentity,
    /// `minutes.history` is missing or exceeds `10` entries.
    InvalidMinutesHistory,
    /// A `minutes` entry failed SHA-256 `sourceHash` or `MeetingMinutes` grounding checks.
    InvalidMinutesEvidence(String),
    /// Pack declares `audio.included == true`, which is unsupported by the pure audio-less codec.
    AudioCarrierUnsupported,
}

impl fmt::Display for MaterialPackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAKoePack => write!(f, "这不是 Koe 资料包"),
            Self::CorruptHeader => write!(f, "资料包已损坏：说明长度无法读取"),
            Self::TruncatedManifest => write!(f, "资料包不完整：说明被截断"),
            Self::TrailingBytes => write!(f, "资料包已损坏：说明之后有多余内容"),
            Self::InvalidManifest => write!(f, "资料包说明无法读取"),
            Self::UnsupportedVersion(v) => {
                write!(f, "资料包来自更新版本的 Koe（v{v}），请先更新 App")
            }
            Self::MinutesInV1Pack => write!(f, "旧版资料包不能携带纪要，请重新导出"),
            Self::MissingIdentity => write!(f, "资料包缺少资料身份"),
            Self::InvalidMinutesHistory => write!(f, "资料包里的纪要历史不完整或超过10版"),
            Self::InvalidMinutesEvidence(detail) => {
                write!(f, "资料包里的纪要或原文依据无法校验，未导入：{detail}")
            }
            Self::AudioCarrierUnsupported => {
                write!(f, "纯资料包解码器仅支持不含原音频的 .koepack")
            }
        }
    }
}

impl std::error::Error for MaterialPackError {}

fn parse_non_negative_u64(value: &JsonValue) -> Result<u64, MaterialPackError> {
    let raw = value.as_i64().ok_or(MaterialPackError::InvalidManifest)?;
    let parsed = u64::try_from(raw).map_err(|_| MaterialPackError::InvalidManifest)?;
    if parsed > MAX_EXACT_JSON_UINT {
        return Err(MaterialPackError::InvalidManifest);
    }
    Ok(parsed)
}

fn validate_u64_for_json(value: u64) -> Result<f64, MaterialPackError> {
    if value > MAX_EXACT_JSON_UINT {
        return Err(MaterialPackError::InvalidManifest);
    }
    Ok(value as f64)
}

fn validate_highlighted_ordinals(
    highlighted_ordinals: &[u32],
    effective_segment_len: usize,
) -> Result<(), MaterialPackError> {
    for &ord in highlighted_ordinals {
        if ord < 1 || (ord as usize) > effective_segment_len {
            return Err(MaterialPackError::InvalidManifest);
        }
    }
    Ok(())
}

/// Encodes and validates a text-only `.koepack v2` archive (`audio.included == false`).
pub fn encode_text_koepack_v2(pack: &MaterialPack) -> Result<Vec<u8>, MaterialPackError> {
    if pack.version != 2 {
        return Err(MaterialPackError::UnsupportedVersion(i64::from(
            pack.version,
        )));
    }
    if !is_valid_sha256_hex(&pack.material.content_hash)
        || pack.material.title.trim().is_empty()
        || contains_disallowed_control_chars(&pack.material.title)
        || pack.exported_at_iso.trim().is_empty()
    {
        return Err(MaterialPackError::MissingIdentity);
    }
    if pack.material.source.trim().is_empty()
        || contains_disallowed_control_chars(&pack.material.source)
        || (pack.segments.is_empty() && pack.minutes.is_none())
    {
        return Err(MaterialPackError::InvalidManifest);
    }
    if pack.material.all_day_run_id.is_some() != pack.material.all_day_ordinal.is_some() {
        return Err(MaterialPackError::InvalidManifest);
    }

    let mut mat = BTreeMap::new();
    mat.insert(
        "contentHash".to_string(),
        JsonValue::String(pack.material.content_hash.clone()),
    );
    mat.insert(
        "title".to_string(),
        JsonValue::String(pack.material.title.trim().to_string()),
    );
    mat.insert(
        "source".to_string(),
        JsonValue::String(pack.material.source.clone()),
    );
    if let Some(id) = pack.material.device_file_id {
        if id == 0 {
            return Err(MaterialPackError::InvalidManifest);
        }
        mat.insert("deviceFileId".to_string(), JsonValue::Number(f64::from(id)));
    }
    if let Some(ref rec) = pack.material.recorded_at_iso {
        if rec.trim().is_empty() || contains_disallowed_control_chars(rec) {
            return Err(MaterialPackError::InvalidManifest);
        }
        mat.insert("recordedAt".to_string(), JsonValue::String(rec.clone()));
    }
    if let Some(ref ext) = pack.material.audio_extension {
        if ext.trim().is_empty() || contains_disallowed_control_chars(ext) {
            return Err(MaterialPackError::InvalidManifest);
        }
        mat.insert("audioExtension".to_string(), JsonValue::String(ext.clone()));
    }
    if let Some(dur) = pack.material.duration_ms {
        mat.insert(
            "durationMs".to_string(),
            JsonValue::Number(validate_u64_for_json(dur)?),
        );
    }
    if let Some(ref mode) = pack.material.mode {
        if mode.trim().is_empty() || contains_disallowed_control_chars(mode) {
            return Err(MaterialPackError::InvalidManifest);
        }
        mat.insert("mode".to_string(), JsonValue::String(mode.clone()));
    }
    if let Some(ref rid) = pack.material.record_id {
        if rid.trim().is_empty() || contains_disallowed_control_chars(rid) {
            return Err(MaterialPackError::InvalidManifest);
        }
        mat.insert("recordId".to_string(), JsonValue::String(rid.trim().to_string()));
    }
    if let (Some(ref run_id), Some(ord)) = (
        &pack.material.all_day_run_id,
        pack.material.all_day_ordinal,
    ) {
        if run_id.trim().is_empty() || contains_disallowed_control_chars(run_id) || ord == 0 {
            return Err(MaterialPackError::InvalidManifest);
        }
        mat.insert(
            "allDayRunId".to_string(),
            JsonValue::String(run_id.trim().to_string()),
        );
        mat.insert(
            "allDayOrdinal".to_string(),
            JsonValue::Number(validate_u64_for_json(ord)?),
        );
    }

    let mut seg_values = Vec::with_capacity(pack.segments.len());
    for seg in &pack.segments {
        if seg.text.trim().is_empty()
            || contains_disallowed_control_chars(&seg.text)
            || seg.end_ms < seg.start_ms
        {
            return Err(MaterialPackError::InvalidManifest);
        }
        let mut seg_obj = BTreeMap::new();
        seg_obj.insert("text".to_string(), JsonValue::String(seg.text.clone()));
        seg_obj.insert(
            "startMs".to_string(),
            JsonValue::Number(validate_u64_for_json(seg.start_ms)?),
        );
        seg_obj.insert(
            "endMs".to_string(),
            JsonValue::Number(validate_u64_for_json(seg.end_ms)?),
        );
        if let Some(ref sp) = seg.speaker {
            if sp.trim().is_empty() || contains_disallowed_control_chars(sp) {
                return Err(MaterialPackError::InvalidManifest);
            }
            seg_obj.insert("speaker".to_string(), JsonValue::String(sp.clone()));
        }
        seg_values.push(JsonValue::Object(seg_obj));
    }

    let mut bookmark_values = Vec::with_capacity(pack.bookmarks_ms.len());
    for &ms in &pack.bookmarks_ms {
        bookmark_values.push(JsonValue::Number(validate_u64_for_json(ms)?));
    }

    let effective_segment_len = if !pack.segments.is_empty() {
        pack.segments.len()
    } else {
        pack.minutes
            .as_ref()
            .map_or(0, |m| m.current.sources.len())
    };
    validate_highlighted_ordinals(&pack.highlighted_ordinals, effective_segment_len)?;
    validate_minutes_against_segments(&pack.segments, pack.minutes.as_ref())?;

    let mut root = BTreeMap::new();
    root.insert(
        "format".to_string(),
        JsonValue::String(KOEPACK_FORMAT_NAME.to_string()),
    );
    root.insert("version".to_string(), JsonValue::Number(2.0));
    root.insert(
        "exportedAt".to_string(),
        JsonValue::String(pack.exported_at_iso.clone()),
    );
    root.insert("material".to_string(), JsonValue::Object(mat));

    let mut audio_obj = BTreeMap::new();
    audio_obj.insert("included".to_string(), JsonValue::Bool(false));
    root.insert("audio".to_string(), JsonValue::Object(audio_obj));

    if !seg_values.is_empty() {
        root.insert("segments".to_string(), JsonValue::Array(seg_values));
    }
    if !bookmark_values.is_empty() {
        root.insert("bookmarksMs".to_string(), JsonValue::Array(bookmark_values));
    }
    if !pack.highlighted_ordinals.is_empty() {
        root.insert(
            "highlightedOrdinals".to_string(),
            JsonValue::Array(
                pack.highlighted_ordinals
                    .iter()
                    .map(|&ord| JsonValue::Number(f64::from(ord)))
                    .collect(),
            ),
        );
    }

    if let Some(ref mins) = pack.minutes {
        if mins.history.len() > KOEPACK_MAX_MINUTES_HISTORY {
            return Err(MaterialPackError::InvalidMinutesHistory);
        }
        mins.current.validate()?;
        for entry in &mins.history {
            entry.validate()?;
        }
        let mut mins_obj = BTreeMap::new();
        mins_obj.insert("current".to_string(), mins.current.to_json_value());
        mins_obj.insert(
            "history".to_string(),
            JsonValue::Array(
                mins.history
                    .iter()
                    .map(PortableMinutesEntry::to_json_value)
                    .collect(),
            ),
        );
        root.insert("minutes".to_string(), JsonValue::Object(mins_obj));
    }

    let manifest_json = JsonValue::Object(root).to_json_string();
    let manifest_bytes = manifest_json.as_bytes();
    if manifest_bytes.is_empty() || manifest_bytes.len() > KOEPACK_MAX_MANIFEST_BYTES {
        return Err(MaterialPackError::CorruptHeader);
    }
    let mut out = format!("{KOEPACK_MAGIC}\n{}\n", manifest_bytes.len()).into_bytes();
    out.extend_from_slice(manifest_bytes);
    Ok(out)
}

/// Decodes and validates an audio-less `.koepack` (`v1`/`v2`) archive from `bytes`.
pub fn decode_koepack(bytes: &[u8]) -> Result<MaterialPack, MaterialPackError> {
    let Some(first_nl) = bytes.iter().position(|&b| b == b'\n') else {
        return Err(MaterialPackError::NotAKoePack);
    };
    let magic_line = &bytes[..first_nl];
    let magic_trimmed = magic_line.strip_suffix(b"\r").unwrap_or(magic_line);
    if magic_trimmed != KOEPACK_MAGIC.as_bytes() {
        return Err(MaterialPackError::NotAKoePack);
    }

    let after_first = &bytes[first_nl + 1..];
    let Some(second_nl_rel) = after_first.iter().position(|&b| b == b'\n') else {
        return Err(MaterialPackError::CorruptHeader);
    };
    let size_line = &after_first[..second_nl_rel];
    let size_trimmed = size_line.strip_suffix(b"\r").unwrap_or(size_line);
    let size_str =
        std::str::from_utf8(size_trimmed).map_err(|_| MaterialPackError::CorruptHeader)?;
    let manifest_len: usize = size_str
        .parse()
        .map_err(|_| MaterialPackError::CorruptHeader)?;
    if manifest_len == 0 || manifest_len > KOEPACK_MAX_MANIFEST_BYTES {
        return Err(MaterialPackError::CorruptHeader);
    }

    let manifest_start = first_nl + 1 + second_nl_rel + 1;
    let remaining = bytes.len().saturating_sub(manifest_start);
    if remaining < manifest_len {
        return Err(MaterialPackError::TruncatedManifest);
    }

    let manifest_slice = &bytes[manifest_start..manifest_start + manifest_len];
    let manifest_str =
        std::str::from_utf8(manifest_slice).map_err(|_| MaterialPackError::InvalidManifest)?;
    let val = JsonValue::parse(manifest_str).map_err(|_| MaterialPackError::InvalidManifest)?;
    let root = val.as_object().ok_or(MaterialPackError::InvalidManifest)?;

    if root.get("format").and_then(JsonValue::as_str) != Some(KOEPACK_FORMAT_NAME) {
        return Err(MaterialPackError::NotAKoePack);
    }

    let version_i64 = root
        .get("version")
        .and_then(JsonValue::as_i64)
        .ok_or(MaterialPackError::UnsupportedVersion(-1))?;
    if version_i64 != 1 && version_i64 != 2 {
        return Err(MaterialPackError::UnsupportedVersion(version_i64));
    }

    if version_i64 == 1 && root.contains_key("minutes") {
        return Err(MaterialPackError::MinutesInV1Pack);
    }

    let exported_at_iso = root
        .get("exportedAt")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or(MaterialPackError::MissingIdentity)?
        .to_string();

    let mat_obj = root
        .get("material")
        .and_then(JsonValue::as_object)
        .ok_or(MaterialPackError::MissingIdentity)?;
    let content_hash = mat_obj
        .get("contentHash")
        .and_then(JsonValue::as_str)
        .filter(|h| is_valid_sha256_hex(h))
        .ok_or(MaterialPackError::MissingIdentity)?
        .to_string();
    let title = mat_obj
        .get("title")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty() && !contains_disallowed_control_chars(t))
        .ok_or(MaterialPackError::MissingIdentity)?
        .to_string();
    let source = match mat_obj.get("source") {
        None | Some(JsonValue::Null) => "localImport".to_string(),
        Some(JsonValue::String(s))
            if !s.trim().is_empty() && !contains_disallowed_control_chars(s) =>
        {
            s.clone()
        }
        _ => return Err(MaterialPackError::InvalidManifest),
    };
    let device_file_id = match mat_obj.get("deviceFileId") {
        None | Some(JsonValue::Null) => None,
        Some(v) => {
            let n = v.as_i64().ok_or(MaterialPackError::InvalidManifest)?;
            let parsed = u32::try_from(n)
                .ok()
                .filter(|&id| id > 0)
                .ok_or(MaterialPackError::InvalidManifest)?;
            Some(parsed)
        }
    };
    let recorded_at_iso = match mat_obj.get("recordedAt") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(s))
            if !s.trim().is_empty() && !contains_disallowed_control_chars(s) =>
        {
            Some(s.clone())
        }
        _ => return Err(MaterialPackError::InvalidManifest),
    };
    let audio_extension = match mat_obj.get("audioExtension") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(s))
            if !s.trim().is_empty() && !contains_disallowed_control_chars(s) =>
        {
            Some(s.clone())
        }
        _ => return Err(MaterialPackError::InvalidManifest),
    };
    let duration_ms = match mat_obj.get("durationMs") {
        None | Some(JsonValue::Null) => None,
        Some(v) => Some(parse_non_negative_u64(v)?),
    };
    let mode = match mat_obj.get("mode") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(s))
            if !s.trim().is_empty() && !contains_disallowed_control_chars(s) =>
        {
            Some(s.clone())
        }
        _ => return Err(MaterialPackError::InvalidManifest),
    };
    let record_id = match mat_obj.get("recordId") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(s))
            if !s.trim().is_empty() && !contains_disallowed_control_chars(s) =>
        {
            Some(s.trim().to_string())
        }
        _ => return Err(MaterialPackError::InvalidManifest),
    };
    let all_day_run_id = match mat_obj.get("allDayRunId") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(s))
            if !s.trim().is_empty() && !contains_disallowed_control_chars(s) =>
        {
            Some(s.trim().to_string())
        }
        _ => return Err(MaterialPackError::InvalidManifest),
    };
    let all_day_ordinal = match mat_obj.get("allDayOrdinal") {
        None | Some(JsonValue::Null) => None,
        Some(v) => {
            let ord = parse_non_negative_u64(v)?;
            if ord == 0 {
                return Err(MaterialPackError::InvalidManifest);
            }
            Some(ord)
        }
    };
    if all_day_run_id.is_some() != all_day_ordinal.is_some() {
        return Err(MaterialPackError::InvalidManifest);
    }

    let audio_obj = root
        .get("audio")
        .and_then(JsonValue::as_object)
        .ok_or(MaterialPackError::InvalidManifest)?;
    match audio_obj.get("included").and_then(JsonValue::as_bool) {
        Some(true) => return Err(MaterialPackError::AudioCarrierUnsupported),
        Some(false) => {}
        None => return Err(MaterialPackError::InvalidManifest),
    }

    if bytes.len() != manifest_start + manifest_len {
        return Err(MaterialPackError::TrailingBytes);
    }

    let segments = match root.get("segments") {
        None | Some(JsonValue::Null) => Vec::new(),
        Some(seg_val) => {
            let seg_arr = seg_val
                .as_array()
                .ok_or(MaterialPackError::InvalidManifest)?;
            let mut out = Vec::with_capacity(seg_arr.len());
            for item in seg_arr {
                let seg_obj = item
                    .as_object()
                    .ok_or(MaterialPackError::InvalidManifest)?;
                let text = seg_obj
                    .get("text")
                    .and_then(JsonValue::as_str)
                    .filter(|s| !s.trim().is_empty() && !contains_disallowed_control_chars(s))
                    .ok_or(MaterialPackError::InvalidManifest)?
                    .to_string();
                let start_ms = seg_obj
                    .get("startMs")
                    .ok_or(MaterialPackError::InvalidManifest)
                    .and_then(parse_non_negative_u64)?;
                let end_ms = seg_obj
                    .get("endMs")
                    .ok_or(MaterialPackError::InvalidManifest)
                    .and_then(parse_non_negative_u64)?;
                if end_ms < start_ms {
                    return Err(MaterialPackError::InvalidManifest);
                }
                let speaker = match seg_obj.get("speaker") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(s))
                        if !s.trim().is_empty() && !contains_disallowed_control_chars(s) =>
                    {
                        Some(s.clone())
                    }
                    _ => return Err(MaterialPackError::InvalidManifest),
                };
                out.push(PortableSegment {
                    text,
                    start_ms,
                    end_ms,
                    speaker,
                });
            }
            out
        }
    };

    let bookmarks_ms = match root.get("bookmarksMs") {
        None | Some(JsonValue::Null) => Vec::new(),
        Some(bm_val) => {
            let bm_arr = bm_val
                .as_array()
                .ok_or(MaterialPackError::InvalidManifest)?;
            let mut out = Vec::with_capacity(bm_arr.len());
            for item in bm_arr {
                out.push(parse_non_negative_u64(item)?);
            }
            out
        }
    };

    let highlighted_ordinals = match root.get("highlightedOrdinals") {
        None | Some(JsonValue::Null) => Vec::new(),
        Some(hl_val) => {
            let hl_arr = hl_val
                .as_array()
                .ok_or(MaterialPackError::InvalidManifest)?;
            let mut out = Vec::with_capacity(hl_arr.len());
            for item in hl_arr {
                let n = item.as_i64().ok_or(MaterialPackError::InvalidManifest)?;
                let ord = u32::try_from(n).map_err(|_| MaterialPackError::InvalidManifest)?;
                out.push(ord);
            }
            out
        }
    };

    let minutes = match root.get("minutes") {
        None | Some(JsonValue::Null) => None,
        Some(mins_val) => {
            let mins_obj = mins_val
                .as_object()
                .ok_or(MaterialPackError::InvalidMinutesHistory)?;
            let hist_arr = mins_obj
                .get("history")
                .and_then(JsonValue::as_array)
                .ok_or(MaterialPackError::InvalidMinutesHistory)?;
            if hist_arr.len() > KOEPACK_MAX_MINUTES_HISTORY {
                return Err(MaterialPackError::InvalidMinutesHistory);
            }
            let current_val = mins_obj
                .get("current")
                .ok_or(MaterialPackError::InvalidMinutesHistory)?;
            let current = PortableMinutesEntry::from_json_value(current_val)?;
            let mut history = Vec::with_capacity(hist_arr.len());
            for item in hist_arr {
                history.push(PortableMinutesEntry::from_json_value(item)?);
            }
            Some(PackMinutes { current, history })
        }
    };

    if version_i64 == 2 && segments.is_empty() && minutes.is_none() {
        return Err(MaterialPackError::InvalidManifest);
    }
    let effective_segment_len = if !segments.is_empty() {
        segments.len()
    } else {
        minutes.as_ref().map_or(0, |m| m.current.sources.len())
    };
    validate_highlighted_ordinals(&highlighted_ordinals, effective_segment_len)?;
    validate_minutes_against_segments(&segments, minutes.as_ref())?;

    Ok(MaterialPack {
        version: version_i64 as u32,
        exported_at_iso,
        material: PackMaterialMeta {
            content_hash,
            title,
            source,
            device_file_id,
            recorded_at_iso,
            audio_extension,
            duration_ms,
            mode,
            record_id,
            all_day_run_id,
            all_day_ordinal,
        },
        segments,
        bookmarks_ms,
        highlighted_ordinals,
        minutes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_minutes_json(title: &str, cite: &str) -> String {
        format!(
            r#"{{"schemaVersion":2,"title":"{title}","overview":"概览","topics":[{{"text":"讨论","sources":["{cite}"],"summary":"摘要","points":[{{"text":"要点","sources":["{cite}"]}}]}}],"terms":[{{"name":"Koe","note":"术语","heard":[],"sources":["{cite}"]}}],"decisions":[],"actions":[],"questions":[]}}"#
        )
    }

    fn build_test_koepack(pack: &MaterialPack) -> Vec<u8> {
        let mut root = BTreeMap::new();
        root.insert(
            "format".to_string(),
            JsonValue::String(KOEPACK_FORMAT_NAME.to_string()),
        );
        root.insert(
            "version".to_string(),
            JsonValue::Number(f64::from(pack.version)),
        );
        root.insert(
            "exportedAt".to_string(),
            JsonValue::String(pack.exported_at_iso.clone()),
        );

        let mut mat = BTreeMap::new();
        mat.insert(
            "contentHash".to_string(),
            JsonValue::String(pack.material.content_hash.clone()),
        );
        mat.insert(
            "title".to_string(),
            JsonValue::String(pack.material.title.clone()),
        );
        mat.insert(
            "source".to_string(),
            JsonValue::String(pack.material.source.clone()),
        );
        if let Some(id) = pack.material.device_file_id {
            mat.insert("deviceFileId".to_string(), JsonValue::Number(f64::from(id)));
        }
        if let Some(ref rec) = pack.material.recorded_at_iso {
            mat.insert("recordedAt".to_string(), JsonValue::String(rec.clone()));
        }
        if let Some(ref ext) = pack.material.audio_extension {
            mat.insert("audioExtension".to_string(), JsonValue::String(ext.clone()));
        }
        root.insert("material".to_string(), JsonValue::Object(mat));

        if let Some(ref mins) = pack.minutes {
            let mut mins_obj = BTreeMap::new();
            mins_obj.insert("current".to_string(), mins.current.to_json_value());
            mins_obj.insert(
                "history".to_string(),
                JsonValue::Array(
                    mins.history
                        .iter()
                        .map(PortableMinutesEntry::to_json_value)
                        .collect(),
                ),
            );
            root.insert("minutes".to_string(), JsonValue::Object(mins_obj));
        }

        let mut audio_obj = BTreeMap::new();
        audio_obj.insert("included".to_string(), JsonValue::Bool(false));
        root.insert("audio".to_string(), JsonValue::Object(audio_obj));

        let manifest_json = JsonValue::Object(root).to_json_string();
        let manifest_bytes = manifest_json.as_bytes();
        let mut out = format!("{KOEPACK_MAGIC}\n{}\n", manifest_bytes.len()).into_bytes();
        out.extend_from_slice(manifest_bytes);
        out
    }

    #[test]
    fn koepack_v2_decodes_valid_pack_and_rejects_trailing_bytes() {
        let sources = vec!["我们今天讨论 Koe 资料包。".to_string()];
        let source_hash = sha256_hex(sources.join("\n").as_bytes());
        let content_hash = sha256_hex(b"dummy-audio-bytes");

        let make_entry = |title: &str, created: &str| PortableMinutesEntry {
            text: sample_minutes_json(title, "S1"),
            source_hash: source_hash.clone(),
            model: "qwen3.8-flash".to_string(),
            instruction: "整理纪要".to_string(),
            sources: sources.clone(),
            created_at_iso: created.to_string(),
            edited_at_iso: None,
            template_id: Some("minutes".to_string()),
            template_version: 4,
            is_draft: false,
        };

        let incoming = make_entry("导入新版", "2026-11-07T11:00:00Z");
        let hist: Vec<PortableMinutesEntry> = (0..10)
            .map(|i| make_entry(&format!("历史-{i}"), &format!("2026-11-07T09:{i:02}:00Z")))
            .collect();

        let pack = MaterialPack {
            version: 2,
            exported_at_iso: "2026-11-07T12:00:00Z".to_string(),
            material: PackMaterialMeta {
                content_hash,
                title: "产品周会".to_string(),
                source: "device".to_string(),
                device_file_id: Some(7),
                recorded_at_iso: Some("2026-11-07T08:00:00Z".to_string()),
                audio_extension: Some(".wav".to_string()),
                duration_ms: None,
                mode: None,
                record_id: None,
                all_day_run_id: None,
                all_day_ordinal: None,
            },
            segments: Vec::new(),
            bookmarks_ms: Vec::new(),
            highlighted_ordinals: Vec::new(),
            minutes: Some(PackMinutes {
                current: incoming,
                history: hist,
            }),
        };

        let encoded = build_test_koepack(&pack);
        let decoded = decode_koepack(&encoded).expect("decode valid v2 pack");
        assert_eq!(decoded, pack);

        let mut trailing = encoded;
        trailing.push(b'x');
        assert_eq!(
            decode_koepack(&trailing),
            Err(MaterialPackError::TrailingBytes)
        );
    }

    #[test]
    fn encode_text_koepack_v2_roundtrips_full_and_transcript_only_packs() {
        let segments = vec![
            PortableSegment {
                text: "今天我们同步 Koe 录音豆文本传输方案。".to_string(),
                start_ms: 0,
                end_ms: 4_200,
                speaker: Some("Xianwei".to_string()),
            },
            PortableSegment {
                text: "手机端先传轻量资料包，蓝牙空闲再补齐原始音频。".to_string(),
                start_ms: 4_200,
                end_ms: 9_800,
                speaker: None,
            },
        ];
        let sources: Vec<String> = segments.iter().map(|s| s.text.clone()).collect();
        let source_hash = sha256_hex(sources.join("\n").as_bytes());
        let content_hash = sha256_hex(b"bean-1763000100-opus");

        let current_minutes = PortableMinutesEntry {
            text: sample_minutes_json("文本传输对齐", "S1"),
            source_hash,
            model: "deepseek-chat".to_string(),
            instruction: "整理核心方案".to_string(),
            sources,
            created_at_iso: "2026-12-13T10:00:00Z".to_string(),
            edited_at_iso: None,
            template_id: Some("minutes".to_string()),
            template_version: 2,
            is_draft: false,
        };

        let full_pack = MaterialPack {
            version: 2,
            exported_at_iso: "2026-12-13T10:01:00Z".to_string(),
            material: PackMaterialMeta {
                content_hash: content_hash.clone(),
                title: "文本传输对齐".to_string(),
                source: "bean".to_string(),
                device_file_id: Some(1_763_000_100),
                recorded_at_iso: Some("2026-12-13T09:50:00Z".to_string()),
                audio_extension: Some(".opus".to_string()),
                duration_ms: Some(9_800),
                mode: Some("meeting".to_string()),
                record_id: Some("bean-1763000100-1-abcdef012345".to_string()),
                all_day_run_id: Some("bean-1763000100".to_string()),
                all_day_ordinal: Some(1),
            },
            segments: segments.clone(),
            bookmarks_ms: vec![1_500, 6_000],
            highlighted_ordinals: vec![1, 2],
            minutes: Some(PackMinutes {
                current: current_minutes,
                history: Vec::new(),
            }),
        };

        let encoded = encode_text_koepack_v2(&full_pack).expect("encode full v2 pack");
        let encoded_str = std::str::from_utf8(&encoded).expect("valid utf8");
        assert!(
            !encoded_str.contains(r#""speaker":null"#),
            "omitted speaker must not emit null key"
        );
        assert_eq!(decode_koepack(&encoded), Ok(full_pack.clone()));

        let transcript_only = MaterialPack {
            minutes: None,
            ..full_pack.clone()
        };
        let encoded_tx_only =
            encode_text_koepack_v2(&transcript_only).expect("encode transcript-only v2 pack");
        assert_eq!(decode_koepack(&encoded_tx_only), Ok(transcript_only));

        let mut bad_version = full_pack.clone();
        bad_version.version = 1;
        assert_eq!(
            encode_text_koepack_v2(&bad_version),
            Err(MaterialPackError::UnsupportedVersion(1))
        );

        let mut bad_highlight = full_pack.clone();
        bad_highlight.highlighted_ordinals = vec![3];
        assert_eq!(
            encode_text_koepack_v2(&bad_highlight),
            Err(MaterialPackError::InvalidManifest)
        );

        let mut bad_segment = full_pack.clone();
        bad_segment.segments[0].end_ms = 100;
        bad_segment.segments[0].start_ms = 200;
        assert_eq!(
            encode_text_koepack_v2(&bad_segment),
            Err(MaterialPackError::InvalidManifest)
        );

        let mut spoofed_minutes = full_pack;
        let fake_sources = vec![
            "伪造的第一句".to_string(),
            "伪造的第二句".to_string(),
        ];
        spoofed_minutes.minutes.as_mut().unwrap().current.sources = fake_sources.clone();
        spoofed_minutes.minutes.as_mut().unwrap().current.source_hash =
            sha256_hex(fake_sources.join("\n").as_bytes());
        assert!(matches!(
            encode_text_koepack_v2(&spoofed_minutes),
            Err(MaterialPackError::InvalidMinutesEvidence(_))
        ));
    }

    #[test]
    fn encode_text_koepack_v2_meets_5min_and_1hr_cjk_byte_budgets() {
        let content_hash = sha256_hex(b"budget-test-audio");
        let phrase_40 = "录音豆在手机后台完成流式转写并通过收件箱将纯文本资料包毫秒级同步到桌面端工作区。";
        assert_eq!(phrase_40.chars().count(), 40);

        let five_min_segments: Vec<PortableSegment> = (0..25u64)
            .map(|i| PortableSegment {
                text: phrase_40.to_string(),
                start_ms: i * 12_000,
                end_ms: (i + 1) * 12_000,
                speaker: (i % 4 == 0).then(|| "发言人 1".to_string()),
            })
            .collect();
        let five_min_pack = MaterialPack {
            version: 2,
            exported_at_iso: "2026-12-13T10:05:00Z".to_string(),
            material: PackMaterialMeta {
                content_hash: content_hash.clone(),
                title: "五分钟随心闪记".to_string(),
                source: "bean".to_string(),
                device_file_id: Some(1_763_000_200),
                recorded_at_iso: Some("2026-12-13T10:00:00Z".to_string()),
                audio_extension: Some(".opus".to_string()),
                duration_ms: Some(300_000),
                mode: Some("quick_note".to_string()),
                record_id: None,
                all_day_run_id: None,
                all_day_ordinal: None,
            },
            segments: five_min_segments,
            bookmarks_ms: vec![60_000, 180_000],
            highlighted_ordinals: vec![2, 10],
            minutes: None,
        };
        let five_min_bytes = encode_text_koepack_v2(&five_min_pack).expect("encode 5-min memo");
        assert!(
            five_min_bytes.len() < 16 * 1024,
            "5-min memo exceeded 16 KiB: {} bytes",
            five_min_bytes.len()
        );
        assert_eq!(decode_koepack(&five_min_bytes), Ok(five_min_pack));

        let phrase_50 = "录音豆在手机后台完成流式转写并通过收件箱将纯文本资料包毫秒级同步到桌面端工作区并且保留原文时间戳。";
        let char_count_per_seg = phrase_50.chars().count();
        assert_eq!(char_count_per_seg, 49);
        let phrase_50 = format!("{phrase_50}好");
        assert_eq!(phrase_50.chars().count(), 50);

        let one_hour_segments: Vec<PortableSegment> = (0..240u64)
            .map(|i| PortableSegment {
                text: phrase_50.clone(),
                start_ms: i * 15_000,
                end_ms: (i + 1) * 15_000,
                speaker: (i % 3 == 0).then(|| format!("发言人 {}", (i % 2) + 1)),
            })
            .collect();
        let total_cjk_chars: usize = one_hour_segments
            .iter()
            .map(|s| s.text.chars().count())
            .sum();
        assert_eq!(total_cjk_chars, 12_000);

        let one_hour_pack = MaterialPack {
            version: 2,
            exported_at_iso: "2026-12-13T11:00:00Z".to_string(),
            material: PackMaterialMeta {
                content_hash,
                title: "一小时产品架构评审".to_string(),
                source: "bean".to_string(),
                device_file_id: Some(1_763_000_300),
                recorded_at_iso: Some("2026-12-13T10:00:00Z".to_string()),
                audio_extension: Some(".opus".to_string()),
                duration_ms: Some(3_600_000),
                mode: Some("meeting".to_string()),
                record_id: None,
                all_day_run_id: None,
                all_day_ordinal: None,
            },
            segments: one_hour_segments,
            bookmarks_ms: vec![300_000, 1_200_000, 2_400_000],
            highlighted_ordinals: vec![1, 60, 120, 180],
            minutes: None,
        };
        let one_hour_bytes = encode_text_koepack_v2(&one_hour_pack).expect("encode 1-hr pack");
        assert!(
            one_hour_bytes.len() <= 100 * 1024,
            "1-hr 12,000-CJK-char pack exceeded 100 KiB: {} bytes",
            one_hour_bytes.len()
        );
        assert_eq!(decode_koepack(&one_hour_bytes), Ok(one_hour_pack));
    }
}
