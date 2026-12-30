use crate::{
    capture::CaptureSelection,
    command::CaptureMode,
    device::BeanControlOwner,
    host::platform::HostPlatformKind,
    projection::{
        all_day::AllDayWorkspaceDto,
        live_minutes::{LiveMinutesWorkspaceDto, SourceView, TranscriptLine},
        WorkspaceItemDto, WorkspaceProjection,
    },
    KoeRuntime,
};
use koe_client_services::product_store::RecordHeader;
use koe_engine::product::{
    build_day_timeline, ProductRecord, RecordMode, RecordOrigin, ADJOINING_EVENT_MERGE_GAP_SEC,
};
use koe_engine::session::{ConnectionPhaseTag, TransferPhaseTag};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const QUICK_NOTE_MCP_READ_NOTE: &str =
    "外部 Agent 可通过只读 MCP 检索已保存闪记原文与已采纳行动，不会自动改写记录。";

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
    primary_hardware_kind: &'static str,
    primary_hardware_title: String,
    primary_hardware_badge: String,
    secondary_dji_ready: bool,
    source_label: String,
    source_badge: String,
    dji_state: &'static str,
    dji_badge: &'static str,
    dji_badge_tone: &'static str,
    dji_summary: Option<String>,
    dji_import_volume_id: Option<String>,
    dji_importing: bool,
    can_switch_to_dji: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    input_version: Option<u64>,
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
    segments: Vec<TranscriptLine>,
    summary_preview: Option<String>,
    gist: Option<String>,
    topics: Vec<QuickNoteTopicDto>,
    next_steps: Vec<WorkspaceItemDto<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QuickNoteTopicDto {
    title: String,
    summary: String,
    sources: Vec<SourceView>,
}

struct ModePickerCounts {
    inbox_count: usize,
    quick_note_total: usize,
    past_meeting_count: usize,
}

impl KoeRuntime {
    fn edition_steps<'a>(
        &self,
        items: &super::SourcedItems<'a>,
        read: &koe_client_services::product_store::VoiceNoteRead,
        minutes: &koe_engine::domain::MeetingMinutes,
    ) -> Vec<WorkspaceItemDto<'a>> {
        // Match final claims to physical sources. Local S1 may recur in every part.
        let members: Vec<_> = read
            .members
            .members
            .iter()
            .filter_map(|m| self.store.record_header(&m.record_id))
            .collect();
        let stored = self.store.state().items;
        items
            .for_day(&members)
            .filter_map(|step| {
                let item = stored.get(step.row.0.id)?;
                let points = match item.kind {
                    koe_engine::product::ItemKind::Task => &minutes.actions,
                    koe_engine::product::ItemKind::Memory => &minutes.decisions,
                };
                let point = points.iter().find(|point| {
                    point.claim == item.text
                        && point
                            .citations
                            .iter()
                            .map(|id| read.source(*id).map(|r| &r.source))
                            .eq(item.sources.iter().map(Some))
                })?;
                // This row also appears outside the note, where it keeps file-relative times.
                let sources = point
                    .citations
                    .iter()
                    .map(|id| self.reading_source(&read.aggregate.recording_id, *id, Some(read)))
                    .collect::<Option<Vec<_>>>()?;
                Some(WorkspaceItemDto {
                    kind: step.kind,
                    row: super::Shared::new(super::SourcedItemRowDto {
                        sources,
                        related_hint: step.row.0.related_hint.clone(),
                        ..*step.row.0
                    }),
                })
            })
            .collect()
    }

    pub(super) fn active_capture_mode_tag(&self) -> Option<CaptureMode> {
        self.capture
            .view()
            .active_mode_non_bean
            .or_else(|| self.is_bean_meeting_recording().then_some(CaptureMode::QuickNote))
    }

    pub(super) fn mode_workspaces_dto<'a>(
        &'a self,
        now: u64,
        context: &WorkspaceProjection<'a, '_>,
    ) -> ModeWorkspacesDto<'a> {
        let active_mode = self.active_capture_mode_tag();
        let quick_note = self.quick_note_workspace_dto(active_mode, context);
        let (all_day, selected_date) = self.all_day_workspace_dto(now, context);
        let (live_minutes, past_meeting_count) = self.live_minutes_workspace_dto(context);
        let today = self.local_date(now);
        let (today_events, today_ms) = if selected_date.is_some() && selected_date == today {
            (all_day.event_count, all_day.total_recorded_ms)
        } else {
            self.today_all_day_summary(today, context.records)
        };
        let picker = self.mode_picker_dto(
            active_mode,
            context.capture_selection,
            ModePickerCounts {
                inbox_count: quick_note.inbox_count,
                quick_note_total: quick_note.total_count,
                past_meeting_count,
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

    fn today_all_day_summary(
        &self,
        today: Option<chrono::NaiveDate>,
        records: &[&RecordHeader],
    ) -> (usize, u64) {
        let revision = self.store.state().revision;
        self.projection_cache
            .today_all_day_or_compute(revision, today, || {
                let mut today_headers: Vec<&RecordHeader> = records
                    .iter()
                    .copied()
                    .filter(|r| {
                        r.is_live()
                            && self.is_all_day_event(r)
                            && self.local_date(r.created_at_epoch_sec()) == today
                    })
                    .collect();
                if today_headers.is_empty() {
                    (0, 0)
                } else if today_headers.iter().all(|h| {
                    h.origin() == RecordOrigin::Bean
                        && h.duration_ms() > 0
                        && !h.has_dji_tx_lanes()
                }) {
                    today_headers.sort_by_key(|h| {
                        (
                            h.created_at_epoch_sec(),
                            h.all_day_ordinal().unwrap_or(0),
                            h.id(),
                        )
                    });
                    let mut event_count = 0usize;
                    let mut total_ms = 0u64;
                    let mut current: Option<(Option<&str>, u64)> = None;
                    for header in today_headers {
                        let active_ms = header.duration_ms();
                        let start_sec = header.created_at_epoch_sec();
                        let end_sec = start_sec.saturating_add(active_ms.div_ceil(1_000));
                        let run_id = header.all_day_run_id();
                        total_ms = total_ms.saturating_add(active_ms);
                        if let Some((cur_run, cur_end)) =
                            current.as_mut().filter(|(cur_run, cur_end)| {
                                cur_run.is_some()
                                    && *cur_run == run_id
                                    && start_sec.saturating_sub(*cur_end)
                                        <= ADJOINING_EVENT_MERGE_GAP_SEC
                            })
                        {
                            *cur_end = (*cur_end).max(end_sec);
                            let _ = cur_run;
                        } else {
                            event_count += 1;
                            current = Some((run_id, end_sec));
                        }
                    }
                    (event_count, total_ms)
                } else {
                    let hydrated: Vec<Arc<ProductRecord>> = today_headers
                        .into_iter()
                        .filter_map(|h| self.store.record(h.id()))
                        .collect();
                    let refs: Vec<&ProductRecord> = hydrated.iter().map(Arc::as_ref).collect();
                    let timeline = build_day_timeline(&refs);
                    (timeline.event_count, timeline.total_recorded_ms)
                }
            })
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
        let cap = self.capture.view();
        let dev = self.device.view();
        let can_start = capture_selection.can_start && cap.is_idle;
        let notes_active = active_mode == Some(CaptureMode::QuickNote);
        let all_day_active =
            cap.all_day_active || active_mode == Some(CaptureMode::AllDay);
        let all_day_paused = cap.all_day_active
            && (cap.mic_is_paused || (cap.all_day_is_bean && dev.ble_realtime_paused));
        let meeting_active = active_mode == Some(CaptureMode::Meeting);

        let is_pulling_offline =
            matches!(dev.ble_transfer_phase, TransferPhaseTag::PullingOffline);
        let device_busy = dev.ble_busy;
        let device_recording = dev.ble_recording_active;
        let owner = self.bean_control_owner();
        let can_release_to_phone = self.can_release_to_phone();

        let is_macos = self.platform.kind == HostPlatformKind::Macos;
        let (bean_badge, bean_badge_tone) = if owner == BeanControlOwner::Released {
            if is_macos {
                ("已让出给手机", "muted")
            } else {
                ("已释放蓝牙控制", "muted")
            }
        } else if !dev.ble_connected {
            match dev.ble_connection_phase {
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

        let dji_volumes_mounted = dev.dji_case_has_volumes;
        let dji_ready = dev.dji_audio_ready && cap.dji_audio_input_id.is_some();
        let dji_importing = dev.dji_case_importing;
        let (dji_state, dji_badge, dji_badge_tone, dji_summary, dji_import_volume_id) =
            if dji_volumes_mounted {
                let (summary, import_id) = dev.dji_case_picker_summary.clone();
                ("case_mounted", "充电仓已挂载", "info", summary, import_id)
            } else if dji_ready {
                (
                    "rx_ready",
                    "DJI 已就绪",
                    "success",
                    dev.dji_online_tx_summary.clone(),
                    None,
                )
            } else if dev.dji_connected {
                if dev.dji_audio_ready {
                    (
                        "rx_waiting_tx",
                        "等待 USB 音频",
                        "warning",
                        Some("接收器已连接，等待系统识别 DJI USB 音频输入".into()),
                        None,
                    )
                } else if dev.dji_has_charging_tx {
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
        let dji_present = dji_state != "disconnected";
        let bean_display_name = dev.ble_device_name.unwrap_or("Soundcore Work");
        let (
            primary_hardware_kind,
            primary_hardware_title,
            primary_hardware_badge,
            secondary_dji_ready,
        ) = if dev.ble_connected || capture_selection.source == "bean" {
            (
                "bean",
                bean_display_name.to_string(),
                bean_badge.to_string(),
                dev.ble_connected && dji_present,
            )
        } else if dji_present {
            (
                "dji",
                dev.dji_display_name.clone(),
                dji_badge.to_string(),
                false,
            )
        } else {
            (
                "system",
                capture_selection.label.clone(),
                capture_selection.badge.clone(),
                false,
            )
        };

        let can_switch_to_bean = can_control
            && dev.ble_connected
            && !device_busy
            && capture_selection.active_source.is_none()
            && capture_selection.source != "bean";
        let can_connect_bean = can_control && !dev.ble_connected;

        let guidance_text: String = if is_pulling_offline {
            if is_macos {
                "切回手机会暂停取回，重新连接后将从断点继续。".into()
            } else {
                "释放蓝牙控制会暂停取回，重新连接后将从断点继续。".into()
            }
        } else if capture_selection.source == "bean" {
            if !dev.ble_connected {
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
        } else if dev.dji_connected {
            if dev.dji_audio_ready {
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
        } else if dev.ble_connected && device_busy {
            if is_macos {
                "录音豆正在同步或录音，当前暂用电脑麦克风，完成后自动恢复。".into()
            } else {
                format!(
                    "录音豆正在同步或录音，当前暂用 {}，完成后自动恢复。",
                    self.platform.mic_label()
                )
            }
        } else if dev.ble_connected {
            if is_macos {
                "当前使用电脑麦克风，如需用录音豆收音可点右侧切换为录音豆。".into()
            } else {
                format!(
                    "当前使用 {}，如需用录音豆收音可点右侧切换为录音豆。",
                    self.platform.mic_label()
                )
            }
        } else if is_macos {
            format!(
                "当前使用「{}」，可连接录音豆随身记录，或直接打开下方模式开关。",
                capture_selection.label
            )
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
            primary_hardware_kind,
            primary_hardware_title,
            primary_hardware_badge,
            secondary_dji_ready,
            source_label: capture_selection.label.clone(),
            source_badge: capture_selection.badge.clone(),
            dji_state,
            dji_badge,
            dji_badge_tone,
            dji_summary,
            dji_import_volume_id,
            dji_importing,
            can_switch_to_dji,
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
            window,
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
                    .view()
                    .ble_device_name
                    .map(str::to_owned)
                    .unwrap_or_else(|| capture_selection.label.clone())
            }
        } else {
            capture_selection.label.clone()
        };

        let quick_records: Vec<&RecordHeader> = records
            .iter()
            .copied()
            .filter(|r| {
                r.is_live()
                    && !r.is_archived()
                    && (r.mode() == RecordMode::QuickNote
                        || self.store.voice_note_for_record(r.id()).is_some())
            })
            .collect();
        let inbox_count = quick_records
            .iter()
            .filter(|r| r.project().is_none())
            .count();

        let mut project_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for rec in &quick_records {
            if let Some(proj) = rec.project() {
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
            .map(|id| self.entry_id(id))
            .filter(|id| quick_records.iter().any(|r| r.id() == *id))
            .or_else(|| quick_records.first().map(|r| r.id()));

        let mut inspectable_ids: std::collections::HashSet<&str> =
            std::collections::HashSet::with_capacity(projects.len() + 2);
        if let Some(id) = selected_record_id {
            inspectable_ids.insert(id);
        }
        if let Some(first) = quick_records.first() {
            inspectable_ids.insert(first.id());
        }
        let mut seen_inbox = false;
        let mut seen_projects: std::collections::HashSet<&str> =
            std::collections::HashSet::with_capacity(projects.len());
        for record in &quick_records {
            let id = record.id();
            if !seen_inbox && record.project().is_none() {
                seen_inbox = true;
                inspectable_ids.insert(id);
            }
            if let Some(project) = record.project() {
                if seen_projects.insert(project) {
                    inspectable_ids.insert(id);
                }
            }
        }

        let configured = self.text_provider_configured();
        let visible_quick_records = window.filter_records(&quick_records, Some(&inspectable_ids));
        let cards: Vec<_> = visible_quick_records
            .iter()
            .map(|record| {
                let rec_id = record.id();
                let is_inspectable = inspectable_ids.contains(rec_id);
                let duration_ms = self.entry_duration_ms(record, live_record_id, live_duration_ms);
                let edition = self.uses_voice_note_edition(record);
                let local = is_inspectable.then(|| self.store.record(rec_id)).flatten();
                let input_version = self.reading_input_version(record, true, local.as_deref());
                let mut next_steps = if is_inspectable && !edition {
                    items.for_record(rec_id)
                } else {
                    Vec::new()
                };
                let (segments, topics) = if is_inspectable {
                    match local {
                        Some(hydrated) => {
                            if record.is_minutes_stale() {
                                let stored = self.store.state().items;
                                next_steps.retain(|step| {
                                    !stored
                                        .get(step.row.0.id)
                                        .is_some_and(|item| hydrated.is_stale_note_candidate(item))
                                });
                            }
                            let reading = self.entry_reading(record, &hydrated);
                            let read = reading.as_ref().map(|(_, read)| read);
                            let hydrated = reading
                                .as_ref()
                                .map_or(hydrated.as_ref(), |(whole, _)| whole);
                            if let (Some(read), Some(minutes)) = (read, &hydrated.aggregate.minutes) {
                                next_steps = self.edition_steps(items, read, minutes);
                            }
                            let (segments, _) = self.reading_transcript(record, hydrated, read);
                            let topics = hydrated
                                .aggregate
                                .minutes
                                .as_ref()
                                .filter(|_| {
                                    read.is_some() || (!edition && !record.is_minutes_stale())
                                })
                                .map(|m| {
                                    m.topics
                                        .iter()
                                        .map(|topic| {
                                            let sources: Vec<SourceView> = topic
                                                .citations
                                                .iter()
                                                .filter_map(|sid| {
                                                    self.reading_source(rec_id, *sid, read)
                                                })
                                                .collect();
                                            QuickNoteTopicDto {
                                                title: topic.title.clone(),
                                                summary: topic.summary.clone(),
                                                sources,
                                            }
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            (segments, topics)
                        }
                        None => (Vec::new(), Vec::new()),
                    }
                } else if record.segment_count() > 0 {
                    let segments = self
                        .store
                        .first_segment(rec_id)
                        .into_iter()
                        .map(|seg| TranscriptLine::from(&seg))
                        .collect();
                    (segments, Vec::new())
                } else {
                    (Vec::new(), Vec::new())
                };
                let summary = self.current_minutes_summary(record);
                let summary_preview = summary
                    .as_ref()
                    .and_then(|m| super::records::summary_preview(record.title(), m));
                let gist = summary
                    .map(|m| m.overview)
                    .filter(|s| !s.is_empty());
                let can_summarize = configured
                    && !self.has_summary_review(record)
                    && record.segment_count() > 0
                    && !record.is_analysis_pending()
                    && self.voice_note_members_ready(rec_id);
                QuickNoteCardDto {
                    input_version,
                    id: rec_id,
                    title: record.title(),
                    created_at_epoch_sec: self.entry_created_at(record),
                    duration_ms,
                    source: self.record_source_label(record),
                    status: self.record_status(record),
                    archived: record.is_archived(),
                    project: record.project(),
                    is_inbox: record.project().is_none(),
                    minutes_stale: !edition && record.is_minutes_stale(),
                    can_summarize,
                    segments,
                    summary_preview,
                    gist,
                    topics,
                    next_steps,
                }
            })
            .collect();

        QuickNoteDto {
            is_active,
            can_start: capture_selection.can_start && self.capture.view().is_idle,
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
