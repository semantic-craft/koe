use super::*;
use crate::minutes::parse_meeting_minutes_json;

fn note() -> (
    ProductWorkspace,
    RequestKey,
    RecordingAggregate,
    Vec<SourceRef>,
    MeetingMinutes,
) {
    let mut ws = ProductWorkspace::new();
    let mut whole = RecordingAggregate::new("first", 0, 100, 2000);
    let mut sources = Vec::new();
    for (id, text, start) in [
        ("first", "决定按70%灰度推进", 0),
        ("second", "周五前完成压测验收", 1000),
    ] {
        ws.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 100, 1000)
            .unwrap();
        ws.append_transcript(id, text, 0, 1000, "manual").unwrap();
        whole
            .spine
            .append_segment(text, start, start + 1000, "zh", "manual")
            .unwrap();
        sources.push(SourceRef {
            record_id: id.into(),
            segment_id: SegmentId::new(1).unwrap(),
        });
    }
    let minutes = parse_meeting_minutes_json(
        r#"{"schemaVersion":2,"title":"灰度评审","overview":"按70%灰度推进","topics":[{"text":"灰度节奏","summary":"按70%灰度推进","sources":["S1"]}],"decisions":[{"text":"按70%灰度推进","sources":["S1"]}],"actions":[{"text":"周五前完成压测验收","due":"周五","sources":["S2"]}],"questions":[]}"#,
        &whole.spine,
    ).unwrap();
    let key = ws
        .begin_analysis("first", AnalysisStage::Summarizing)
        .unwrap();
    (ws, key, whole, sources, minutes)
}

#[test]
fn publishes_whole_note_once_with_real_sources_and_no_local_minutes() {
    let (mut ws, key, whole, sources, minutes) = note();
    let ids = ws
        .complete_voice_note(&key, &whole, &sources, &minutes)
        .unwrap();
    assert_eq!(ids.len(), 2);
    let task = &ws.items()[&ids[0]];
    assert_eq!(task.kind, ItemKind::Task);
    assert_eq!(task.due.as_deref(), Some("周五"));
    assert_eq!(task.sources, sources[1..]);
    let memory = &ws.items()[&ids[1]];
    assert_eq!(memory.kind, ItemKind::Memory);
    assert_eq!(memory.sources, sources[..1]);
    let mut ws = ProductWorkspace::restore(ws.export_state()).unwrap();
    let entry = ws.record("first").unwrap();
    assert_eq!(entry.completed_request(), Some(&key));
    assert!(matches!(entry.analysis, AnalysisState::Idle));
    assert!(entry.aggregate.minutes.is_none());
    let revision = ws.revision();
    assert_eq!(
        ws.complete_voice_note(&key, &whole, &sources, &minutes),
        Err(ProductError::StaleRequest)
    );
    assert_eq!(ws.revision(), revision);
}

#[test]
fn rejects_an_entry_outside_the_note_even_when_all_sentences_match() {
    let (ws, _, mut whole, sources, _) = note();
    whole.recording_id = "unrelated".into();
    assert_eq!(
        ws.validate_note_sources(&whole, &sources),
        Err(ProductError::InvalidSource)
    );
}

#[test]
fn rejects_wrong_sources_stale_attempt_and_deleted_member_without_partial_publication() {
    let (mut ws, key, whole, mut sources, mut minutes) = note();
    let revision = ws.revision();
    sources.swap(0, 1);
    assert!(
        ws.complete_voice_note(&key, &whole, &sources, &minutes)
            .is_err()
    );
    sources.swap(0, 1);
    let mut stale = key.clone();
    stale.attempt += 1;
    assert!(matches!(
        ws.complete_voice_note(&stale, &whole, &sources, &minutes),
        Err(ProductError::StaleRequest)
    ));
    let saved = minutes.decisions[0].citations.clone();
    minutes.decisions[0].citations = vec![SegmentId::new(3).unwrap()];
    assert!(matches!(
        ws.complete_voice_note(&key, &whole, &sources, &minutes),
        Err(ProductError::InvalidEvidence)
    ));
    assert_eq!(ws.revision(), revision);
    minutes.decisions[0].citations = saved;
    ws.trash_record("second", 100).unwrap();
    assert!(
        ws.complete_voice_note(&key, &whole, &sources, &minutes)
            .is_err()
    );
    assert!(ws.items().is_empty());
    assert!(ws.record("first").unwrap().has_pending_analysis());
}

#[test]
fn retries_preserve_review_decisions_and_skip_preexisting_items() {
    let (mut ws, key, whole, sources, minutes) = note();
    let manual = ws
        .propose_item(
            ItemKind::Memory,
            &minutes.decisions[0].claim,
            sources[..1].to_vec(),
        )
        .unwrap();
    let ids = ws
        .complete_voice_note(&key, &whole, &sources, &minutes)
        .unwrap();
    assert_eq!(ids.len(), 1);
    let task = &ids[0];
    let published = ws.items()[task].clone();
    ws.review_item(task, ReviewDecision::Accept).unwrap();
    ws.review_item(&manual, ReviewDecision::Dismiss).unwrap();
    ws.withdraw_voice_note_proposals(std::slice::from_ref(&published));
    let retry = ws
        .begin_analysis("first", AnalysisStage::Summarizing)
        .unwrap();
    assert!(
        ws.complete_voice_note(&retry, &whole, &sources, &minutes)
            .unwrap()
            .is_empty()
    );
    assert_eq!(ws.items().len(), 2);
    assert_eq!(ws.items()[task].review, ReviewState::Accepted);
    assert_eq!(ws.items()[&manual].review, ReviewState::Dismissed);
}

#[test]
fn withdraws_only_unchanged_automatic_proposals() {
    let (mut ws, key, whole, sources, minutes) = note();
    let ids = ws
        .complete_voice_note(&key, &whole, &sources, &minutes)
        .unwrap();
    let published: Vec<_> = ids.iter().map(|id| ws.items()[id].clone()).collect();
    ws.edit_item(&ids[0], "已调整的任务", None).unwrap();
    ws.withdraw_voice_note_proposals(&published);
    assert_eq!(ws.items().len(), 1);
    assert_eq!(ws.items()[&ids[0]].text, "已调整的任务");
    let revision = ws.revision();
    ws.withdraw_voice_note_proposals(&published);
    assert_eq!(ws.revision(), revision);
}

#[test]
fn rejects_ungrounded_claim_missing_member_sentence_and_superseded_revision() {
    let (mut ws, key, whole, sources, mut minutes) = note();
    let claim = minutes.decisions[0].claim.clone();
    minutes.decisions[0].claim = "按99%灰度推进".into();
    assert_eq!(
        ws.complete_voice_note(&key, &whole, &sources, &minutes),
        Err(ProductError::InvalidEvidence)
    );
    minutes.decisions[0].claim = claim;
    ws.append_transcript("second", "改为下周验收", 1000, 2000, "manual")
        .unwrap();
    assert_eq!(
        ws.complete_voice_note(&key, &whole, &sources, &minutes),
        Err(ProductError::InvalidSource)
    );
    ws.append_transcript("first", "取消灰度", 1000, 2000, "manual")
        .unwrap();
    assert_eq!(
        ws.complete_voice_note(&key, &whole, &sources, &minutes),
        Err(ProductError::StaleRequest)
    );
    assert!(ws.items().is_empty());
}

#[test]
fn trashed_member_is_excluded_from_a_fresh_edition() {
    let (mut ws, key, whole, sources, minutes) = note();
    ws.insert_record("old".into(), "old".into(), RecordOrigin::Note, 0, 100, 1000)
        .unwrap();
    ws.append_transcript("old", "周五前完成压测验收", 0, 1000, "manual")
        .unwrap();
    ws.trash_record("old", 101).unwrap();
    let mut stale = sources.clone();
    stale[1].record_id = "old".into();
    assert!(
        ws.complete_voice_note(&key, &whole, &stale, &minutes)
            .is_err()
    );
    assert_eq!(
        ws.complete_voice_note(&key, &whole, &sources, &minutes)
            .unwrap()
            .len(),
        2
    );
}
