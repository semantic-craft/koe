use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone};
use serde_json::{json, Map, Value};

use super::blocking::{
    ensure_allowed_keys, evidence_json, optional_bool, optional_limit, optional_scope,
    optional_str, optional_u64, required_str,
};
use super::{McpToolCallState, McpToolError};
use crate::projection;
use crate::KoeRuntime;
use koe_engine::context::SearchFilter;
use koe_engine::product::{
    ItemKind, RecordMode, RecordOrigin, ReviewState, SearchScope, SourcedItem, SpeakerName,
};

// Keep old physical links local. Only a visible entry represents the entire note.
fn entry_has_highlights(rt: &KoeRuntime, id: &str) -> bool {
    if rt.store.voice_note_entry_id(id) != Some(id) {
        return rt.record_has_highlights(id);
    }
    rt.store.voice_note_for_record(id).is_some_and(|note| {
        !note.marks_ms.is_empty()
            || note.members.iter().any(|member| {
                rt.store
                    .record_header(&member.record_id)
                    .is_some_and(|header| header.is_live() && header.has_highlights())
            })
    })
}

pub(in crate::mcp_surface) const MCP_RESPONSE_BYTE_BUDGET: usize = 1_200_000;
const QUOTE_EXCERPT_MAX_JSON_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RecordSegmentPageRequest {
    include_segments: bool,
    offset: usize,
    limit: Option<usize>,
}

fn parse_record_segment_page(
    obj: &Map<String, Value>,
) -> Result<RecordSegmentPageRequest, McpToolError> {
    let include_segments = optional_bool(obj, "include_segments")?.unwrap_or(true);
    let offset = match optional_u64(obj, "segment_offset")? {
        None => 0,
        Some(raw) => usize::try_from(raw)
            .map_err(|_| McpToolError::invalid_params("segment_offset 超出范围"))?,
    };
    let limit = match optional_u64(obj, "segment_limit")? {
        None => None,
        Some(0) => {
            return Err(McpToolError::invalid_params("segment_limit 必须大于等于 1"));
        }
        Some(raw) => Some(
            usize::try_from(raw)
                .map_err(|_| McpToolError::invalid_params("segment_limit 超出范围"))?,
        ),
    };
    Ok(RecordSegmentPageRequest {
        include_segments,
        offset,
        limit,
    })
}

fn set_pagination_fields(
    detail: &mut Value,
    total_segments: usize,
    segment_offset: usize,
    segments_truncated: bool,
    next_segment_offset: Option<usize>,
    metadata_truncated: bool,
) {
    if let Some(obj) = detail.as_object_mut() {
        obj.insert("totalSegments".into(), json!(total_segments));
        obj.insert("segmentOffset".into(), json!(segment_offset));
        obj.insert("segmentsTruncated".into(), json!(segments_truncated));
        obj.insert("nextSegmentOffset".into(), json!(next_segment_offset));
        obj.insert("metadataTruncated".into(), json!(metadata_truncated));
    }
}

pub(in crate::mcp_surface) fn json_byte_len<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |v| v.len())
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut idx = max_bytes.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

pub(in crate::mcp_surface) fn truncate_str_to_json_budget(
    text: &str,
    max_json_bytes: usize,
) -> Option<String> {
    if text.is_empty() || json_byte_len(text) <= max_json_bytes {
        return None;
    }
    const SUFFIX: &str = "…";
    let mut lo = 0usize;
    let mut hi = text.len().saturating_sub(1);
    let mut best = String::new();
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let cut = floor_char_boundary(text, mid);
        let mut candidate = String::with_capacity(cut + SUFFIX.len());
        candidate.push_str(&text[..cut]);
        candidate.push_str(SUFFIX);
        if json_byte_len(candidate.as_str()) <= max_json_bytes {
            best = candidate;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    Some(best)
}

fn truncate_string_field_to_shed(
    obj: &mut Map<String, Value>,
    key: &str,
    excess: &mut usize,
) -> bool {
    if *excess == 0 {
        return false;
    }
    let Some(current) = obj.get(key).and_then(Value::as_str) else {
        return false;
    };
    let old_len = json_byte_len(current);
    if old_len <= 2 {
        return false;
    }
    let target = old_len.saturating_sub(*excess).max(2);
    let Some(shortened) = truncate_str_to_json_budget(current, target) else {
        return false;
    };
    let new_len = json_byte_len(shortened.as_str());
    *excess = excess.saturating_sub(old_len.saturating_sub(new_len));
    obj.insert(key.into(), Value::String(shortened));
    true
}

fn pop_json_elem(arr: &mut Vec<Value>, excess: &mut usize) -> bool {
    let Some(removed) = arr.pop() else {
        return false;
    };
    let saved = json_byte_len(&removed).saturating_add(usize::from(!arr.is_empty()));
    *excess = excess.saturating_sub(saved);
    true
}

fn trim_array_to_shed(arr: &mut Vec<Value>, excess: &mut usize) -> bool {
    let mut modified = false;
    while *excess > 0 && pop_json_elem(arr, excess) {
        modified = true;
    }
    modified
}

fn truncate_source_quotes(sources: &mut [Value], max_quote_json_bytes: usize) -> bool {
    let mut modified = false;
    for source in sources {
        let Some(obj) = source.as_object_mut() else {
            continue;
        };
        let Some(quote) = obj.get("quote").and_then(Value::as_str) else {
            continue;
        };
        if let Some(shortened) = truncate_str_to_json_budget(quote, max_quote_json_bytes) {
            obj.insert("quote".into(), Value::String(shortened));
            modified = true;
        }
    }
    modified
}

fn trim_summary_sections_to_shed(sections: &mut Vec<Value>, excess: &mut usize) -> bool {
    let mut modified = false;
    while *excess > 0 && !sections.is_empty() {
        let can_trim_in_place = sections.len() == 1
            || sections
                .last()
                .and_then(|s| s.get("text"))
                .and_then(Value::as_str)
                .is_some_and(|text| json_byte_len(text).saturating_sub(2) >= *excess);
        if can_trim_in_place {
            if let Some(last_obj) = sections.last_mut().and_then(Value::as_object_mut) {
                let trimmed_text = truncate_string_field_to_shed(last_obj, "text", excess);
                let trimmed_title = truncate_string_field_to_shed(last_obj, "title", excess);
                if trimmed_text || trimmed_title {
                    modified = true;
                    continue;
                }
            }
        }
        modified |= pop_json_elem(sections, excess);
    }
    modified
}

fn visit_record_sources(detail: &mut Value, mut visit: impl FnMut(&mut [Value])) {
    if let Some(highlights) = detail.get_mut("highlights").and_then(Value::as_array_mut) {
        visit(highlights);
    }
    if let Some(summary) = detail.get_mut("summary").and_then(Value::as_array_mut) {
        for section in summary {
            if let Some(sources) = section.get_mut("sources").and_then(Value::as_array_mut) {
                visit(sources);
            }
        }
    }
}

fn compact_metadata_to_budget(detail: &mut Value, metadata_budget: usize) -> bool {
    if json_byte_len(detail) <= metadata_budget {
        return false;
    }

    let mut truncated = false;
    visit_record_sources(detail, |sources| {
        truncated |= truncate_source_quotes(sources, QUOTE_EXCERPT_MAX_JSON_BYTES);
    });

    if json_byte_len(detail) > metadata_budget {
        if let Some(minutes) = detail.get_mut("structuredMinutes") {
            *minutes = Value::Null;
            truncated = true;
        }
    }
    let mut excess = json_byte_len(detail).saturating_sub(metadata_budget);
    if excess == 0 {
        return truncated;
    }

    if let Some(lanes) = detail
        .get_mut("captureLanes")
        .and_then(Value::as_array_mut)
    {
        for lane in lanes {
            if let Some(timeline) = lane.get_mut("timeline").and_then(Value::as_array_mut) {
                if !timeline.is_empty() {
                    timeline.clear();
                    truncated = true;
                }
            }
        }
    }

    excess = json_byte_len(detail).saturating_sub(metadata_budget);
    if excess == 0 {
        return truncated;
    }

    if let Some(highlights) = detail.get_mut("highlights").and_then(Value::as_array_mut) {
        truncated |= trim_array_to_shed(highlights, &mut excess);
    }
    if excess > 0 {
        if let Some(summary) = detail.get_mut("summary").and_then(Value::as_array_mut) {
            for section in summary.iter_mut().rev() {
                if excess == 0 {
                    break;
                }
                if let Some(sources) = section.get_mut("sources").and_then(Value::as_array_mut) {
                    truncated |= trim_array_to_shed(sources, &mut excess);
                }
            }
            if excess > 0 {
                truncated |= trim_summary_sections_to_shed(summary, &mut excess);
            }
        }
    }
    if excess > 0 {
        if let Some(speakers) = detail.get_mut("speakers").and_then(Value::as_array_mut) {
            truncated |= trim_array_to_shed(speakers, &mut excess);
        }
    }
    if excess > 0 {
        if let Some(lanes) = detail
            .get_mut("captureLanes")
            .and_then(Value::as_array_mut)
        {
            truncated |= trim_array_to_shed(lanes, &mut excess);
        }
    }
    if excess > 0 {
        if let Some(obj) = detail.as_object_mut() {
            for key in ["title", "project"] {
                truncated |= truncate_string_field_to_shed(obj, key, &mut excess);
            }
        }
    }

    truncated
}

fn cap_single_segment_to_budget(mut segment: Value, remaining_budget: usize) -> Option<Value> {
    let obj = segment.as_object_mut()?;
    let original_text = obj
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    obj.insert("text".into(), Value::String(String::new()));
    if obj.get("originalText").is_some_and(Value::is_string) {
        obj.insert("originalText".into(), Value::Null);
    }
    let empty_len = serde_json::to_vec(&segment).ok()?.len();
    if empty_len > remaining_budget {
        return None;
    }
    let max_text_json_bytes = remaining_budget - empty_len + 2;
    let text =
        truncate_str_to_json_budget(&original_text, max_text_json_bytes).unwrap_or(original_text);
    if let Some(obj) = segment.as_object_mut() {
        obj.insert("text".into(), Value::String(text));
    }
    (serde_json::to_vec(&segment).ok()?.len() <= remaining_budget).then_some(segment)
}

fn paginate_record_detail(
    mut detail: Value,
    page: RecordSegmentPageRequest,
    byte_budget: usize,
) -> Value {
    let all_segments = detail
        .get_mut("segments")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default();
    if let Some(obj) = detail.as_object_mut() {
        obj.insert("segments".into(), Value::Array(Vec::new()));
    }
    let total_segments = all_segments.len();

    if !page.include_segments {
        let segments_truncated = total_segments > 0;
        let next_segment_offset = segments_truncated.then_some(0);
        set_pagination_fields(
            &mut detail,
            total_segments,
            0,
            segments_truncated,
            next_segment_offset,
            false,
        );
        let over_budget = json_byte_len(&detail) > byte_budget;
        visit_record_sources(&mut detail, |sources| {
            for source in sources {
                if let Some(fields) = source.as_object_mut() {
                    fields.retain(|key, _| {
                        matches!(key.as_str(), "recordId" | "segmentId" | "startMs" | "endMs")
                    });
                }
            }
        });
        if over_budget {
            compact_metadata_to_budget(&mut detail, byte_budget);
            detail["metadataTruncated"] = Value::Bool(true);
        }
        return detail;
    }

    let start = page.offset.min(total_segments);
    let metadata_budget = if total_segments > 0 {
        byte_budget / 2
    } else {
        byte_budget
    };
    set_pagination_fields(
        &mut detail,
        total_segments,
        start,
        false,
        Some(total_segments.max(9_999)),
        false,
    );
    let metadata_truncated = compact_metadata_to_budget(&mut detail, metadata_budget);
    if metadata_truncated {
        if let Some(obj) = detail.as_object_mut() {
            obj.insert("metadataTruncated".into(), Value::Bool(true));
        }
    }

    let base_bytes = json_byte_len(&detail);
    let max_count = page.limit.unwrap_or(usize::MAX);
    let mut included = Vec::new();
    let mut used_bytes = base_bytes;
    let mut capped_single_segment = false;

    for segment in all_segments.into_iter().skip(start).take(max_count) {
        let sep = usize::from(!included.is_empty());
        let seg_bytes = json_byte_len(&segment);
        if used_bytes.saturating_add(sep).saturating_add(seg_bytes) <= byte_budget {
            used_bytes = used_bytes.saturating_add(sep).saturating_add(seg_bytes);
            included.push(segment);
            continue;
        }
        if included.is_empty() {
            let remaining = byte_budget.saturating_sub(base_bytes);
            if let Some(capped) = cap_single_segment_to_budget(segment, remaining) {
                included.push(capped);
                capped_single_segment = true;
            }
        }
        break;
    }

    let included_count = included.len();
    let has_more = start.saturating_add(included_count) < total_segments;
    let segments_truncated = has_more || capped_single_segment;
    let next_segment_offset =
        (has_more && included_count > 0).then_some(start.saturating_add(included_count));
    if let Some(obj) = detail.as_object_mut() {
        obj.insert("segments".into(), Value::Array(included));
    }
    set_pagination_fields(
        &mut detail,
        total_segments,
        start,
        segments_truncated,
        next_segment_offset,
        metadata_truncated,
    );
    detail
}

pub(in crate::mcp_surface) fn is_read_tool(name: &str) -> bool {
    matches!(
        name,
        "search"
            | "get_today_brief"
            | "list_records"
            | "get_record"
            | "ask"
            | "list_review_items"
            | "device_status"
            | "poll_updates"
    )
}

fn parse_mcp_date_bound(
    raw: &str,
    field: &str,
    tz_offset_secs: i32,
    end_of_day: bool,
) -> Result<u64, McpToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(McpToolError::invalid_params(format!(
            "{field} 不能为空，应为 YYYY-MM-DD 或 RFC3339 时间戳"
        )));
    }
    let bytes = trimmed.as_bytes();
    let is_iso_date = trimmed.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
    let timestamp = if is_iso_date {
        let date = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").map_err(|_| {
            McpToolError::invalid_params(format!("{field} 日期无效，应为 YYYY-MM-DD"))
        })?;
        let naive = if end_of_day {
            date.and_hms_opt(23, 59, 59)
        } else {
            date.and_hms_opt(0, 0, 0)
        }
        .ok_or_else(|| McpToolError::invalid_params(format!("{field} 日期无效")))?;
        let tz = FixedOffset::east_opt(tz_offset_secs)
            .ok_or_else(|| McpToolError::invalid_params("时区偏移无效"))?;
        tz.from_local_datetime(&naive)
            .single()
            .ok_or_else(|| McpToolError::invalid_params(format!("{field} 日期无法解析")))?
            .timestamp()
    } else {
        DateTime::parse_from_rfc3339(trimmed)
            .map_err(|_| {
                McpToolError::invalid_params(format!(
                    "{field} 格式无效，应为 YYYY-MM-DD 或 RFC3339 时间戳"
                ))
            })?
            .timestamp()
    };
    u64::try_from(timestamp)
        .map_err(|_| McpToolError::invalid_params(format!("{field} 早于 1970-01-01 不支持")))
}

impl KoeRuntime {
    fn mcp_search_tz_offset_secs(&self) -> i32 {
        self.env.effective_tz_offset_secs()
    }

    fn search_evidence_filtered(
        &self,
        scope: &SearchScope,
        query: &str,
        filter: &SearchFilter,
        limit: usize,
    ) -> Result<Vec<koe_engine::product::Evidence>, String> {
        if filter.is_empty() {
            self.search_evidence(scope, query, limit)
        } else {
            self.store
                .search_filtered(scope, query, filter, limit)
                .map_err(|err| err.to_string())
        }
    }
}

fn parse_search_filter(
    rt: &KoeRuntime,
    obj: &Map<String, Value>,
) -> Result<SearchFilter, McpToolError> {
    let tz_offset = rt.mcp_search_tz_offset_secs();
    let date_from = match optional_str(obj, "date_from")? {
        None => None,
        Some(raw) => Some(parse_mcp_date_bound(raw, "date_from", tz_offset, false)?),
    };
    let date_to = match optional_str(obj, "date_to")? {
        None => None,
        Some(raw) => Some(parse_mcp_date_bound(raw, "date_to", tz_offset, true)?),
    };
    if matches!((date_from, date_to), (Some(from), Some(to)) if from > to) {
        return Err(McpToolError::invalid_params("date_from 不能晚于 date_to"));
    }
    let speaker = match optional_str(obj, "speaker")? {
        None => None,
        Some(raw) => Some(
            SpeakerName::parse(raw)
                .map_err(|err| McpToolError::invalid_params(err.to_string()))?
                .as_str()
                .to_owned(),
        ),
    };
    let mode = match optional_str(obj, "mode")? {
        None => None,
        Some(raw) => {
            let parsed = RecordMode::parse(raw).ok_or_else(|| {
                McpToolError::invalid_params("无效的 mode 过滤条件，应为 quick_note、all_day 或 meeting")
            })?;
            Some(parsed.as_str().to_owned())
        }
    };
    Ok(SearchFilter {
        date_from,
        date_to,
        speaker,
        mode,
    })
}

pub(in crate::mcp_surface) fn call_read_tool(
    rt: &mut KoeRuntime,
    name: &str,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    match name {
        "search" => {
            ensure_allowed_keys(
                obj,
                &[
                    "query",
                    "record_id",
                    "limit",
                    "date_from",
                    "date_to",
                    "speaker",
                    "mode",
                ],
            )?;
            let query = required_str(obj, "query")?;
            let scope = optional_scope(obj)?;
            let limit = optional_limit(obj, 10)?;
            let filter = parse_search_filter(rt, obj)?;
            if query.trim().is_empty() {
                return Ok(McpToolCallState::Completed(Err("请输入搜索内容".into())));
            }
            let result = rt
                .search_evidence_filtered(&scope, query, &filter, limit)
                .map(|evidence| {
                    json!({
                        "query": query,
                        "sources": evidence.iter().map(evidence_json).collect::<Vec<_>>()
                    })
                });
            Ok(McpToolCallState::Completed(result))
        }
        "get_today_brief" => {
            ensure_allowed_keys(obj, &[])?;
            let eff_now = rt.effective_now_sec(now);
            let today = rt.local_date(eff_now);
            let live_records: Vec<&crate::RecordHeader> = rt
                .sorted_records()
                .into_iter()
                .filter(|r| r.is_live())
                .collect();
            let live_count = live_records.len();
            let live_non_archived: Vec<&crate::RecordHeader> = live_records
                .iter()
                .copied()
                .filter(|r| !r.is_archived())
                .collect();
            let today_record_ids: Vec<&str> = live_records
                .iter()
                .filter(|r| {
                    today.is_some_and(|t| rt.local_date(r.created_at_epoch_sec()) == Some(t))
                })
                .map(|r| r.id())
                .collect();
            let today_count = today_record_ids.len();
            let (live_record_id, live_duration_ms) = rt.live_bean_capture_progress();
            let recent_records: Vec<Value> = live_non_archived
                .iter()
                .take(5)
                .map(|r| rt.live_record_row_json(r, live_record_id, live_duration_ms))
                .collect();
            let (tasks, memories) = rt.tasks_and_memories_json();
            let pending_tasks = tasks.iter().filter(|t| t["state"] == "proposed").count();
            let pending_memories = memories.iter().filter(|m| m["state"] == "proposed").count();
            let open_tasks = tasks
                .iter()
                .filter(|t| t["state"] == "accepted" && t["completed"] == Value::Bool(false))
                .count();
            let accepted_memories =
                memories.iter().filter(|m| m["state"] == "accepted").count();
            let device = rt.device_json();
            Ok(McpToolCallState::Completed(Ok(json!({
                "generation": rt.generation(),
                "revision": rt.store_state().revision,
                "todayRecordIds": today_record_ids,
                "recentRecords": recent_records,
                "counts": {
                    "liveRecords": live_count,
                    "todayRecords": today_count,
                    "pendingTasks": pending_tasks,
                    "pendingMemories": pending_memories,
                    "openTasks": open_tasks,
                    "acceptedMemories": accepted_memories
                },
                "device": {
                    "connected": device["connected"],
                    "phase": device["phase"],
                    "state": device["state"],
                    "deviceName": device["deviceName"],
                    "batteryPercent": device["batteryPercent"],
                    "boxBatteryPercent": device["boxBatteryPercent"],
                    "autoConnect": device["autoConnect"]
                }
            }))))
        }
        "list_records" => {
            ensure_allowed_keys(
                obj,
                &[
                    "include_archived",
                    "include_trashed",
                    "origin",
                    "mode",
                    "project",
                    "date_from",
                    "date_to",
                    "has_highlights",
                    "hasHighlights",
                    "limit",
                    "offset",
                ],
            )?;
            let include_archived = optional_bool(obj, "include_archived")?.unwrap_or(false);
            let include_trashed = optional_bool(obj, "include_trashed")?.unwrap_or(false);
            let origin_filter = match optional_str(obj, "origin")? {
                None | Some("all") => None,
                Some("microphone") => Some(RecordOrigin::Microphone),
                Some("bean") => Some(RecordOrigin::Bean),
                Some("imported_audio") => Some(RecordOrigin::ImportedAudio),
                Some("imported_text") => Some(RecordOrigin::ImportedText),
                Some("note") => Some(RecordOrigin::Note),
                Some(_) => {
                    return Err(McpToolError::invalid_params("无效的 origin 过滤条件"));
                }
            };
            let mode_filter = match optional_str(obj, "mode")? {
                None => None,
                Some(raw) => Some(RecordMode::parse(raw).ok_or_else(|| {
                    McpToolError::invalid_params(
                        "无效的 mode 过滤条件，应为 quick_note、all_day 或 meeting",
                    )
                })?),
            };
            let project_filter = match optional_str(obj, "project")? {
                None => None,
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err(McpToolError::invalid_params("project 过滤条件不能为空"));
                    }
                    Some(trimmed)
                }
            };
            let tz_offset = rt.mcp_search_tz_offset_secs();
            let date_from = match optional_str(obj, "date_from")? {
                None => None,
                Some(raw) => Some(parse_mcp_date_bound(raw, "date_from", tz_offset, false)?),
            };
            let date_to = match optional_str(obj, "date_to")? {
                None => None,
                Some(raw) => Some(parse_mcp_date_bound(raw, "date_to", tz_offset, true)?),
            };
            if matches!((date_from, date_to), (Some(from), Some(to)) if from > to) {
                return Err(McpToolError::invalid_params("date_from 不能晚于 date_to"));
            }
            let has_highlights_filter = match (
                optional_bool(obj, "has_highlights")?,
                optional_bool(obj, "hasHighlights")?,
            ) {
                (Some(a), Some(b)) if a != b => {
                    return Err(McpToolError::invalid_params(
                        "has_highlights 与 hasHighlights 参数值冲突",
                    ));
                }
                (Some(v), _) | (None, Some(v)) => Some(v),
                (None, None) => None,
            };
            let limit = optional_limit(obj, 20)?;
            let offset = optional_u64(obj, "offset")?.unwrap_or(0) as usize;
            let eff_now = rt.effective_now_sec(now);

            let mut records: Vec<_> = rt.live_entries().collect();
            if include_trashed {
                // Trash operations still target individual files.
                records.extend(rt.sorted_records().into_iter().filter(|r| r.is_trashed()));
            }
            let created_at = |r: &crate::RecordHeader| {
                if r.is_trashed() {
                    r.created_at_epoch_sec()
                } else {
                    rt.entry_created_at(r)
                }
            };
            records.sort_by(|a, b| {
                created_at(b).cmp(&created_at(a)).then_with(|| b.id().cmp(a.id()))
            });
            let filtered: Vec<_> = records
                .into_iter()
                .filter(|r| {
                    if r.is_archived() && !include_archived {
                        return false;
                    }
                    let ts = created_at(r);
                    origin_filter.is_none_or(|wanted| r.origin() == wanted)
                        && mode_filter.is_none_or(|wanted| r.mode() == wanted)
                        && project_filter.is_none_or(|wanted| r.project() == Some(wanted))
                        && date_from.is_none_or(|from| ts >= from)
                        && date_to.is_none_or(|to| ts <= to)
                        && has_highlights_filter
                            .is_none_or(|wanted| entry_has_highlights(rt, r.id()) == wanted)
                })
                .collect();
            let total = filtered.len();
            let rows: Vec<Value> = filtered
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|record| {
                    let (duration, count, has_minutes, summary) = if record.is_trashed() {
                        (record.duration_ms(), record.segment_count(), record.has_minutes(), None)
                    } else {
                        let (has_minutes, summary) = rt.entry_minutes_preview(record);
                        let duration = rt.entry_duration_ms(record, None, 0);
                        (duration, rt.entry_segment_count(record), has_minutes, summary)
                    };
                    let preview = summary
                        .as_deref()
                        .unwrap_or_else(|| record.first_segment_preview())
                        .chars()
                        .take(100)
                        .collect::<String>();
                    json!({
                        "id": record.id(),
                        "title": record.title(),
                        "createdAtEpochSec": created_at(record),
                        "durationMs": duration,
                        "origin": projection::origin_slug(record.origin()),
                        "source": rt.record_source_label(record),
                        "mode": record.mode().as_str(),
                        "project": record.project(),
                        "runId": record.all_day_run_id(),
                        "ordinal": record.all_day_ordinal(),
                        "status": rt.record_status(record),
                        "segmentCount": count,
                        "preview": preview,
                        "archived": record.is_archived(),
                        "trashed": record.is_trashed(),
                        "hasHighlights": entry_has_highlights(rt, record.id()),
                        "isTranscribing": rt.is_record_transcribing(record),
                        "hasMinutes": has_minutes,
                        "trashedAtMs": record.retention().trashed_at_ms(),
                        "expiresAtMs": record.retention().expires_at_ms(),
                        "remainingDays": projection::trash_remaining_days(record, eff_now)
                    })
                })
                .collect();
            Ok(McpToolCallState::Completed(Ok(json!({
                "total": total,
                "offset": offset,
                "limit": limit,
                "records": rows
            }))))
        }
        "get_record" => {
            ensure_allowed_keys(
                obj,
                &[
                    "record_id",
                    "include_segments",
                    "segment_offset",
                    "segment_limit",
                ],
            )?;
            let id = required_str(obj, "record_id")?;
            let page = parse_record_segment_page(obj)?;
            let has_highlights = entry_has_highlights(rt, id);
            let result = rt.record_detail_json(id).map(|mut detail| {
                if let Some(detail_obj) = detail.as_object_mut() {
                    detail_obj.insert("hasHighlights".into(), Value::Bool(has_highlights));
                }
                paginate_record_detail(detail, page, MCP_RESPONSE_BYTE_BUDGET)
            });
            Ok(McpToolCallState::Completed(result))
        }
        "ask" => {
            ensure_allowed_keys(obj, &["question", "record_id"])?;
            let question = required_str(obj, "question")?;
            let scope = optional_scope(obj)?;
            if question.trim().is_empty() {
                return Ok(McpToolCallState::Completed(Err("请输入问题".into())));
            }
            let message_id = match rt.begin_mcp_ask(&scope, question, now) {
                Ok(id) => id,
                Err(err) => return Ok(McpToolCallState::Completed(Err(err))),
            };
            match resolve_settled_ask(rt, &message_id, &scope) {
                None => Ok(McpToolCallState::PendingAsk(message_id, scope)),
                Some(done) => Ok(McpToolCallState::Completed(done)),
            }
        }
        "list_review_items" => {
            ensure_allowed_keys(obj, &["kind", "state"])?;
            let kind_filter = match optional_str(obj, "kind")? {
                None | Some("all") => None,
                Some("task") => Some(ItemKind::Task),
                Some("memory") => Some(ItemKind::Memory),
                Some(_) => return Err(McpToolError::invalid_params("无效的 kind 参数")),
            };
            let state_filter = match optional_str(obj, "state")? {
                None | Some("all") => None,
                Some("proposed") => Some(ReviewState::Proposed),
                Some("accepted") => Some(ReviewState::Accepted),
                Some("dismissed") => Some(ReviewState::Dismissed),
                Some(_) => return Err(McpToolError::invalid_params("无效的 state 参数")),
            };
            let mut items = Vec::new();
            for item in rt.store_state().items.values() {
                if kind_filter.is_some_and(|wanted| item.kind != wanted) {
                    continue;
                }
                if state_filter.is_some_and(|wanted| item.review != wanted) {
                    continue;
                }
                let sources: Vec<Value> = item
                    .sources
                    .iter()
                    .filter_map(|s| rt.source_json(s))
                    .collect();
                if sources.is_empty() {
                    continue;
                }
                items.push(item_json(item, sources));
            }
            Ok(McpToolCallState::Completed(Ok(json!({ "items": items }))))
        }
        "device_status" => {
            ensure_allowed_keys(obj, &[])?;
            Ok(McpToolCallState::Completed(Ok(
                rt.device_status_mcp_json(now),
            )))
        }
        "poll_updates" => {
            ensure_allowed_keys(obj, &["since_generation", "since_revision"])?;
            let since_generation = optional_u64(obj, "since_generation")?;
            let since_revision = optional_u64(obj, "since_revision")?;
            let generation = rt.generation();
            let revision = rt.store_state().revision;
            let generation_reset = since_generation.is_some_and(|prev| prev > generation);
            let has_updates = generation_reset
                || match (since_generation, since_revision) {
                    (None, None) => true,
                    (g, r) => {
                        g.is_some_and(|prev| generation > prev)
                            || r.is_some_and(|prev| revision > prev)
                    }
                };
            let pending_jobs = rt.pending_mcp_jobs();
            let device = rt.device_json();
            Ok(McpToolCallState::Completed(Ok(json!({
                "generation": generation,
                "revision": revision,
                "hasUpdates": has_updates,
                "generationReset": generation_reset,
                "pendingJobs": pending_jobs,
                "askInFlight": rt.store_state().ask_session.in_flight,
                "notice": rt.notice_str(),
                "error": rt.error_str(),
                "device": {
                    "connected": device["connected"],
                    "phase": device["phase"],
                    "transferPhase": device["transferPhase"],
                    "batteryPercent": device["batteryPercent"],
                    "autoConnect": device["autoConnect"]
                }
            }))))
        }
        _ => Err(McpToolError::invalid_params("未知工具")),
    }
}

pub(in crate::mcp_surface) fn poll_ask_for(
    rt: &mut KoeRuntime,
    message_id: &str,
    scope: &SearchScope,
    elapsed_ms: u64,
    now: u64,
) -> Option<Result<Value, String>> {
    rt.poll_timers(elapsed_ms, now);
    resolve_settled_ask(rt, message_id, scope)
}

fn resolve_settled_ask(
    rt: &KoeRuntime,
    message_id: &str,
    scope: &SearchScope,
) -> Option<Result<Value, String>> {
    use koe_engine::context::AskStatus;
    let Some((index, message)) = rt.store_state().ask_session.messages.iter()
        .enumerate().find(|(_, m)| m.id == message_id) else {
        return Some(Err("问答消息已不存在".into()));
    };
    if message.status == AskStatus::Pending {
        return None;
    }
    if message.status == AskStatus::Failed {
        let reason = message.text.trim();
        return Some(Err(if reason.is_empty() { "问答处理失败，原始记录已保留" } else { reason }.into()));
    }
    let mut response = rt.ask_json();
    response["phase"] = json!("ready");
    let record_id = match scope {
        SearchScope::All => None,
        SearchScope::Record(id) => Some(id),
    };
    response["scope"] = json!(if record_id.is_some() { "record" } else { "all" });
    response["recordId"] = json!(record_id);
    response["messages"].as_array_mut()?.truncate(index + 1);
    let mut bytes = json_byte_len(&response);
    let messages = response["messages"].as_array_mut()?;
    let keep = if index >= 1 && messages[index - 1]["role"] == "user" { 2 } else { 1 };
    let mut first = 0;
    while bytes > MCP_RESPONSE_BYTE_BUDGET && first + keep < messages.len() {
        bytes = bytes.saturating_sub(json_byte_len(&messages[first]) + 1);
        first += 1;
    }
    messages.drain(..first);
    Some(if bytes <= MCP_RESPONSE_BYTE_BUDGET {
        Ok(response)
    } else {
        Err("本轮问答超过响应大小限制".into())
    })
}

fn item_json(item: &SourcedItem, sources: Vec<Value>) -> Value {
    let state = match item.review {
        ReviewState::Proposed => "proposed",
        ReviewState::Accepted => "accepted",
        ReviewState::Dismissed => "dismissed",
    };
    let kind = match item.kind {
        ItemKind::Task => "task",
        ItemKind::Memory => "memory",
    };
    json!({
        "id": item.id,
        "kind": kind,
        "text": item.text,
        "state": state,
        "completed": item.completed,
        "due": item.due,
        "sources": sources
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::AnalysisStage;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempWorkspace(PathBuf);

    impl TempWorkspace {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let path = std::env::temp_dir().join(format!(
                "koe-read-tools-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn call_get_record(runtime: &mut KoeRuntime, args: Value, now: u64) -> Value {
        match runtime.call_mcp_tool_step("get_record", &args, now).unwrap() {
            McpToolCallState::Completed(Ok(value)) => value,
            other => panic!("get_record failed: {other:?}"),
        }
    }

    #[test]
    fn get_record_bounds_highlighted_and_cited_giant_utf8_segment_metadata() {
        const NOW: u64 = 1_800_000_000;
        let ws = TempWorkspace::new();
        let mut runtime = KoeRuntime::open(&ws.0).unwrap();
        let rec_id = "giant-highlighted-cited";
        let giant_text = "中".repeat(550_000);

        runtime
            .commit(|w| {
                w.insert_record(
                    rec_id.into(),
                    "Giant Cited".into(),
                    RecordOrigin::Note,
                    0,
                    NOW,
                    0,
                )?;
                w.append_transcript(rec_id, &giant_text, 0, 1_000, "manual")?;
                w.append_transcript(rec_id, "follow-up short segment", 1_000, 2_000, "manual")?;
                let key = w.begin_analysis(rec_id, AnalysisStage::Summarizing)?;
                let minutes = parse_meeting_minutes_json(
                    r#"{"schemaVersion":2,"title":"Giant Cited","overview":"关键纪要","topics":[{"text":"核心议题","summary":"引用了超长段落","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                    &w.record(rec_id).unwrap().aggregate.spine,
                )
                .unwrap();
                w.complete_summary(&key, minutes)
            })
            .unwrap();

        let _ = runtime
            .call_mcp_tool_step(
                "annotate_segment",
                &json!({
                    "record_id": rec_id,
                    "segment_id": "S1",
                    "kind": "highlight"
                }),
                NOW + 1,
            )
            .unwrap();

        let meta_only = call_get_record(
            &mut runtime,
            json!({"record_id": rec_id, "include_segments": false}),
            NOW + 2,
        );
        let meta_bytes = serde_json::to_vec(&meta_only).unwrap().len();
        assert!(
            meta_bytes <= MCP_RESPONSE_BYTE_BUDGET,
            "include_segments=false exceeded byte budget: {meta_bytes} > {MCP_RESPONSE_BYTE_BUDGET}"
        );
        assert_eq!(meta_only["metadataTruncated"], true);
        assert_eq!(meta_only["segments"], json!([]));
        assert_eq!(meta_only["totalSegments"], 2);
        assert_eq!(meta_only["segmentsTruncated"], true);
        assert_eq!(meta_only["nextSegmentOffset"], 0);
        assert_eq!(meta_only["highlights"].as_array().unwrap().len(), 1);
        assert!(!meta_only.to_string().contains("\"quote\""));
        assert_eq!(meta_only["highlights"][0]["segmentId"], "S1");
        assert_eq!(meta_only["summary"][1]["sources"][0]["segmentId"], "S1");
        assert_eq!(
            meta_only["structuredMinutes"]["chapters"][0]["segmentId"],
            "S1"
        );
        assert_eq!(meta_only["minutesStale"], false);
        assert_eq!(
            meta_only["contentRevision"],
            runtime.store.record(rec_id).unwrap().content_revision
        );

        let page0 = call_get_record(
            &mut runtime,
            json!({"record_id": rec_id, "include_segments": true, "segment_offset": 0}),
            NOW + 3,
        );
        let page0_bytes = serde_json::to_vec(&page0).unwrap().len();
        assert!(
            page0_bytes <= MCP_RESPONSE_BYTE_BUDGET,
            "page 0 exceeded byte budget: {page0_bytes} > {MCP_RESPONSE_BYTE_BUDGET}"
        );
        assert_eq!(page0["metadataTruncated"], true);
        for source in [&page0["highlights"][0], &page0["summary"][1]["sources"][0]] {
            let quote = source["quote"].as_str().unwrap();
            assert!(quote.ends_with('…'));
            assert!(quote.len() < 1_024);
        }
        assert_eq!(page0["contentRevision"], meta_only["contentRevision"]);
        let segs0 = page0["segments"].as_array().unwrap();
        assert_eq!(segs0.len(), 1, "segment 0 must not be starved by metadata");
        assert_eq!(segs0[0]["id"], "S1");
        let seg0_text = segs0[0]["text"].as_str().unwrap();
        assert!(!seg0_text.is_empty());
        assert!(seg0_text.ends_with('…'));
        assert_eq!(page0["segmentsTruncated"], true);
        assert_eq!(page0["nextSegmentOffset"], 1);

        let page1 = call_get_record(
            &mut runtime,
            json!({"record_id": rec_id, "include_segments": true, "segment_offset": 1}),
            NOW + 4,
        );
        let page1_bytes = serde_json::to_vec(&page1).unwrap().len();
        assert!(page1_bytes <= MCP_RESPONSE_BYTE_BUDGET);
        assert_eq!(page1["metadataTruncated"], true);
        let segs1 = page1["segments"].as_array().unwrap();
        assert_eq!(segs1.len(), 1);
        assert_eq!(segs1[0]["id"], "S2");
        assert_eq!(segs1[0]["text"], "follow-up short segment");
        assert_eq!(page1["segmentsTruncated"], false);
        assert!(page1["nextSegmentOffset"].is_null());
    }

    #[test]
    fn paginate_record_detail_compacts_timeline_and_large_summary_under_budget() {
        let timeline: Vec<Value> = (0..500)
            .map(|i| {
                json!({
                    "epoch": 1,
                    "startNs": i * 20_000_000u64,
                    "sampleOffset": i * 320u64,
                    "sampleCount": 320
                })
            })
            .collect();
        let detail = json!({
            "id": "rec-dense",
            "title": "Dense Record",
            "segments": [
                {"id": "S1", "text": "hello world", "originalText": null, "isEdited": false, "startMs": 0, "endMs": 1000, "timed": true, "speaker": null}
            ],
            "captureLanes": [
                {
                    "lane": "bean",
                    "audioPath": "/tmp/bean.wav",
                    "sampleRate": 16000,
                    "durationMs": 10000,
                    "interruption": null,
                    "timeline": timeline
                }
            ],
            "summary": [
                {"title": "摘要", "text": "段".repeat(4_000), "sources": []}
            ],
            "highlights": []
        });

        let budget = 8_000;
        let meta_only = paginate_record_detail(
            detail.clone(),
            RecordSegmentPageRequest {
                include_segments: false,
                offset: 0,
                limit: None,
            },
            budget,
        );
        let meta_len = serde_json::to_vec(&meta_only).unwrap().len();
        assert!(meta_len <= budget, "meta_only exceeded budget: {meta_len}");
        assert_eq!(meta_only["metadataTruncated"], true);
        assert_eq!(meta_only["captureLanes"][0]["lane"], "bean");
        assert_eq!(meta_only["captureLanes"][0]["audioPath"], "/tmp/bean.wav");
        assert_eq!(meta_only["captureLanes"][0]["sampleRate"], 16000);
        assert_eq!(meta_only["captureLanes"][0]["durationMs"], 10000);
        assert_eq!(meta_only["captureLanes"][0]["timeline"], json!([]));
        assert!(meta_only["summary"][0]["text"].as_str().unwrap().ends_with('…'));

        let with_segments = paginate_record_detail(
            detail,
            RecordSegmentPageRequest {
                include_segments: true,
                offset: 0,
                limit: None,
            },
            budget,
        );
        let with_seg_len = serde_json::to_vec(&with_segments).unwrap().len();
        assert!(
            with_seg_len <= budget,
            "with_segments exceeded budget: {with_seg_len}"
        );
        assert_eq!(with_segments["metadataTruncated"], true);
        assert_eq!(with_segments["segments"].as_array().unwrap().len(), 1);
        assert_eq!(with_segments["segments"][0]["text"], "hello world");
        assert_eq!(with_segments["segmentsTruncated"], false);
        assert!(with_segments["nextSegmentOffset"].is_null());
    }

    #[test]
    fn metadata_only_keeps_locations_and_drops_oversized_outlines_atomically() {
        let source = json!({"recordId":"r", "segmentId":"S1", "startMs":4, "endMs":9,
            "title":"private", "quote":"secret"});
        let mut detail = json!({"segments":[], "contentRevision":7, "highlights":[source],
            "summary":[{"sources":[source]}], "structuredMinutes":{"title":"note"}});
        let page = || RecordSegmentPageRequest {
            include_segments: false,
            offset: 0,
            limit: None,
        };
        let normal = paginate_record_detail(detail.clone(), page(), 1024);
        assert_eq!(normal["metadataTruncated"], false);
        assert_eq!(normal["structuredMinutes"]["title"], "note");
        let location = json!({"recordId":"r", "segmentId":"S1", "startMs":4, "endMs":9});
        assert_eq!(normal["summary"][0]["sources"][0], location);
        assert_eq!(normal["highlights"][0], location);

        detail["structuredMinutes"]["overview"] = json!("文".repeat(1024));
        let capped = paginate_record_detail(detail, page(), 1024);
        assert_eq!(capped["metadataTruncated"], true);
        assert!(capped["structuredMinutes"].is_null());
        assert_eq!(capped["contentRevision"], 7);
        assert!(json_byte_len(&capped) <= 1024);
    }

    #[test]
    fn paginate_record_detail_sets_metadata_truncated_false_when_within_budget() {
        let detail = json!({
            "id": "rec-normal",
            "title": "Normal",
            "segments": [
                {"id": "S1", "text": "short line", "originalText": null, "isEdited": false, "startMs": 0, "endMs": 500, "timed": true, "speaker": null}
            ],
            "captureLanes": [],
            "summary": [{"title": "摘要", "text": "简短总结", "sources": []}],
            "highlights": [{"recordId": "rec-normal", "segmentId": "S1", "title": "Normal", "quote": "short line", "startMs": 0}]
        });

        let out = paginate_record_detail(
            detail,
            RecordSegmentPageRequest {
                include_segments: true,
                offset: 0,
                limit: None,
            },
            MCP_RESPONSE_BYTE_BUDGET,
        );
        assert_eq!(out["metadataTruncated"], false);
        assert_eq!(out["highlights"][0]["quote"], "short line");
        assert_eq!(out["segments"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn paginate_record_detail_does_not_starve_segments_when_metadata_exceeds_budget() {
        let giant_quote = "汉".repeat(10_000);
        let detail = json!({
            "id": "rec-starve",
            "title": "Starvation Check",
            "segments": [
                {"id": "S1", "text": "中".repeat(8_000), "originalText": null, "isEdited": false, "startMs": 0, "endMs": 1000, "timed": true, "speaker": null},
                {"id": "S2", "text": "tail", "originalText": null, "isEdited": false, "startMs": 1000, "endMs": 2000, "timed": true, "speaker": null}
            ],
            "captureLanes": [],
            "summary": [
                {
                    "title": "摘要",
                    "text": "概述",
                    "sources": [
                        {"recordId": "rec-starve", "segmentId": "S1", "title": "Starvation Check", "quote": giant_quote, "startMs": 0}
                    ]
                }
            ],
            "highlights": [
                {"recordId": "rec-starve", "segmentId": "S1", "title": "Starvation Check", "quote": giant_quote, "startMs": 0}
            ]
        });

        let budget = 8_000;
        let page0 = paginate_record_detail(
            detail,
            RecordSegmentPageRequest {
                include_segments: true,
                offset: 0,
                limit: None,
            },
            budget,
        );
        let segs = page0["segments"].as_array().unwrap();
        assert_eq!(
            segs.len(),
            1,
            "segment 0 starved: segments={segs:?}, nextSegmentOffset={}",
            page0["nextSegmentOffset"]
        );
        assert_eq!(segs[0]["id"], "S1");
        assert!(segs[0]["text"].as_str().unwrap().ends_with('…'));
        assert_eq!(page0["segmentsTruncated"], true);
        assert_eq!(page0["nextSegmentOffset"], 1);
        assert_eq!(page0["metadataTruncated"], true);
        let encoded = serde_json::to_vec(&page0).unwrap().len();
        assert!(encoded <= budget, "page0 exceeded budget: {encoded} > {budget}");
    }

    #[test]
    fn paginate_record_detail_trims_huge_highlights_sources_and_sections_under_budget() {
        let highlights: Vec<Value> = (0..400)
            .map(|i| {
                json!({
                    "recordId": "rec-many",
                    "segmentId": format!("S{}", i + 1),
                    "title": "Many",
                    "quote": format!("excerpt-{i:04}-{}", "a".repeat(80)),
                    "startMs": i as u64 * 1000
                })
            })
            .collect();
        let summary_sources: Vec<Value> = (0..400)
            .map(|i| {
                json!({
                    "recordId": "rec-many",
                    "segmentId": format!("S{}", i + 1),
                    "title": "Many",
                    "quote": format!("src-{i:04}-{}", "b".repeat(80)),
                    "startMs": i as u64 * 1000
                })
            })
            .collect();
        let summary: Vec<Value> = (0..50)
            .map(|i| {
                json!({
                    "title": format!("议题 {i}"),
                    "text": "议".repeat(200),
                    "sources": if i == 0 { summary_sources.clone() } else { vec![] }
                })
            })
            .collect();
        let detail = json!({
            "id": "rec-many",
            "title": "Many Metadata Entries",
            "segments": [
                {"id": "S1", "text": "first segment", "originalText": null, "isEdited": false, "startMs": 0, "endMs": 500, "timed": true, "speaker": null}
            ],
            "captureLanes": [],
            "summary": summary,
            "highlights": highlights
        });

        let budget = 8_000;
        let out = paginate_record_detail(
            detail,
            RecordSegmentPageRequest {
                include_segments: true,
                offset: 0,
                limit: None,
            },
            budget,
        );
        let encoded = serde_json::to_vec(&out).unwrap().len();
        assert!(encoded <= budget, "exceeded budget: {encoded} > {budget}");
        assert_eq!(out["metadataTruncated"], true);
        assert_eq!(out["segments"].as_array().unwrap().len(), 1);
        assert_eq!(out["segments"][0]["text"], "first segment");
    }

    #[test]
    fn mcp_search_enforces_date_speaker_mode_filters_and_rejects_malformed_inputs() {
        use crate::observability::env::RuntimeEnv;
        use crate::processing::credentials::IsolatedCredentials;
        use koe_engine::product::SourceRef;

        const DAY_JAN_10: u64 = 1_768_032_000; // 2026-01-10T08:00:00Z
        const DAY_FEB_15: u64 = 1_771_142_400; // 2026-02-15T08:00:00Z
        const DAY_MAR_20: u64 = 1_774_003_200; // 2026-03-20T10:40:00Z

        let ws = TempWorkspace::new();
        let env = RuntimeEnv::deterministic(DAY_MAR_20, 7, Some(0));
        let mut runtime = KoeRuntime::open_with_env(
            &ws.0,
            Box::<IsolatedCredentials>::default(),
            env,
        )
        .unwrap();

        runtime
            .commit(|w| {
                w.insert_record(
                    "rec-jan".into(),
                    "一月架构会议".into(),
                    RecordOrigin::Microphone,
                    0,
                    DAY_JAN_10,
                    10_000,
                )?;
                w.set_record_mode("rec-jan", RecordMode::Meeting)?;
                let s1 = w.append_transcript("rec-jan", "星河项目预算冻结确认", 0, 2_000, "qwen")?;
                w.set_segment_speaker(
                    &SourceRef {
                        record_id: "rec-jan".into(),
                        segment_id: s1,
                    },
                    Some("Alice"),
                )?;
                let s2 = w.append_transcript("rec-jan", "星河项目测试排期同步", 2_000, 4_000, "qwen")?;
                w.set_segment_speaker(
                    &SourceRef {
                        record_id: "rec-jan".into(),
                        segment_id: s2,
                    },
                    Some("Bob"),
                )?;

                w.insert_record(
                    "rec-feb".into(),
                    "二月随心闪记".into(),
                    RecordOrigin::Note,
                    0,
                    DAY_FEB_15,
                    10_000,
                )?;
                w.set_record_mode("rec-feb", RecordMode::QuickNote)?;
                let f1 = w.append_transcript("rec-feb", "星河项目补充想法", 0, 2_000, "qwen")?;
                w.set_segment_speaker(
                    &SourceRef {
                        record_id: "rec-feb".into(),
                        segment_id: f1,
                    },
                    Some("Alice"),
                )?;

                w.insert_record(
                    "rec-mar".into(),
                    "三月全天切片".into(),
                    RecordOrigin::Bean,
                    0,
                    DAY_MAR_20,
                    10_000,
                )?;
                w.set_record_mode("rec-mar", RecordMode::AllDay)?;
                let m1 = w.append_transcript(
                    "rec-mar",
                    "提到Alice说过星河项目需要注意风险",
                    0,
                    2_000,
                    "qwen",
                )?;
                w.set_segment_speaker(
                    &SourceRef {
                        record_id: "rec-mar".into(),
                        segment_id: m1,
                    },
                    Some("Carol"),
                )?;
                Ok(())
            })
            .unwrap();

        let call_search = |rt: &mut KoeRuntime, args: Value| -> Vec<String> {
            match rt.call_mcp_tool_step("search", &args, DAY_MAR_20).unwrap() {
                McpToolCallState::Completed(Ok(val)) => val["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| format!("{}#{}", s["recordId"].as_str().unwrap(), s["segmentId"].as_str().unwrap()))
                    .collect(),
                other => panic!("search failed: {other:?}"),
            }
        };

        assert_eq!(
            call_search(&mut runtime, json!({"query": "星河项目", "mode": "meeting"})),
            vec!["rec-jan#S1", "rec-jan#S2"]
        );
        assert_eq!(
            call_search(
                &mut runtime,
                json!({"query": "星河项目", "mode": "meeting", "speaker": "alice"})
            ),
            vec!["rec-jan#S1"]
        );
        assert_eq!(
            call_search(
                &mut runtime,
                json!({"query": "星河项目", "speaker": "Alice"})
            ),
            vec!["rec-feb#S1", "rec-jan#S1"]
        );
        assert_eq!(
            call_search(
                &mut runtime,
                json!({"query": "星河项目", "date_from": "2026-02-01", "date_to": "2026-02-28"})
            ),
            vec!["rec-feb#S1"]
        );
        assert_eq!(
            call_search(
                &mut runtime,
                json!({
                    "query": "星河项目",
                    "date_from": "2026-03-20T00:00:00Z",
                    "date_to": "2026-03-20T23:59:59Z",
                    "mode": "all_day",
                    "speaker": "Carol"
                })
            ),
            vec!["rec-mar#S1"]
        );
        assert!(call_search(
            &mut runtime,
            json!({"query": "星河项目", "record_id": "rec-jan", "mode": "quick_note"})
        )
        .is_empty());

        for bad_args in [
            json!({"query": "星河", "date_from": "not-a-date"}),
            json!({"query": "星河", "date_to": "2026-02-30"}),
            json!({"query": "星河", "date_from": "2026-03-01", "date_to": "2026-02-01"}),
            json!({"query": "星河", "date_from": "1969-12-31"}),
            json!({"query": "星河", "date_from": "   "}),
            json!({"query": "星河", "mode": "unknown_mode"}),
            json!({"query": "星河", "speaker": "   "}),
            json!({"query": "星河", "speaker": "bad\nname"}),
            json!({"query": "星河", "date_from": 12345}),
        ] {
            let err = runtime
                .call_mcp_tool_step("search", &bad_args, DAY_MAR_20)
                .unwrap_err();
            assert_eq!(
                err.code, -32602,
                "malformed filter {bad_args} must return -32602 invalid_params, got {err:?}"
            );
        }
    }
}
