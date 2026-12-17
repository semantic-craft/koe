#![allow(clippy::unwrap_used, clippy::expect_used)]

use koe_engine::domain::{MeetingMinutes, SegmentId};
use koe_engine::minutes::parse_meeting_minutes_json;
use koe_engine::product::*;

fn workspace() -> ProductWorkspace {
    let mut workspace = ProductWorkspace::new();
    for id in ["a", "b"] {
        workspace
            .insert_record(
                id.to_string(),
                id.to_string(),
                RecordOrigin::Note,
                0,
                1_800_000_000,
                0,
            )
            .unwrap();
    }
    workspace
}

fn source(id: &str, ordinal: u32) -> SourceRef {
    SourceRef {
        record_id: id.to_string(),
        segment_id: SegmentId::new(ordinal).unwrap(),
    }
}

fn minutes(workspace: &ProductWorkspace, id: &str) -> MeetingMinutes {
    parse_meeting_minutes_json(r#"{"schemaVersion":2,"title":"alpha","overview":"alpha","topics":[{"text":"alpha","summary":"alpha","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#, &workspace.record(id).unwrap().aggregate.spine).unwrap()
}

#[test]
fn independent_records_keep_finals_and_equal_segment_ids_separate() {
    let mut w = workspace();
    let capture_a = w.begin_analysis("a", AnalysisStage::Transcribing).unwrap();
    w.accept_transcript(&capture_a, "first", "alpha recording", 0, 1000, "test")
        .unwrap();
    w.append_transcript("b", "beta recording", 0, 1000, "manual")
        .unwrap();
    w.accept_transcript(&capture_a, "second", "alpha final", 1000, 2000, "test")
        .unwrap();
    let revision = w.revision();
    w.accept_transcript(&capture_a, "second", "alpha final", 1000, 2000, "test")
        .unwrap();
    assert_eq!(w.revision(), revision, "duplicate finals are idempotent");
    w.finish_transcription(&capture_a).unwrap();
    assert_eq!(w.record("a").unwrap().aggregate.spine.len(), 2);
    assert_eq!(w.record("b").unwrap().aggregate.spine.len(), 1);
    assert_eq!(
        w.resolve_source(&source("a", 1)).unwrap().quote,
        "alpha recording"
    );
    assert_eq!(
        w.resolve_source(&source("b", 1)).unwrap().quote,
        "beta recording"
    );
    assert!(w.resolve_source(&source("missing", 1)).is_err());
    assert!(w
        .search(&SearchScope::Record("a".into()), "beta", 10)
        .unwrap()
        .is_empty());
    assert_eq!(
        w.search(&SearchScope::All, "beta", 10).unwrap()[0].source,
        source("b", 1)
    );
}

#[test]
fn stale_attempts_and_changed_input_cannot_replace_content() {
    let mut w = workspace();
    w.append_transcript("a", "alpha", 0, 1000, "manual")
        .unwrap();
    let old = w.begin_analysis("a", AnalysisStage::Summarizing).unwrap();
    let output = minutes(&w, "a");
    w.append_transcript("a", "more content", 1000, 2000, "manual")
        .unwrap();
    assert_eq!(
        w.complete_summary(&old, output),
        Err(ProductError::StaleRequest)
    );
    let current = w.begin_analysis("a", AnalysisStage::Summarizing).unwrap();
    assert_eq!(
        w.fail_analysis(&old, "late error"),
        Err(ProductError::StaleRequest)
    );
    assert!(
        matches!(&w.record("a").unwrap().analysis, AnalysisState::Pending { key, .. } if key == &current)
    );
    let output = minutes(&w, "a");
    w.complete_summary(&current, output.clone()).unwrap();
    let revision = w.revision();
    w.complete_summary(&current, output).unwrap();
    assert_eq!(w.revision(), revision);
}

#[test]
fn review_decisions_are_explicit_reversible_and_source_preserving() {
    let mut w = workspace();
    w.append_transcript("a", "submit the report", 0, 1000, "manual")
        .unwrap();
    let id = w
        .propose_item(ItemKind::Task, "submit the report", vec![source("a", 1)])
        .unwrap();
    assert_eq!(w.items()[&id].review, ReviewState::Proposed);
    assert_eq!(
        w.complete_task(&id, true),
        Err(ProductError::InvalidTransition)
    );
    w.review_item(&id, ReviewDecision::Accept).unwrap();
    w.edit_item(&id, "Send report", Some("2026-11-12".into()))
        .unwrap();
    w.complete_task(&id, true).unwrap();
    assert!(w.items()[&id].completed);
    w.complete_task(&id, false).unwrap();
    w.review_item(&id, ReviewDecision::Dismiss).unwrap();
    w.review_item(&id, ReviewDecision::Reset).unwrap();
    assert_eq!(w.items()[&id].review, ReviewState::Proposed);
    assert_eq!(
        w.resolve_source(&source("a", 1)).unwrap().quote,
        "submit the report"
    );
    assert_eq!(
        w.propose_item(ItemKind::Memory, "invented", vec![source("a", 99)]),
        Err(ProductError::InvalidSource)
    );
}

#[test]
fn ask_answers_require_request_evidence_and_cannot_cross_scopes() {
    let mut w = workspace();
    w.append_transcript("a", "alpha decision", 0, 1000, "manual")
        .unwrap();
    w.append_transcript("b", "beta decision", 0, 1000, "manual")
        .unwrap();
    let request = w
        .begin_ask(SearchScope::Record("b".into()), "beta", 1_800_000_000)
        .unwrap()
        .unwrap();
    assert_eq!(request.evidence.len(), 1);
    assert_eq!(request.evidence[0].source, source("b", 1));
    assert_eq!(
        w.complete_ask(request.operation, "beta [S2]"),
        Err(ProductError::InvalidEvidence)
    );
    assert_eq!(
        w.complete_ask(request.operation, "answer without evidence"),
        Err(ProductError::InvalidEvidence)
    );
    w.complete_ask(request.operation, "beta decision [S1]")
        .unwrap();
    let next = w
        .begin_ask(SearchScope::All, "alpha", 1_800_000_001)
        .unwrap()
        .unwrap();
    assert_eq!(
        w.complete_ask(request.operation, "beta decision [S1]"),
        Err(ProductError::StaleRequest)
    );
    w.complete_retrieval(next.operation).unwrap();
    let last = w.ask_session().messages.last().unwrap();
    assert!(
        last.notice,
        "local snippets must be labeled separately from a model answer"
    );
    assert_eq!(last.sources[0].source.recording_key, "a");
    assert_eq!(last.sources[0].source.segment_id.ordinal(), 1);
}

#[test]
fn empty_workspace_and_unmatched_questions_never_create_fake_sources() {
    let mut w = ProductWorkspace::new();
    assert!(w
        .begin_ask(SearchScope::All, "什么决定", 100)
        .unwrap()
        .is_none());
    assert!(w.records().is_empty());
    assert!(w.items().is_empty());
    assert!(w.ask_session().messages.last().unwrap().sources.is_empty());
}

#[test]
fn highlighting_one_untimed_sentence_does_not_highlight_all_zero_offsets() {
    let mut w = workspace();
    w.append_transcript("a", "first sentence", 0, 0, "manual")
        .unwrap();
    w.append_transcript("a", "second sentence", 0, 0, "manual")
        .unwrap();
    w.add_highlight(source("a", 2)).unwrap();
    assert_eq!(
        w.record("a").unwrap().aggregate.bookmarks.len(),
        0,
        "untimed text must not create an ambiguous timestamp bookmark"
    );
    assert_eq!(
        w.record("a")
            .unwrap()
            .highlighted_segments
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![SegmentId::new(2).unwrap()]
    );
}

#[test]
fn summary_candidates_keep_due_dates_and_do_not_overwrite_user_edits() {
    let mut w = workspace();
    w.append_transcript("a", "Send alpha report", 0, 1000, "manual")
        .unwrap();
    let output = parse_meeting_minutes_json(r#"{"schemaVersion":2,"title":"alpha","overview":"Send alpha report","topics":[],"decisions":[],"actions":[{"text":"Send alpha report","sources":["S1"],"due":"2026-11-12"}],"questions":[]}"#, &w.record("a").unwrap().aggregate.spine).unwrap();
    let key = w.begin_analysis("a", AnalysisStage::Summarizing).unwrap();
    w.complete_summary(&key, output.clone()).unwrap();
    let item = w.items().values().next().unwrap();
    assert_eq!(item.due.as_deref(), Some("2026-11-12"));
    let id = item.id.clone();
    w.edit_item(&id, "Send alpha report", Some("2026-11-13".into()))
        .unwrap();
    let key = w.begin_analysis("a", AnalysisStage::Summarizing).unwrap();
    w.complete_summary(&key, output).unwrap();
    assert_eq!(w.items().len(), 1);
    assert_eq!(w.items()[&id].due.as_deref(), Some("2026-11-13"));
}

#[test]
fn ble_auto_connect_purged_tombstone_and_transcript_editing_preserve_invariants() {
    let mut w = workspace();
    assert!(w.ble_auto_connect());

    w.set_ble_auto_connect(false);
    w.record_purged_bean_file_id(0);
    assert!(w.purged_bean_file_ids().is_empty());
    w.record_purged_bean_file_id(501);
    assert!(w.is_bean_file_purged(501));

    let mut bad_state = w.export_state();
    bad_state.purged_bean_file_ids.insert(0);
    assert_eq!(
        ProductWorkspace::restore(bad_state),
        Err(ProductError::InvalidPersistedState)
    );

    let bad_cfg = ProviderConfiguration {
        chat_endpoint: "http://192.168.1.5/v1/chat/completions".into(),
        ..Default::default()
    };
    assert_eq!(
        w.configure_provider(bad_cfg),
        Err(ProductError::InvalidConfiguration)
    );

    w.append_transcript("a", "alpha draft", 0, 1_000, "manual")
        .unwrap();
    w.append_transcript("a", "beta draft", 1_000, 2_000, "manual")
        .unwrap();
    w.set_segment_speaker(&source("a", 1), Some("Speaker 1"))
        .unwrap();
    w.set_segment_speaker(&source("a", 2), Some("Speaker 1"))
        .unwrap();

    let key = w.begin_analysis("a", AnalysisStage::Transcribing).unwrap();
    assert_eq!(
        w.edit_segment_text(&source("a", 1), "blocked while transcribing"),
        Err(ProductError::Busy)
    );
    w.finish_transcription(&key).unwrap();

    let sum_key = w.begin_analysis("a", AnalysisStage::Summarizing).unwrap();
    let initial_minutes = minutes(&w, "a");
    w.complete_summary(&sum_key, initial_minutes).unwrap();
    assert!(matches!(
        w.record("a").unwrap().analysis,
        AnalysisState::Ready { .. }
    ));

    let rev_before_noop = w.revision();
    w.edit_segment_text(&source("a", 1), "alpha draft").unwrap();
    assert_eq!(w.revision(), rev_before_noop);
    assert!(!w.record("a").unwrap().is_minutes_stale());

    w.edit_segment_text(&source("a", 1), "alpha corrected")
        .unwrap();
    assert_eq!(
        w.resolve_source(&source("a", 1)).unwrap().quote,
        "alpha corrected"
    );
    assert!(w.record("a").unwrap().is_minutes_stale());

    let renamed = w.rename_speaker("a", "Speaker 1", "Alice").unwrap();
    assert_eq!(renamed.updated_segments, 2);
    for seg in &w.record("a").unwrap().aggregate.spine {
        assert_eq!(seg.speaker.as_deref(), Some("Alice"));
    }

    let restored = ProductWorkspace::restore(w.export_state()).unwrap();
    assert!(!restored.ble_auto_connect());
    assert!(restored.is_bean_file_purged(501));
}

#[test]
fn finish_capture_clamps_bookmarks_to_duration() {
    let mut ws = ProductWorkspace::new();
    ws.insert_record(
        "rec-1".into(),
        "Meeting".into(),
        RecordOrigin::Bean,
        1,
        1_700_000_000,
        0,
    )
    .unwrap();
    ws.finish_capture("rec-1", 27_660, &[12_000, 27_680, 28_000])
        .unwrap();
    let record = ws.record("rec-1").unwrap();
    assert_eq!(record.aggregate.duration_ms, 27_660);
    assert_eq!(record.aggregate.bookmarks, vec![12_000, 27_660]);
}

#[test]
fn finish_capture_preserves_bookmarks_when_duration_zero_and_subsequent_duration_clamps() {
    let mut ws = ProductWorkspace::new();
    ws.insert_record(
        "rec-zero".into(),
        "Meeting".into(),
        RecordOrigin::Bean,
        1,
        1_700_000_000,
        0,
    )
    .unwrap();
    ws.finish_capture("rec-zero", 0, &[12_000, 27_680]).unwrap();
    let record = ws.record("rec-zero").unwrap();
    assert_eq!(record.aggregate.duration_ms, 0);
    assert_eq!(record.aggregate.bookmarks, vec![12_000, 27_680]);

    ws.finish_capture("rec-zero", 27_660, &[]).unwrap();
    let updated = ws.record("rec-zero").unwrap();
    assert_eq!(updated.aggregate.duration_ms, 27_660);
    assert_eq!(updated.aggregate.bookmarks, vec![12_000, 27_660]);
}

#[test]
fn finish_transcription_no_speech_is_idempotent_exempts_audio_and_supports_retranscribe() {
    let mut ws = ProductWorkspace::new();
    ws.insert_record(
        "silent".into(),
        "Silent Reading".into(),
        RecordOrigin::Bean,
        7,
        1_800_000_000,
        30_000,
    )
    .unwrap();
    let key = ws
        .begin_analysis("silent", AnalysisStage::Transcribing)
        .unwrap();
    ws.finish_transcription_no_speech(&key).unwrap();
    let rev_after = ws.revision();
    ws.finish_transcription_no_speech(&key).unwrap();
    assert_eq!(ws.revision(), rev_after);

    let stale = RequestKey {
        attempt: key.attempt + 99,
        ..key.clone()
    };
    assert_eq!(
        ws.finish_transcription_no_speech(&stale),
        Err(ProductError::StaleRequest)
    );

    let rec = ws.record("silent").unwrap();
    assert_eq!(rec.analysis, AnalysisState::NoSpeech { key: key.clone() });
    assert_eq!(rec.completed_request(), Some(&key));
    assert!(!rec.has_completed_transcription());
    assert!(rec.is_exempt_from_audio_retention());
    assert!(!ws.interrupt_pending());

    let state = ws.export_state();
    let mut bad_next_op = state.clone();
    bad_next_op.next_operation = key.attempt;
    assert_eq!(
        ProductWorkspace::restore(bad_next_op),
        Err(ProductError::InvalidPersistedState)
    );
    let restored = ProductWorkspace::restore(state).unwrap();
    assert_eq!(
        restored.record("silent").unwrap().analysis,
        AnalysisState::NoSpeech { key: key.clone() }
    );

    let retry = ws
        .begin_analysis("silent", AnalysisStage::Transcribing)
        .unwrap();
    assert!(retry.attempt > key.attempt);
    ws.accept_transcript(&retry, "s1", "Now heard speech", 0, 1_500, "asr")
        .unwrap();
    ws.finish_transcription(&retry).unwrap();
    assert_eq!(ws.record("silent").unwrap().analysis, AnalysisState::Idle);
    assert!(ws.record("silent").unwrap().has_completed_transcription());
}

#[test]
fn next_steps_uses_only_real_record_evidence_for_a_zero_hit_question() {
    let mut w = workspace();
    let question = "根据这条记录，下一步最值得做什么？请列出具体行动并引用原文。";
    let scope = SearchScope::Record("a".into());
    w.rename_record("a", "读书笔记").unwrap();
    assert!(w.begin_ask(scope.clone(), question, 100).unwrap().is_none());
    w.append_transcript("a", "先读目录。", 0, 1000, "manual")
        .unwrap();
    w.append_transcript("a", "再梳理各章论据。", 1000, 2000, "manual")
        .unwrap();
    w.append_transcript("b", "外部材料", 0, 1000, "manual")
        .unwrap();
    assert!(w
        .begin_ask(SearchScope::All, question, 101)
        .unwrap()
        .is_none());
    assert!(w
        .begin_ask(scope.clone(), "下一步火星探测预算是多少？", 102)
        .unwrap()
        .is_none());
    let request = w.begin_ask(scope, question, 103).unwrap().unwrap();
    assert_eq!(request.evidence.len(), 2);
    assert_eq!(request.evidence[0].source, source("a", 1));
    assert_eq!(request.evidence[1].source, source("a", 2));
    assert_eq!(request.evidence[1].quote, "再梳理各章论据。");
    assert!(!request.source_text.contains("外部材料"));
    assert_eq!(
        w.complete_ask(request.operation, "错误 [S3]"),
        Err(ProductError::InvalidEvidence)
    );
    w.complete_ask(request.operation, "先读目录 [S1]，再梳理论据 [S2]")
        .unwrap();
    assert_eq!(w.ask_session().messages.last().unwrap().sources.len(), 2);
}

#[test]
fn whole_record_outline_samples_both_ends_within_ask_limits() {
    use koe_engine::context::{ASK_MAX_CORPUS_CHARS, ASK_TOP_K_LIMIT};
    let mut w = workspace();
    for n in 0..100 {
        w.append_transcript("a", &format!("段落 {n}"), n, n + 1, "manual")
            .unwrap();
    }
    let request = w
        .begin_ask(SearchScope::Record("a".into()), "请总结这条记录。", 100)
        .unwrap()
        .unwrap();
    assert!(request.evidence.len() <= ASK_TOP_K_LIMIT);
    assert!(request.source_text.chars().count() <= ASK_MAX_CORPUS_CHARS);
    assert_eq!(request.evidence.first().unwrap().source, source("a", 1));
    assert_eq!(request.evidence.last().unwrap().source, source("a", 100));
}
