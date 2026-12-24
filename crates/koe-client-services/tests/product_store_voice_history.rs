#![allow(clippy::unwrap_used)]

#[path = "support/mod.rs"]
mod support;

use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers, WORKSPACE_DB_FILE};
use koe_engine::product::{ProductError, ProductWorkspace, RecordOrigin, SourceRef};
use rusqlite::Connection;

fn insert(
    w: &mut ProductWorkspace,
    id: &str,
    text: &str,
    end: u64,
) -> Result<SourceRef, ProductError> {
    w.insert_record(
        id.into(),
        id.into(),
        RecordOrigin::ImportedAudio,
        0,
        1_900_000_000,
        end,
    )?;
    let segment_id = w.append_transcript(id, text, 0, end, "test-asr")?;
    Ok(SourceRef {
        record_id: id.into(),
        segment_id,
    })
}

#[test]
fn first_edit_keeps_untimed_original_but_append_and_title_do_not_create_history() {
    let dir = support::Directory::new("history-single");
    let mut store = dir.open();
    let source = store
        .transact_records(&["a"], |w| insert(w, "a", "不买三本", 0))
        .unwrap();
    store
        .transact_records(&["a"], |w| {
            w.append_transcript("a", "第二句", 0, 0, "test-asr")
        })
        .unwrap();
    store
        .transact_records(&["a"], |w| w.rename_record("a", "书单"))
        .unwrap();
    assert!(store.voice_note_for_record("a").is_none());
    store
        .transact_records(&["a"], |w| w.edit_segment_text(&source, "买三本"))
        .unwrap();
    drop(store);
    let store = dir.open();
    let note = store
        .voice_note_for_record("a")
        .expect("edited QuickNote must retain source");
    assert_eq!(note.batch_id, "single:a");
    assert_eq!(note.source_duration_ms, 0);
    assert!(note.member_at_ms(0).is_none());
    let history = store.voice_note_history("a").unwrap();
    assert_eq!(history.len(), 1);
    let revision = &history[0];
    assert_eq!(revision.before.len(), 1);
    assert_eq!(revision.before[0].text, "不买三本");
    assert_eq!(revision.after[0].text, "买三本");
    assert_eq!(revision.after[0].original_text.as_deref(), Some("不买三本"));
    assert_eq!(revision.before[0].provider, "test-asr");
    assert_eq!(revision.replacements[&1], [1]);
    assert_eq!(store.full_hydration_count(), 0);
}

#[test]
fn partial_purge_removes_only_its_history_and_failed_edit_does_not_publish() {
    let dir = support::Directory::new("history-group");
    let mut store = dir.open();
    let member = |id: &str, start_ms| VoiceNoteMember {
        record_id: id.into(),
        start_ms,
        end_ms: start_ms + 1000,
        file_offset_ms: 0,
    };
    let note = VoiceNoteMembers::new(
        "take".into(),
        2000,
        vec![member("a", 0), member("b", 1000)],
        vec![],
    );
    let (a, b) = store
        .transact_voice_note(&["a", "b"], note, |w| {
            Ok((
                insert(w, "a", "私密原话", 1000)?,
                insert(w, "b", "不买三本", 1000)?,
            ))
        })
        .unwrap();
    let db = Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    db.execute(r#"UPDATE voice_notes SET manual_json='{"version":1,"title":"手写标题"}', edition_json='{}', progress_json='{}'"#,[]).unwrap();
    let read = || {
        db.query_row("SELECT input_version,manual_json,edition_json IS NULL AND progress_json IS NULL FROM voice_notes",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?))).unwrap()
    };
    let initial = read();
    store
        .transact_records(&["b"], |w| w.rename_record("b", "修订标题"))
        .unwrap();
    store
        .transact_records(&["b"], |w| w.edit_segment_text(&b, "不买三本"))
        .unwrap();
    assert_eq!(initial, read());
    {
        let _fail = arm_fs_fault(FsFaultPoint::AtomicWrite, 0, "rollback");
        assert!(store
            .transact_records(&["a"], |w| w.edit_segment_text(&a, "失败"))
            .is_err());
    }
    assert_eq!(initial, read());
    store
        .transact_records(&["a", "b"], |w| {
            w.edit_segment_text(&a, "私密修订")?;
            w.edit_segment_text(&b, "买三本")
        })
        .unwrap();
    let (version, manual, withdrawn) = read();
    assert_eq!(version, 2);
    assert!(withdrawn);
    assert!(manual.contains("私密原话") && manual.contains("买三本"));
    store
        .transact_records(&["b"], |w| w.edit_segment_text(&b, "买四本"))
        .unwrap();
    store
        .transact_records(&["b"], |w| w.set_segment_speaker(&b, Some("小李")))
        .unwrap();
    store
        .transact_records(&["a"], |w| w.trash_record("a", 1_900_000_000_000))
        .unwrap();
    store.transact(|w| w.purge_record("a")).unwrap();
    drop(store);
    let store = dir.open();
    let history = store.voice_note_history("b").unwrap();
    assert_eq!(history.len(), 3);
    assert!(history
        .iter()
        .all(|h| h.record_id == "b" && h.after_revision > h.before_revision));
    assert_eq!(history[0].after_revision, history[1].before_revision);
    assert_eq!(history[1].before[0].text, "买三本");
    assert_eq!(history[1].after[0].text, "买四本");
    assert_eq!(history[2].before[0].speaker, None);
    assert_eq!(history[2].after[0].speaker.as_deref(), Some("小李"));
    assert!(store.voice_note_history("a").unwrap().is_empty());
    let (_, manual, _) = read();
    assert!(!manual.contains("私密"));
    assert!(manual.contains("手写标题") && manual.contains("不买三本") && manual.contains("小李"));
}
