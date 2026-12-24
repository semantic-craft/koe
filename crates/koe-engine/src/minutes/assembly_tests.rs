use super::*;
use crate::domain::SegmentId;
use crate::minutes::{note_blocks, validate_minutes_grounding, NotePart};

fn recording(rows: &[(u64, &str)]) -> RecordingAggregate {
    let mut rec = RecordingAggregate::new("recording", 0, 0, 3_600_000);
    for (min, text) in rows {
        let at = min * 60_000;
        assert!(rec
            .spine
            .append_segment(*text, at, at + 1_000, "zh", "test")
            .is_some());
    }
    rec
}

fn blocks(rec: &RecordingAggregate, limit: usize) -> Vec<NoteBlock> {
    note_blocks(&[NotePart::new(rec, 7)], limit, true).unwrap_or_default()
}

fn extract(block: &NoteBlock, kind: &str) -> MeetingMinutes {
    let source = &block.lines[0].text;
    let raw = format!(
        r#"{{"schemaVersion":2,"title":"{source}","overview":"{source}","topics":[{{"text":"{source}","sources":["S1"]}}],"{kind}":[{{"text":"{source}","sources":["S1"]}}]}}"#
    );
    parse_meeting_minutes_json(&raw, &block.spine).unwrap_or_else(|e| panic!("{e:?}"))
}

fn ids(note: &MeetingMinutes) -> Vec<u32> {
    note.topics
        .iter()
        .flat_map(|t| t.citations.iter().map(|id| id.ordinal()))
        .collect()
}

#[test]
fn same_local_numbers_carry_a_change_of_mind_through_the_final_edit() {
    let rec = recording(&[
        (5, "我打算跳读末章"),
        (26, "反对跳读，概念在前面定义"),
        (50, "改为先读前两章"),
    ]);
    let parts = blocks(&rec, 200);
    let drafts = vec![
        extract(&parts[0], "actions"),
        extract(&parts[1], "questions"),
        extract(&parts[2], "actions"),
    ];
    let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
        panic!("valid edit")
    };
    let prompt = edit.prompt(2000).unwrap_or_default();
    assert!(prompt.contains("S2") && prompt.contains("反对跳读") && prompt.contains("S3"));
    let raw = r#"{"schemaVersion":2,"title":"读书顺序","overview":"改为先读前两章","topics":[{"text":"先读前两章","sources":["S3"]}],"actions":[{"text":"先读前两章","sources":["S3"]}]}"#;
    let note = edit.finish(Some(raw));
    assert_eq!(ids(&note), [3, 1, 2]);
    assert_eq!(note.actions.len(), 1);
    assert_eq!(note.actions[0].citations[0].ordinal(), 3);
    assert!(note.decisions.is_empty());
    assert!(validate_minutes_grounding(&note, &rec.spine).is_ok());
    assert_eq!(note.spine_revision, rec.spine.revision());
    for bad in [
        None,
        Some("bad json"),
        Some(raw.replace("S3", "S9").as_str()),
        Some(raw.replace("先读前两章", "“跳读末章”").as_str()),
    ] {
        let fallback = edit.finish(bad);
        assert_eq!(ids(&fallback), [1, 2, 3]);
        assert!(fallback.actions.is_empty() && fallback.decisions.is_empty());
        assert!(!fallback.review_items.is_empty());
        assert!(validate_minutes_grounding(&fallback, &rec.spine).is_ok());
    }
}

#[test]
fn tight_budget_groups_local_evidence_without_losing_the_last_correction() {
    let last = format!("{}取消跳读，改为从头读", "我再想想".repeat(18));
    let rec = recording(&[
        (5, "跳读末章"),
        (26, "定义在哪里？"),
        (27, "第一章有定义"),
        (50, &last),
    ]);
    let mut parts = blocks(&rec, 200);
    parts[1].lines[0].marks_ms.push(26 * 60_000);
    let mut drafts = [
        extract(&parts[0], "actions"),
        extract(&parts[1], "questions"),
        extract(&parts[2], "decisions"),
    ];
    drafts[1].topics[0].citations.extend(SegmentId::new(2));
    drafts[1].review_items.push("重听 S2".into());
    let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
        panic!("valid edit")
    };
    let full = edit.prompt(24_000).unwrap_or_default();
    let size = full.chars().count();
    assert!(full.contains("[S1] 当时行动 跳读末章"));
    assert_eq!(edit.prompt(size).as_ref(), Some(&full));
    let compact = edit
        .prompt(size - 1)
        .unwrap_or_else(|| panic!("shared sources fit"));
    assert!(compact.chars().count() < size);
    assert!(compact.contains("[S1]") && compact.contains("当时行动 跳读末章"));
    assert!(compact.contains("[S2,S3] 主题") && compact.contains("问题 定义在哪里？"));
    assert!(compact.contains("★") && compact.contains("第一章有定义"));
    assert!(compact.contains("待核实 重听 S3"));
    assert!(compact.contains("[S4]") && compact.contains(&format!("当时决定 {last}")));
    assert!(edit.prompt(compact.chars().count() - 1).is_none());
    let fallback = edit.finish(None);
    assert!(fallback.actions.is_empty() && fallback.decisions.is_empty());
    assert!(fallback
        .review_items
        .iter()
        .any(|s| s.contains("未完成整篇")));
    assert_eq!(fallback.questions[0].citations[0].ordinal(), 2);
}

#[test]
fn three_questions_survive_an_hour_without_a_final_request() {
    let rec = recording(&[
        (0, "预算谁负责？"),
        (25, "课程何时开始？"),
        (59, "谁来审稿？"),
    ]);
    for size in [12, 200] {
        let parts = blocks(&rec, size);
        let drafts: Vec<_> = parts.iter().map(|b| extract(b, "questions")).collect();
        let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
            panic!("valid edit")
        };
        assert!(edit.prompt(10).is_none());
        let fallback = edit.finish(None);
        assert_eq!(ids(&fallback), [1, 2, 3]);
        assert_eq!(
            fallback
                .questions
                .iter()
                .map(|p| p.citations[0].ordinal())
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert!(!fallback.review_items.is_empty());
    }
}

#[test]
fn split_unicode_ranges_cannot_be_reordered_reused_or_stale() {
    let rec = recording(&[(1, "甲乙🌿丙丁戊")]);
    let mut parts = blocks(&rec, 3);
    let mut drafts: Vec<_> = parts.iter().map(|b| extract(b, "questions")).collect();
    let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
        panic!("valid edit")
    };
    let prompt = edit.prompt(1200).unwrap_or_default();
    assert!(prompt.contains("0..3") && prompt.contains("3..6"));
    assert_eq!(ids(&edit.finish(None)), [1, 1]);
    assert!(NoteAssembly::new(&rec, 8, &parts, &drafts).is_none());
    assert!(NoteAssembly::new(&rec, 7, &parts[..1], &drafts[..1]).is_none());
    parts.swap(0, 1);
    assert!(NoteAssembly::new(&rec, 7, &parts, &drafts).is_none());
    parts.swap(0, 1);
    parts[1].lines[0].revision += 1;
    assert!(NoteAssembly::new(&rec, 7, &parts, &drafts).is_none());
    parts[1].lines[0].revision -= 1;
    drafts[1].questions[0].citations = SegmentId::new(2).into_iter().collect();
    assert!(NoteAssembly::new(&rec, 7, &parts, &drafts).is_none());
}

#[test]
fn final_edit_cannot_cite_a_line_absent_from_the_request() {
    let rec = recording(&[(1, "先看文献"), (2, "不要转发")]);
    let parts = blocks(&rec, 200);
    let drafts = [extract(&parts[0], "actions")];
    let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
        panic!("valid edit")
    };
    assert!(!edit.prompt(1000).unwrap_or_default().contains("不要转发"));
    let raw = r#"{"schemaVersion":2,"title":"阅读","overview":"阅读","topics":[{"text":"先看文献","sources":["S1"]}],"actions":[{"text":"转发","sources":["S2"]}]}"#;
    let note = edit.finish(Some(raw));
    assert!(note.actions.is_empty());
    assert!(!note.review_items.is_empty());
}

#[test]
fn one_reference_to_a_split_sentence_does_not_cover_both_parts() {
    let rec = recording(&[(1, "讨论甲讨论乙")]);
    let parts = blocks(&rec, 3);
    let drafts: Vec<_> = parts.iter().map(|b| extract(b, "questions")).collect();
    let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
        panic!("valid edit")
    };
    let full = edit.prompt(1_000).unwrap_or_default();
    let grouped = edit.prompt(full.chars().count() - 1).unwrap_or_default();
    let mut rows = grouped.lines().filter(|s| s.starts_with("[S1]"));
    let first = rows.next().unwrap_or_default();
    let second = rows.next().unwrap_or_default();
    assert!(first.contains("0..3") && first.contains("问题 讨论甲"));
    assert!(second.contains("3..6") && second.contains("问题 讨论乙"));
    let raw = r#"{"schemaVersion":2,"title":"讨论甲","overview":"讨论甲","topics":[{"text":"讨论甲","sources":["S1"]}]}"#;
    let note = edit.finish(Some(raw));
    assert_eq!(
        note.topics
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["讨论甲", "讨论乙"]
    );
    assert!(!note.review_items.is_empty());
}

#[test]
fn split_plan_sources_cannot_certify_the_old_plan() {
    let raw = r#"{"schemaVersion":2,"title":"跳读末章","overview":"跳读末章","topics":[{"text":"跳读末章","sources":["S1"]}],"actions":[{"text":"跳读末章","sources":["S1"]}],"decisions":[{"text":"跳读末章","sources":["S1"]}]}"#;
    for kind in ["actions", "decisions"] {
        let rec = recording(&[(5, "跳读末章改读开头")]);
        let parts = blocks(&rec, 4);
        let drafts = [extract(&parts[0], "actions"), extract(&parts[1], kind)];
        let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
            panic!("valid edit")
        };
        let note = edit.finish(Some(raw));
        assert!(note.actions.is_empty() && note.decisions.is_empty());
        assert!(!note.title.contains("跳读") && !note.overview.contains("跳读"));
        assert!(note.review_items.iter().any(|item| item.contains("S1")));
        assert_eq!(ids(&note), [1, 1]);
        assert_eq!(note.topics[0].title, "跳读末章");
        assert_eq!(note.topics[1].title, "改读开头");
        let summary = r#"{"schemaVersion":2,"title":"跳读末章","overview":"跳读末章","topics":[{"text":"跳读末章","sources":["S1"]}]}"#;
        let without_actions = edit.finish(Some(summary));
        assert_eq!(without_actions.overview, note.overview);
        assert_eq!(without_actions.title, note.title);
    }

    let rec = recording(&[(5, "跳读末章几点开会")]);
    let parts = blocks(&rec, 4);
    let mut first = extract(&parts[0], "actions");
    first.decisions.clone_from(&first.actions);
    let drafts = [first, extract(&parts[1], "questions")];
    let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
        panic!("valid edit")
    };
    let note = edit.finish(Some(raw));
    assert_eq!(note.overview, "跳读末章");
    assert_eq!(note.actions[0].claim, "跳读末章");
    assert_eq!(note.questions[0].claim, "几点开会");
}

#[test]
fn an_editor_stopping_before_a_change_of_plan_cannot_publish_the_old_plan(
) -> Result<(), crate::product::ProductError> {
    use crate::product::{AnalysisStage, ProductWorkspace, RecordOrigin, SourceRef};

    let rows = [
        (5, "我打算跳读末章"),
        (26, "反对跳读，概念在前面定义"),
        (50, "改为先读前两章"),
    ];
    let rec = recording(&rows);
    let parts = blocks(&rec, 200);
    let drafts = [
        extract(&parts[0], "actions"),
        extract(&parts[1], "questions"),
        extract(&parts[2], "actions"),
    ];
    let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
        panic!("valid edit")
    };
    let raw = r#"{"schemaVersion":2,"title":"跳读末章","overview":"我打算跳读末章","topics":[{"text":"我打算跳读末章","sources":["S1"]}],"actions":[{"text":"跳读末章","sources":["S1"]}],"decisions":[{"text":"跳读末章","sources":["S1"]}]}"#;
    let note = edit.finish(Some(raw));

    let mut ws = ProductWorkspace::new();
    ws.insert_record(
        "recording".into(),
        "读书".into(),
        RecordOrigin::Note,
        0,
        0,
        3_600_000,
    )?;
    let mut sources = Vec::new();
    for line in rec.spine.iter() {
        ws.append_transcript("recording", &line.text, line.start_ms, line.end_ms, "test")?;
        sources.push(SourceRef {
            record_id: "recording".into(),
            segment_id: line.id,
        });
    }
    let key = ws.begin_analysis("recording", AnalysisStage::Summarizing)?;
    let published = ws.complete_voice_note(&key, &rec, &sources, &note)?;
    assert!(published.is_empty(), "{published:?} {}", note.overview);
    assert!(!note.title.contains("跳读末章") && !note.overview.contains("跳读末章"));
    assert_eq!(ids(&note), [1, 2, 3]);
    assert_eq!(note.topics[0].title, rows[0].1);
    assert_eq!(note.topics[1].title, rows[1].1);
    assert_eq!(note.topics[2].title, rows[2].1);
    assert!(note.review_items.iter().any(|item| item.contains("S3")));

    let overview_only = r#"{"schemaVersion":2,"title":"跳读末章","overview":"我打算跳读末章","topics":[{"text":"我打算跳读末章","sources":["S1"]}]}"#;
    let without_actions = edit.finish(Some(overview_only));
    assert_eq!(without_actions.overview, note.overview);
    assert_eq!(without_actions.title, note.title);
    Ok(())
}

#[test]
fn a_later_unrelated_question_does_not_invalidate_an_edited_plan() {
    let rec = recording(&[(5, "先读前两章"), (50, "周五几点开会？")]);
    let parts = blocks(&rec, 200);
    let drafts = [
        extract(&parts[0], "actions"),
        extract(&parts[1], "questions"),
    ];
    let Some(edit) = NoteAssembly::new(&rec, 7, &parts, &drafts) else {
        panic!("valid edit")
    };
    let raw = r#"{"schemaVersion":2,"title":"读书顺序","overview":"先读前两章","topics":[{"text":"先读前两章","sources":["S1"]}],"actions":[{"text":"先读前两章","sources":["S1"]}]}"#;
    let note = edit.finish(Some(raw));
    assert_eq!(note.overview, "先读前两章");
    assert_eq!(note.actions[0].claim, "先读前两章");
    assert_eq!(note.questions[0].citations[0].ordinal(), 2);
}
