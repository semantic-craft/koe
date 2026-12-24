#![allow(clippy::unwrap_used)]

#[path = "support/mod.rs"]
mod support;

use koe_client_services::product_store::{ProductStore, StoreError, WORKSPACE_DB_FILE};
use koe_engine::product::{ProductError, ProductWorkspace, RecordOrigin};
use rusqlite::Connection;

fn insert_audio(w: &mut ProductWorkspace, id: &str) -> Result<(), ProductError> {
    w.insert_record(
        id.into(),
        id.into(),
        RecordOrigin::ImportedAudio,
        0,
        1_900_000_100,
        1000,
    )
}

#[test]
fn reopening_rejects_a_record_claimed_by_two_notes() {
    let dir = support::Directory::new("voice-notes");
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact_records(&["a", "b", "tail"], |w| {
            insert_audio(w, "a")?;
            insert_audio(w, "b")?;
            insert_audio(w, "tail")
        })
        .unwrap();
    drop(store);
    let db = Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    for id in ["a", "b"] {
        let payload = serde_json::json!({"version":1, "note_id":id, "batch_id":id, "source_duration_ms":2000,
            "members":[
              {"record_id":id,"start_ms":0,"end_ms":1000,"file_offset_ms":0},
              {"record_id":"tail","start_ms":1000,"end_ms":2000,"file_offset_ms":0}
            ], "marks_ms":[]});
        db.execute(
            "INSERT INTO voice_notes(note_id,input_version,members_json) VALUES (?1,1,?2)",
            [id, &payload.to_string()],
        )
        .unwrap();
    }
    drop(db);
    assert!(matches!(
        ProductStore::open(&dir.0),
        Err(StoreError::InvalidData(_))
    ));
}

use koe_client_base::fault_injection::{FsFaultPoint, arm_fs_fault};
use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
use koe_engine::product::{AllDaySegment, RecordMode};

fn member(id: &str, start_ms: u64) -> VoiceNoteMember {
    VoiceNoteMember {
        record_id: id.into(),
        start_ms,
        end_ms: start_ms + 1000,
        file_offset_ms: 0,
    }
}

fn note(batch: &str, a: &str, b: &str) -> VoiceNoteMembers {
    VoiceNoteMembers::new(
        batch.into(),
        2000,
        vec![member(a, 0), member(b, 1000)],
        vec![1000, 1000, 2000],
    )
}

#[test]
fn source_clock_survives_backfill_recut_and_reopen() {
    let dir = support::Directory::new("voice-notes");
    let mut store = dir.open();
    let mut partial = VoiceNoteMembers::new(
        "take".into(),
        4000,
        vec![member("mid", 1000), member("tail", 3000)],
        vec![50, 1000, 1000, 2500, 4000],
    );
    partial.members[1].file_offset_ms = 3000;
    store
        .transact_voice_note(&["mid", "tail", "unrelated"], partial.clone(), |w| {
            insert_audio(w, "mid")?;
            insert_audio(w, "tail")?;
            insert_audio(w, "unrelated")
        })
        .unwrap();
    drop(store);
    let mut store = dir.open();
    assert_eq!(store.full_hydration_count(), 0);
    assert!(store.voice_note_for_record("unrelated").is_none());
    let saved = store.voice_note_for_record("tail").unwrap();
    assert_eq!(saved, &partial);
    assert_eq!(saved.gaps().collect::<Vec<_>>(), [0..1000, 2000..3000]);
    assert!(saved.member_at_ms(2500).is_none());
    assert_eq!(saved.member_at_ms(4000), Some(&partial.members[1]));
    let mut complete = partial.clone();
    complete.members = vec![
        member("head", 0),
        member("mid", 1000),
        member("fill", 2000),
        member("tail", 3000),
    ];
    complete.note_id = "head".into();
    store
        .transact_voice_note(&["head", "fill"], complete, |w| {
            insert_audio(w, "head")?;
            insert_audio(w, "fill")
        })
        .unwrap();
    drop(store);
    let store = dir.open();
    let saved = store.voice_note_for_batch("take").unwrap();
    assert_eq!(saved.note_id, "mid");
    assert_eq!(saved.member_at_ms(1000), Some(&member("mid", 1000)));
    assert_eq!(saved.member_at_ms(2500), Some(&member("fill", 2000)));
    assert_eq!(saved.marks_ms, partial.marks_ms);
    assert_eq!(saved.gaps().count(), 0);
}

#[test]
fn invalid_membership_and_sql_failure_leave_neither_records_nor_note() {
    let dir = support::Directory::new("voice-notes");
    let mut store = dir.open();
    let original = note("first", "a", "b");
    {
        let _guard = arm_fs_fault(FsFaultPoint::AtomicWrite, 0, "rollback");
        assert!(
            store
                .transact_voice_note(&["a", "b"], original.clone(), |w| {
                    insert_audio(w, "a")?;
                    insert_audio(w, "b")
                })
                .is_err()
        );
    }
    assert!(store.voice_note_for_batch("first").is_none());
    assert!(store.record_header("a").is_none());
    drop(store);
    let mut store = dir.open();
    assert!(store.voice_note_for_batch("first").is_none());
    assert!(store.record_header("a").is_none());
    store
        .transact_voice_note(&["a", "b"], original.clone(), |w| {
            insert_audio(w, "a")?;
            insert_audio(w, "b")
        })
        .unwrap();
    let mut overlap = note("second", "c", "d");
    overlap.members[1].start_ms = 900;
    let mut future = note("second", "c", "d");
    future.version = 2;
    for bad in [
        note("second", "c", "b"),
        note("second", "c", "c"),
        note("second", "c", "missing"),
        overlap,
        future,
    ] {
        assert!(matches!(
            store.transact_voice_note(&["c", "d"], bad, |w| {
                insert_audio(w, "c")?;
                insert_audio(w, "d")
            }),
            Err(StoreError::InvalidData(_))
        ));
        assert!(store.record_header("c").is_none());
    }
    drop(store);
    let store = dir.open();
    assert_eq!(store.voice_note_for_record("b"), Some(&original));
    assert!(store.voice_note_for_batch("second").is_none());
}

#[test]
fn change_and_purge_preserve_manual_data_and_withdraw_outdated_editions() {
    let dir = support::Directory::new("voice-notes");
    let mut store = dir.open();
    let mut membership = note("first", "a", "b");
    store
        .transact_voice_note(&["a", "b"], membership.clone(), |w| {
            insert_audio(w, "a")?;
            insert_audio(w, "b")
        })
        .unwrap();
    let db = Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    let publish = || {
        db.execute(r#"UPDATE voice_notes SET manual_json='{"version":1,"title":"mine"}', edition_json='{"version":1}',progress_json='{"version":1}'"#,[]).unwrap()
    };
    let check = |version: i64| {
        let preserved:bool=db.query_row(r#"SELECT input_version=?1 AND manual_json='{"version":1,"title":"mine"}' AND edition_json IS NULL AND progress_json IS NULL FROM voice_notes"#,[version],|r|r.get(0)).unwrap();
        assert!(preserved);
    };
    publish();
    assert!(matches!(
        store.transact_records(&["a"], |w| w.set_record_mode("a", RecordMode::Meeting)),
        Err(StoreError::InvalidData(_))
    ));
    membership.marks_ms.push(1500);
    store
        .transact_voice_note(&["a", "b"], membership.clone(), |_| Ok(()))
        .unwrap();
    check(2);
    store
        .transact_voice_note(&["a", "b"], membership, |_| Ok(()))
        .unwrap();
    check(2);
    store
        .transact_records(&["b"], |w| w.trash_record("b", 1_900_000_000_000))
        .unwrap();
    check(3);
    publish();
    store.transact(|w| w.purge_record("b")).unwrap();
    check(4);
    drop(store);
    let mut store = dir.open();
    assert_eq!(
        store.voice_note_for_record("a").unwrap().members,
        vec![member("a", 0)]
    );
    assert!(store.voice_note_for_record("b").is_none());
    store
        .transact_records(&["a"], |w| w.trash_record("a", 1_900_000_000_000))
        .unwrap();
    store
        .transact_records(&["a"], |w| w.purge_record("a"))
        .unwrap();
    drop(store);
    assert!(dir.open().voice_note_for_batch("first").is_none());
}

#[test]
fn only_an_explicit_same_source_bean_transfer_can_use_all_day_slices() {
    let dir = support::Directory::new("voice-notes");
    let mut store = dir.open();
    store
        .transact_records(&["a", "b", "c", "d", "e", "f"], |w| {
            for (id, file, created, ordinal) in [
                ("a", 1, 86399, 1),
                ("b", 1, 86400, 2),
                ("c", 2, 86400, 3),
                ("d", 1, 86410, 4),
            ] {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::Bean,
                    file,
                    created,
                    1000,
                )?;
                w.group_all_day(
                    id,
                    AllDaySegment {
                        run_id: "same-day".into(),
                        ordinal,
                    },
                )?;
            }
            insert_audio(w, "e")?;
            w.set_record_mode("e", RecordMode::Meeting)?;
            insert_audio(w, "f")?;
            w.set_record_mode("f", RecordMode::AllDay)
        })
        .unwrap();
    drop(store);
    let mut store = dir.open();
    assert!(store.voice_note_for_record("a").is_none());
    for id in ["c", "d", "e", "f"] {
        assert!(matches!(
            store.transact_voice_note(&["a", id], note("file", "a", id), |_| Ok(())),
            Err(StoreError::InvalidData(_))
        ));
    }
    store
        .transact_voice_note(&["a", "b"], note("file", "a", "b"), |_| Ok(()))
        .unwrap();
    drop(store);
    let store = dir.open();
    assert_eq!(
        store.voice_note_for_record("b"),
        Some(&note("file", "a", "b"))
    );
    assert!(store.voice_note_for_record("c").is_none());
}
