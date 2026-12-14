use std::fs;
use std::path::{Component, Path, PathBuf};

use chrono::NaiveDate;
use serde_json::{json, Map, Value};

use super::blocking::{
    ensure_allowed_keys, optional_bool, optional_nullable_string, optional_str, required_str,
};
use super::confirm::DestructiveOperation;
use super::read_tools::{json_byte_len, truncate_str_to_json_budget, MCP_RESPONSE_BYTE_BUDGET};
use super::{McpToolCallState, McpToolError};
use crate::command::{DispatchMessage, HostIntent};
use crate::processing::daily_rollup;
use crate::{projection, KoeRuntime, RecordQuery};

const MAX_BATCH_RECORD_IDS: usize = 500;
const MAX_PATH_BYTES: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::mcp_surface) enum PathExpectation {
    ExistingFile,
    OutputFile,
    ExistingDir,
    InboxDir,
}

fn path_starts_with_insensitive(path: &Path, prefix: &Path) -> bool {
    let mut path_iter = path.components();
    for pref_comp in prefix.components() {
        let Some(path_comp) = path_iter.next() else {
            return false;
        };
        let equal = match (path_comp, pref_comp) {
            (Component::Normal(a), Component::Normal(b)) => {
                if cfg!(target_os = "macos") {
                    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
                } else {
                    a == b
                }
            }
            (a, b) => a == b,
        };
        if !equal {
            return false;
        }
    }
    true
}

fn is_forbidden_sensitive_path_with_home(path: &Path, home: Option<&Path>) -> bool {
    const FORBIDDEN_SYSTEM_PREFIXES: [&str; 12] = [
        "/etc",
        "/private/etc",
        "/System",
        "/usr",
        "/bin",
        "/sbin",
        "/Library",
        "/dev",
        "/proc",
        "/var/root",
        "/private/var/root",
        "/var/db",
    ];
    if FORBIDDEN_SYSTEM_PREFIXES
        .iter()
        .any(|prefix| path_starts_with_insensitive(path, Path::new(prefix)))
    {
        return true;
    }
    if path_starts_with_insensitive(path, Path::new("/private/var/db")) {
        return true;
    }
    if let Some(home_path) = home {
        const FORBIDDEN_HOME_SUBS: [&str; 6] = [
            ".private_keys",
            ".ssh",
            ".aws",
            ".gnupg",
            "Library/Keychains",
            "Archive",
        ];
        let normalized_home = normalize_macos_system_temp_prefix(home_path);
        let deepest_home = canonicalize_deepest_existing(&normalized_home);
        let mut home_bases = vec![home_path.to_path_buf(), normalized_home, deepest_home];
        if let Ok(canon_home) = fs::canonicalize(home_path) {
            home_bases.push(canon_home);
        }
        home_bases.sort();
        home_bases.dedup();
        for base in &home_bases {
            for sub in FORBIDDEN_HOME_SUBS {
                let candidate = base.join(sub);
                if path_starts_with_insensitive(path, &candidate) {
                    return true;
                }
                if let Ok(canon_sub) = fs::canonicalize(&candidate) {
                    if canon_sub.components().count() > 1
                        && path_starts_with_insensitive(path, &canon_sub)
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn normalize_macos_system_temp_prefix(path: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(rest) = path.strip_prefix("/tmp") {
            return Path::new("/private/tmp").join(rest);
        }
        if let Ok(rest) = path.strip_prefix("/var/folders") {
            return Path::new("/private/var/folders").join(rest);
        }
    }
    path.to_path_buf()
}

fn canonicalize_deepest_existing(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(std::ffi::OsStr::to_owned) else {
            break;
        };
        tail.push(name);
        if !existing.pop() {
            break;
        }
    }
    let mut resolved = fs::canonicalize(&existing).unwrap_or(existing);
    for segment in tail.into_iter().rev() {
        resolved.push(segment);
    }
    resolved
}

pub(in crate::mcp_surface) fn validate_mcp_fs_path(
    raw: &str,
    expectation: PathExpectation,
) -> Result<String, McpToolError> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    validate_mcp_fs_path_with_home(raw, expectation, home.as_deref())
}

#[cfg(test)]
pub(in crate::mcp_surface) fn validate_mcp_fs_path_for_test(
    raw: &str,
    expectation: PathExpectation,
    home: &Path,
) -> Result<String, McpToolError> {
    validate_mcp_fs_path_with_home(raw, expectation, Some(home))
}

fn validate_mcp_fs_path_with_home(
    raw: &str,
    expectation: PathExpectation,
    home: Option<&Path>,
) -> Result<String, McpToolError> {
    if raw.len() > MAX_PATH_BYTES || raw.trim().is_empty() {
        return Err(McpToolError::invalid_params("路径不能为空或超出长度限制"));
    }
    if raw.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(McpToolError::invalid_params("路径包含非法控制字符"));
    }
    let raw_path = Path::new(raw.trim());
    if !raw_path.is_absolute() {
        return Err(McpToolError::invalid_params("路径必须是绝对路径"));
    }
    if raw_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(McpToolError::invalid_params("路径不允许包含相对上级目录 (..)"));
    }
    if is_forbidden_sensitive_path_with_home(raw_path, home) {
        return Err(McpToolError::invalid_params("路径位于受保护的系统或敏感目录内"));
    }

    let normalized = normalize_macos_system_temp_prefix(raw_path);
    if is_forbidden_sensitive_path_with_home(&normalized, home) {
        return Err(McpToolError::invalid_params("路径位于受保护的系统或敏感目录内"));
    }

    let mut cur = PathBuf::new();
    for component in normalized.components() {
        cur.push(component);
        if matches!(component, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(McpToolError::invalid_params(
                        "路径包含符号链接，出于安全边界拒绝访问",
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => {
                return Err(McpToolError::invalid_params("无法安全校验路径元数据"));
            }
        }
    }

    let resolved = canonicalize_deepest_existing(&normalized);
    if is_forbidden_sensitive_path_with_home(&resolved, home) {
        return Err(McpToolError::invalid_params("路径解析后指向受保护的敏感目录"));
    }

    match expectation {
        PathExpectation::ExistingFile => {
            if let Ok(meta) = fs::symlink_metadata(&normalized) {
                if meta.file_type().is_symlink() || meta.is_dir() {
                    return Err(McpToolError::invalid_params("目标路径必须是常规文件"));
                }
            }
        }
        PathExpectation::OutputFile => {
            if let Ok(meta) = fs::symlink_metadata(&normalized) {
                if meta.file_type().is_symlink() || meta.is_dir() {
                    return Err(McpToolError::invalid_params("导出文件路径不能是目录或符号链接"));
                }
            }
        }
        PathExpectation::ExistingDir | PathExpectation::InboxDir => {
            if let Ok(meta) = fs::symlink_metadata(&normalized) {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(McpToolError::invalid_params("目标路径必须是常规目录"));
                }
            }
        }
    }

    Ok(normalized.to_string_lossy().into_owned())
}

fn required_record_ids(obj: &Map<String, Value>) -> Result<Vec<String>, McpToolError> {
    let items = obj
        .get("record_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| McpToolError::invalid_params("record_ids 必须是字符串数组"))?;
    if items.is_empty() || items.len() > MAX_BATCH_RECORD_IDS {
        return Err(McpToolError::invalid_params(format!(
            "record_ids 必须包含 1 到 {MAX_BATCH_RECORD_IDS} 条记录标识"
        )));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(McpToolError::invalid_params(
                "record_ids 中的每一项都必须是非空字符串",
            ));
        };
        out.push(text.to_owned());
    }
    Ok(out)
}

fn run_intent(rt: &mut KoeRuntime, intent: HostIntent, now: u64) -> Result<u64, String> {
    rt.run_mcp_message(DispatchMessage::Intent(intent), now)
}

fn call_batch_manage_records(
    rt: &mut KoeRuntime,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    ensure_allowed_keys(obj, &["record_ids", "action", "project"])?;
    let record_ids = required_record_ids(obj)?;
    let action = required_str(obj, "action")?;
    let has_project = obj.contains_key("project");
    if action != "set_project" && has_project && !obj["project"].is_null() {
        return Err(McpToolError::invalid_params(
            "仅 set_project 操作接受 project 参数",
        ));
    }
    let requested_count = record_ids.len();
    let intent = match action {
        "archive" => HostIntent::BatchSetRecordArchived {
            record_ids,
            archived: true,
        },
        "unarchive" => HostIntent::BatchSetRecordArchived {
            record_ids,
            archived: false,
        },
        "set_project" => HostIntent::BatchSetRecordProject {
            record_ids,
            project: optional_nullable_string(obj, "project")?,
        },
        "trash" => HostIntent::BatchTrashRecords { record_ids },
        "restore" => HostIntent::BatchRestoreRecords { record_ids },
        _ => {
            return Err(McpToolError::invalid_params(
                "无效的 batch_manage_records action",
            ));
        }
    };
    let result = run_intent(rt, intent, now).map(|generation| {
        json!({
            "ok": true,
            "action": action,
            "requestedCount": requested_count,
            "generation": generation,
            "notice": rt.notice_str(),
        })
    });
    Ok(McpToolCallState::Completed(result))
}

fn cap_single_trash_row_to_budget(mut row: Value, remaining_budget: usize) -> Option<Value> {
    let mut excess = json_byte_len(&row).saturating_sub(remaining_budget);
    if excess == 0 {
        return Some(row);
    }
    if let Some(obj) = row.as_object_mut() {
        for key in ["preview", "title", "source"] {
            if excess == 0 {
                break;
            }
            let Some(current) = obj.get(key).and_then(Value::as_str) else {
                continue;
            };
            let old_len = json_byte_len(current);
            if old_len <= 2 {
                continue;
            }
            let target = old_len.saturating_sub(excess).max(2);
            if let Some(shortened) = truncate_str_to_json_budget(current, target) {
                let new_len = json_byte_len(shortened.as_str());
                excess = excess.saturating_sub(old_len.saturating_sub(new_len));
                obj.insert(key.into(), Value::String(shortened));
            }
        }
    }
    (json_byte_len(&row) <= remaining_budget).then_some(row)
}

fn build_bounded_trash_list_response(
    row_iter: impl IntoIterator<Item = Value>,
    total_trashed: usize,
    generation: u64,
    byte_budget: usize,
) -> Value {
    let base_bytes = json_byte_len(&json!({
        "ok": true,
        "action": "list",
        "count": total_trashed,
        "total": total_trashed,
        "truncated": false,
        "records": [],
        "generation": generation,
    }));
    let mut rows = Vec::new();
    let mut used_bytes = base_bytes;
    let mut truncated = false;

    for row in row_iter {
        let sep = usize::from(!rows.is_empty());
        let row_bytes = json_byte_len(&row);
        if used_bytes.saturating_add(sep).saturating_add(row_bytes) <= byte_budget {
            used_bytes = used_bytes.saturating_add(sep).saturating_add(row_bytes);
            rows.push(row);
            continue;
        }
        truncated = true;
        if rows.is_empty() {
            let remaining = byte_budget.saturating_sub(base_bytes);
            if let Some(capped) = cap_single_trash_row_to_budget(row, remaining) {
                rows.push(capped);
            }
        }
        break;
    }

    json!({
        "ok": true,
        "action": "list",
        "count": rows.len(),
        "total": total_trashed,
        "truncated": truncated,
        "records": rows,
        "generation": generation,
    })
}

fn call_manage_trash(
    rt: &mut KoeRuntime,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    ensure_allowed_keys(obj, &["action", "record_id", "confirm_token"])?;
    let action = required_str(obj, "action")?;
    let record_id = optional_str(obj, "record_id")?;
    let confirm_token = optional_str(obj, "confirm_token")?;
    let eff_now = rt.effective_now_sec(now);

    match action {
        "list" => {
            if record_id.is_some() || confirm_token.is_some() {
                return Err(McpToolError::invalid_params(
                    "manage_trash list 不接受 record_id 或 confirm_token 参数",
                ));
            }
            let mut trashed = rt.query_headers(RecordQuery::Trashed);
            trashed.sort_by(|a, b| {
                b.retention()
                    .trashed_at_ms()
                    .cmp(&a.retention().trashed_at_ms())
                    .then_with(|| b.created_at_epoch_sec().cmp(&a.created_at_epoch_sec()))
                    .then_with(|| a.id().cmp(b.id()))
            });
            let total_trashed = trashed.len();
            let generation = rt.generation();
            let rows_iter = trashed.into_iter().map(|record| {
                let preview: String = if record.segment_count() > 0 {
                    record.first_segment_preview().chars().take(100).collect()
                } else {
                    String::new()
                };
                json!({
                    "id": record.id(),
                    "title": record.title(),
                    "createdAtEpochSec": record.created_at_epoch_sec(),
                    "durationMs": record.duration_ms(),
                    "source": rt.record_source_label(record),
                    "segmentCount": record.segment_count(),
                    "preview": preview,
                    "trashedAtMs": record.retention().trashed_at_ms(),
                    "expiresAtMs": record.retention().expires_at_ms(),
                    "remainingDays": projection::trash_remaining_days(record, eff_now),
                })
            });
            let payload = build_bounded_trash_list_response(
                rows_iter,
                total_trashed,
                generation,
                MCP_RESPONSE_BYTE_BUDGET,
            );
            Ok(McpToolCallState::Completed(Ok(payload)))
        }
        "restore" => {
            if confirm_token.is_some() {
                return Err(McpToolError::invalid_params(
                    "manage_trash restore 不接受 confirm_token 参数",
                ));
            }
            let id = record_id
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| McpToolError::invalid_params("restore 缺少 record_id"))?
                .to_owned();
            let result = run_intent(
                rt,
                HostIntent::RestoreRecord {
                    record_id: id.clone(),
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "action": "restore",
                    "recordId": id,
                    "generation": generation,
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "purge_record" => {
            let id = record_id
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| McpToolError::invalid_params("purge_record 缺少 record_id"))?
                .to_owned();
            let token = confirm_token
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    McpToolError::invalid_params(
                        "purge_record 必须提供由 prepare_destructive_action 签发的 confirm_token",
                    )
                })?;
            let result = rt
                .mcp_consume_destructive_token(
                    DestructiveOperation::PurgeRecord,
                    Some(&id),
                    None,
                    token,
                    now,
                )
            .and_then(|(purged_count, _)| {
                let generation = run_intent(
                    rt,
                    HostIntent::PurgeRecord {
                        record_id: id.clone(),
                    },
                    now,
                )?;
                Ok(json!({
                    "ok": true,
                    "action": "purge_record",
                    "recordId": id,
                    "purgedCount": purged_count,
                    "generation": generation,
                    "notice": rt.notice_str(),
                }))
            });
            Ok(McpToolCallState::Completed(result))
        }
        "empty_trash" => {
            if record_id.is_some() {
                return Err(McpToolError::invalid_params(
                    "empty_trash 不接受 record_id 参数",
                ));
            }
            let token = confirm_token
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    McpToolError::invalid_params(
                        "empty_trash 必须提供由 prepare_destructive_action 签发的 confirm_token",
                    )
                })?;
            let result = rt
                .mcp_consume_destructive_token(
                    DestructiveOperation::EmptyTrash,
                    None,
                    None,
                    token,
                    now,
                )
            .and_then(|(purged_count, _)| {
                let generation = run_intent(rt, HostIntent::EmptyTrash, now)?;
                Ok(json!({
                    "ok": true,
                    "action": "empty_trash",
                    "purgedCount": purged_count,
                    "generation": generation,
                    "notice": rt.notice_str(),
                }))
            });
            Ok(McpToolCallState::Completed(result))
        }
        _ => Err(McpToolError::invalid_params("无效的 manage_trash action")),
    }
}

impl KoeRuntime {
    fn mcp_call_daily_rollup_control(
        &mut self,
        obj: &Map<String, Value>,
        now: u64,
    ) -> Result<McpToolCallState, McpToolError> {
        ensure_allowed_keys(obj, &["action", "date", "if_stale"])?;
        let action = required_str(obj, "action")?;
        let raw_date = required_str(obj, "date")?;
        let date = daily_rollup::canonical_date(raw_date)
            .map_err(McpToolError::invalid_params)?;
        let if_stale = optional_bool(obj, "if_stale")?;

        match action {
            "get" => {
                if if_stale.is_some() {
                    return Err(McpToolError::invalid_params(
                        "daily_rollup_control get 不接受 if_stale 参数",
                    ));
                }
                let eff_now = self.effective_now_sec(now);
                let snap = self.mcp_snapshot_for_all_day_date(&date, eff_now);
                let all_day = &snap["workspaces"]["allDay"];
                Ok(McpToolCallState::Completed(Ok(json!({
                    "ok": true,
                    "action": "get",
                    "date": date,
                    "dailyReview": all_day["dailyReview"],
                    "canGenerateDailyRollup": all_day["canGenerateDailyRollup"],
                    "dailyRollupGenerating": all_day["dailyRollupGenerating"],
                    "eventCount": all_day["eventCount"],
                    "totalRecordedMs": all_day["totalRecordedMs"],
                    "reviewDecisions": all_day["reviewDecisions"],
                    "generation": self.generation(),
                }))))
            }
            "generate" => {
                let check_stale = if_stale.unwrap_or(false);
                if check_stale {
                    if self.processing.has_pending_daily_rollup(&date) {
                        return Ok(McpToolCallState::Completed(Ok(json!({
                            "ok": true,
                            "action": "generate",
                            "date": date,
                            "skipped": true,
                            "reason": "already_generating",
                            "generation": self.generation(),
                        }))));
                    }
                    let day_hydrated = match daily_rollup::collect_day_records(
                        &self.store,
                        &date,
                        |ts| self.local_date(ts),
                    ) {
                        Ok(records) => records,
                        Err(err) => return Ok(McpToolCallState::Completed(Err(err))),
                    };
                    let day_records: Vec<&koe_engine::product::ProductRecord> =
                        day_hydrated.iter().map(std::sync::Arc::as_ref).collect();
                    let model = self.store_state().provider.model.clone();
                    let Some(current_key) =
                        daily_rollup::compute_daily_rollup_key(&date, &day_records, &model)
                    else {
                        return Ok(McpToolCallState::Completed(Err(
                            "当日暂无已完成转写的切片，无法生成 AI 回顾".into(),
                        )));
                    };
                    if self
                        .processing
                        .cached_daily_rollup(&date)
                        .is_some_and(|cached| cached.request_key == current_key)
                    {
                        return Ok(McpToolCallState::Completed(Ok(json!({
                            "ok": true,
                            "action": "generate",
                            "date": date,
                            "skipped": true,
                            "reason": "already_fresh",
                            "generation": self.generation(),
                        }))));
                    }
                }
                let result = self
                    .run_mcp_message(
                        DispatchMessage::Intent(HostIntent::GenerateDailyRollup {
                            date: date.clone(),
                        }),
                        now,
                    )
                    .map(|generation| {
                    json!({
                        "ok": true,
                        "action": "generate",
                        "date": date,
                        "skipped": false,
                        "generation": generation,
                        "notice": self.notice_str(),
                    })
                });
                Ok(McpToolCallState::Completed(result))
            }
            _ => Err(McpToolError::invalid_params(
                "无效的 daily_rollup_control action",
            )),
        }
    }
}

fn call_import_export(
    rt: &mut KoeRuntime,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    ensure_allowed_keys(
        obj,
        &[
            "action",
            "path",
            "directory",
            "record_id",
            "record_ids",
            "date",
            "include_analysis",
            "include_sources",
        ],
    )?;
    let action = required_str(obj, "action")?;
    let path = optional_str(obj, "path")?;
    let directory = optional_str(obj, "directory")?;
    let record_id = optional_str(obj, "record_id")?;
    let has_record_ids = obj.get("record_ids").is_some_and(|v| !v.is_null());
    let date = optional_str(obj, "date")?;
    let include_analysis = optional_bool(obj, "include_analysis")?;
    let include_sources = optional_bool(obj, "include_sources")?;

    match action {
        "import_file" => {
            if directory.is_some()
                || record_id.is_some()
                || has_record_ids
                || date.is_some()
                || include_analysis.is_some()
                || include_sources.is_some()
            {
                return Err(McpToolError::invalid_params(
                    "import_file 仅接受 path 参数",
                ));
            }
            let raw_path =
                path.ok_or_else(|| McpToolError::invalid_params("import_file 缺少 path"))?;
            let safe_path = validate_mcp_fs_path(raw_path, PathExpectation::ExistingFile)?;
            let result = run_intent(
                rt,
                HostIntent::ImportFile {
                    path: safe_path.clone(),
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "action": "import_file",
                    "path": safe_path,
                    "recordId": rt.selection.location.record,
                    "generation": generation,
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "export_workspace_markdown" => {
            if directory.is_some() || has_record_ids {
                return Err(McpToolError::invalid_params(
                    "export_workspace_markdown 不接受 directory 或 record_ids 参数",
                ));
            }
            let raw_path = path.ok_or_else(|| {
                McpToolError::invalid_params("export_workspace_markdown 缺少 path")
            })?;
            let safe_path = validate_mcp_fs_path(raw_path, PathExpectation::OutputFile)?;
            let target_record = record_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let target_date = match date {
                Some(raw) => {
                    let parsed = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d").map_err(
                        |_| McpToolError::invalid_params("date 格式无效，应为 YYYY-MM-DD"),
                    )?;
                    Some(parsed.format("%Y-%m-%d").to_string())
                }
                None => None,
            };
            if target_record.is_some() == target_date.is_some() {
                return Err(McpToolError::invalid_params(
                    "export_workspace_markdown 必须且仅能指定 record_id 或 date 之一",
                ));
            }
            let result = run_intent(
                rt,
                HostIntent::ExportWorkspaceMarkdown {
                    record_id: target_record.clone(),
                    date: target_date.clone(),
                    path: safe_path.clone(),
                    include_analysis: include_analysis.unwrap_or(true),
                    include_sources: include_sources.unwrap_or(true),
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "action": "export_workspace_markdown",
                    "path": safe_path,
                    "recordId": target_record,
                    "date": target_date,
                    "generation": generation,
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "export_records_markdown" => {
            if path.is_some() || record_id.is_some() || date.is_some() {
                return Err(McpToolError::invalid_params(
                    "export_records_markdown 不接受 path、record_id 或 date 参数",
                ));
            }
            let raw_dir = directory.ok_or_else(|| {
                McpToolError::invalid_params("export_records_markdown 缺少 directory")
            })?;
            let safe_dir = validate_mcp_fs_path(raw_dir, PathExpectation::ExistingDir)?;
            let record_ids = required_record_ids(obj)?;
            let requested_count = record_ids.len();
            let result = run_intent(
                rt,
                HostIntent::ExportRecordsMarkdown {
                    record_ids,
                    directory: safe_dir.clone(),
                    include_analysis: include_analysis.unwrap_or(true),
                    include_sources: include_sources.unwrap_or(true),
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "action": "export_records_markdown",
                    "directory": safe_dir,
                    "requestedCount": requested_count,
                    "generation": generation,
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        _ => Err(McpToolError::invalid_params("无效的 import_export action")),
    }
}

pub(in crate::mcp_surface) fn call_record_control_tool(
    rt: &mut KoeRuntime,
    name: &str,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    match name {
        "batch_manage_records" => call_batch_manage_records(rt, obj, now),
        "manage_trash" => call_manage_trash(rt, obj, now),
        "daily_rollup_control" => rt.mcp_call_daily_rollup_control(obj, now),
        "import_export" => call_import_export(rt, obj, now),
        _ => Err(McpToolError::invalid_params("未知工具")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_trash_list_truncates_oversized_preview_within_tight_budget() {
        let row = json!({
            "id": "trash-1",
            "title": "短标题",
            "createdAtEpochSec": 1_800_000_000u64,
            "durationMs": 5_000u64,
            "source": "速记",
            "segmentCount": 1usize,
            "preview": "预".repeat(100),
            "trashedAtMs": 1_800_000_000_000u64,
            "expiresAtMs": 1_802_592_000_000u64,
            "remainingDays": 30u64,
        });
        let full_len = json_byte_len(&build_bounded_trash_list_response(
            vec![row.clone()],
            1,
            7,
            MCP_RESPONSE_BYTE_BUDGET,
        ));
        let tight_budget = full_len - 120;
        let bounded = build_bounded_trash_list_response(vec![row], 1, 7, tight_budget);
        assert!(json_byte_len(&bounded) <= tight_budget);
        assert_eq!(bounded["total"], 1);
        assert_eq!(bounded["count"], 1);
        assert_eq!(bounded["truncated"], true);
        assert_eq!(bounded["records"][0]["title"], "短标题");
        assert!(bounded["records"][0]["preview"]
            .as_str()
            .unwrap()
            .ends_with('…'));
    }
}
