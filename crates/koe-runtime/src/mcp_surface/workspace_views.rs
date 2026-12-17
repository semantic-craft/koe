use std::collections::BTreeMap;

use chrono::NaiveDate;
use koe_engine::product::RecordMode;
use serde_json::{json, Map, Value};

use super::blocking::{ensure_allowed_keys, optional_str, required_str};
use super::read_tools::{json_byte_len, truncate_str_to_json_budget, MCP_RESPONSE_BYTE_BUDGET};
use super::{McpToolCallState, McpToolError};
use crate::observability::flight_recorder::redact_json_value;
use crate::{KoeRuntime, RecordQuery};

pub(in crate::mcp_surface) fn redact_dji_value(mut dji: Value) -> Value {
    if let Some(volumes) = dji.get_mut("volumes").and_then(Value::as_array_mut) {
        for volume in volumes {
            if let Some(obj) = volume.as_object_mut() {
                let eligible = obj
                    .remove("cleanConfirmToken")
                    .and_then(|v| v.as_str().map(|s| !s.trim().is_empty()))
                    .unwrap_or(false);
                obj.insert("cleanEligible".into(), Value::Bool(eligible));
            }
        }
    }
    dji
}

impl KoeRuntime {
    pub(in crate::mcp_surface) fn mcp_dji_redacted_json(&self) -> Value {
        let raw = serde_json::to_value(self.device.snapshot_dtos(&self.root, &self.store, None, 0).1)
            .unwrap_or(Value::Null);
        redact_dji_value(raw)
    }

    pub(in crate::mcp_surface) fn mcp_snapshot_for_all_day_date(
        &mut self,
        date: &str,
        now: u64,
    ) -> Value {
        let prev = self
            .selection
            .selected_all_day_date
            .replace(date.to_owned());
        let snap = self.snapshot(now);
        self.selection.selected_all_day_date = prev;
        snap
    }

    fn mcp_snapshot_for_live_minutes(
        &mut self,
        record_id: Option<&str>,
        eff_now: u64,
    ) -> Result<Value, String> {
        let Some(id) = record_id else {
            return Ok(self.snapshot(eff_now));
        };
        let current = self.snapshot(eff_now);
        let live_minutes = &current["workspaces"]["liveMinutes"];
        if live_minutes["selectedRecordId"].as_str() == Some(id) {
            return Ok(current);
        }
        match self.record_header(id) {
            Some(h) if h.is_live() && h.mode() == RecordMode::Meeting => {
                if live_minutes["isActive"].as_bool() == Some(true) {
                    return Err(
                        "当前正在进行实时纪要采集，无法切换 live_minutes 视图到其他会议，请改用 get_record 读取指定记录"
                            .into(),
                    );
                }
                let prev = self
                    .selection
                    .selected_live_minutes_record
                    .replace(id.to_owned());
                let snap = self.snapshot(eff_now);
                self.selection.selected_live_minutes_record = prev;
                if snap["workspaces"]["liveMinutes"]["selectedRecordId"].as_str() != Some(id) {
                    return Err(
                        "当前正在进行实时纪要采集，无法切换 live_minutes 视图到其他会议，请改用 get_record 读取指定记录"
                            .into(),
                    );
                }
                Ok(snap)
            }
            Some(h) if h.is_live() => Err("该记录不是实时纪要会议".into()),
            _ => Err("记录不存在".into()),
        }
    }
}

fn validate_iso_date(raw: &str) -> Result<String, McpToolError> {
    let trimmed = raw.trim();
    NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        .map(|d| d.format("%Y-%m-%d").to_string())
        .map_err(|_| McpToolError::invalid_params("date 格式无效，应为 YYYY-MM-DD"))
}

impl KoeRuntime {
    fn mcp_build_projects_view(&self) -> Value {
        #[derive(Default)]
        struct ProjectStats {
            total: usize,
            quick_note: usize,
            all_day: usize,
            meeting: usize,
            archived: usize,
        }

        let live = self.query_headers(RecordQuery::Live);
        let mut inbox_count = 0usize;
        let mut by_project: BTreeMap<String, ProjectStats> = BTreeMap::new();
        for header in &live {
            match header.project().filter(|p| !p.trim().is_empty()) {
                None => inbox_count += 1,
                Some(project) => {
                    let stats = by_project.entry(project.to_owned()).or_default();
                    stats.total += 1;
                    match header.mode() {
                        RecordMode::QuickNote => stats.quick_note += 1,
                        RecordMode::AllDay => stats.all_day += 1,
                        RecordMode::Meeting => stats.meeting += 1,
                    }
                    if header.is_archived() {
                        stats.archived += 1;
                    }
                }
            }
        }
        let projects: Vec<Value> = by_project
            .into_iter()
            .map(|(name, stats)| {
                json!({
                    "name": name,
                    "totalCount": stats.total,
                    "quickNoteCount": stats.quick_note,
                    "allDayCount": stats.all_day,
                    "meetingCount": stats.meeting,
                    "archivedCount": stats.archived,
                })
            })
            .collect();
        json!({
            "view": "projects",
            "generation": self.generation(),
            "revision": self.store_state().revision,
            "inboxCount": inbox_count,
            "totalLiveRecords": live.len(),
            "projects": projects,
            "truncated": false,
        })
    }
}

fn shed_value_bytes(value: &mut Value, excess: &mut usize) -> bool {
    if *excess == 0 {
        return false;
    }
    match value {
        Value::String(s) => {
            let old_len = json_byte_len(s.as_str());
            if old_len <= 128 {
                return false;
            }
            let target = old_len.saturating_sub(*excess).max(128);
            if let Some(shortened) = truncate_str_to_json_budget(s, target) {
                let new_len = json_byte_len(shortened.as_str());
                *excess = excess.saturating_sub(old_len.saturating_sub(new_len));
                *s = shortened;
                return true;
            }
            false
        }
        Value::Array(arr) => {
            let mut changed = false;
            for item in arr.iter_mut().rev() {
                if *excess == 0 {
                    break;
                }
                changed |= shed_value_bytes(item, excess);
            }
            while *excess > 0 && !arr.is_empty() {
                if let Some(removed) = arr.pop() {
                    let saved =
                        json_byte_len(&removed).saturating_add(usize::from(!arr.is_empty()));
                    *excess = excess.saturating_sub(saved);
                    changed = true;
                }
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = false;
            for key in [
                "segments",
                "cards",
                "spans",
                "pastMeetings",
                "records",
                "messages",
                "sources",
                "highlights",
                "timeline",
                "files",
            ] {
                if *excess == 0 {
                    break;
                }
                if let Some(child) = map.get_mut(key) {
                    changed |= shed_value_bytes(child, excess);
                }
            }
            if *excess > 0 {
                let keys: Vec<String> = map
                    .keys()
                    .filter(|k| {
                        !matches!(
                            k.as_str(),
                            "view" | "generation" | "revision" | "truncated"
                        )
                    })
                    .cloned()
                    .collect();
                for key in keys {
                    if *excess == 0 {
                        break;
                    }
                    if let Some(child) = map.get_mut(&key) {
                        changed |= shed_value_bytes(child, excess);
                    }
                }
            }
            changed
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

fn bound_view_response(mut payload: Value, budget: usize) -> Value {
    if json_byte_len(&payload) <= budget {
        return payload;
    }
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("truncated".into(), Value::Bool(true));
    }
    let mut excess = json_byte_len(&payload).saturating_sub(budget);
    for _ in 0..4 {
        if excess == 0 {
            break;
        }
        if !shed_value_bytes(&mut payload, &mut excess) {
            break;
        }
        excess = json_byte_len(&payload).saturating_sub(budget);
    }
    payload
}

impl KoeRuntime {
    pub(in crate::mcp_surface) fn mcp_call_get_workspace_view(
        &mut self,
        obj: &Map<String, Value>,
        now: u64,
    ) -> Result<McpToolCallState, McpToolError> {
        ensure_allowed_keys(obj, &["view", "date", "record_id"])?;
        let view = required_str(obj, "view")?;
        let date = optional_str(obj, "date")?;
        let record_id = optional_str(obj, "record_id")?;

        let eff_now = self.effective_now_sec(now);
        let result: Result<Value, String> = match view {
            "overview" => {
                if date.is_some() || record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "overview 视图不接受 date 或 record_id 参数",
                    ));
                }
                let snap = self.snapshot(eff_now);
                Ok(json!({
                    "view": "overview",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "section": snap["section"],
                    "canGoBack": snap["canGoBack"],
                    "selectedRecordId": snap["selectedRecordId"],
                    "focusSegmentId": snap["focusSegmentId"],
                    "platform": snap["platform"],
                    "lifecycle": snap["lifecycle"],
                    "picker": snap["workspaces"]["picker"],
                    "activeCapture": snap["activeCapture"],
                    "recordWindow": snap["recordWindow"],
                    "recordSearch": snap["recordSearch"],
                    "reviewCounts": snap["reviewCounts"],
                    "undoTrash": snap["undoTrash"],
                    "error": snap["error"],
                    "notice": snap["notice"],
                    "truncated": false,
                }))
            }
            "quick_note" => {
                if date.is_some() {
                    return Err(McpToolError::invalid_params(
                        "quick_note 视图不接受 date 参数",
                    ));
                }
                let snap = if let Some(id) = record_id {
                    let header = self
                        .record_header(id)
                        .filter(|h| h.is_live())
                        .ok_or_else(|| "记录不存在".to_owned());
                    match header {
                        Ok(_) => {
                            let prev = self
                                .selection
                                .selected_quick_note_record
                                .replace(id.to_owned());
                            let snap = self.snapshot(eff_now);
                            self.selection.selected_quick_note_record = prev;
                            snap
                        }
                        Err(err) => return Ok(McpToolCallState::Completed(Err(err))),
                    }
                } else {
                    self.snapshot(eff_now)
                };
                Ok(json!({
                    "view": "quick_note",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "quickNote": snap["workspaces"]["quickNote"],
                    "truncated": false,
                }))
            }
            "all_day" => {
                if record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "all_day 视图不接受 record_id 参数",
                    ));
                }
                let snap = match date {
                    Some(raw) => {
                        let canon = validate_iso_date(raw)?;
                        self.mcp_snapshot_for_all_day_date(&canon, eff_now)
                    }
                    None => self.snapshot(eff_now),
                };
                Ok(json!({
                    "view": "all_day",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "allDay": snap["workspaces"]["allDay"],
                    "truncated": false,
                }))
            }
            "live_minutes" => {
                if date.is_some() {
                    return Err(McpToolError::invalid_params(
                        "live_minutes 视图不接受 date 参数",
                    ));
                }
                self.mcp_snapshot_for_live_minutes(record_id, eff_now)
                    .map(|snap| {
                        json!({
                            "view": "live_minutes",
                            "generation": self.generation(),
                            "revision": self.store_state().revision,
                            "liveMinutes": snap["workspaces"]["liveMinutes"],
                            "liveCaption": snap["liveCaption"],
                            "truncated": false,
                        })
                    })
            }
            "capture" => {
                if date.is_some() || record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "capture 视图不接受 date 或 record_id 参数",
                    ));
                }
                let snap = self.snapshot(eff_now);
                Ok(json!({
                    "view": "capture",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "activeCapture": snap["activeCapture"],
                    "microphone": snap["microphone"],
                    "capture": snap["capture"],
                    "liveCaption": snap["liveCaption"],
                    "device": snap["device"],
                    "dji": redact_dji_value(snap["dji"].clone()),
                    "truncated": false,
                }))
            }
            "playback" => {
                if date.is_some() {
                    return Err(McpToolError::invalid_params(
                        "playback 视图不接受 date 参数",
                    ));
                }
                let snap = self.snapshot(eff_now);
                let requested = if let Some(id) = record_id {
                    match self.record_detail_json(id) {
                        Ok(detail) => Some(json!({
                            "recordId": detail["id"],
                            "title": detail["title"],
                            "durationMs": detail["durationMs"],
                            "audioPath": detail["audioPath"],
                            "captureLanes": detail["captureLanes"],
                        })),
                        Err(err) => return Ok(McpToolCallState::Completed(Err(err))),
                    }
                } else {
                    None
                };
                let mut body = json!({
                    "view": "playback",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "playback": snap["playback"],
                    "truncated": false,
                });
                if let (Some(obj), Some(rec)) = (body.as_object_mut(), requested) {
                    obj.insert("record".into(), rec);
                }
                Ok(body)
            }
            "settings" => {
                if date.is_some() || record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "settings 视图不接受 date 或 record_id 参数",
                    ));
                }
                let snap = self.snapshot(eff_now);
                let provider = redact_json_value(&snap["provider"]);
                Ok(json!({
                    "view": "settings",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "provider": provider,
                    "credentials": {
                        "qwen": snap["provider"]["credentialState"],
                        "deepseek": snap["provider"]["deepseekCredentialState"],
                        "doubao": snap["provider"]["doubaoCredentialState"],
                        "isolated": snap["provider"]["isolated"],
                    },
                    "speech": snap["speech"],
                    "retention": {
                        "localAudioRetentionDays": snap["inboxSync"]["localAudioRetentionDays"],
                    },
                    "inboxSync": snap["inboxSync"],
                    "dji": redact_dji_value(snap["dji"].clone()),
                    "appUpdate": snap["appUpdate"],
                    "audioStorage": snap["capture"]["audioStorage"],
                    "platform": snap["platform"],
                    "minutesVocabularyCount": self.store_state().provider.minutes_vocabulary.len(),
                    "truncated": false,
                }))
            }
            "trash" => {
                if date.is_some() || record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "trash 视图不接受 date 或 record_id 参数",
                    ));
                }
                let snap = self.snapshot(eff_now);
                let count = snap["trashRecords"].as_array().map_or(0, Vec::len);
                Ok(json!({
                    "view": "trash",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "count": count,
                    "records": snap["trashRecords"],
                    "undoTrash": snap["undoTrash"],
                    "truncated": false,
                }))
            }
            "ask_history" => {
                if date.is_some() || record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "ask_history 视图不接受 date 或 record_id 参数",
                    ));
                }
                let snap = self.snapshot(eff_now);
                Ok(json!({
                    "view": "ask_history",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "ask": snap["ask"],
                    "truncated": false,
                }))
            }
            "projects" => {
                if date.is_some() || record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "projects 视图不接受 date 或 record_id 参数",
                    ));
                }
                Ok(self.mcp_build_projects_view())
            }
            "doctor" => {
                if date.is_some() || record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "doctor 视图不接受 date 或 record_id 参数",
                    ));
                }
                let doctor = redact_json_value(&self.doctor_snapshot_readonly());
                Ok(json!({
                    "view": "doctor",
                    "generation": self.generation(),
                    "revision": self.store_state().revision,
                    "doctor": doctor,
                    "truncated": false,
                }))
            }
            _ => {
                return Err(McpToolError::invalid_params(
                    "无效的 view 参数，应为 overview、quick_note、all_day、live_minutes、capture、playback、settings、trash、ask_history、projects 或 doctor",
                ));
            }
        };

        Ok(McpToolCallState::Completed(
            result.map(|payload| bound_view_response(payload, MCP_RESPONSE_BYTE_BUDGET)),
        ))
    }
}
