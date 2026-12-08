use serde_json::{json, Map, Value};

use super::blocking::{
    ensure_allowed_keys, optional_bool, optional_nullable_string, optional_u64, required_bool,
    required_str,
};
use super::{McpToolCallState, McpToolError};
use crate::command::{AdapterEvent, DispatchMessage, HostIntent};
use crate::*;
use koe_engine::product::{
    normalize_minutes_vocabulary, ItemKind, MAX_MINUTES_VOCABULARY_TERMS,
};

pub(in crate::mcp_surface) fn call_write_tool(
    rt: &mut KoeRuntime,
    name: &str,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    match name {
        "review_item" => {
            ensure_allowed_keys(obj, &["item_id", "decision"])?;
            let item_id = required_str(obj, "item_id")?.to_string();
            let decision = required_str(obj, "decision")?.to_string();
            if !matches!(decision.as_str(), "accept" | "dismiss" | "reset") {
                return Err(McpToolError::invalid_params("无效的 decision 参数"));
            }
            let result = run_mcp_intent(
                rt,
                HostIntent::ReviewItem {
                    item_id: item_id.clone(),
                    decision: decision.clone(),
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "itemId": item_id,
                    "decision": decision,
                    "generation": generation
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "complete_task" => {
            ensure_allowed_keys(obj, &["item_id", "completed"])?;
            let item_id = required_str(obj, "item_id")?.to_string();
            let completed = required_bool(obj, "completed")?;
            let result = run_mcp_intent(
                rt,
                HostIntent::CompleteTask {
                    item_id: item_id.clone(),
                    completed,
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "itemId": item_id,
                    "completed": completed,
                    "generation": generation
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "edit_item" => {
            ensure_allowed_keys(obj, &["item_id", "text", "due"])?;
            let item_id = required_str(obj, "item_id")?.to_string();
            let text = required_str(obj, "text")?.to_string();
            let due = optional_nullable_string(obj, "due")?;
            let result = run_mcp_intent(
                rt,
                HostIntent::EditItem {
                    item_id: item_id.clone(),
                    text,
                    due,
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "itemId": item_id,
                    "generation": generation
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "create_note" => {
            ensure_allowed_keys(obj, &["title", "text"])?;
            let title = required_str(obj, "title")?.to_string();
            let text = required_str(obj, "text")?.to_string();
            let result = mcp_create_note(rt, title, &text, now);
            Ok(McpToolCallState::Completed(result))
        }
        "annotate_segment" => {
            ensure_allowed_keys(obj, &["record_id", "segment_id", "kind"])?;
            let record_id = required_str(obj, "record_id")?.to_string();
            let segment_id = required_str(obj, "segment_id")?.to_string();
            let kind = required_str(obj, "kind")?;
            if !matches!(kind, "highlight" | "task" | "memory") {
                return Err(McpToolError::invalid_params("无效的 kind 参数"));
            }
            let result = mcp_annotate_segment(rt, &record_id, &segment_id, kind, now);
            Ok(McpToolCallState::Completed(result))
        }
        "edit_transcript" => {
            ensure_allowed_keys(
                obj,
                &[
                    "record_id",
                    "action",
                    "segment_id",
                    "text",
                    "speaker",
                    "from_speaker",
                    "to_speaker",
                ],
            )?;
            let record_id = required_str(obj, "record_id")?.to_string();
            let action = required_str(obj, "action")?;
            match action {
                "edit_segment" => {
                    let segment_id = required_str(obj, "segment_id")?.to_string();
                    let text = required_str(obj, "text")?.to_string();
                    let result = run_mcp_intent(
                        rt,
                        HostIntent::EditSegmentText {
                            record_id: record_id.clone(),
                            segment_id: segment_id.clone(),
                            text,
                        },
                        now,
                    )
                    .map(|generation| {
                        json!({
                            "ok": true,
                            "action": "edit_segment",
                            "recordId": record_id,
                            "segmentId": segment_id,
                            "generation": generation
                        })
                    });
                    Ok(McpToolCallState::Completed(result))
                }
                "set_speaker" => {
                    let segment_id = required_str(obj, "segment_id")?.to_string();
                    let speaker = optional_nullable_string(obj, "speaker")?;
                    let result = run_mcp_intent(
                        rt,
                        HostIntent::SetSegmentSpeaker {
                            record_id: record_id.clone(),
                            segment_id: segment_id.clone(),
                            speaker,
                        },
                        now,
                    )
                    .map(|generation| {
                        json!({
                            "ok": true,
                            "action": "set_speaker",
                            "recordId": record_id,
                            "segmentId": segment_id,
                            "generation": generation
                        })
                    });
                    Ok(McpToolCallState::Completed(result))
                }
                "rename_speaker" => {
                    let from_speaker = required_str(obj, "from_speaker")?.to_string();
                    let to_speaker = required_str(obj, "to_speaker")?.to_string();
                    let result = mcp_rename_speaker(rt, &record_id, &from_speaker, &to_speaker, now);
                    Ok(McpToolCallState::Completed(result))
                }
                _ => Err(McpToolError::invalid_params("无效的 edit_transcript action")),
            }
        }
        "manage_record" => {
            ensure_allowed_keys(obj, &["record_id", "action", "title", "project", "if_idle"])?;
            let record_id = required_str(obj, "record_id")?.to_string();
            let action = required_str(obj, "action")?;
            let if_idle = optional_bool(obj, "if_idle")?.unwrap_or(false);
            let command = match action {
                "rename" => HostIntent::RenameRecord {
                    record_id: record_id.clone(),
                    title: required_str(obj, "title")?.to_string(),
                },
                "set_project" => HostIntent::SetRecordProject {
                    record_id: record_id.clone(),
                    project: optional_nullable_string(obj, "project")?,
                },
                "archive" => HostIntent::SetRecordArchived {
                    record_id: record_id.clone(),
                    archived: true,
                },
                "unarchive" => HostIntent::SetRecordArchived {
                    record_id: record_id.clone(),
                    archived: false,
                },
                "trash" => HostIntent::TrashRecord {
                    record_id: record_id.clone(),
                },
                "restore" => HostIntent::RestoreRecord {
                    record_id: record_id.clone(),
                },
                "transcribe" => HostIntent::Transcribe {
                    record_id: record_id.clone(),
                },
                "summarize" => HostIntent::Summarize {
                    record_id: record_id.clone(),
                },
                "purge" | "empty_trash" => {
                    return Err(McpToolError::invalid_params(
                        "永久删除操作未对 MCP 开放，请在 Koe 应用内确认执行",
                    ));
                }
                _ => return Err(McpToolError::invalid_params("无效的 manage_record action")),
            };
            if if_idle {
                if let Some(reason) = rt.manage_record_if_idle_skip_reason(&record_id, action) {
                    return Ok(McpToolCallState::Completed(Ok(json!({
                        "ok": true,
                        "skipped": true,
                        "reason": reason,
                        "recordId": record_id,
                        "action": action,
                        "generation": rt.generation()
                    }))));
                }
            }
            let result = run_mcp_intent(rt, command, now).map(|generation| {
                json!({
                    "ok": true,
                    "recordId": record_id,
                    "action": action,
                    "generation": generation
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "device_control" => {
            ensure_allowed_keys(obj, &["action", "file_id", "enabled"])?;
            let action = required_str(obj, "action")?;
            let message = match action {
                "start_recording" => DispatchMessage::Intent(HostIntent::DeviceStart),
                "stop_recording" => DispatchMessage::Intent(HostIntent::DeviceStop),
                "download_file" => {
                    let raw = optional_u64(obj, "file_id")?
                        .ok_or_else(|| McpToolError::invalid_params("缺少 file_id"))?;
                    let file_id = u32::try_from(raw)
                        .ok()
                        .filter(|&id| id > 0)
                        .ok_or_else(|| McpToolError::invalid_params("无效的 file_id"))?;
                    DispatchMessage::Intent(HostIntent::DeviceDownload { file_id })
                }
                "download_all" => DispatchMessage::Intent(HostIntent::DeviceDownloadAll),
                "disconnect" => DispatchMessage::Adapter(AdapterEvent::DeviceDisconnect),
                "release_ble" => DispatchMessage::Intent(HostIntent::DeviceRelease),
                "set_auto_connect" => DispatchMessage::Intent(HostIntent::SetBleAutoConnect {
                    enabled: required_bool(obj, "enabled")?,
                }),
                "refresh" => DispatchMessage::Intent(HostIntent::DeviceRefresh),
                _ => return Err(McpToolError::invalid_params("无效的 device_control action")),
            };
            let result = rt.run_mcp_message(message, now).map(|generation| {
                json!({
                    "ok": true,
                    "action": action,
                    "generation": generation,
                    "device": rt.device_json()
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "manage_vocabulary" => {
            ensure_allowed_keys(obj, &["action", "terms"])?;
            let action = required_str(obj, "action")?;
            match action {
                "get" => {
                    if obj.get("terms").is_some_and(|v| !v.is_null()) {
                        return Err(McpToolError::invalid_params("get 操作不接受 terms 参数"));
                    }
                    let state = rt.store_state();
                    let terms = &state.provider.minutes_vocabulary;
                    Ok(McpToolCallState::Completed(Ok(json!({
                        "ok": true,
                        "action": "get",
                        "terms": terms,
                        "count": terms.len(),
                        "maxTerms": MAX_MINUTES_VOCABULARY_TERMS,
                        "generation": rt.generation(),
                        "revision": state.revision,
                    }))))
                }
                "set" => {
                    let raw_terms = required_string_array(obj, "terms")?;
                    let normalized = normalize_minutes_vocabulary(&raw_terms)
                        .map_err(|err| McpToolError::invalid_params(err.to_string()))?;
                    let result = mcp_set_minutes_vocabulary(rt, &normalized, now);
                    Ok(McpToolCallState::Completed(result))
                }
                _ => Err(McpToolError::invalid_params("无效的 manage_vocabulary action")),
            }
        }
        _ => Err(McpToolError::invalid_params("未知工具")),
    }
}

fn run_mcp_intent(rt: &mut KoeRuntime, intent: HostIntent, now: u64) -> Result<u64, String> {
    rt.run_mcp_message(DispatchMessage::Intent(intent), now)
}

fn mcp_create_note(
    rt: &mut KoeRuntime,
    title: String,
    text: &str,
    now: u64,
) -> Result<Value, String> {
    rt.run_mcp_write(now, |rt| {
        let id = rt.create_quick_note(title, text, false, now)?;
        rt.record_detail_json(&id)
    })
    .map(|(detail, _)| detail)
}

fn mcp_annotate_segment(
    rt: &mut KoeRuntime,
    record_id: &str,
    segment_id: &str,
    kind: &str,
    now: u64,
) -> Result<Value, String> {
    let (item_id, generation) = rt.run_mcp_write(now, |rt| match kind {
        "highlight" => rt.highlight_segment(record_id, segment_id).map(|()| None),
        "task" => rt
            .accept_segment_item(ItemKind::Task, record_id, segment_id)
            .map(Some),
        "memory" => rt
            .accept_segment_item(ItemKind::Memory, record_id, segment_id)
            .map(Some),
        _ => unreachable!(),
    })?;
    Ok(match item_id {
        None => json!({
            "ok": true,
            "kind": "highlight",
            "recordId": record_id,
            "segmentId": segment_id,
            "generation": generation
        }),
        Some(item_id) => json!({
            "ok": true,
            "kind": kind,
            "itemId": item_id,
            "recordId": record_id,
            "segmentId": segment_id,
            "generation": generation
        }),
    })
}

fn mcp_rename_speaker(
    rt: &mut KoeRuntime,
    record_id: &str,
    from_speaker: &str,
    to_speaker: &str,
    now: u64,
) -> Result<Value, String> {
    let (receipt, generation) =
        rt.run_mcp_write(now, |rt| rt.rename_speaker(record_id, from_speaker, to_speaker))?;
    Ok(json!({
        "ok": true,
        "action": "rename_speaker",
        "recordId": record_id,
        "updatedSegments": receipt.updated_segments,
        "generation": generation
    }))
}

fn mcp_set_minutes_vocabulary(
    rt: &mut KoeRuntime,
    normalized: &[String],
    now: u64,
) -> Result<Value, String> {
    let (terms, generation) =
        rt.run_mcp_write(now, |rt| rt.commit(|w| w.set_minutes_vocabulary(normalized)))?;
    Ok(json!({
        "ok": true,
        "action": "set",
        "terms": terms,
        "count": terms.len(),
        "maxTerms": MAX_MINUTES_VOCABULARY_TERMS,
        "generation": generation,
        "revision": rt.store_state().revision,
    }))
}

fn required_string_array(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Vec<String>, McpToolError> {
    let items = obj
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| McpToolError::invalid_params(format!("{key} 必须是字符串数组")))?;
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(McpToolError::invalid_params(format!(
                "{key} 中的每一项都必须是字符串"
            )));
        };
        values.push(text.to_string());
    }
    Ok(values)
}
