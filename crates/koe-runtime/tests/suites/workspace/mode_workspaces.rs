#![allow(clippy::unwrap_used, clippy::expect_used)]

use koe_client_services::product_store::ProductStore;
use koe_engine::{
    minutes::parse_meeting_minutes_json,
    product::{
        AllDaySegment, AnalysisStage, CaptureLaneRecord, CaptureSpan, ItemKind, RecordMode,
        RecordOrigin, ReviewDecision, SourceRef,
    },
};
use koe_runtime::KoeRuntime;
use serde_json::{json, Value};

use super::common::{dispatch_ok, dispatch_raw, finish_mic_capture, Sandbox};

const NOW: u64 = 1_768_478_400;

fn new_sandbox() -> Sandbox {
    Sandbox::new("koe-mode-ws")
}

fn runtime() -> (KoeRuntime, Sandbox) {
    let sb = new_sandbox();
    let rt = sb.open();
    (rt, sb)
}

fn send_at(runtime: &mut KoeRuntime, now: u64, command: Value) -> Value {
    dispatch_ok(runtime, command, now)
}

fn send_raw_at(runtime: &mut KoeRuntime, now: u64, command: Value) -> Value {
    dispatch_raw(runtime, command, now)
}

fn add_summary(w: &mut koe_engine::product::ProductWorkspace, id: &str, json_str: &str) {
    let key = w.begin_analysis(id, AnalysisStage::Summarizing).unwrap();
    let mins = parse_meeting_minutes_json(json_str, &w.record(id).unwrap().aggregate.spine).unwrap();
    w.complete_summary(&key, mins).unwrap();
}

#[test]
fn pure_navigation_across_all_mode_workspaces_has_zero_session_or_host_side_effects() {
    let (mut rt, _sb) = runtime();
    let initial: Value = serde_json::from_str(&rt.snapshot_json(NOW)).unwrap();
    let initial_auto_connect = initial["device"]["autoConnect"].clone();

    for section in ["notes", "all_day", "live_minutes", "today"] {
        let snap = send_at(&mut rt, NOW, json!({ "type": "navigate", "section": section }));
        assert_eq!(snap["section"], section);
        assert_eq!(snap["device"]["autoConnect"], initial_auto_connect);
        assert!(snap["activeCapture"].is_null());
    }
}

#[test]
fn mode_stamping_stay_on_page_session_exclusivity_and_archived_filtering() {
    let (mut rt, _sb) = runtime();

    send_at(&mut rt, NOW, json!({ "type": "navigate", "section": "notes" }));
    let saved = send_at(
        &mut rt,
        NOW + 1,
        json!({ "type": "create_note", "title": "页内保存闪记", "text": "直接留在随心闪记页", "stayOnPage": true }),
    );
    assert_eq!(saved["section"], "notes", "stayOnPage must keep user on notes");
    assert_eq!(saved["notice"], "记录已保存");
    let stayed_id = saved["workspaces"]["quickNote"]["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();
    for ws in ["quickNote", "allDay", "liveMinutes"] {
        assert_eq!(saved["workspaces"][ws]["canStart"], true);
    }

    let back_to_picker = send_at(&mut rt, NOW + 1, json!({ "type": "back" }));
    assert_eq!(back_to_picker["section"], "today", "stayOnPage must not push Detail onto back stack");
    assert_eq!(back_to_picker["canGoBack"], false);

    let archived = send_at(
        &mut rt,
        NOW + 2,
        json!({ "type": "set_record_archived", "recordId": stayed_id, "archived": true }),
    );
    assert_eq!(archived["workspaces"]["quickNote"]["totalCount"], 0);
    assert_eq!(archived["workspaces"]["quickNote"]["cards"], json!([]));

    let created = send_at(
        &mut rt,
        NOW + 3,
        json!({ "type": "create_note", "title": "灵感卡片", "text": "第一条闪记内容" }),
    );
    let note_id = created["selectedRecordId"].as_str().unwrap().to_owned();
    assert_eq!(created["detail"]["mode"], "quick_note");
    assert!(created["detail"]["project"].is_null());
    assert!(created["records"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == note_id && r["mode"] == "quick_note"));
    send_at(&mut rt, NOW + 3, json!({ "type": "navigate", "section": "today" }));

    let meeting_started = send_at(
        &mut rt,
        NOW + 4,
        json!({ "type": "start_capture_mode", "mode": "meeting", "stayOnPage": true }),
    );
    assert_eq!(meeting_started["section"], "today", "stayOnPage must keep Mode Picker on today");
    let picker_cards = meeting_started["workspaces"]["picker"]["cards"].as_array().unwrap();
    assert_eq!(picker_cards.len(), 3);
    let active_cards: Vec<&Value> = picker_cards
        .iter()
        .filter(|c| c["isSessionActive"] == true)
        .collect();
    assert_eq!(active_cards.len(), 1, "at most one mode card may be active");
    assert_eq!(active_cards[0]["id"], "live_minutes");
    assert_eq!(active_cards[0]["canToggleSession"], true);
    for ws in ["quickNote", "allDay", "liveMinutes"] {
        assert_eq!(meeting_started["workspaces"][ws]["canStart"], false);
    }

    let meeting_id = meeting_started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let saved_meeting = finish_mic_capture(&mut rt, &meeting_started, NOW + 4);
    let meeting_row = saved_meeting["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == meeting_id)
        .unwrap();
    assert_eq!(meeting_row["mode"], "meeting");

    let jump_meeting = send_at(&mut rt, NOW + 20, json!({ "type": "start_capture_mode", "mode": "meeting" }));
    assert_eq!(jump_meeting["section"], "live_minutes");
    let _ = finish_mic_capture(&mut rt, &jump_meeting, NOW + 20);

    let final_snap = send_at(&mut rt, NOW + 30, json!({ "type": "select_record", "recordId": note_id }));
    assert_eq!(final_snap["detail"]["mode"], "quick_note");
}

#[test]
fn quick_note_projects_inbox_counts_selection_and_reload_persistence() {
    let sb = new_sandbox();
    let note_a_id;
    let note_b_id;
    {
        let mut rt = sb.open();
        note_a_id = send_at(
            &mut rt,
            NOW,
            json!({ "type": "create_note", "title": "闪记 A", "text": "收件箱想法 A" }),
        )["selectedRecordId"]
            .as_str()
            .unwrap()
            .to_owned();
        let b = send_at(
            &mut rt,
            NOW + 5,
            json!({ "type": "create_note", "title": "闪记 B", "text": "收件箱想法 B" }),
        );
        note_b_id = b["selectedRecordId"].as_str().unwrap().to_owned();

        assert_eq!(b["workspaces"]["quickNote"]["inboxCount"], 2);
        assert_eq!(b["workspaces"]["quickNote"]["totalCount"], 2);
        assert_eq!(b["workspaces"]["quickNote"]["selectedRecordId"], note_b_id);
        assert!(b["workspaces"]["quickNote"]["mcpReadNote"].as_str().unwrap().contains("只读 MCP"));

        let assigned = send_at(
            &mut rt,
            NOW + 6,
            json!({ "type": "set_record_project", "recordId": note_a_id, "project": "  Koe 架构评审  " }),
        );
        assert_eq!(assigned["notice"], "已更新项目归类");
        assert_eq!(assigned["workspaces"]["quickNote"]["inboxCount"], 1);
        assert_eq!(
            assigned["workspaces"]["quickNote"]["projects"],
            json!([{ "name": "Koe 架构评审", "count": 1 }])
        );
        assert_eq!(
            send_at(&mut rt, NOW + 7, json!({ "type": "select_quick_note_record", "recordId": note_a_id }))
                ["workspaces"]["quickNote"]["selectedRecordId"],
            note_a_id
        );
    }

    let mut reopened = sb.open();
    let snap: Value = serde_json::from_str(&reopened.snapshot_json(NOW + 10)).unwrap();
    assert_eq!(snap["workspaces"]["quickNote"]["inboxCount"], 1);
    let card_a = snap["workspaces"]["quickNote"]["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == note_a_id)
        .unwrap();
    assert_eq!(card_a["project"], "Koe 架构评审");
    assert_eq!(card_a["isInbox"], false);

    send_at(&mut reopened, NOW + 11, json!({ "type": "select_quick_note_record", "recordId": note_a_id }));
    let trashed = send_at(&mut reopened, NOW + 12, json!({ "type": "trash_record", "recordId": note_a_id }));
    assert_eq!(trashed["workspaces"]["quickNote"]["selectedRecordId"], note_b_id);
}

#[test]
fn all_day_workspace_projects_merged_events_pauses_gaps_and_grounded_review() {
    let sb = new_sandbox();
    {
        let mut store = ProductStore::open(&sb.0).unwrap();
        store
            .transact(|w| {
                w.insert_record("ad-1".into(), "录音 1".into(), RecordOrigin::Microphone, 0, NOW, 120_000)?;
                w.group_all_day("ad-1", AllDaySegment { run_id: "day-run-1".into(), ordinal: 1 })?;
                let s1 = w.append_transcript("ad-1", "上午讨论接口契约与测试边界", 0, 30_000, "asr")?;
                add_summary(
                    w,
                    "ad-1",
                    r#"{"schemaVersion":2,"title":"接口契约评审","overview":"明确了跨层 JSON 契约","topics":[{"text":"接口契约评审","summary":"保持 C ABI v2 不变","sources":["S1"]}],"decisions":[{"text":"采用单一 workspaces 投影信封","sources":["S1"]}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                );
                w.propose_item(
                    ItemKind::Task,
                    "补齐全天时间线回退测试",
                    vec![SourceRef { record_id: "ad-1".into(), segment_id: s1 }],
                )?;
                w.insert_record("ad-3".into(), "下午同步".into(), RecordOrigin::Microphone, 0, NOW + 600, 60_000)?;
                w.group_all_day("ad-3", AllDaySegment { run_id: "day-run-2".into(), ordinal: 1 })?;
                w.append_transcript("ad-3", "下午复盘进度", 0, 20_000, "asr")?;
                w.set_capture_lanes(
                    "ad-3",
                    vec![CaptureLaneRecord {
                        lane: "microphone".into(),
                        timeline: vec![
                            CaptureSpan { epoch: 0, start_ns: 0, sample_offset: 0, sample_count: 480_000 },
                            CaptureSpan { epoch: 1, start_ns: 35_000_000_000, sample_offset: 480_000, sample_count: 480_000 },
                        ],
                        asset_id: Some("ad-3".into()),
                        sample_rate: Some(16_000),
                        duration_ms: 60_000,
                        interruption: None,
                    }],
                )?;
                Ok(())
            })
            .unwrap();
    }

    let mut rt = sb.open();
    let snap: Value = serde_json::from_str(&rt.snapshot_json(NOW + 700)).unwrap();
    let all_day = &snap["workspaces"]["allDay"];
    // Detailed timeline merge/pause/gap arithmetic is covered by koe-engine::product_mode_workspaces.
    assert_eq!(all_day["eventCount"], 3);
    assert_eq!(all_day["pauseCount"], 1);
    assert_eq!(all_day["gapCount"], 1);
    assert_eq!(all_day["reviewTasks"].as_array().unwrap().len(), 1);
    assert_eq!(all_day["reviewDecisions"].as_array().unwrap().len(), 1);
    assert!(all_day["dailyReview"]["overview"].as_str().unwrap().contains("明确了跨层 JSON 契约"));

    let bad = send_raw_at(&mut rt, NOW + 701, json!({ "type": "select_all_day_date", "date": "2026/99/99" }));
    assert_eq!(bad["error"], "日期格式无效");

    let empty_day = send_at(&mut rt, NOW + 702, json!({ "type": "select_all_day_date", "date": "2020-01-02" }));
    assert_eq!(empty_day["workspaces"]["allDay"]["selectedDate"], "2020-01-02");
    assert_eq!(empty_day["workspaces"]["allDay"]["spans"], json!([]));
    assert!(empty_day["workspaces"]["allDay"]["dailyReview"].is_null(), "empty day must not fabricate dailyReview");
}

#[test]
fn export_workspace_markdown_supports_record_and_all_day() {
    let sb = new_sandbox();
    {
        let mut store = ProductStore::open(&sb.0).unwrap();
        store
            .transact(|w| {
                w.insert_record("qn-exp".into(), "导出测试闪记".into(), RecordOrigin::Note, 0, NOW, 0)?;
                w.set_record_mode("qn-exp", RecordMode::QuickNote)?;
                w.append_transcript("qn-exp", "这是第一段原始文字。", 0, 0, "manual")?;
                w.insert_record("ad-exp".into(), "上午站会".into(), RecordOrigin::Microphone, 0, NOW, 60_000)?;
                w.group_all_day("ad-exp", AllDaySegment { run_id: "run-exp".into(), ordinal: 1 })?;
                w.append_transcript("ad-exp", "全天切片原文行", 0, 10_000, "asr")?;
                Ok(())
            })
            .unwrap();
    }

    let mut rt = sb.open();
    let initial: Value = serde_json::from_str(&rt.snapshot_json(NOW)).unwrap();
    let selected_date = initial["workspaces"]["allDay"]["selectedDate"].as_str().unwrap().to_owned();

    // Formatting order & includeAnalysis/includeSources flags covered by koe-engine::product_mode_workspaces.
    let record_path = sb.0.join("qn.md");
    let exported = send_at(
        &mut rt,
        NOW,
        json!({ "type": "export_workspace_markdown", "recordId": "qn-exp", "path": record_path }),
    );
    assert_eq!(exported["notice"], "已导出 Markdown");
    assert!(std::fs::read_to_string(&record_path).unwrap().contains("这是第一段原始文字。"));

    let day_path = sb.0.join("day.md");
    let day_exported = send_at(
        &mut rt,
        NOW,
        json!({ "type": "export_workspace_markdown", "date": selected_date, "path": day_path }),
    );
    assert_eq!(day_exported["notice"], "已导出当日记录 Markdown");
    let day_md = std::fs::read_to_string(&day_path).unwrap();
    assert!(day_md.contains("# 全天听记") && day_md.contains("全天切片原文行"));
}

#[test]
fn live_minutes_workspace_isolation_consolidation_chronological_export_and_retry() {
    let sb = new_sandbox();
    {
        let mut store = ProductStore::open(&sb.0).unwrap();
        store
            .transact(|w| {
                w.insert_record("qn-only".into(), "非会议闪记".into(), RecordOrigin::Note, 0, NOW, 0)?;
                w.set_record_mode("qn-only", RecordMode::QuickNote)?;
                w.append_transcript("qn-only", "闪记文本", 0, 0, "manual")?;

                w.insert_record("mtg-1".into(), "架构周会".into(), RecordOrigin::Microphone, 0, NOW, 100_000)?;
                w.set_record_mode("mtg-1", RecordMode::Meeting)?;
                let _s1 = w.append_transcript("mtg-1", "先过一下引擎层覆盖率指标", 0, 50_000, "asr")?;
                let s2 = w.append_transcript("mtg-1", "确认会后整理与实时整理分层", 50_000, 80_000, "asr")?;
                add_summary(
                    w,
                    "mtg-1",
                    r#"{"schemaVersion":2,"title":"架构周会","overview":"完成会议纪要覆盖率定义","topics":[{"text":"覆盖率指标","summary":"转写覆盖率与纪要引用覆盖率分开展示","sources":["S1"]}],"decisions":[{"text":"往期会议在空闲时直接可回看","sources":["S2"]}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                );
                let item_id = w.propose_item(
                    ItemKind::Task,
                    "验证窄窗口单栏切换",
                    vec![SourceRef { record_id: "mtg-1".into(), segment_id: s2 }],
                )?;
                w.review_item(&item_id, ReviewDecision::Accept)?;

                w.insert_record("mtg-stale".into(), "待重算会议".into(), RecordOrigin::Microphone, 0, NOW + 10, 60_000)?;
                w.set_record_mode("mtg-stale", RecordMode::Meeting)?;
                w.set_record_project("mtg-stale", Some("专项评审"))?;
                let ms1 = w.append_transcript("mtg-stale", "初始会议句子", 0, 20_000, "asr")?;
                add_summary(
                    w,
                    "mtg-stale",
                    r#"{"schemaVersion":2,"title":"待重算会议","overview":"初版纪要","topics":[{"text":"议题","summary":"初版摘要","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                );
                w.edit_segment_text(
                    &SourceRef { record_id: "mtg-stale".into(), segment_id: ms1 },
                    "修改后的会议句子",
                )?;

                for (id, title, ts, ord, text, ov, dec) in [
                    ("z-morning", "早间记录", NOW + 20, 1, "早上八点讨论", "早间复盘总览", "早间先定目标"),
                    ("a-afternoon", "午后记录", NOW + 400, 2, "下午两点讨论", "午后推进总览", "午后确认排期"),
                ] {
                    w.insert_record(id.into(), title.into(), RecordOrigin::Microphone, 0, ts, 60_000)?;
                    w.group_all_day(id, AllDaySegment { run_id: "day-sort".into(), ordinal: ord })?;
                    w.append_transcript(id, text, 0, 10_000, "asr")?;
                    add_summary(
                        w,
                        id,
                        &format!(
                            r#"{{"schemaVersion":2,"title":"{title}","overview":"{ov}","topics":[],"decisions":[{{"text":"{dec}","sources":["S1"]}}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}}"#
                        ),
                    );
                }
                Ok(())
            })
            .unwrap();
    }

    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(640, 16000).to_vec();
    wav.extend(vec![0u8; 640]);
    std::fs::create_dir_all(sb.0.join("audio")).unwrap();
    std::fs::write(sb.0.join("audio").join("mtg-stale.wav"), &wav).unwrap();

    let mut rt = sb.open();
    let idle_snap: Value = serde_json::from_str(&rt.snapshot_json(NOW + 500)).unwrap();
    assert!(idle_snap.get("liveMinutes").is_none(), "top-level legacy liveMinutes key must be absent");
    assert_eq!(idle_snap["workspaces"]["liveMinutes"]["isActive"], false);
    assert_eq!(idle_snap["workspaces"]["liveMinutes"]["selectedRecordId"], "mtg-stale");
    assert_eq!(idle_snap["workspaces"]["liveMinutes"]["pastMeetings"].as_array().unwrap().len(), 2);
    assert_eq!(idle_snap["workspaces"]["liveMinutes"]["coverage"]["consolidationStage"], "stale");
    assert_eq!(idle_snap["workspaces"]["liveMinutes"]["finalSections"], json!([]));

    let reject = send_raw_at(&mut rt, NOW + 500, json!({ "type": "select_live_minutes_record", "recordId": "qn-only" }));
    assert!(!reject["error"].is_null(), "select_live_minutes_record must reject non-Meeting records");

    let lm1 = &send_at(&mut rt, NOW + 501, json!({ "type": "select_live_minutes_record", "recordId": "mtg-1" }))
        ["workspaces"]["liveMinutes"];
    assert_eq!(lm1["coverage"]["transcriptPercent"], 80);
    assert_eq!(lm1["coverage"]["minutesPercent"], 100);
    assert_eq!(lm1["coverage"]["consolidationStage"], "ready");
    assert!(!lm1["finalSections"].as_array().unwrap().is_empty());
    let items = lm1["actionItems"].as_array().unwrap();
    assert!(items.iter().any(|i| i["kind"] == "task" && i["state"] == "accepted" && i["text"] == "验证窄窗口单栏切换"));
    assert!(items.iter().any(|i| i["kind"] == "memory" && i["state"] == "proposed"));

    let active_mtg = send_at(&mut rt, NOW + 502, json!({ "type": "start_capture_mode", "mode": "meeting", "stayOnPage": true }));
    let active_id = active_mtg["workspaces"]["liveMinutes"]["activeRecordId"].as_str().unwrap().to_owned();
    assert!(!active_mtg["workspaces"]["liveMinutes"]["pastMeetings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == active_id));
    let _ = finish_mic_capture(&mut rt, &active_mtg, NOW + 502);

    let selected_date = idle_snap["workspaces"]["allDay"]["selectedDate"].as_str().unwrap().to_owned();
    let day_export_path = sb.0.join("sorted-day.md");
    send_at(
        &mut rt,
        NOW + 505,
        json!({ "type": "export_workspace_markdown", "date": selected_date, "path": day_export_path, "includeAnalysis": true, "includeSources": false }),
    );
    let day_md = std::fs::read_to_string(&day_export_path).unwrap();
    assert!(day_md.find("早间先定目标").unwrap() < day_md.find("午后确认排期").unwrap());
    assert!(day_md.find("早间复盘总览").unwrap() < day_md.find("午后推进总览").unwrap());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    send_at(
        &mut rt,
        NOW + 510,
        json!({ "type": "configure_provider", "apiKey": "policy-fixture", "model": "fixture", "asrEndpoint": format!("ws://{}", listener.local_addr().unwrap()) }),
    );
    send_at(&mut rt, NOW + 510, json!({ "type": "configure_speech", "engine": "cloud" }));
    let retried = send_at(&mut rt, NOW + 511, json!({ "type": "transcribe", "recordId": "mtg-stale" }));
    assert!(retried["selectedRecordId"].as_str().unwrap().starts_with("mtg-stale-retry-"));
    assert_eq!(retried["detail"]["mode"], "meeting");
    assert_eq!(retried["detail"]["project"], "专项评审");
}
