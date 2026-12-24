#![allow(clippy::unwrap_used)]

#[path = "support/mod.rs"]
mod support;

use koe_client_services::product_store::{SearchFilter, VoiceNoteMember, VoiceNoteMembers};
use koe_engine::domain::SegmentId;
use koe_engine::product::{RecordOrigin, SourceRef};

#[test]
fn grouped_search_pages_notes_but_locates_the_matching_physical_slice() {
    let dir = support::Directory::new("voice-search");
    let mut store = dir.open();
    let members = [("a", 0), ("b", 1000)].map(|(id, start_ms)| VoiceNoteMember {
        record_id: id.into(),
        start_ms,
        end_ms: start_ms + 1000,
        file_offset_ms: 0,
    });
    let note = VoiceNoteMembers::new("take".into(), 2000, members.into(), vec![]);
    store
        .transact_voice_note(&["a", "b", "z"], note, |ws| {
            for (id, text) in [("a", "budget"), ("b", "budget"), ("z", "budget")] {
                ws.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    100,
                    2000,
                )?;
                ws.append_transcript(id, text, 0, 900, "local")?;
                ws.set_segment_speaker(
                    &SourceRef {
                        record_id: id.into(),
                        segment_id: SegmentId::new(1).unwrap(),
                    },
                    Some("Alice"),
                )?;
            }
            ws.append_transcript("b", "amendment", 1000, 1700, "local")?;
            Ok(())
        })
        .unwrap();
    drop(store);
    let store = dir.open();
    let alice = SearchFilter {
        speaker: Some("alice".into()),
        ..SearchFilter::default()
    };
    let by_date = SearchFilter {
        date_to: Some(100),
        ..SearchFilter::default()
    };
    for (query, filter) in [
        ("budget", &SearchFilter::default()),
        ("budget", &by_date),
        ("budget", &alice),
        ("", &alice),
    ] {
        let hits = store
            .search_records_grouped_filtered(query, filter, 2)
            .unwrap();
        assert_eq!(hits.len(), 2, "{query} {filter:?}");
        assert!(
            hits.iter().any(|e| e.source.record_id == "z"),
            "{query} {filter:?}"
        );
    }
    let hits = store.search_records_grouped("amendment", 1).unwrap();
    assert_eq!(hits[0].source.record_id, "b");
    assert_eq!(hits[0].source.segment_id.ordinal(), 2);
    assert_eq!(hits[0].quote, "amendment");
    assert!(store
        .search_records_grouped_filtered("amendment", &alice, 2)
        .unwrap()
        .is_empty());
}

#[test]
fn a_long_take_cannot_crowd_another_record_out_of_exact_or_partial_matches() {
    let dir = support::Directory::new("voice-many");
    let mut store = dir.open();
    let ids: Vec<_> = (0..260).map(|i| format!("r{i:03}")).collect();
    let members = ids
        .iter()
        .zip(0_u64..)
        .map(|(id, i)| VoiceNoteMember {
            record_id: id.clone(),
            start_ms: i * 1000,
            end_ms: i * 1000 + 1000,
            file_offset_ms: 0,
        })
        .collect();
    let note = VoiceNoteMembers::new("long".into(), 260000, members, vec![]);
    let scope: Vec<_> = ids.iter().map(String::as_str).chain(["z"]).collect();
    store
        .transact_voice_note(&scope, note, |ws| {
            for &id in &scope {
                ws.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    100,
                    1000,
                )?;
                let text = if id == "z" {
                    "budget unrelated additional details"
                } else {
                    "budget plan"
                };
                ws.append_transcript(id, text, 0, 900, "local")?;
            }
            Ok(())
        })
        .unwrap();
    for query in ["budget", "budget plan"] {
        let hits = store.search_records_grouped(query, 2).unwrap();
        assert_eq!(hits.len(), 2, "{query}");
        assert!(
            hits.iter().any(|hit| hit.source.record_id == "z"),
            "{query}"
        );
    }
}
