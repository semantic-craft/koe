use chrono::NaiveDate;
use serde_json::{json, Map, Value};

use super::blocking::{
    ensure_allowed_keys, optional_bool, optional_nullable_string, optional_str, optional_u64,
    required_bool, required_str,
};
use super::confirm::DestructiveOperation;
use super::control_records::{validate_mcp_fs_path, PathExpectation};
use super::{McpToolCallState, McpToolError};
use crate::command::{CaptureAction, CaptureMode, DispatchMessage, DjiActionKind, HostIntent, Page};
use crate::KoeRuntime;

fn run_intent(rt: &mut KoeRuntime, intent: HostIntent, now: u64) -> Result<u64, String> {
    rt.run_mcp_message(DispatchMessage::Intent(intent), now)
}

fn page_slug(page: Page) -> &'static str {
    match page {
        Page::Today => "today",
        Page::Notes => "notes",
        Page::AllDay => "all_day",
        Page::Capture => "capture",
        Page::Records => "records",
        Page::Detail => "detail",
        Page::Tasks => "tasks",
        Page::Memory => "memory",
        Page::Ask => "ask",
        Page::LiveMinutes => "live_minutes",
        Page::Trash => "trash",
        Page::Settings => "settings",
    }
}

fn reject_non_null_keys(obj: &Map<String, Value>, disallowed: &[&str]) -> Result<(), McpToolError> {
    for &key in disallowed {
        if obj.get(key).is_some_and(|v| !v.is_null()) {
            return Err(McpToolError::invalid_params(format!(
                "当前操作不接受 {key} 参数"
            )));
        }
    }
    Ok(())
}

fn call_capture_control(
    rt: &mut KoeRuntime,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    ensure_allowed_keys(
        obj,
        &[
            "action",
            "mode",
            "stay_on_page",
            "source",
            "enabled",
            "record_id",
            "input_id",
        ],
    )?;
    let action = required_str(obj, "action")?;
    let intent = match action {
        "start_mode" => {
            reject_non_null_keys(obj, &["enabled", "record_id"])?;
            let mode_raw = required_str(obj, "mode")?;
            let mode = match mode_raw {
                "quick_note" => CaptureMode::QuickNote,
                "all_day" => CaptureMode::AllDay,
                "live_minutes" => CaptureMode::Meeting,
                _ => {
                    return Err(McpToolError::invalid_params(
                        "无效的 mode，应为 quick_note、all_day 或 live_minutes",
                    ));
                }
            };
            let stay_on_page = optional_bool(obj, "stay_on_page")?.unwrap_or(true);
            let source = optional_str(obj, "source")?;
            let input_id = optional_str(obj, "input_id")?;
            if source.is_some() || input_id.is_some() {
                if mode != CaptureMode::AllDay {
                    return Err(McpToolError::invalid_params(
                        "仅 all_day 模式支持在 start_mode 中传 source/input_id",
                    ));
                }
                let src = source
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| McpToolError::invalid_params("传 input_id 时必须提供 source"))?;
                HostIntent::StartAllDay {
                    source: src.to_owned(),
                    input_id: input_id.map(str::to_owned),
                }
            } else {
                HostIntent::StartCaptureMode { mode, stay_on_page }
            }
        }
        "start_system_meeting" => {
            reject_non_null_keys(
                obj,
                &["mode", "stay_on_page", "source", "enabled", "record_id", "input_id"],
            )?;
            HostIntent::StartSystemAudioMeeting
        }
        "pause" | "resume" | "end" | "cancel" | "retry_save" | "retry_stop" => {
            reject_non_null_keys(
                obj,
                &["mode", "stay_on_page", "source", "enabled", "record_id", "input_id"],
            )?;
            let capture_action = match action {
                "pause" => CaptureAction::Pause,
                "resume" => CaptureAction::Resume,
                "end" => CaptureAction::End,
                "cancel" => CaptureAction::Cancel,
                "retry_save" => CaptureAction::RetrySave,
                "retry_stop" => CaptureAction::RetryStop,
                _ => return Err(McpToolError::invalid_params("无效的 capture_control action")),
            };
            HostIntent::CaptureAction {
                action: capture_action,
                clock_ns: None,
            }
        }
        "mark_highlight" => {
            reject_non_null_keys(
                obj,
                &["mode", "stay_on_page", "source", "enabled", "record_id", "input_id"],
            )?;
            HostIntent::MarkActiveCapture
        }
        "promote_to_meeting" => {
            reject_non_null_keys(
                obj,
                &["mode", "stay_on_page", "source", "enabled", "input_id"],
            )?;
            let record_id = required_str(obj, "record_id")?.trim();
            if record_id.is_empty() {
                return Err(McpToolError::invalid_params("record_id 不能为空"));
            }
            HostIntent::PromoteRecordToMeeting {
                record_id: record_id.to_owned(),
            }
        }
        "select_source" => {
            reject_non_null_keys(
                obj,
                &["mode", "stay_on_page", "enabled", "record_id", "input_id"],
            )?;
            let source = required_str(obj, "source")?.trim();
            if source.is_empty() {
                return Err(McpToolError::invalid_params("source 不能为空"));
            }
            HostIntent::SelectCaptureSource {
                source: source.to_owned(),
            }
        }
        "set_system_audio" => {
            reject_non_null_keys(
                obj,
                &["mode", "stay_on_page", "source", "record_id", "input_id"],
            )?;
            HostIntent::SetCaptureSystemAudio {
                enabled: required_bool(obj, "enabled")?,
            }
        }
        _ => return Err(McpToolError::invalid_params("无效的 capture_control action")),
    };

    let result = run_intent(rt, intent, now).map(|generation| {
        let snap = rt.snapshot(now);
        json!({
            "ok": true,
            "action": action,
            "generation": generation,
            "activeCapture": snap["activeCapture"],
            "capture": snap["capture"],
            "notice": rt.notice_str(),
        })
    });
    Ok(McpToolCallState::Completed(result))
}

fn call_playback_control(
    rt: &mut KoeRuntime,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    ensure_allowed_keys(obj, &["action", "position_ms", "lane"])?;
    let action = required_str(obj, "action")?;
    let intent = match action {
        "play" => {
            reject_non_null_keys(obj, &["position_ms", "lane"])?;
            HostIntent::Playback { is_playing: true }
        }
        "pause" => {
            reject_non_null_keys(obj, &["position_ms", "lane"])?;
            HostIntent::Playback { is_playing: false }
        }
        "seek" => {
            reject_non_null_keys(obj, &["lane"])?;
            let position_ms = optional_u64(obj, "position_ms")?
                .ok_or_else(|| McpToolError::invalid_params("seek 缺少 position_ms"))?;
            HostIntent::Seek { position_ms }
        }
        "select_lane" => {
            reject_non_null_keys(obj, &["position_ms"])?;
            let lane_raw = required_str(obj, "lane")?;
            if !matches!(
                lane_raw,
                "microphone"
                    | "system"
                    | "mix"
                    | "original"
                    | "dji_backup"
                    | "dji_backup_tx1"
                    | "dji_backup_tx2"
                    | "dji_tx1"
                    | "dji_tx2"
            ) {
                return Err(McpToolError::invalid_params(
                    "无效的 lane，应为 microphone、system、mix 或对应音频轨标识",
                ));
            }
            let resolved_lane = if lane_raw == "mix" {
                let pb = serde_json::to_value(rt.playback_dto()).unwrap_or(Value::Null);
                let has_mix = pb["lanes"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|l| l["id"] == "mix"));
                if has_mix {
                    "mix".to_owned()
                } else {
                    "original".to_owned()
                }
            } else {
                lane_raw.to_owned()
            };
            HostIntent::SelectPlaybackLane {
                lane: resolved_lane,
            }
        }
        _ => return Err(McpToolError::invalid_params("无效的 playback_control action")),
    };

    let result = run_intent(rt, intent, now).map(|generation| {
        json!({
            "ok": true,
            "action": action,
            "generation": generation,
            "playback": rt.playback_dto(),
        })
    });
    Ok(McpToolCallState::Completed(result))
}

fn call_configure_settings(
    rt: &mut KoeRuntime,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    let domain = required_str(obj, "domain")?;
    match domain {
        "speech" => {
            ensure_allowed_keys(obj, &["domain", "speech_action", "engine", "model_id"])?;
            let speech_action = optional_str(obj, "speech_action")?.unwrap_or("configure");
            let intent = match speech_action {
                "configure" => {
                    let engine = required_str(obj, "engine")?.trim();
                    if engine.is_empty() {
                        return Err(McpToolError::invalid_params("engine 不能为空"));
                    }
                    HostIntent::ConfigureSpeech {
                        engine: engine.to_owned(),
                        model_id: optional_nullable_string(obj, "model_id")?,
                    }
                }
                "prepare_model" => {
                    reject_non_null_keys(obj, &["engine"])?;
                    let model_id = required_str(obj, "model_id")?.trim();
                    if model_id.is_empty() {
                        return Err(McpToolError::invalid_params("model_id 不能为空"));
                    }
                    HostIntent::PrepareSpeechModel {
                        model_id: model_id.to_owned(),
                    }
                }
                "cancel_model" => {
                    reject_non_null_keys(obj, &["engine", "model_id"])?;
                    HostIntent::CancelSpeechModel
                }
                _ => {
                    return Err(McpToolError::invalid_params(
                        "无效的 speech_action，应为 configure、prepare_model 或 cancel_model",
                    ));
                }
            };
            let result = run_intent(rt, intent, now).map(|generation| {
                json!({
                    "ok": true,
                    "domain": "speech",
                    "speechAction": speech_action,
                    "generation": generation,
                    "speech": rt.speech_dto(),
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "provider" => {
            ensure_allowed_keys(
                obj,
                &[
                    "domain",
                    "asr_provider",
                    "asr_model",
                    "llm_provider",
                    "model",
                    "enable_thinking",
                    "qwen_workspace_id",
                    "asr_endpoint",
                    "chat_endpoint",
                ],
            )?;
            let asr_provider = optional_str(obj, "asr_provider")?.map(str::to_owned);
            let asr_model = optional_str(obj, "asr_model")?.map(str::to_owned);
            let llm_provider = optional_str(obj, "llm_provider")?.map(str::to_owned);
            let explicit_model = optional_str(obj, "model")?.map(str::to_owned);
            let enable_thinking = optional_bool(obj, "enable_thinking")?;
            let qwen_workspace_id = optional_str(obj, "qwen_workspace_id")?.map(str::to_owned);
            let asr_endpoint = optional_str(obj, "asr_endpoint")?.map(str::to_owned);
            let chat_endpoint = optional_str(obj, "chat_endpoint")?.map(str::to_owned);
            if asr_provider.is_none()
                && asr_model.is_none()
                && llm_provider.is_none()
                && explicit_model.is_none()
                && enable_thinking.is_none()
                && qwen_workspace_id.is_none()
                && asr_endpoint.is_none()
                && chat_endpoint.is_none()
            {
                return Err(McpToolError::invalid_params(
                    "provider 配置至少需要提供一个非密钥字段",
                ));
            }
            let model = explicit_model.unwrap_or_else(|| rt.store_state().provider.model.clone());
            let intent = HostIntent::ConfigureProvider {
                api_key: None,
                deepseek_api_key: None,
                doubao_api_key: None,
                clear_doubao_api_key: false,
                asr_provider,
                asr_model,
                llm_provider,
                model,
                enable_thinking,
                qwen_workspace_id,
                asr_endpoint,
                chat_endpoint,
                minutes_vocabulary: None,
            };
            let result = run_intent(rt, intent, now).map(|generation| {
                json!({
                    "ok": true,
                    "domain": "provider",
                    "generation": generation,
                    "provider": rt.provider_json(),
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "audio_policy" => {
            ensure_allowed_keys(obj, &["domain", "policy"])?;
            let policy = required_str(obj, "policy")?;
            if !matches!(policy, "local_only" | "cloud_allowed") {
                return Err(McpToolError::invalid_params(
                    "无效的 policy，应为 local_only 或 cloud_allowed",
                ));
            }
            let result = run_intent(
                rt,
                HostIntent::SetMeetingAudioPolicy {
                    policy: policy.to_owned(),
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "domain": "audio_policy",
                    "policy": policy,
                    "generation": generation,
                    "provider": rt.provider_json(),
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "retention" => {
            ensure_allowed_keys(obj, &["domain", "days"])?;
            let raw_days = optional_u64(obj, "days")?
                .ok_or_else(|| McpToolError::invalid_params("retention 缺少 days 参数"))?;
            let days = u32::try_from(raw_days)
                .map_err(|_| McpToolError::invalid_params("days 超出范围"))?;
            let result = run_intent(rt, HostIntent::SetLocalAudioRetentionDays { days }, now).map(
                |generation| {
                    json!({
                        "ok": true,
                        "domain": "retention",
                        "days": days,
                        "effectiveDays": rt.effective_audio_retention_days(),
                        "generation": generation,
                        "notice": rt.notice_str(),
                    })
                },
            );
            Ok(McpToolCallState::Completed(result))
        }
        "inbox_sync" => {
            ensure_allowed_keys(obj, &["domain", "inbox_action", "enabled", "inbox_dir"])?;
            let inbox_action = optional_str(obj, "inbox_action")?.unwrap_or("configure");
            let intent = match inbox_action {
                "configure" => {
                    let enabled = required_bool(obj, "enabled")?;
                    let raw_dir = optional_nullable_string(obj, "inbox_dir")?;
                    let inbox_dir = match raw_dir {
                        Some(dir) => {
                            if dir.chars().any(|c| c == '\0' || c.is_control()) {
                                return Err(McpToolError::invalid_params(
                                    "inbox_dir 包含非法控制字符",
                                ));
                            }
                            if dir.trim().is_empty() {
                                Some(dir)
                            } else {
                                Some(validate_mcp_fs_path(&dir, PathExpectation::InboxDir)?)
                            }
                        }
                        None => None,
                    };
                    HostIntent::ConfigureInboxSync { enabled, inbox_dir }
                }
                "poll" => {
                    reject_non_null_keys(obj, &["enabled", "inbox_dir"])?;
                    HostIntent::PollInboxSync
                }
                _ => {
                    return Err(McpToolError::invalid_params(
                        "无效的 inbox_action，应为 configure 或 poll",
                    ));
                }
            };
            let result = run_intent(rt, intent, now).map(|generation| {
                json!({
                    "ok": true,
                    "domain": "inbox_sync",
                    "inboxAction": inbox_action,
                    "generation": generation,
                    "inboxSync": rt.inbox_sync_dto(now),
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "dji" => {
            ensure_allowed_keys(
                obj,
                &[
                    "domain",
                    "auto_stereo_on_dual_tx",
                    "auto_import",
                    "tx_quick_note_sync",
                    "primary_tx_slot",
                    "tx_slot",
                    "tx_float32",
                    "mic_led_off",
                    "noise_cancellation",
                    "tx_auto_record_mode",
                    "tx_low_battery_auto_record",
                    "rx_channel_mode",
                    "rx_safety_track",
                ],
            )?;
            let auto_stereo_on_dual_tx = optional_bool(obj, "auto_stereo_on_dual_tx")?;
            let auto_import = optional_bool(obj, "auto_import")?;
            let tx_quick_note_sync = optional_bool(obj, "tx_quick_note_sync")?;
            let primary_tx_slot = match optional_u64(obj, "primary_tx_slot")? {
                None => None,
                Some(raw) => Some(
                    u8::try_from(raw)
                        .map_err(|_| McpToolError::invalid_params("primary_tx_slot 超出范围"))?,
                ),
            };
            let tx_slot = match optional_u64(obj, "tx_slot")? {
                None => None,
                Some(raw) => Some(
                    usize::try_from(raw)
                        .map_err(|_| McpToolError::invalid_params("tx_slot 超出范围"))?,
                ),
            };
            let tx_float32 = optional_bool(obj, "tx_float32")?;
            let mic_led_off = optional_bool(obj, "mic_led_off")?;
            let noise_cancellation = optional_str(obj, "noise_cancellation")?.map(str::to_owned);
            let tx_auto_record_mode = optional_str(obj, "tx_auto_record_mode")?.map(str::to_owned);
            let tx_low_battery_auto_record = optional_bool(obj, "tx_low_battery_auto_record")?;
            let rx_channel_mode = optional_str(obj, "rx_channel_mode")?.map(str::to_owned);
            let rx_safety_track = optional_bool(obj, "rx_safety_track")?;
            if auto_stereo_on_dual_tx.is_none()
                && auto_import.is_none()
                && tx_quick_note_sync.is_none()
                && primary_tx_slot.is_none()
                && tx_slot.is_none()
                && tx_float32.is_none()
                && mic_led_off.is_none()
                && noise_cancellation.is_none()
                && tx_auto_record_mode.is_none()
                && tx_low_battery_auto_record.is_none()
                && rx_channel_mode.is_none()
                && rx_safety_track.is_none()
            {
                return Err(McpToolError::invalid_params(
                    "dji 配置至少需要提供一项设置字段",
                ));
            }
            let result = run_intent(
                rt,
                HostIntent::ConfigureDji {
                    auto_stereo_on_dual_tx,
                    auto_import,
                    tx_quick_note_sync,
                    primary_tx_slot,
                    tx_slot,
                    tx_float32,
                    mic_led_off,
                    noise_cancellation,
                    tx_auto_record_mode,
                    tx_low_battery_auto_record,
                    rx_channel_mode,
                    rx_safety_track,
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "domain": "dji",
                    "generation": generation,
                    "dji": rt.mcp_dji_redacted_json(),
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        _ => Err(McpToolError::invalid_params(
            "无效的 domain，应为 speech、provider、audio_policy、retention、inbox_sync 或 dji",
        )),
    }
}

fn call_dji_control(
    rt: &mut KoeRuntime,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    ensure_allowed_keys(
        obj,
        &[
            "action",
            "slot",
            "active",
            "volume_id",
            "expected_count",
            "confirm_token",
        ],
    )?;
    let action = required_str(obj, "action")?;
    match action {
        "set_tx_internal_recording" => {
            reject_non_null_keys(obj, &["volume_id", "expected_count", "confirm_token"])?;
            let raw_slot = optional_u64(obj, "slot")?
                .ok_or_else(|| McpToolError::invalid_params("缺少 slot 参数"))?;
            let slot = usize::try_from(raw_slot)
                .map_err(|_| McpToolError::invalid_params("slot 超出范围"))?;
            let active = required_bool(obj, "active")?;
            let result = run_intent(
                rt,
                HostIntent::DjiAction {
                    action: DjiActionKind::SetTxInternalRecording,
                    slot: Some(slot),
                    active: Some(active),
                    volume_id: None,
                    expected_count: None,
                    confirm_token: None,
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "action": action,
                    "generation": generation,
                    "dji": rt.mcp_dji_redacted_json(),
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "import_volume" | "remember_volume" => {
            reject_non_null_keys(obj, &["slot", "active", "expected_count", "confirm_token"])?;
            let volume_id = required_str(obj, "volume_id")?.trim();
            if volume_id.is_empty() {
                return Err(McpToolError::invalid_params("volume_id 不能为空"));
            }
            let kind = if action == "import_volume" {
                DjiActionKind::ImportVolume
            } else {
                DjiActionKind::RememberVolume
            };
            let result = run_intent(
                rt,
                HostIntent::DjiAction {
                    action: kind,
                    slot: None,
                    active: None,
                    volume_id: Some(volume_id.to_owned()),
                    expected_count: None,
                    confirm_token: None,
                },
                now,
            )
            .map(|generation| {
                json!({
                    "ok": true,
                    "action": action,
                    "volumeId": volume_id,
                    "generation": generation,
                    "dji": rt.mcp_dji_redacted_json(),
                    "notice": rt.notice_str(),
                })
            });
            Ok(McpToolCallState::Completed(result))
        }
        "clean_verified_volume" => {
            reject_non_null_keys(obj, &["slot", "active"])?;
            let volume_id = required_str(obj, "volume_id")?.trim();
            if volume_id.is_empty() {
                return Err(McpToolError::invalid_params("volume_id 不能为空"));
            }
            let expected_count = match optional_u64(obj, "expected_count")? {
                None => None,
                Some(0) => {
                    return Err(McpToolError::invalid_params("expected_count 必须大于等于 1"));
                }
                Some(raw) => Some(
                    usize::try_from(raw)
                        .map_err(|_| McpToolError::invalid_params("expected_count 超出范围"))?,
                ),
            };
            let mcp_token = optional_str(obj, "confirm_token")?
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    McpToolError::invalid_params(
                        "clean_verified_volume 必须提供由 prepare_destructive_action 签发的 confirm_token",
                    )
                })?;
            let result = rt
                .mcp_consume_destructive_token(
                    DestructiveOperation::CleanVerifiedVolume,
                    Some(volume_id),
                    expected_count,
                    mcp_token,
                    now,
                )
            .and_then(|(live_count, internal_token)| {
                let dji_token = internal_token
                    .ok_or_else(|| "当前卷暂不可执行安全清理，请重新扫描后再试".to_owned())?;
                let generation = run_intent(
                    rt,
                    HostIntent::DjiAction {
                        action: DjiActionKind::CleanVerifiedVolume,
                        slot: None,
                        active: None,
                        volume_id: Some(volume_id.to_owned()),
                        expected_count: Some(expected_count.unwrap_or(live_count)),
                        confirm_token: Some(dji_token),
                    },
                    now,
                )?;
                Ok(json!({
                    "ok": true,
                    "action": action,
                    "volumeId": volume_id,
                    "generation": generation,
                    "dji": rt.mcp_dji_redacted_json(),
                    "notice": rt.notice_str(),
                }))
            });
            Ok(McpToolCallState::Completed(result))
        }
        _ => Err(McpToolError::invalid_params("无效的 dji_control action")),
    }
}

fn call_ui_control(
    rt: &mut KoeRuntime,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    ensure_allowed_keys(
        obj,
        &[
            "action",
            "section",
            "record_id",
            "segment_id",
            "date",
            "query",
            "limit",
            "window_days",
            "scope",
            "window_action",
        ],
    )?;
    let action = required_str(obj, "action")?;
    if action == "window" {
        reject_non_null_keys(
            obj,
            &[
                "section",
                "record_id",
                "segment_id",
                "date",
                "query",
                "limit",
                "window_days",
                "scope",
            ],
        )?;
        let window_action = required_str(obj, "window_action")?;
        return match window_action {
            "status" => {
                let (seq, last_action) = rt.window_request_state();
                Ok(McpToolCallState::Completed(Ok(json!({
                    "ok": true,
                    "action": "window",
                    "windowAction": "status",
                    "lastWindowAction": last_action,
                    "windowRequestSeq": seq,
                    "page": page_slug(rt.selection.location.page),
                    "selectedRecordId": rt.selection.location.record,
                    "generation": rt.generation(),
                }))))
            }
            "show" | "hide" | "focus" => {
                let (seq, generation) = rt.request_window_action(window_action);
                Ok(McpToolCallState::Completed(Ok(json!({
                    "ok": true,
                    "action": "window",
                    "windowAction": window_action,
                    "lastWindowAction": window_action,
                    "windowRequestSeq": seq,
                    "page": page_slug(rt.selection.location.page),
                    "selectedRecordId": rt.selection.location.record,
                    "generation": generation,
                }))))
            }
            _ => Err(McpToolError::invalid_params(
                "无效的 window_action，应为 status、show、hide 或 focus",
            )),
        };
    }

    reject_non_null_keys(obj, &["window_action"])?;
    let intent = match action {
        "navigate" => {
            reject_non_null_keys(
                obj,
                &[
                    "record_id",
                    "segment_id",
                    "date",
                    "query",
                    "limit",
                    "window_days",
                    "scope",
                ],
            )?;
            let section = match required_str(obj, "section")? {
                "today" => Page::Today,
                "records" => Page::Records,
                "tasks" => Page::Tasks,
                "ask" => Page::Ask,
                "settings" => Page::Settings,
                "trash" => Page::Trash,
                "quick_note" => Page::Notes,
                "all_day" => Page::AllDay,
                "live_minutes" => Page::LiveMinutes,
                _ => {
                    return Err(McpToolError::invalid_params(
                        "无效的 section，应为 today、records、tasks、ask、settings、trash、quick_note、all_day 或 live_minutes",
                    ));
                }
            };
            HostIntent::Navigate { section }
        }
        "back" => {
            reject_non_null_keys(
                obj,
                &[
                    "section",
                    "record_id",
                    "segment_id",
                    "date",
                    "query",
                    "limit",
                    "window_days",
                    "scope",
                ],
            )?;
            HostIntent::Back
        }
        "select_record" => {
            reject_non_null_keys(
                obj,
                &["section", "segment_id", "date", "query", "limit", "window_days", "scope"],
            )?;
            let record_id = required_str(obj, "record_id")?.trim();
            if record_id.is_empty() {
                return Err(McpToolError::invalid_params("record_id 不能为空"));
            }
            HostIntent::SelectRecord {
                record_id: record_id.to_owned(),
            }
        }
        "open_source" => {
            reject_non_null_keys(
                obj,
                &["section", "date", "query", "limit", "window_days", "scope"],
            )?;
            let record_id = required_str(obj, "record_id")?.trim();
            let segment_id = required_str(obj, "segment_id")?.trim();
            if record_id.is_empty() || segment_id.is_empty() {
                return Err(McpToolError::invalid_params("record_id 与 segment_id 不能为空"));
            }
            HostIntent::OpenSource {
                record_id: record_id.to_owned(),
                segment_id: segment_id.to_owned(),
            }
        }
        "select_all_day_date" => {
            reject_non_null_keys(
                obj,
                &[
                    "section",
                    "record_id",
                    "segment_id",
                    "query",
                    "limit",
                    "window_days",
                    "scope",
                ],
            )?;
            let raw = required_str(obj, "date")?.trim();
            let parsed = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .map_err(|_| McpToolError::invalid_params("date 格式无效，应为 YYYY-MM-DD"))?;
            HostIntent::SelectAllDayDate {
                date: parsed.format("%Y-%m-%d").to_string(),
            }
        }
        "select_quick_note" => {
            reject_non_null_keys(
                obj,
                &["section", "segment_id", "date", "query", "limit", "window_days", "scope"],
            )?;
            HostIntent::SelectQuickNoteRecord {
                record_id: optional_nullable_string(obj, "record_id")?,
            }
        }
        "select_live_minutes" => {
            reject_non_null_keys(
                obj,
                &["section", "segment_id", "date", "query", "limit", "window_days", "scope"],
            )?;
            HostIntent::SelectLiveMinutesRecord {
                record_id: optional_nullable_string(obj, "record_id")?,
            }
        }
        "search_records" => {
            reject_non_null_keys(
                obj,
                &["section", "record_id", "segment_id", "date", "window_days", "scope"],
            )?;
            let query = required_str(obj, "query")?.to_owned();
            let limit = match optional_u64(obj, "limit")? {
                None => None,
                Some(n) if (1..=100).contains(&n) => Some(n as u32),
                Some(_) => {
                    return Err(McpToolError::invalid_params("limit 必须在 1 到 100 之间"));
                }
            };
            HostIntent::SearchRecords { query, limit }
        }
        "set_record_window" => {
            reject_non_null_keys(
                obj,
                &["section", "record_id", "segment_id", "date", "query", "limit", "scope"],
            )?;
            let window_days = match optional_u64(obj, "window_days")? {
                None => None,
                Some(n) => {
                    let days = u32::try_from(n)
                        .map_err(|_| McpToolError::invalid_params("window_days 超出范围"))?;
                    Some(days)
                }
            };
            HostIntent::SetRecordWindow { window_days }
        }
        "set_ask_scope" => {
            reject_non_null_keys(
                obj,
                &["section", "segment_id", "date", "query", "limit", "window_days"],
            )?;
            let scope = required_str(obj, "scope")?;
            if !matches!(scope, "all" | "record") {
                return Err(McpToolError::invalid_params(
                    "无效的 scope，应为 all 或 record",
                ));
            }
            let record_id = optional_nullable_string(obj, "record_id")?;
            if scope == "all" && record_id.is_some() {
                return Err(McpToolError::invalid_params(
                    "scope 为 all 时不接受 record_id 参数",
                ));
            }
            if scope == "record" && record_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
                return Err(McpToolError::invalid_params("scope 为 record 时缺少 record_id"));
            }
            HostIntent::SetAskScope {
                scope: scope.to_owned(),
                record_id,
            }
        }
        "clear_error" => {
            reject_non_null_keys(
                obj,
                &[
                    "section",
                    "record_id",
                    "segment_id",
                    "date",
                    "query",
                    "limit",
                    "window_days",
                    "scope",
                ],
            )?;
            HostIntent::ClearError
        }
        "check_update" => {
            reject_non_null_keys(
                obj,
                &[
                    "section",
                    "record_id",
                    "segment_id",
                    "date",
                    "query",
                    "limit",
                    "window_days",
                    "scope",
                ],
            )?;
            HostIntent::CheckAppUpdate
        }
        _ => return Err(McpToolError::invalid_params("无效的 ui_control action")),
    };

    let result = run_intent(rt, intent, now).map(|generation| {
        json!({
            "ok": true,
            "action": action,
            "page": page_slug(rt.selection.location.page),
            "selectedRecordId": rt.selection.location.record,
            "focusSegmentId": rt.selection.location.segment,
            "generation": generation,
            "notice": rt.notice_str(),
        })
    });
    Ok(McpToolCallState::Completed(result))
}

pub(in crate::mcp_surface) fn call_settings_ui_tool(
    rt: &mut KoeRuntime,
    name: &str,
    obj: &Map<String, Value>,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    match name {
        "capture_control" => call_capture_control(rt, obj, now),
        "playback_control" => call_playback_control(rt, obj, now),
        "configure_settings" => call_configure_settings(rt, obj, now),
        "dji_control" => call_dji_control(rt, obj, now),
        "ui_control" => call_ui_control(rt, obj, now),
        _ => Err(McpToolError::invalid_params("未知工具")),
    }
}
