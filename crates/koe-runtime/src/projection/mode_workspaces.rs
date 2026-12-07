use crate::{
    capture::{
        live_minutes::{SourceView, TranscriptLine},
        microphone::Phase,
        studio::CaptureSelection,
    },
    command::CaptureMode,
    projection::{
        all_day::AllDayWorkspaceDto, live_minutes::LiveMinutesWorkspaceDto,
        WorkspaceItemDto, WorkspaceProjection,
    },
    workspace::platform::HostPlatformKind,
    *,
};
use chrono::NaiveDate;
use koe_client_base::write_atomic;
use koe_engine::session::{ConnectionPhaseTag, TransferPhaseTag};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const QUICK_NOTE_MCP_READ_NOTE: &str =
    "外部 Agent 可通过只读 MCP 检索已保存闪记原文与已采纳行动，不会自动改写记录。";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeanControlOwner {
    ThisDevice,
    Released,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModeWorkspacesDto<'a> {
    picker: ModePickerDto,
    quick_note: QuickNoteDto<'a>,
    all_day: AllDayWorkspaceDto<'a>,
    pub(super) live_minutes: LiveMinutesWorkspaceDto<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModePickerDto {
    source_label: String,
    source_badge: String,
    dji_state: &'static str,
    dji_badge: &'static str,
    dji_badge_tone: &'static str,
    dji_summary: Option<String>,
    dji_import_volume_id: Option<String>,
    dji_importing: bool,
    can_switch_to_dji: bool,
    show_bean_controls: bool,
    bean_badge: &'static str,
    bean_badge_tone: &'static str,
    bean_control_owner: &'static str,
    bean_control_state: &'static str,
    guidance_text: String,
    can_switch_to_bean: bool,
    can_connect_bean: bool,
    can_release_to_phone: bool,
    cards: [ModeCardDto; 3],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModeCardDto {
    id: &'static str,
    mode: &'static str,
    title: &'static str,
    subtitle: &'static str,
    is_session_active: bool,
    can_toggle_session: bool,
    status_badge: String,
    metric_text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QuickNoteDto<'a> {
    is_active: bool,
    can_start: bool,
    source_label: String,
    inbox_count: usize,
    total_count: usize,
    projects: Vec<ProjectCountDto<'a>>,
    selected_record_id: Option<&'a str>,
    mcp_read_note: &'static str,
    cards: Vec<QuickNoteCardDto<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectCountDto<'a> {
    name: &'a str,
    count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QuickNoteCardDto<'a> {
    id: &'a str,
    title: &'a str,
    created_at_epoch_sec: u64,
    duration_ms: u64,
    source: String,
    status: &'static str,
    archived: bool,
    project: Option<&'a str>,
    is_inbox: bool,
    minutes_stale: bool,
    can_summarize: bool,
    segments: Vec<TranscriptLine<'a>>,
    gist: Option<&'a str>,
    topics: Vec<QuickNoteTopicDto<'a>>,
    next_steps: Vec<WorkspaceItemDto<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QuickNoteTopicDto<'a> {
    title: &'a str,
    summary: &'a str,
    sources: Vec<SourceView<'a>>,
}

struct ModePickerCounts {
    inbox_count: usize,
    quick_note_total: usize,
    past_meeting_count: usize,
}

fn sanitize_export_filename(title: &str) -> String {
    let cleaned: String = title
        .trim()
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim();
    if trimmed.is_empty() {
        "Koe 记录".to_string()
    } else {
        trimmed.chars().take(80).collect()
    }
}

impl KoeRuntime {
    pub(crate) fn set_record_project(
        &mut self,
        record_id: &str,
        project: Option<&str>,
    ) -> Result<(), String> {
        self.commit(|w| w.set_record_project(record_id, project))?;
        self.notice = Some("已更新项目归类".into());
        Ok(())
    }

    pub(crate) fn promote_record_to_meeting(&mut self, record_id: &str) -> Result<(), String> {
        if self
            .active_capture
            .microphone()
            .is_some_and(|m| m.owns_id(record_id))
        {
            return Err("正在录制中的记录暂不可切换模式".into());
        }
        self.commit(|w| w.promote_record_to_meeting(record_id))?;
        self.selection.selected_live_minutes_record = Some(record_id.to_owned());
        self.notice = Some("已转为实时纪要".into());
        Ok(())
    }

    pub(crate) fn batch_set_record_project(
        &mut self,
        record_ids: &[String],
        project: Option<&str>,
    ) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        let live_ids: Vec<String> = record_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty() && seen.insert((*id).to_owned()))
            .filter(|id| self.workspace().record(id).is_some_and(|r| r.is_live()))
            .map(ToOwned::to_owned)
            .collect();
        if live_ids.is_empty() {
            return Err("请先选择至少一条记录".into());
        }
        let count = live_ids.len();
        self.commit(|w| {
            for id in &live_ids {
                w.set_record_project(id, project)?;
            }
            Ok(())
        })?;
        let trimmed = project.map(str::trim).filter(|s| !s.is_empty());
        self.notice = Some(match trimmed {
            Some(name) => format!("已将 {count} 条记录归类到项目「{name}」"),
            None => format!("已将 {count} 条记录移回收件箱"),
        });
        Ok(())
    }

    pub(crate) fn select_quick_note_record(
        &mut self,
        record_id: Option<String>,
    ) -> Result<(), String> {
        if let Some(id) = &record_id {
            let record = self.workspace().record(id).ok_or("记录不存在")?;
            if !record.is_live() {
                return Err("记录不存在".into());
            }
        }
        self.selection.selected_quick_note_record = record_id;
        Ok(())
    }

    pub(crate) fn select_all_day_date(&mut self, date: &str) -> Result<(), String> {
        let trimmed = date.trim();
        NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
            .map_err(|_| "日期格式无效".to_string())?;
        self.selection.selected_all_day_date = Some(trimmed.to_owned());
        Ok(())
    }

    pub(crate) fn select_live_minutes_record(
        &mut self,
        record_id: Option<String>,
    ) -> Result<(), String> {
        if let Some(id) = &record_id {
            let record = self.workspace().record(id).ok_or("记录不存在")?;
            if !record.is_live() {
                return Err("记录不存在".into());
            }
            if record.mode != RecordMode::Meeting {
                return Err("该记录不是实时纪要会议".into());
            }
        }
        self.selection.selected_live_minutes_record = record_id;
        Ok(())
    }

    fn write_exported_markdown(
        &mut self,
        path: &Path,
        output: &str,
        notice: &str,
    ) -> Result<(), String> {
        write_atomic(path, output.as_bytes()).map_err(|e| format!("导出失败：{e}"))?;
        self.notice = Some(notice.into());
        Ok(())
    }

    pub(crate) fn export_workspace_markdown(
        &mut self,
        record_id: Option<&str>,
        date: Option<&str>,
        path: &Path,
        include_analysis: bool,
        include_sources: bool,
    ) -> Result<(), String> {
        if self.env.is_replay_mode() {
            return Ok(());
        }
        let options = MarkdownExportOptions {
            include_analysis,
            include_sources,
        };
        let live_items = self.live_sourced_items();
        if let Some(id) = record_id {
            let record = self.workspace().record(id).ok_or("记录不存在")?;
            record.ensure_live().map_err(|e| e.to_string())?;
            let output = format_record_markdown(record, &live_items, options);
            self.write_exported_markdown(path, &output, "已导出 Markdown")
        } else if let Some(d) = date {
            let trimmed = d.trim();
            let parsed = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
                .map_err(|_| "日期格式无效".to_string())?;
            let mut day_records: Vec<&ProductRecord> = self
                .workspace()
                .records()
                .values()
                .filter(|r| {
                    r.is_live()
                        && r.mode == RecordMode::AllDay
                        && self.local_date(r.aggregate.created_at_epoch_sec) == Some(parsed)
                })
                .collect();
            day_records.sort_by_key(|r| {
                (
                    r.aggregate.created_at_epoch_sec,
                    r.all_day.as_ref().map_or(0, |s| s.ordinal),
                    r.aggregate.recording_id.as_str(),
                )
            });
            let timeline = build_day_timeline(&day_records);
            let output = format_day_markdown(trimmed, &timeline, &day_records, &live_items, options);
            self.write_exported_markdown(path, &output, "已导出当日记录 Markdown")
        } else {
            Err("缺少导出目标".into())
        }
    }

    pub(crate) fn export_records_markdown(
        &mut self,
        record_ids: &[String],
        directory: &Path,
        include_analysis: bool,
        include_sources: bool,
    ) -> Result<(), String> {
        if self.env.is_replay_mode() {
            return Ok(());
        }
        if !directory.is_dir() {
            return Err("导出目录不存在或无法写入".into());
        }
        let mut seen = BTreeSet::new();
        let live_ids: Vec<String> = record_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty() && seen.insert((*id).to_owned()))
            .filter(|id| self.workspace().record(id).is_some_and(|r| r.is_live()))
            .map(ToOwned::to_owned)
            .collect();
        if live_ids.is_empty() {
            return Err("请先选择至少一条要导出的记录".into());
        }
        let options = MarkdownExportOptions {
            include_analysis,
            include_sources,
        };
        let live_items = self.live_sourced_items();
        let mut used_names = BTreeSet::new();
        let mut exported = 0usize;
        for id in &live_ids {
            let record = self.workspace().record(id).ok_or("记录不存在")?;
            let output = format_record_markdown(record, &live_items, options);
            let stem = sanitize_export_filename(&record.title);
            let mut candidate_idx = 1usize;
            let path = loop {
                let name = if candidate_idx == 1 {
                    format!("{stem}.md")
                } else {
                    format!("{stem}-{candidate_idx}.md")
                };
                let key = name.to_lowercase();
                let candidate_path = directory.join(&name);
                if used_names.insert(key) && !candidate_path.exists() {
                    break candidate_path;
                }
                candidate_idx += 1;
            };
            write_atomic(&path, output.as_bytes()).map_err(|e| format!("导出失败：{e}"))?;
            exported += 1;
        }
        self.notice = Some(format!("已导出 {exported} 条记录 Markdown"));
        Ok(())
    }

    pub(super) fn active_capture_mode_tag(&self) -> Option<CaptureMode> {
        self.active_capture
            .active_capture_mode_tag(self.is_bean_meeting_recording())
    }

    pub(super) fn live_sourced_items(&self) -> Vec<&SourcedItem> {
        self.workspace()
            .items()
            .values()
            .filter(|item| {
                item.sources
                    .iter()
                    .any(|s| self.source_view(&s.record_id, s.segment_id).is_some())
            })
            .collect()
    }

    pub(crate) fn bean_control_owner(&self) -> BeanControlOwner {
        if !self.workspace().ble_auto_connect()
            && !self.device.is_connected()
            && matches!(
                self.device.session.connection_phase,
                ConnectionPhaseTag::Disconnected
            )
        {
            BeanControlOwner::Released
        } else {
            BeanControlOwner::ThisDevice
        }
    }

    pub(super) fn mode_workspaces_dto<'a>(
        &'a self,
        now: u64,
        context: &WorkspaceProjection<'a, '_>,
    ) -> ModeWorkspacesDto<'a> {
        let active_mode = self.active_capture_mode_tag();
        let quick_note = self.quick_note_workspace_dto(active_mode, context);
        let (all_day, selected_date) = self.all_day_workspace_dto(now, context);
        let live_minutes = self.live_minutes_workspace_dto(context);
        let today = self.local_date(now);
        let (today_events, today_ms) = if selected_date.is_some() && selected_date == today {
            (all_day.event_count, all_day.total_recorded_ms)
        } else {
            let records: Vec<_> = context
                .records
                .iter()
                .copied()
                .filter(|r| {
                    r.is_live()
                        && r.mode == RecordMode::AllDay
                        && self.local_date(r.aggregate.created_at_epoch_sec) == today
                })
                .collect();
            let timeline = build_day_timeline(&records);
            (timeline.event_count, timeline.total_recorded_ms)
        };
        let picker = self.mode_picker_dto(
            active_mode,
            context.capture_selection,
            ModePickerCounts {
                inbox_count: quick_note.inbox_count,
                quick_note_total: quick_note.total_count,
                past_meeting_count: live_minutes.past_meetings.len(),
            },
            today_events,
            today_ms,
        );
        ModeWorkspacesDto {
            picker,
            quick_note,
            all_day,
            live_minutes,
        }
    }

    fn mode_picker_dto(
        &self,
        active_mode: Option<CaptureMode>,
        capture_selection: &CaptureSelection,
        counts: ModePickerCounts,
        today_events: usize,
        today_ms: u64,
    ) -> ModePickerDto {
        let ModePickerCounts {
            inbox_count,
            quick_note_total,
            past_meeting_count,
        } = counts;
        let can_control = !self.is_quitting() && !self.store.requires_reopen();
        let can_start = self.can_start_capture_mode(capture_selection);
        let notes_active = active_mode == Some(CaptureMode::QuickNote);
        let all_day_active =
            self.active_capture.all_day_run().is_some() || active_mode == Some(CaptureMode::AllDay);
        let all_day_paused = self.active_capture.all_day_run().is_some()
            && self
                .active_capture
                .microphone()
                .is_some_and(|m| m.phase == Phase::Paused);
        let meeting_active = active_mode == Some(CaptureMode::Meeting);

        let is_pulling_offline = matches!(
            self.device.session.transfer.phase,
            TransferPhaseTag::PullingOffline
        );
        let device_busy = self.is_device_busy();
        let device_recording = self.device.session.device_recording_active;
        let owner = self.bean_control_owner();
        let can_release_to_phone = self.can_release_to_phone();

        let is_macos = self.platform.kind == HostPlatformKind::Macos;
        let (bean_badge, bean_badge_tone) = if owner == BeanControlOwner::Released {
            if is_macos {
                ("已让出给手机", "muted")
            } else {
                ("已释放蓝牙控制", "muted")
            }
        } else if !self.device.is_connected() {
            match self.device.session.connection_phase {
                ConnectionPhaseTag::Scanning => ("录音豆 查找中", "warning"),
                ConnectionPhaseTag::Connecting | ConnectionPhaseTag::Handshaking => {
                    ("录音豆 连接中", "warning")
                }
                ConnectionPhaseTag::Disconnected | ConnectionPhaseTag::Connected => {
                    ("录音豆 未连接", "muted")
                }
            }
        } else if device_recording {
            ("录音豆 录音中", "success")
        } else if device_busy {
            ("录音豆 同步中", "success")
        } else {
            ("录音豆 已连接", "success")
        };

        let dji_volumes_mounted = self.dji_case.has_volumes();
        let dji_ready = self.dji_ready();
        let dji_importing = self.dji_case.importing();
        let (dji_state, dji_badge, dji_badge_tone, dji_summary, dji_import_volume_id) =
            if dji_volumes_mounted {
                let (summary, import_id) = self.dji_case.picker_summary();
                ("case_mounted", "充电仓已挂载", "info", summary, import_id)
            } else if dji_ready {
                (
                    "rx_ready",
                    "DJI 已就绪",
                    "success",
                    self.dji.online_tx_summary(),
                    None,
                )
            } else if self.dji.is_connected() {
                if self.dji.is_audio_ready() {
                    (
                        "rx_waiting_tx",
                        "等待 USB 音频",
                        "warning",
                        Some("接收器已连接，等待系统识别 DJI USB 音频输入".into()),
                        None,
                    )
                } else if self.dji.has_charging_tx() {
                    (
                        "rx_waiting_tx",
                        "发射器在仓中",
                        "warning",
                        Some("发射器在充电仓中，取出即可实时收音".into()),
                        None,
                    )
                } else {
                    (
                        "rx_waiting_tx",
                        "等待发射器",
                        "warning",
                        Some("接收器已连接，打开 TX 发射器即可实时收音".into()),
                        None,
                    )
                }
            } else {
                ("disconnected", "DJI 未连接", "muted", None, None)
            };

        let can_switch_to_dji = can_control
            && dji_ready
            && capture_selection.active_source.is_none()
            && capture_selection.source != "dji";
        let show_bean_controls = self.device.is_connected() && dji_state == "disconnected";

        let can_switch_to_bean = can_control
            && self.device.is_connected()
            && !device_busy
            && capture_selection.active_source.is_none()
            && capture_selection.source != "bean";
        let can_connect_bean = can_control && !self.device.is_connected();

        let guidance_text: String = if is_pulling_offline {
            if is_macos {
                "正在从录音豆拉取离线录音，请等待完成后再切回手机，避免传输中断。".into()
            } else {
                "正在从录音豆拉取离线录音，请等待完成后再释放蓝牙控制，避免传输中断。".into()
            }
        } else if capture_selection.source == "bean" {
            if !self.device.is_connected() {
                if is_macos {
                    "请先将录音豆放入充电仓长按 2 秒连接，或切换为电脑麦克风后再选模式。".into()
                } else {
                    format!(
                        "请先将录音豆放入充电仓长按 2 秒连接，或切换为 {} 后再选模式。",
                        self.platform.mic_label()
                    )
                }
            } else if device_busy {
                "录音豆正在同步或录音，完成后可开启下方模式，或单按侧键录闪记。".into()
            } else {
                "录音豆已就绪，可直接打开下方模式开关，或单按豆子侧键录闪记。".into()
            }
        } else if dji_volumes_mounted {
            if dji_importing {
                format!(
                    "DJI 充电仓正在只读导入离线录音；发射器在仓期间，桌面实时录音暂用「{}」。",
                    capture_selection.label
                )
            } else if !capture_selection.can_start {
                "DJI 充电仓已挂载，可直接导入离线录音；发射器在仓中，暂不可使用 DJI 实时收音。".into()
            } else {
                format!(
                    "DJI 充电仓已挂载，可直接导入离线录音；发射器在仓期间，桌面实时录音暂用「{}」。",
                    capture_selection.label
                )
            }
        } else if dji_ready {
            if capture_selection.source == "dji" {
                "DJI Mic Mini 2S 已就绪，可打开下方模式开关，或按 TX 电源键独立内录后回仓导入".into()
            } else if can_switch_to_dji {
                format!(
                    "当前使用「{}」，DJI Mic Mini 2S 已就绪，可点右侧切换为 DJI 收音。",
                    capture_selection.label
                )
            } else {
                format!(
                    "当前正在使用「{}」录音，DJI Mic Mini 2S 已就绪，停止当前录音后可切换。",
                    capture_selection.label
                )
            }
        } else if self.dji.is_connected() {
            if self.dji.is_audio_ready() {
                if capture_selection.source == "dji" {
                    "DJI 接收器已连接，正在等待系统识别 DJI USB 音频输入，识别后即可开始录音。".into()
                } else {
                    format!(
                        "DJI 接收器已连接，正在等待系统识别 DJI USB 音频输入，当前暂用「{}」。",
                        capture_selection.label
                    )
                }
            } else if !capture_selection.can_start {
                "DJI 发射器在充电仓中或未开启，已阻止录空；请取出 TX 发射器或连接其他麦克风。".into()
            } else {
                format!(
                    "DJI 发射器在充电仓中或未开启，当前自动回退至「{}」避免录空。",
                    capture_selection.label
                )
            }
        } else if owner == BeanControlOwner::Released {
            if is_macos {
                "已释放 Mac 蓝牙占用，可在 iPhone 飞书妙记连接。若未搜到，将录音豆放入充电仓短按下方按钮。".into()
            } else {
                format!(
                    "已释放 {} 蓝牙占用，可在其他设备连接录音豆。若未搜到，将录音豆放入充电仓短按下方按钮。",
                    self.platform.host_display_name
                )
            }
        } else if self.device.is_connected() && device_busy {
            if is_macos {
                "录音豆正在同步或录音，当前暂用电脑麦克风，完成后自动恢复。".into()
            } else {
                format!(
                    "录音豆正在同步或录音，当前暂用 {}，完成后自动恢复。",
                    self.platform.mic_label()
                )
            }
        } else if self.device.is_connected() {
            if is_macos {
                "当前使用电脑麦克风，如需用录音豆收音可点右侧切换为录音豆。".into()
            } else {
                format!(
                    "当前使用 {}，如需用录音豆收音可点右侧切换为录音豆。",
                    self.platform.mic_label()
                )
            }
        } else if is_macos {
            "插入 DJI 接收器实时收音，或插入充电仓导入离线录音".into()
        } else {
            format!(
                "当前使用 {}，可打开下方模式开关开始记录。",
                self.platform.mic_label()
            )
        };

        let cards = [
            ModeCardDto {
                id: "notes",
                mode: "quick_note",
                title: "随心闪记",
                subtitle: "想到就记，原文优先，收件箱与项目自由归类",
                is_session_active: notes_active,
                can_toggle_session: can_control && (notes_active || can_start),
                status_badge: if notes_active {
                    "记录中".to_string()
                } else if inbox_count > 0 {
                    format!("收件箱 {inbox_count}")
                } else {
                    "就绪".to_string()
                },
                metric_text: format!("共 {quick_note_total} 条闪记，收件箱 {inbox_count} 条"),
            },
            ModeCardDto {
                id: "all_day",
                mode: "all_day",
                title: "全天听记",
                subtitle: "按事件回看全天对话，自动标记暂停与未录音空档",
                is_session_active: all_day_active,
                can_toggle_session: can_control && (all_day_active || can_start),
                status_badge: if all_day_paused {
                    "已暂停".to_string()
                } else if all_day_active {
                    "听记中".to_string()
                } else {
                    "待开启".to_string()
                },
                metric_text: format!(
                    "今日 {} 个事件，已录 {} 分钟",
                    today_events,
                    today_ms / 60_000
                ),
            },
            ModeCardDto {
                id: "live_minutes",
                mode: "meeting",
                title: "实时纪要",
                subtitle: "边听边整理议题与待办，会后核对完整纪要",
                is_session_active: meeting_active,
                can_toggle_session: can_control && (meeting_active || can_start),
                status_badge: if meeting_active {
                    "会议中".to_string()
                } else if past_meeting_count > 0 {
                    "可回看".to_string()
                } else {
                    "就绪".to_string()
                },
                metric_text: format!("往期会议 {past_meeting_count} 场"),
            },
        ];

        ModePickerDto {
            source_label: capture_selection.label.clone(),
            source_badge: capture_selection.badge.clone(),
            dji_state,
            dji_badge,
            dji_badge_tone,
            dji_summary,
            dji_import_volume_id,
            dji_importing,
            can_switch_to_dji,
            show_bean_controls,
            bean_badge,
            bean_badge_tone,
            bean_control_owner: match owner {
                BeanControlOwner::ThisDevice => "mac",
                BeanControlOwner::Released => "phone",
            },
            bean_control_state: match owner {
                BeanControlOwner::ThisDevice => "this_device",
                BeanControlOwner::Released => "released",
            },
            guidance_text,
            can_switch_to_bean,
            can_connect_bean,
            can_release_to_phone,
            cards,
        }
    }

    fn quick_note_workspace_dto<'a>(
        &'a self,
        active_mode: Option<CaptureMode>,
        context: &WorkspaceProjection<'a, '_>,
    ) -> QuickNoteDto<'a> {
        let WorkspaceProjection {
            records,
            items,
            live_record_id,
            live_duration_ms,
            microphone,
            capture_selection,
        } = *context;
        let is_active = active_mode == Some(CaptureMode::QuickNote);
        let source_label = if is_active {
            if let Some(m) = microphone {
                m.input_label.clone()
            } else {
                self.device
                    .device_name
                    .clone()
                    .unwrap_or_else(|| capture_selection.label.clone())
            }
        } else {
            capture_selection.label.clone()
        };

        let quick_records: Vec<&ProductRecord> = records
            .iter()
            .copied()
            .filter(|r| r.is_live() && !r.is_archived() && r.mode == RecordMode::QuickNote)
            .collect();
        let inbox_count = quick_records
            .iter()
            .filter(|r| r.is_quick_note_inbox())
            .count();

        let mut project_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for rec in &quick_records {
            if let Some(proj) = rec.project.as_deref() {
                *project_counts.entry(proj).or_insert(0) += 1;
            }
        }
        let projects: Vec<_> = project_counts
            .into_iter()
            .map(|(name, count)| ProjectCountDto { name, count })
            .collect();

        let selected_record_id = self
            .selection
            .selected_quick_note_record
            .as_deref()
            .filter(|id| {
                quick_records
                    .iter()
                    .any(|r| r.aggregate.recording_id == *id)
            })
            .or_else(|| {
                quick_records
                    .first()
                    .map(|r| r.aggregate.recording_id.as_str())
            });

        let mut inspectable_ids: std::collections::HashSet<&str> =
            std::collections::HashSet::with_capacity(projects.len() + 2);
        if let Some(id) = selected_record_id {
            inspectable_ids.insert(id);
        }
        if let Some(first) = quick_records.first() {
            inspectable_ids.insert(first.aggregate.recording_id.as_str());
        }
        let mut seen_inbox = false;
        let mut seen_projects: std::collections::HashSet<&str> =
            std::collections::HashSet::with_capacity(projects.len());
        for record in &quick_records {
            let id = record.aggregate.recording_id.as_str();
            if !seen_inbox && record.is_quick_note_inbox() {
                seen_inbox = true;
                inspectable_ids.insert(id);
            }
            if let Some(project) = record.project.as_deref() {
                if seen_projects.insert(project) {
                    inspectable_ids.insert(id);
                }
            }
        }

        let configured = self.text_provider_configured();
        let cards: Vec<_> = quick_records
            .iter()
            .map(|record| {
                let rec_id = record.aggregate.recording_id.as_str();
                let is_inspectable = inspectable_ids.contains(rec_id);
                let duration_ms = if Some(rec_id) == live_record_id {
                    record.aggregate.duration_ms.max(live_duration_ms)
                } else {
                    record.aggregate.duration_ms
                };
                let segments: Vec<_> = if is_inspectable {
                    record
                        .aggregate
                        .spine
                        .segments()
                        .iter()
                        .map(TranscriptLine::from)
                        .collect()
                } else {
                    record
                        .aggregate
                        .spine
                        .segments()
                        .iter()
                        .take(1)
                        .map(TranscriptLine::from)
                        .collect()
                };
                let gist = record
                    .aggregate
                    .minutes
                    .as_ref()
                    .map(|m| m.overview.trim())
                    .filter(|s| !s.is_empty());
                let topics: Vec<_> = if is_inspectable {
                    record
                        .aggregate
                        .minutes
                        .as_ref()
                        .map(|m| {
                            m.topics
                                .iter()
                                .map(|topic| {
                                    let sources: Vec<SourceView<'_>> = topic
                                        .citations
                                        .iter()
                                        .filter_map(|sid| self.source_view(rec_id, *sid))
                                        .collect();
                                    QuickNoteTopicDto {
                                        title: &topic.title,
                                        summary: &topic.summary,
                                        sources,
                                    }
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let next_steps = if is_inspectable {
                    items.for_record(rec_id)
                } else {
                    Vec::new()
                };
                let can_summarize = !record.aggregate.spine.is_empty()
                    && configured
                    && !matches!(record.analysis, AnalysisState::Pending { .. });
                QuickNoteCardDto {
                    id: rec_id,
                    title: &record.title,
                    created_at_epoch_sec: record.aggregate.created_at_epoch_sec,
                    duration_ms,
                    source: self.record_source_label(record),
                    status: self.record_status(record),
                    archived: record.is_archived(),
                    project: record.project.as_deref(),
                    is_inbox: record.is_quick_note_inbox(),
                    minutes_stale: record.is_minutes_stale(),
                    can_summarize,
                    segments,
                    gist,
                    topics,
                    next_steps,
                }
            })
            .collect();

        QuickNoteDto {
            is_active,
            can_start: self.can_start_capture_mode(capture_selection),
            source_label,
            inbox_count,
            total_count: quick_records.len(),
            projects,
            selected_record_id,
            mcp_read_note: QUICK_NOTE_MCP_READ_NOTE,
            cards,
        }
    }
}
