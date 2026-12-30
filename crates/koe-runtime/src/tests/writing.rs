use super::common::{
    accept_provider_request, command_at, poll_timers_until, read_http_request, Sandbox, NOW,
};
use crate::KoeRuntime;
use koe_engine::minutes::parse_meeting_minutes_json;
use koe_engine::product::{AnalysisStage, ItemKind, RecordOrigin, ReviewDecision, ReviewState};
use serde_json::{json, Value};
use std::io::Write;
use std::net::TcpListener;
use std::time::Duration;

pub(super) fn original(dir: &Sandbox) -> KoeRuntime {
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        w.insert_record("read".into(), "读书讨论".into(), RecordOrigin::ImportedAudio, 0, NOW, 40_000)?;
        for (i,text) in ["周五提交报告", "联系编辑", "核对页码", "整理附录", "确认授权"].iter().enumerate() {
            w.append_transcript("read", text, i as u64 * 1000, i as u64 * 1000 + 950, "test")?;
        }
        let key = w.begin_analysis("read", AnalysisStage::Summarizing)?;
        let old = json!({
            "schemaVersion":2,"title":"旧稿","overview":"周五提交报告",
            "topics":[{"text":"提交报告","sources":["S1"]}],
            "organized":[{"text":"周五提交报告，联系编辑，安排终校。","sources":["S1","S2"]},
                         {"text":"核对页码并审阅索引","sources":["S3"]}],
            "actions":[{"text":"周五提交报告","sources":["S1"]},{"text":"联系编辑","sources":["S2"]},
                      {"text":"核对页码","sources":["S3"]}, {"text":"确认授权","sources":["S5"]}]
        });
        let minutes = parse_meeting_minutes_json(&old.to_string(), &w.record("read").unwrap().aggregate.spine).unwrap();
        w.complete_summary(&key, minutes)?;
        let id = |text| w.items().values().find(|i| i.text == text).unwrap().id.clone();
        let completed = id("联系编辑");
        let edited = id("核对页码");
        w.review_item(&completed, ReviewDecision::Accept)?;
        w.complete_task(&completed, true)?;
        w.edit_item(&edited, "人工核对页码", None)?;
        Ok(())
    }).unwrap();
    select(&mut rt);
    rt
}

fn select(rt: &mut KoeRuntime) -> Value {
    command_at(rt, json!({"type":"select_record","recordId":"read"}), NOW)
}

fn send(rt: &mut KoeRuntime, message: Value) -> Value {
    serde_json::from_str(&rt.dispatch_json(&message.to_string(), NOW)).unwrap()
}

fn regenerate(rt: &mut KoeRuntime) -> Value {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    command_at(
        rt,
        json!({"type":"configure_provider","model":"fixture","chatEndpoint":format!("http://{}/chat/completions", server.local_addr().unwrap())}),
        NOW,
    );
    command_at(rt, json!({"type":"summarize","recordId":"read"}), NOW);
    let mut stream = accept_provider_request(rt, &server);
    assert!(read_http_request(&mut stream).contains("周五提交报告"));
    let minutes = json!({"schemaVersion":2,"title":"新稿","overview":"整理附录",
        "topics":[{"text":"附录","sources":["S4"]}],
        "chapters":[{"title":"报告","start":"S1"},{"title":"附录","start":"S4"}],
        "organized":[{"text":"整理附录，提交报告。","sources":["S4","S1"]}],
        "actions":[{"text":"整理附录","sources":["S4"]}],
        "decisions":[{"text":"周五提交报告","sources":["S1"]}]
    });
    let body = json!({"choices":[{"message":{"content":minutes.to_string()}}]}).to_string();
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(),body).unwrap();
    drop(stream);
    poll_timers_until(rt, 0, NOW, Duration::from_secs(10), |r| {
        !r.processing.has_pending_summary("read")
    })
}

fn approve(writing: &Value, accept: bool, ids: Value) -> Value {
    json!({"type":"review_summary","recordId":"read","inputVersion":writing["inputVersion"],
        "draftId":writing["review"]["draftId"],"accept":accept,"acceptedChangeIds":ids})
}

#[test]
fn editing_is_independent_of_the_transcript_and_conflicting_edits_are_rejected() {
    let dir = Sandbox::new("koe-writing-edit");
    let mut rt = original(&dir);
    let detail = rt.snapshot(NOW)["detail"].clone();
    let writing = &detail["writing"];
    assert_eq!(writing["paragraphs"][0]["citations"], json!(["S1", "S2"]));
    let edit = json!({"type":"edit_organized_text","recordId":"read","inputVersion":writing["inputVersion"],
        "revision":writing["revision"],"text":"用户改写的文章\n\n保留分段。"});
    let saved = command_at(&mut rt, edit.clone(), NOW);
    assert_eq!(saved["detail"]["writing"]["edited"], true);
    assert_eq!(saved["detail"]["writing"]["paragraphs"], json!([]));
    assert_eq!(saved["detail"]["segments"], detail["segments"]);
    assert_eq!(
        saved["detail"]["structuredMinutes"],
        detail["structuredMinutes"]
    );
    assert!(send(&mut rt, edit)["error"].is_string());
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(
        select(&mut rt)["detail"]["writing"]["text"],
        "用户改写的文章\n\n保留分段。"
    );
}

#[test]
fn regeneration_is_a_durable_diff_until_selected_changes_are_applied() {
    let dir = Sandbox::new("koe-writing-preview");
    let mut rt = original(&dir);
    let before = rt.store.state().items.clone();
    let first = rt.snapshot(NOW)["detail"]["writing"].clone();
    assert!(first.is_object());
    command_at(
        &mut rt,
        json!({"type":"edit_organized_text","recordId":"read","inputVersion":first["inputVersion"],"revision":first["revision"],"text":"保留我的稿件"}),
        NOW,
    );
    let generated = regenerate(&mut rt);
    assert_eq!(generated["detail"]["structuredMinutes"]["title"], "旧稿");
    assert_eq!(&before, rt.store.state().items);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let snap = select(&mut rt);
    let writing = &snap["detail"]["writing"];
    assert_eq!(writing["review"]["newTitle"], "新稿");
    let changes = writing["review"]["changes"].as_array().unwrap();
    for kind in ["added", "removed", "reclassified"] {
        assert!(changes.iter().any(|c| c["kind"] == kind), "{changes:?}");
    }
    let selected: Vec<_> = changes
        .iter()
        .filter(|c| c["kind"] != "added")
        .map(|c| c["id"].clone())
        .collect();
    assert!(send(&mut rt, approve(writing, true, json!(["bad"])))["error"].is_string());
    let submit = approve(writing, true, json!(selected));
    let applied = command_at(&mut rt, submit.clone(), NOW);
    assert_eq!(applied["detail"]["writing"]["text"], "保留我的稿件");
    assert_eq!(applied["detail"]["structuredMinutes"]["title"], "新稿");
    assert_eq!(
        applied["detail"]["structuredMinutes"]["chapters"][1]["segmentId"],
        "S4"
    );
    assert!(applied["detail"]["writing"]["review"].is_null());
    let items = rt.store.state().items;
    assert!(items
        .values()
        .any(|i| i.text == "周五提交报告" && i.kind == ItemKind::Memory));
    assert!(items.values().any(|i| i.text == "联系编辑" && i.completed));
    assert!(items.values().any(|i| i.text == "人工核对页码"));
    assert!(!items.values().any(|i| i.text == "确认授权"
        || i.text == "整理附录"
        || (i.text == "周五提交报告" && i.kind == ItemKind::Task)));
    assert!(send(&mut rt, submit)["error"].is_string());
}

#[test]
fn discard_and_transcript_changes_invalidate_unapplied_reviews() {
    let dir = Sandbox::new("koe-writing-stale");
    let mut rt = original(&dir);
    let snap = regenerate(&mut rt);
    let draft = &snap["detail"]["writing"];
    let kept = command_at(&mut rt, approve(draft, false, json!([])), NOW);
    assert!(kept["detail"]["writing"]["review"].is_null());
    assert_eq!(kept["detail"]["structuredMinutes"]["title"], "旧稿");
    let snap = regenerate(&mut rt);
    let stale = approve(&snap["detail"]["writing"], true, json!([]));
    command_at(
        &mut rt,
        json!({"type":"edit_segment_text","recordId":"read","segmentId":"S1","text":"原文已校正"}),
        NOW,
    );
    assert!(send(&mut rt, stale)["error"].is_string());
    assert!(rt.snapshot(NOW)["detail"]["writing"]["review"].is_null());
}

#[test]
fn published_prose_is_searchable_by_its_own_words_and_unique_source_after_reopen() {
    let dir = Sandbox::new("koe-writing-source-search");
    let mut rt = original(&dir);
    let check = |rt: &mut KoeRuntime| {
        let result = command_at(rt, json!({"type":"search_records","query":"审阅索引"}), NOW);
        let hit = &result["recordSearch"]["hits"][0];
        assert_eq!(hit["category"], "summary");
        assert_eq!(hit["matchedSegmentId"], "S3");
        assert_eq!(hit["startMs"], 2000);
    };
    check(&mut rt);
    drop(rt);
    let mut reopened = KoeRuntime::open(&dir.0).unwrap();
    check(&mut reopened);
    let result = command_at(
        &mut reopened,
        json!({"type":"search_records","query":"安排终校"}),
        NOW,
    );
    let hit = &result["recordSearch"]["hits"][0];
    assert_eq!(hit["category"], "summary");
    assert!(hit["matchedSegmentId"].is_null());
    assert!(hit["startMs"].is_null());
    let writing = select(&mut reopened)["detail"]["writing"].clone();
    command_at(
        &mut reopened,
        json!({"type":"edit_organized_text","recordId":"read",
        "inputVersion":writing["inputVersion"], "revision":writing["revision"], "text":"我的手稿"}),
        NOW,
    );
    let result = command_at(
        &mut reopened,
        json!({"type":"search_records","query":"审阅索引"}),
        NOW,
    );
    assert_eq!(result["recordSearch"]["totalHits"], 0);
}

#[test]
fn standalone_summary_and_edited_prose_are_discoverable_without_inventing_citations() {
    let dir = Sandbox::new("koe-writing-search");
    let mut rt = original(&dir);
    let result = command_at(
        &mut rt,
        json!({"type":"search_records","query":"旧稿"}),
        NOW,
    );
    let hit = &result["recordSearch"]["hits"][0];
    assert_eq!(hit["category"], "summary");
    assert!(hit["matchedSegmentId"].is_null());
    let writing = select(&mut rt)["detail"]["writing"].clone();
    command_at(
        &mut rt,
        json!({"type":"edit_organized_text","recordId":"read","inputVersion":writing["inputVersion"],
        "revision":writing["revision"],"text":"初春的调研计划"}),
        NOW,
    );
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let result = command_at(
        &mut rt,
        json!({"type":"search_records","query":"初春"}),
        NOW,
    );
    let hit = &result["recordSearch"]["hits"][0];
    assert_eq!(hit["category"], "summary");
    assert!(hit["matchedSegmentId"].is_null());
}

#[test]
fn declining_model_changes_does_not_recreate_a_manually_edited_task() {
    let dir = Sandbox::new("koe-writing-keep-edits");
    let mut rt = original(&dir);
    let snap = regenerate(&mut rt);
    let action = approve(&snap["detail"]["writing"], true, json!([]));
    let before = rt.store.state().items.clone();
    let result = send(&mut rt, action);
    assert!(result["error"].is_null(), "{}", result["error"]);
    assert_eq!(result["detail"]["structuredMinutes"]["title"], "新稿");
    assert_eq!(rt.store.state().items, &before);
}

#[test]
fn approved_removal_of_an_automatic_decision_retires_the_proposal_in_meetings() {
    let dir = Sandbox::new("koe-writing-decision");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        w.insert_record(
            "read".into(),
            "会谈".into(),
            RecordOrigin::ImportedAudio,
            0,
            NOW,
            5_000,
        )?;
        w.set_record_mode("read", koe_engine::product::RecordMode::Meeting)?;
        w.append_transcript("read", "决定周五提交报告", 0, 900, "test")?;
        let parse = |title: &str, decisions: Value| {
            let raw = json!({"schemaVersion":2,"title":title,"overview":"周五提交报告",
                "topics":[{"text":"提交报告","sources":["S1"]}],"decisions":decisions});
            parse_meeting_minutes_json(&raw.to_string(), &w.record("read").unwrap().aggregate.spine)
                .unwrap()
        };
        let old = parse("旧稿", json!([{"text":"周五提交报告","sources":["S1"]}]));
        let new = parse("新稿", json!([]));
        let key = w.begin_analysis("read", AnalysisStage::Summarizing)?;
        w.complete_summary(&key, old)?;
        let key = w.begin_analysis("read", AnalysisStage::Summarizing)?;
        w.stage_summary_review(&key, None, new)
    })
    .unwrap();
    let snap = select(&mut rt);
    let writing = &snap["detail"]["writing"];
    let action = approve(
        writing,
        true,
        json!([writing["review"]["changes"][0]["id"]]),
    );
    assert_eq!(rt.store.state().items.len(), 1);
    let result = send(&mut rt, action);
    assert!(result["error"].is_null(), "{}", result["error"]);
    assert!(rt.store.state().items.is_empty());
}

fn report_task_id(rt: &KoeRuntime) -> String {
    rt.store
        .state()
        .items
        .values()
        .find(|v| v.text == "周五提交报告")
        .unwrap()
        .id
        .clone()
}

#[test]
fn approved_deadline_uses_the_existing_item_and_respects_a_user_edit() {
    for edited in [false, true] {
        let dir = Sandbox::new("koe-writing-due");
        let mut rt = original(&dir);
        let id = report_task_id(&rt);
        rt.commit(|w| {
            let mut next = w.record("read").unwrap().aggregate.minutes.clone().unwrap();
            next.actions[0].due = Some("周五".into());
            let key = w.begin_analysis("read", AnalysisStage::Summarizing)?;
            w.stage_summary_review(&key, None, next)?;
            if edited {
                w.edit_item(&id, "手动改期", Some("周一".into()))?;
            } else {
                // Saving unchanged fields must not claim the model's proposal.
                w.edit_item(&id, " 周五提交报告 ", Some(" ".into()))?;
            }
            Ok(())
        })
        .unwrap();
        let snap = select(&mut rt);
        let writing = &snap["detail"]["writing"];
        let change = &writing["review"]["changes"][0];
        assert_eq!(change["kind"], "updated");
        let count = rt.store.state().items.len();
        let result = send(&mut rt, approve(writing, true, json!([change["id"]])));
        assert!(result["error"].is_null(), "{}", result["error"]);
        let items = rt.store.state().items;
        assert_eq!(items.len(), count);
        assert_eq!(
            items[&id].due.as_deref(),
            Some(if edited { "周一" } else { "周五" })
        );
    }
}

fn matching_edit_survives_reopen_and_removal(text: &str, due: Option<&str>) {
    let dir = Sandbox::new("koe-writing-matching-edit");
    let mut rt = original(&dir);
    let id = report_task_id(&rt);
    command_at(
        &mut rt,
        json!({"type":"edit_item","itemId":id,"text":text,"due":due}),
        NOW,
    );
    for remove in [false, true] {
        rt.commit(|w| {
            let mut next = w.record("read").unwrap().aggregate.minutes.clone().unwrap();
            if remove {
                next.actions.remove(0);
            } else {
                next.actions[0].claim = text.into();
                next.actions[0].due = due.map(str::to_owned);
            }
            let key = w.begin_analysis("read", AnalysisStage::Summarizing)?;
            w.stage_summary_review(&key, None, next)
        })
        .unwrap();
        let writing = &select(&mut rt)["detail"]["writing"];
        let changes = writing["review"]["changes"].as_array().unwrap();
        assert!(!changes.is_empty());
        let ids: Vec<_> = changes.iter().map(|c| &c["id"]).collect();
        command_at(&mut rt, approve(writing, true, json!(ids)), NOW);
        drop(rt);
        rt = KoeRuntime::open(&dir.0).unwrap();
        let record = rt.record("read").unwrap();
        let published = record.published_minutes().unwrap();
        assert_eq!(
            published
                .actions
                .iter()
                .any(|p| p.claim == text && p.due.as_deref() == due),
            !remove
        );
        let item = rt.store.state().items.get(&id);
        assert!(item.is_some(), "lost {text} due {due:?}, remove={remove}");
        let item = item.unwrap();
        assert_eq!(item.text, text);
        assert_eq!(item.due.as_deref(), due);
        assert_eq!(item.review, ReviewState::Proposed);
    }
}

#[test]
fn pending_deadline_survives_when_a_new_edition_matches_then_removes_it() {
    matching_edit_survives_reopen_and_removal("周五提交报告", Some("周五"));
}

#[test]
fn pending_text_survives_when_a_new_edition_matches_then_removes_it() {
    matching_edit_survives_reopen_and_removal("提交报告", None);
}

#[test]
fn legacy_topic_prose_is_searchable_with_its_actual_citations_until_edited() {
    let dir = Sandbox::new("koe-legacy-prose");
    let mut rt = original(&dir);
    rt.commit(|w| {
        let minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"旧稿","overview":"工作安排",
            "topics":[{"text":"出版","summary":"启动终校流程","sources":["S1","S2"]},
                      {"text":"人员","sources":["S2"],"points":[{"text":"外聘校对","sources":["S3"]}]},
                      {"text":"签约流程","sources":["S4"]}]}"#,
            &w.record("read").unwrap().aggregate.spine,
        ).unwrap();
        let key = w.begin_analysis("read", AnalysisStage::Summarizing)?;
        w.complete_summary(&key, minutes)
    }).unwrap();
    let check = |rt: &mut KoeRuntime| {
        for (query, sentence) in [
            ("启动终校流程", Value::Null),
            ("外聘校对", json!("S3")),
            ("签约流程", json!("S4")),
        ] {
            let snap = command_at(rt, json!({"type":"search_records","query":query}), NOW);
            let hit = &snap["recordSearch"]["hits"][0];
            assert_eq!(hit["snippet"], query, "{hit}");
            assert_eq!(hit["category"], "summary");
            assert_eq!(hit["matchedSegmentId"], sentence);
        }
    };
    check(&mut rt);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    check(&mut rt);
    let writing = &select(&mut rt)["detail"]["writing"];
    assert_eq!(writing["text"], "启动终校流程\n\n外聘校对\n\n签约流程");
    command_at(
        &mut rt,
        json!({"type":"edit_organized_text","recordId":"read",
        "inputVersion":writing["inputVersion"],"revision":writing["revision"],"text":"终稿已交付"}),
        NOW,
    );
    let snap = command_at(
        &mut rt,
        json!({"type":"search_records","query":"签约流程"}),
        NOW,
    );
    assert_eq!(snap["recordSearch"]["totalHits"], 0);
}
