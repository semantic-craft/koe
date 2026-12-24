#![allow(clippy::unwrap_used)]

#[path = "support/mod.rs"]
mod support;

use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::product_store::{
    ProductStore, StoreError, VoiceNoteMember, VoiceNoteMembers, WORKSPACE_DB_FILE,
};
use koe_engine::domain::{MeetingMinutes, SegmentId};
use koe_engine::minutes::parse_persisted_meeting_minutes_json;
use koe_engine::product::{ItemKind, ProductError, RecordOrigin};
use serde_json::json;

fn seed(store: &mut ProductStore) -> MeetingMinutes {
    let slices = [("a", 0), ("b", 1000)];
    let members = slices.map(|(id, start_ms)| VoiceNoteMember {
        record_id: id.into(),
        start_ms,
        end_ms: start_ms + 1000,
        file_offset_ms: 0,
    });
    let note = VoiceNoteMembers::new("take".into(), 2000, members.into(), vec![]);
    store
        .transact_voice_note(&["a", "b"], note, |workspace| {
            for (id, text) in [("a", "先读末章"), ("b", "改读前两章")] {
                workspace.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    100,
                    1000,
                )?;
                workspace.append_transcript(id, text, 0, 900, "local")?;
            }
            Ok(())
        })
        .unwrap();
    let read = store.voice_note_read("b").unwrap().unwrap();
    parse_persisted_meeting_minutes_json(
        r#"{"schemaVersion":2,"title":"读书","overview":"改读前两章",
        "topics":[{"text":"顺序","summary":"改读前两章","sources":["S1","S2"]}],
        "decisions":[],"actions":[],"questions":[]}"#,
        &read.aggregate.spine,
        false,
    )
    .unwrap()
}

#[test]
fn progress_survives_restart_and_publish_keeps_both_local_s1s() {
    let dir = support::Directory::new("edition");
    let mut store = dir.open();
    let minutes = seed(&mut store);
    let partial = json!({"attempt":2,"done":[1]});
    assert_eq!(store.voice_note_input_version("b").unwrap(), Some(1));
    store
        .transact_voice_note_progress("b", 1, Some(&partial), |_| Ok(()))
        .unwrap();
    drop(store);
    let mut store = dir.open();
    assert_eq!(store.voice_note_progress("a").unwrap(), Some(partial));
    assert!(store.voice_note_edition("b").unwrap().is_none());
    store
        .publish_voice_note("a", 1, &minutes, |_| Ok(()))
        .unwrap();
    drop(store);
    let store = dir.open();
    let summary = store.voice_note_summary("b").unwrap().unwrap();
    assert_eq!(summary.title, minutes.title);
    assert_eq!(summary.overview, minutes.overview);
    assert_eq!(store.voice_note_input_version("a").unwrap(), Some(1));
    assert_eq!(store.voice_note_progress("b").unwrap(), None);
    assert_eq!(store.voice_note_edition("b").unwrap(), Some(minutes));
    drop(store);
    let db = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    let raw: String = db
        .query_row("SELECT edition_json FROM voice_notes", [], |r| r.get(0))
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let sources = &value["sources"];
    for (i, record) in ["a", "b"].into_iter().enumerate() {
        assert_eq!(sources[i]["record_id"], record);
        assert_eq!(sources[i]["segment_id"], 1);
        assert_eq!(sources[i]["start_char"], 0);
        assert_eq!(sources[i]["end_char"], 4 + i);
    }
    db.execute(
        "UPDATE voice_notes SET edition_json=json_set(edition_json,'$.sources[1].record_id','a')",
        [],
    )
    .unwrap();
    drop(db);
    assert!(dir.open().voice_note_edition("b").is_err());
}

#[test]
fn stale_or_invalid_results_cannot_commit_or_resurrect_a_note() {
    let dir = support::Directory::new("stale-edition");
    let mut store = dir.open();
    let mut minutes = seed(&mut store);
    store
        .publish_voice_note("b", 1, &minutes, |_| Ok(()))
        .unwrap();
    store
        .transact_voice_note_progress("a", 1, Some(&json!({"done":1})), |_| Ok(()))
        .unwrap();
    store
        .transact_records(&["b"], |w| {
            w.append_transcript("b", "再等等", 900, 1000, "local")
        })
        .unwrap();
    assert_eq!(store.voice_note_input_version("a").unwrap(), Some(2));
    assert!(matches!(
        store.publish_voice_note("a", 1, &minutes, |_| Ok(())),
        Err(StoreError::Domain(ProductError::StaleRequest))
    ));
    assert!(store
        .transact_voice_note_progress("a", 1, Some(&json!({})), |_| Ok(()))
        .is_err());
    minutes.spine_revision = store
        .voice_note_read("b")
        .unwrap()
        .unwrap()
        .aggregate
        .spine
        .revision();
    minutes.topics[0]
        .citations
        .push(SegmentId::new(999).unwrap());
    assert!(store
        .publish_voice_note("b", 2, &minutes, |_| Ok(()))
        .is_err());
    drop(store);
    let store = dir.open();
    assert!(store.voice_note_progress("b").unwrap().is_none());
    assert!(store.voice_note_summary("a").unwrap().is_none());
}

#[test]
fn edition_and_workspace_changes_commit_or_roll_back_together() {
    let dir = support::Directory::new("atomic-edition");
    let mut store = dir.open();
    let minutes = seed(&mut store);
    let partial = json!({"attempt":1});
    store
        .transact_voice_note_progress("b", 1, Some(&partial), |_| Ok(()))
        .unwrap();
    let err = store
        .publish_voice_note("a", 1, &minutes, |w| {
            w.append_transcript("b", "再等等", 900, 1000, "local")
        })
        .unwrap_err();
    assert!(matches!(
        err,
        StoreError::Domain(ProductError::StaleRequest)
    ));
    assert_eq!(store.voice_note_input_version("b").unwrap(), Some(1));
    assert_eq!(
        store
            .voice_note_read("b")
            .unwrap()
            .unwrap()
            .aggregate
            .spine
            .iter()
            .count(),
        2
    );
    for (fault, committed) in [
        (FsFaultPoint::AtomicRename, false),
        (FsFaultPoint::StoreDirSync, true),
    ] {
        let guard = arm_fs_fault(fault, 0, "edition fault");
        let err = store
            .publish_voice_note("b", 1, &minutes, |w| {
                w.propose_item(ItemKind::Task, "改读前两章", vec![support::source("b")])?;
                Ok(())
            })
            .unwrap_err();
        drop(guard);
        assert_eq!(matches!(err, StoreError::CommitUncertain(_)), committed);
        drop(store);
        store = dir.open();
        assert_eq!(store.state().items.len(), usize::from(committed));
        assert_eq!(
            store.voice_note_progress("a").unwrap().as_ref(),
            (!committed).then_some(&partial)
        );
        assert_eq!(
            store.voice_note_edition("b").unwrap().as_ref(),
            committed.then_some(&minutes)
        );
    }
}

#[test]
fn recovered_note_preserves_edits_and_rejects_old_results_even_after_final_purge() {
    let dir = support::Directory::new("trash-edition");
    let mut store = dir.open();
    let mut minutes = seed(&mut store);
    let source = koe_engine::product::SourceRef {
        record_id: "b".into(),
        segment_id: SegmentId::new(1).unwrap(),
    };
    store
        .transact_records(&["b"], |w| w.edit_segment_text(&source, "改读前两章。"))
        .unwrap();
    let version = store.voice_note_input_version("a").unwrap().unwrap();
    minutes.spine_revision = store
        .voice_note_read("a")
        .unwrap()
        .unwrap()
        .aggregate
        .spine
        .revision();
    store
        .publish_voice_note("a", version, &minutes, |_| Ok(()))
        .unwrap();
    store
        .transact_voice_note_progress("a", version, Some(&json!({"done":1})), |_| Ok(()))
        .unwrap();
    let trash = |store: &mut ProductStore| {
        store
            .transact_records(&["a", "b"], |w| {
                w.trash_record("a", 1_900_000_000_000)?;
                w.trash_record("b", 1_900_000_000_000)
            })
            .unwrap();
    };
    let reject_late_result = |store: &mut ProductStore| {
        assert!(store
            .publish_voice_note("a", version, &minutes, |_| Ok(()))
            .is_err());
    };
    trash(&mut store);
    reject_late_result(&mut store);
    store
        .transact_records(&["a", "b"], |w| {
            w.restore_record("a")?;
            w.restore_record("b")
        })
        .unwrap();
    reject_late_result(&mut store);
    assert!(store.voice_note_progress("a").unwrap().is_none());
    assert!(store.voice_note_edition("b").unwrap().is_none());
    assert_eq!(store.voice_note_history("b").unwrap().len(), 1);

    trash(&mut store);
    for id in ["a", "b"] {
        store.transact(|w| w.purge_record(id)).unwrap();
    }
    drop(store);
    let mut store = dir.open();
    reject_late_result(&mut store);
    let db = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    let count: i64 = db
        .query_row("SELECT count(*) FROM voice_notes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        count, 0,
        "history, edition and progress share the deleted row"
    );
}

#[test]
fn edition_search_keeps_physical_sources_through_reopen_rebuild_and_withdrawal() {
    use koe_client_services::product_store::SearchFilter;
    let dir = support::Directory::new("edition-search");
    let mut store = dir.open();
    seed(&mut store);
    store
        .transact_records(&["b"], |w| {
            w.append_transcript("b", "交给小林", 900, 1000, "local")
        })
        .unwrap();
    let version = store.voice_note_input_version("b").unwrap().unwrap();
    let read = store.voice_note_read("b").unwrap().unwrap();
    let minutes = parse_persisted_meeting_minutes_json(
        r#"{"schemaVersion":2,"title":"ReadingPlan","overview":"OverviewOnly",
            "topics":[{"text":"WorkHandoff","summary":"SecondTopic","sources":["S3"],
            "points":[{"text":"Proofread","sources":["S3"]}]}],
            "decisions":[],"actions":[{"text":"PublishDraft","sources":["S3"]}],"questions":[]}"#,
        &read.aggregate.spine,
        false,
    )
    .unwrap();
    store
        .publish_voice_note("a", version, &minutes, |_| Ok(()))
        .unwrap();
    let check = |store: &ProductStore| {
        for query in [
            "ReadingPlan",
            "OverviewOnly",
            "WorkHandoff",
            "SecondTopic",
            "Proofread",
            "PublishDraft",
        ] {
            for filter in [
                SearchFilter::default(),
                SearchFilter {
                    date_to: Some(100),
                    ..SearchFilter::default()
                },
            ] {
                let hits = store
                    .search_records_grouped_filtered(query, &filter, 2)
                    .unwrap();
                assert_eq!(hits.len(), 1, "{query} {filter:?}");
                let evidence = store
                    .search_filtered(&koe_engine::product::SearchScope::All, query, &filter, 2)
                    .unwrap();
                if matches!(query, "ReadingPlan" | "OverviewOnly") {
                    assert!(evidence.is_empty(), "{query} {filter:?}");
                } else {
                    assert_eq!(evidence.len(), 1);
                    assert_eq!(evidence[0].quote, "交给小林");
                }
                if !matches!(query, "ReadingPlan" | "OverviewOnly") {
                    assert_eq!(hits[0].source.record_id, "b");
                    assert_eq!(hits[0].source.segment_id.ordinal(), 2);
                    assert_eq!(hits[0].quote, "交给小林");
                }
            }
        }
    };
    check(&store);
    store
        .transact_records(&["b"], |w| w.rename_record("b", "EditorialTitle"))
        .unwrap();
    check(&store);
    assert_eq!(store.search_records_grouped("EditorialTitle", 1).unwrap().len(), 1);
    let renamed = store
        .search(&koe_engine::product::SearchScope::All, "EditorialTitle", 1)
        .unwrap();
    assert_eq!(renamed[0].source.record_id, "b");
    drop(store);
    check(&dir.open());
    let db = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    db.execute("DELETE FROM record_title_fts", []).unwrap();
    drop(db);
    let mut store = dir.open();
    check(&store);
    store
        .transact_records(&["a"], |w| {
            w.append_transcript("a", "改口", 900, 1000, "local")
        })
        .unwrap();
    drop(store);
    let store = dir.open();
    for query in ["ReadingPlan", "PublishDraft"] {
        assert!(store.search_records_grouped(query, 1).unwrap().is_empty());
    }
}

#[test]
fn search_keeps_the_correction_as_evidence_even_when_the_note_summarizes_it() {
    use koe_client_services::product_store::SearchFilter;
    use koe_engine::product::SearchScope;

    let dir = support::Directory::new("edition-correction");
    let mut store = dir.open();
    let minutes = seed(&mut store);
    let version = store.voice_note_input_version("a").unwrap().unwrap();
    store
        .publish_voice_note("a", version, &minutes, |_| Ok(()))
        .unwrap();
    for filter in [
        SearchFilter::default(),
        SearchFilter {
            date_to: Some(100),
            ..SearchFilter::default()
        },
    ] {
        let evidence = store
            .search_filtered(&SearchScope::All, "改读前两章", &filter, 10)
            .unwrap();
        assert_eq!(evidence.len(), 1, "{filter:?} {evidence:?}");
        assert_eq!(evidence[0].source.record_id, "b");
        let grouped = store
            .search_records_grouped_filtered("改读前两章", &filter, 1)
            .unwrap();
        assert_eq!(grouped[0].source.record_id, "b");
        assert!(store
            .search_filtered(&SearchScope::All, "读书", &filter, 10)
            .unwrap()
            .is_empty());
        assert_eq!(
            store
                .search_records_grouped_filtered("读书", &filter, 1)
                .unwrap()
                .len(),
            1
        );
    }
}
