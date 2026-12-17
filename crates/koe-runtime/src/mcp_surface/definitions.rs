use serde_json::{json, Value};

pub(in crate::mcp_surface) fn tool_definitions() -> Vec<Value> {
        vec![
            json!({
                "name": "search",
                "description": "全库或单条记录 BM25 检索，支持按日期范围、说话人与模式过滤，返回原文引用与时间戳。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "record_id": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "date_from": { "type": "string" },
                        "date_to": { "type": "string" },
                        "speaker": { "type": "string" },
                        "mode": {
                            "type": "string",
                            "enum": ["quick_note", "all_day", "meeting"]
                        }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "get_today_brief",
                "description": "读取「今天」视图摘要、近期记录、待审核数量与录音豆状态。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "list_records",
                "description": "按归档、回收站状态、来源类型、模式、项目、日期范围与重点标记分页列出记录元数据。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "include_archived": { "type": "boolean" },
                        "include_trashed": { "type": "boolean" },
                        "origin": {
                            "type": "string",
                            "enum": ["all", "microphone", "bean", "imported_audio", "imported_text", "note"]
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["quick_note", "all_day", "meeting"]
                        },
                        "project": { "type": "string" },
                        "date_from": { "type": "string" },
                        "date_to": { "type": "string" },
                        "has_highlights": { "type": "boolean" },
                        "hasHighlights": { "type": "boolean" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "offset": { "type": "integer", "minimum": 0 }
                    },
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "get_record",
                "description": "读取指定记录的元数据、说话人、纪要、高亮重点、来源证据与分页转写段落。contentRevision 标记内容修订，structuredMinutes 仅含已校验且未过期的纪要。include_segments=false 时来源只含定位信息。超长记录自动分页，metadataTruncated 表示元数据因字节预算被裁剪。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "record_id": { "type": "string" },
                        "include_segments": { "type": "boolean" },
                        "segment_offset": { "type": "integer", "minimum": 0 },
                        "segment_limit": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["record_id"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "ask",
                "description": "基于全库或指定记录提问并保留问答历史；未配置模型时返回本地检索来源。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "question": { "type": "string" },
                        "record_id": { "type": "string" }
                    },
                    "required": ["question"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "list_review_items",
                "description": "列出待审核或已生效的待办事项与个人记忆条目。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["all", "task", "memory"] },
                        "state": { "type": "string", "enum": ["all", "proposed", "accepted", "dismissed"] }
                    },
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "review_item",
                "description": "审核通过、忽略或重置待办与记忆候选条目。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "item_id": { "type": "string" },
                        "decision": { "type": "string", "enum": ["accept", "dismiss", "reset"] }
                    },
                    "required": ["item_id", "decision"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "complete_task",
                "description": "勾选完成或重新打开一条已确认的待办事项。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "item_id": { "type": "string" },
                        "completed": { "type": "boolean" }
                    },
                    "required": ["item_id", "completed"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "edit_item",
                "description": "修改待办或记忆条目的正文与截止日期。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "item_id": { "type": "string" },
                        "text": { "type": "string" },
                        "due": { "type": ["string", "null"] }
                    },
                    "required": ["item_id", "text"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "create_note",
                "description": "直接写入一条纯文本速记或外部 AI 汇总笔记到 Koe 工作区。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "text": { "type": "string" }
                    },
                    "required": ["title", "text"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "annotate_segment",
                "description": "从指定转写段落生成高亮重点、待办事项或个人记忆。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "record_id": { "type": "string" },
                        "segment_id": { "type": "string" },
                        "kind": { "type": "string", "enum": ["highlight", "task", "memory"] }
                    },
                    "required": ["record_id", "segment_id", "kind"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "edit_transcript",
                "description": "修正单段转写文字、设置单段说话人或批量重命名整条记录中的说话人。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "record_id": { "type": "string" },
                        "action": { "type": "string", "enum": ["edit_segment", "set_speaker", "rename_speaker"] },
                        "segment_id": { "type": "string" },
                        "text": { "type": "string" },
                        "speaker": { "type": ["string", "null"] },
                        "from_speaker": { "type": "string" },
                        "to_speaker": { "type": "string" }
                    },
                    "required": ["record_id", "action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "manage_record",
                "description": "重命名、设置项目归属、归档、取消归档、移入回收站、恢复记录，或触发转写与纪要重算（支持 if_idle 幂等保护，不含永久清除）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "record_id": { "type": "string" },
                        "action": {
                            "type": "string",
                            "enum": [
                                "rename",
                                "set_project",
                                "archive",
                                "unarchive",
                                "trash",
                                "restore",
                                "transcribe",
                                "summarize"
                            ]
                        },
                        "title": { "type": "string" },
                        "project": { "type": ["string", "null"] },
                        "if_idle": { "type": "boolean" }
                    },
                    "required": ["record_id", "action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "device_status",
                "description": "读取 D3200 录音豆在线状态、电量、固件、存储、目录文件与同步进度。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "device_control",
                "description": "控制录音豆开始/停止录音、下载指定或全部离线文件、刷新状态、断开或释放蓝牙控制权，以及切换自动重连。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": [
                                "start_recording",
                                "stop_recording",
                                "download_file",
                                "download_all",
                                "disconnect",
                                "release_ble",
                                "set_auto_connect",
                                "refresh"
                            ]
                        },
                        "file_id": { "type": "integer", "minimum": 1 },
                        "enabled": { "type": "boolean" }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "poll_updates",
                "description": "轮询工作区代次、修订号、后台转写/纪要/问答任务进度以及设备状态变更。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "since_generation": { "type": "integer", "minimum": 0 },
                        "since_revision": { "type": "integer", "minimum": 0 }
                    },
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "manage_vocabulary",
                "description": "读取或更新会议纪要专有名词/热词表（最多 200 个不重复词条，单条不超过 64 字符，自动去重并拒绝控制字符）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["get", "set"] },
                        "terms": {
                            "type": "array",
                            "items": { "type": "string" }
                        }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": {
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                }
            }),
            json!({
                "name": "get_workspace_view",
                "description": "只读获取工作区指定切面视图（overview/quick_note/all_day/live_minutes/capture/playback/settings/trash/ask_history/projects/doctor），受 1.2 MiB 响应预算保护且脱敏凭据。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "view": {
                            "type": "string",
                            "enum": [
                                "overview",
                                "quick_note",
                                "all_day",
                                "live_minutes",
                                "capture",
                                "playback",
                                "settings",
                                "trash",
                                "ask_history",
                                "projects",
                                "doctor"
                            ]
                        },
                        "date": { "type": "string" },
                        "record_id": { "type": "string" }
                    },
                    "required": ["view"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "prepare_destructive_action",
                "description": "只读预检永久销毁或 DJI 闪存清理目标，签发绑定目标哈希且 60 秒有效的单次 confirmToken（不修改工作区数据）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "operation": {
                            "type": "string",
                            "enum": ["purge_record", "empty_trash", "clean_verified_volume"]
                        },
                        "record_id": { "type": "string" },
                        "volume_id": { "type": "string" },
                        "expected_count": { "type": "integer", "minimum": 0 }
                    },
                    "required": ["operation"],
                    "additionalProperties": false
                },
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                }
            }),
            json!({
                "name": "capture_control",
                "description": "控制麦克风、系统音频与录音豆采集流程（默认后台静默不切页），支持模式启停、暂停/继续、重点标记、转会议与音源配置。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": [
                                "start_mode",
                                "start_system_meeting",
                                "pause",
                                "resume",
                                "end",
                                "cancel",
                                "retry_save",
                                "retry_stop",
                                "mark_highlight",
                                "promote_to_meeting",
                                "select_source",
                                "set_system_audio"
                            ]
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["quick_note", "all_day", "live_minutes"]
                        },
                        "stay_on_page": { "type": "boolean" },
                        "source": { "type": "string" },
                        "enabled": { "type": "boolean" },
                        "record_id": { "type": "string" },
                        "input_id": { "type": "string" }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "playback_control",
                "description": "控制当前选中记录的音频播放、暂停、进度跳转与分轨选择。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["play", "pause", "seek", "select_lane"]
                        },
                        "position_ms": { "type": "integer", "minimum": 0 },
                        "lane": {
                            "type": "string",
                            "enum": [
                                "microphone",
                                "system",
                                "mix",
                                "original",
                                "dji_backup",
                                "dji_backup_tx1",
                                "dji_backup_tx2",
                                "dji_tx1",
                                "dji_tx2"
                            ]
                        }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "batch_manage_records",
                "description": "对最多 500 条记录批量执行归档、取消归档、项目归类、移入回收站或恢复操作。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "record_ids": {
                            "type": "array",
                            "items": { "type": "string" },
                            "minItems": 1,
                            "maxItems": 500
                        },
                        "action": {
                            "type": "string",
                            "enum": ["archive", "unarchive", "set_project", "trash", "restore"]
                        },
                        "project": { "type": ["string", "null"] }
                    },
                    "required": ["record_ids", "action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "manage_trash",
                "description": "查看回收站、恢复记录，或在持有 prepare_destructive_action 签发的单次 confirm_token 时永久清除单条记录或清空回收站。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["list", "restore", "purge_record", "empty_trash"]
                        },
                        "record_id": { "type": "string" },
                        "confirm_token": { "type": "string" }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "daily_rollup_control",
                "description": "读取或触发指定日期（YYYY-MM-DD）的全天听记 AI 每日回顾，支持 if_stale 避免重复云端调用。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["get", "generate"] },
                        "date": { "type": "string" },
                        "if_stale": { "type": "boolean" }
                    },
                    "required": ["action", "date"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "import_export",
                "description": "按安全路径边界导入音频/文本文件，或导出单条/当日/批量记录 Markdown。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": [
                                "import_file",
                                "export_workspace_markdown",
                                "export_records_markdown"
                            ]
                        },
                        "path": { "type": "string" },
                        "directory": { "type": "string" },
                        "record_id": { "type": "string" },
                        "record_ids": {
                            "type": "array",
                            "items": { "type": "string" },
                            "minItems": 1,
                            "maxItems": 500
                        },
                        "date": { "type": "string" },
                        "include_analysis": { "type": "boolean" },
                        "include_sources": { "type": "boolean" }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "configure_settings",
                "description": "配置语音引擎、模型与端点、音频上传策略、本机音频保留期、收件箱同步及 DJI 非密钥参数（严禁读写任何 API Key 或 Keychain 凭据）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "domain": {
                            "type": "string",
                            "enum": [
                                "speech",
                                "provider",
                                "audio_policy",
                                "retention",
                                "inbox_sync",
                                "dji"
                            ]
                        },
                        "speech_action": {
                            "type": "string",
                            "enum": ["configure", "prepare_model", "cancel_model"]
                        },
                        "engine": { "type": "string" },
                        "model_id": { "type": ["string", "null"] },
                        "asr_provider": { "type": "string" },
                        "asr_model": { "type": "string" },
                        "llm_provider": { "type": "string" },
                        "model": { "type": "string" },
                        "enable_thinking": { "type": "boolean" },
                        "qwen_workspace_id": { "type": "string" },
                        "asr_endpoint": { "type": "string" },
                        "chat_endpoint": { "type": "string" },
                        "policy": { "type": "string", "enum": ["local_only", "cloud_allowed"] },
                        "days": { "type": "integer", "minimum": 0 },
                        "inbox_action": { "type": "string", "enum": ["configure", "poll"] },
                        "enabled": { "type": "boolean" },
                        "inbox_dir": { "type": ["string", "null"] },
                        "auto_stereo_on_dual_tx": { "type": "boolean" },
                        "auto_import": { "type": "boolean" },
                        "tx_quick_note_sync": { "type": "boolean" },
                        "primary_tx_slot": { "type": "integer", "minimum": 1, "maximum": 2 },
                        "tx_slot": { "type": "integer", "minimum": 0, "maximum": 3 },
                        "tx_float32": { "type": "boolean" },
                        "mic_led_off": { "type": "boolean" },
                        "noise_cancellation": { "type": "string" },
                        "tx_auto_record_mode": { "type": "string" },
                        "tx_low_battery_auto_record": { "type": "boolean" },
                        "rx_channel_mode": { "type": "string" },
                        "rx_safety_track": { "type": "boolean" }
                    },
                    "required": ["domain"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
            json!({
                "name": "dji_control",
                "description": "控制 DJI 发射器内录开关、充电仓离线卷导入/记忆，及经 prepare_destructive_action 令牌门控的已核验卷清理。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": [
                                "set_tx_internal_recording",
                                "import_volume",
                                "remember_volume",
                                "clean_verified_volume"
                            ]
                        },
                        "slot": { "type": "integer", "minimum": 0, "maximum": 3 },
                        "active": { "type": "boolean" },
                        "volume_id": { "type": "string" },
                        "expected_count": { "type": "integer", "minimum": 1 },
                        "confirm_token": { "type": "string" }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false }
            }),
            json!({
                "name": "ui_control",
                "description": "控制 Koe 原生界面导航、记录与原话定位、过滤与问答范围、检查更新以及窗口显隐/前置状态。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": [
                                "navigate",
                                "back",
                                "select_record",
                                "open_source",
                                "select_all_day_date",
                                "select_quick_note",
                                "select_live_minutes",
                                "search_records",
                                "set_record_window",
                                "set_ask_scope",
                                "clear_error",
                                "check_update",
                                "window"
                            ]
                        },
                        "section": {
                            "type": "string",
                            "enum": [
                                "today",
                                "records",
                                "tasks",
                                "ask",
                                "settings",
                                "trash",
                                "quick_note",
                                "all_day",
                                "live_minutes"
                            ]
                        },
                        "record_id": { "type": ["string", "null"] },
                        "segment_id": { "type": "string" },
                        "date": { "type": "string" },
                        "query": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "window_days": { "type": ["integer", "null"], "minimum": 1, "maximum": 3650 },
                        "scope": { "type": "string", "enum": ["all", "record"] },
                        "window_action": {
                            "type": "string",
                            "enum": ["status", "show", "hide", "focus"]
                        }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }),
        ]
}

pub(in crate::mcp_surface) fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "search"
            | "get_today_brief"
            | "list_records"
            | "get_record"
            | "list_review_items"
            | "device_status"
            | "poll_updates"
            | "get_workspace_view"
            | "prepare_destructive_action"
    )
}

pub(in crate::mcp_surface) fn tools_list() -> Value {
    json!({ "tools": tool_definitions() })
}
