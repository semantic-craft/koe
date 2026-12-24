use super::{command_at, json, KoeRuntime, RecordOrigin, Sandbox, NOW};
use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};

#[test]
fn marking_a_later_slice_updates_the_whole_note_once_and_survives_reopening() {
    let dir = Sandbox::new("manual-note-marks");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let member = |id: &str, start_ms, end_ms| VoiceNoteMember {
        record_id: id.into(),
        start_ms,
        end_ms,
        file_offset_ms: 500,
    };
    let members = VoiceNoteMembers::new(
        "batch".into(),
        110_000,
        vec![member("head", 0, 105_000), member("tail", 105_000, 110_000)],
        vec![1_000, 1_000, 109_000],
    );
    runtime
        .store
        .transact_voice_note(&["head", "tail"], members, |w| {
            for (id, duration) in [("head", 105_000), ("tail", 5_000)] {
                w.insert_record(id.into(), id.into(), RecordOrigin::Bean, 7, NOW, duration)?;
                w.append_transcript(id, id, 0, 2_000, "manual")?;
                w.append_transcript(id, "second", 2_000, duration, "manual")?;
            }
            Ok(())
        })
        .unwrap();
    let version = runtime
        .store
        .voice_note_input_version("head")
        .unwrap()
        .unwrap();
    runtime
        .store
        .transact_voice_note_progress("head", version, Some(&json!({"old":true})), |_| Ok(()))
        .unwrap();
    runtime
        .commit_record("head", |w| w.rename_record("head", "改名"))
        .unwrap();
    assert_eq!(
        runtime.store.voice_note_input_version("head").unwrap(),
        Some(version)
    );
    assert!(runtime.store.voice_note_progress("head").unwrap().is_some());

    for _ in 0..2 {
        command_at(
            &mut runtime,
            json!({"type":"add_highlight","recordId":"tail","segmentId":"S2"}),
            NOW,
        );
    }
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(runtime.record("tail").unwrap().aggregate.bookmarks, [2_000]);
    let note = runtime.store.voice_note_read("head").unwrap().unwrap();
    assert_eq!(note.members.marks_ms, [1_000, 1_000, 107_000, 109_000]);
    assert_eq!(note.aggregate.bookmarks, [1_000, 107_000, 109_000]);
    assert_eq!(
        runtime.store.voice_note_input_version("head").unwrap(),
        Some(version + 1)
    );
    assert!(runtime.store.voice_note_progress("head").unwrap().is_none());
    let selected = command_at(
        &mut runtime,
        json!({"type":"select_record","recordId":"head"}),
        NOW,
    );
    assert_eq!(
        selected["detail"]["segments"][3]["marksMs"],
        json!([107_000, 109_000])
    );
}
