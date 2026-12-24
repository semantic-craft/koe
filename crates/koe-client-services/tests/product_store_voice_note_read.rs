#![allow(clippy::unwrap_used)]

#[path = "support/mod.rs"]
mod support;

use koe_client_services::product_store::{ProductStore, VoiceNoteMember, VoiceNoteMembers};
use koe_engine::domain::SegmentId;
use koe_engine::product::{ProductError, ProductWorkspace, RecordOrigin, SourceRef};

fn member(id: &str, start_ms: u64, file_offset_ms: u64) -> VoiceNoteMember {
    VoiceNoteMember {
        record_id: id.into(),
        start_ms,
        end_ms: start_ms + 1000,
        file_offset_ms,
    }
}

fn insert(w: &mut ProductWorkspace, id: &str) -> Result<(), ProductError> {
    w.insert_record(
        id.into(),
        id.into(),
        RecordOrigin::ImportedAudio,
        0,
        1_900_000_100,
        1000,
    )
}

fn seed(store: &mut ProductStore) {
    let note = VoiceNoteMembers::new(
        "take".into(),
        3000,
        vec![member("a", 0, 0), member("b", 2000, 500)],
        vec![100, 1500, 2100, 2100, 2200, 3000],
    );
    store
        .transact_voice_note(&["a", "b", "legacy"], note, |w| {
            insert(w, "legacy")?;
            insert(w, "a")?;
            insert(w, "b")?;
            w.append_transcript("a", "第一句", 0, 300, "local")?;
            let source = SourceRef {
                record_id: "b".into(),
                segment_id: w.append_transcript("b", "片段二", 100, 400, "local")?,
            };
            w.set_segment_speaker(&source, Some("乙"))?;
            w.edit_segment_text(&source, "第二句")?;
            w.append_transcript("b", "无时间", 0, 0, "local")?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn reading_from_second_slice_preserves_originals_and_joins_on_the_source_clock() {
    let dir = support::Directory::new("voice-note-read");
    seed(&mut dir.open());
    let store = dir.open();
    let read = store.voice_note_read("b").unwrap().unwrap();
    let aggregate = &read.aggregate;
    assert_eq!(
        aggregate
            .spine
            .iter()
            .map(|s| (s.id.ordinal(), s.text.as_str(), s.start_ms, s.end_ms))
            .collect::<Vec<_>>(),
        [
            (1, "第一句", 0, 300),
            (2, "第二句", 2100, 2400),
            (3, "无时间", 0, 0),
        ]
    );

    assert_eq!(aggregate.recording_id, "a");
    assert_eq!(aggregate.duration_ms, 3000);
    assert_eq!(aggregate.bookmarks, [100, 1500, 2100, 2200, 3000]);
    assert_eq!(read.members.marks_ms, [100, 1500, 2100, 2100, 2200, 3000]);
    let s1 = SegmentId::new(1).unwrap();
    let s2 = SegmentId::new(2).unwrap();
    let second = read.source(s2).unwrap();
    assert_eq!(
        second.source,
        SourceRef {
            record_id: "b".into(),
            segment_id: s1
        }
    );
    assert_eq!(read.segment_id(&second.source), Some(s2));
    assert_eq!(read.segment_id(&read.source(s1).unwrap().source), Some(s1));
    assert_eq!(
        read.segment_id(&SourceRef {
            record_id: "legacy".into(),
            segment_id: s1
        }),
        None
    );
    let original = store.record("b").unwrap();
    let seg = original.aggregate.spine.get(s1).unwrap();
    assert_eq!(second.content_revision, original.content_revision);
    assert_eq!(second.revision, seg.revision);
    assert_eq!(seg.start_ms, 100);
    assert_eq!(
        aggregate.spine.get(s2).unwrap().speaker.as_deref(),
        Some("乙")
    );
    assert_eq!(
        aggregate.spine.get(s2).unwrap().original_text,
        seg.original_text
    );
    assert_eq!(read.file_position(2100), Some(("b", 600)));
    assert_eq!(read.note_position("b", 600), Some(2100));
    assert_eq!(read.file_position(3000), Some(("b", 1500)));
    assert_eq!(read.note_position("b", 1500), Some(3000));
    assert!(read.file_position(1500).is_none());
    assert!(read.note_position("a", 1000).is_none());
    assert!(read.note_position("b", 499).is_none());
    assert!(read.note_position("b", u64::MAX).is_none());
    assert_eq!(store.voice_note_read("a").unwrap().unwrap(), read);
    assert!(store.voice_note_read("legacy").unwrap().is_none());
}

fn seed_backfilled(store: &mut ProductStore) {
    let mut note = VoiceNoteMembers::new(
        "partial".into(),
        2000,
        vec![member("b", 1000, 0)],
        vec![1000],
    );
    store
        .transact_voice_note(&["b"], note.clone(), |w| {
            insert(w, "b")?;
            w.append_transcript("b", "后半", 50, 300, "local")?;
            Ok(())
        })
        .unwrap();
    note.members.insert(0, member("a", 0, 0));
    store
        .transact_voice_note(&["a"], note, |w| {
            insert(w, "a")?;
            w.append_transcript("a", "前半", 0, 300, "local")?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn backfilled_note_publishes_under_the_original_entry_with_earlier_sources() {
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::AnalysisStage;

    let dir = support::Directory::new("voice-note-backfill");
    let mut store = dir.open();
    seed_backfilled(&mut store);
    let read = store.voice_note_read("a").unwrap().unwrap();
    let entry = &read.aggregate.recording_id;
    assert_eq!(entry, "b");
    let sources = [1, 2].map(|id| {
        read.source(SegmentId::new(id).unwrap())
            .unwrap()
            .source
            .clone()
    });
    assert_eq!(sources, [support::source("a"), support::source("b")]);
    let minutes = parse_meeting_minutes_json(
        r#"{"schemaVersion":2,"title":"前后两段","overview":"前半","topics":[{"text":"前半","summary":"前半","sources":["S1"]}],"decisions":[],"actions":[],"questions":[]}"#,
        &read.aggregate.spine,
    ).unwrap();
    let version = store.voice_note_input_version(entry).unwrap().unwrap();
    store
        .publish_voice_note(entry, version, &minutes, |w| {
            let key = w.begin_analysis(entry, AnalysisStage::Summarizing)?;
            w.complete_voice_note(&key, &read.aggregate, &sources, &minutes)
        })
        .unwrap();
    drop(store);
    let store = dir.open();
    assert_eq!(store.voice_note_entry_id("a"), Some("b"));
    assert_eq!(
        store.voice_note_edition("b").unwrap().unwrap().title,
        minutes.title
    );
}

#[test]
fn entry_survives_backfill_and_a_trashed_member_becomes_a_gap() {
    let dir = support::Directory::new("voice-note-entry");
    let mut store = dir.open();
    seed_backfilled(&mut store);
    drop(store);
    let mut store = dir.open();
    assert_eq!(store.voice_note_entry_id("a"), Some("b"));
    assert_eq!(store.full_hydration_count(), 0);
    let read = store.voice_note_read("a").unwrap().unwrap();
    assert_eq!(read.aggregate.recording_id, "b");
    assert_eq!(read.aggregate.spine.first().unwrap().text, "前半");
    assert_eq!(read.file_position(1000), Some(("b", 0)));
    assert!(read.note_position("a", 1000).is_none());
    store
        .transact_records(&["b"], |w| w.trash_record("b", 1_900_000_000_000))
        .unwrap();
    assert!(store.voice_note_entry_id("b").is_none());
    assert!(store.voice_note_read("b").unwrap().is_none());
    assert_eq!(store.voice_note_entry_id("a"), Some("a"));
    let visible = store.voice_note_read("a").unwrap().unwrap();
    assert_eq!(visible.members.note_id, "b");
    assert_eq!(visible.members.gaps().collect::<Vec<_>>(), vec![1000..2000]);
    assert_eq!(visible.aggregate.spine.len(), 1);
    assert!(visible.file_position(1000).is_none());
    assert!(visible.note_position("b", 0).is_none());
}

#[test]
fn existing_minutes_belong_only_to_the_unchanged_single_record() {
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::AnalysisStage;

    let dir = support::Directory::new("voice-note-single");
    let mut store = dir.open();
    let mut note = VoiceNoteMembers::new("take".into(), 1000, vec![member("a", 0, 0)], vec![]);
    store.transact_records(&["a"], |w| {
        insert(w, "a")?;
        w.append_transcript("a", "周一开会", 0, 100, "local")?;
        let key = w.begin_analysis("a", AnalysisStage::Summarizing)?;
        let minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"安排","overview":"周一开会","topics":[{"text":"时间","summary":"周一开会","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
            &w.record("a").unwrap().aggregate.spine,
        ).unwrap();
        w.complete_summary(&key, minutes)?;
        Ok(())
    }).unwrap();
    let original = store.record("a").unwrap();
    assert!(original.aggregate.minutes.is_some());
    store
        .transact_voice_note(&["a"], note.clone(), |_| Ok(()))
        .unwrap();
    let read = store.voice_note_read("a").unwrap().unwrap();
    assert_eq!(read.aggregate, original.aggregate);

    note.members.push(member("b", 1000, 0));
    note.source_duration_ms = 2000;
    store
        .transact_voice_note(&["b"], note, |w| {
            insert(w, "b")?;
            w.append_transcript("b", "改成周二", 0, 100, "local")?;
            Ok(())
        })
        .unwrap();
    assert!(store
        .voice_note_read("a")
        .unwrap()
        .unwrap()
        .aggregate
        .minutes
        .is_none());
    assert_eq!(store.record("a").unwrap().aggregate, original.aggregate);
}
