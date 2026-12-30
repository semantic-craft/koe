#![allow(clippy::unwrap_used)]

#[path = "support/mod.rs"]
mod support;

use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::product_store::{ProductStore, VoiceNoteMember, VoiceNoteMembers};
use koe_engine::domain::MeetingMinutes;
use koe_engine::minutes::parse_meeting_minutes_json;
use koe_engine::product::{AnalysisStage, ItemKind, RecordOrigin, ReviewDecision};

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
            for (id, text) in [("a", "决定按70%灰度推进"), ("b", "周五前完成压测验收")]
            {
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
    parse_meeting_minutes_json(
        r#"{"schemaVersion":2,"title":"灰度评审","overview":"按70%灰度推进","topics":[{"text":"灰度节奏","summary":"按70%灰度推进","sources":["S1"]}],"decisions":[{"text":"按70%灰度推进","sources":["S1"]}],"actions":[{"text":"周五前完成压测验收","due":"周五","sources":["S2"]}],"questions":[]}"#,
        &read.aggregate.spine,
    ).unwrap()
}
fn publish(store: &mut ProductStore, minutes: &MeetingMinutes) -> Vec<String> {
    let read = store.voice_note_read("a").unwrap().unwrap();
    let sources = [support::source("a"), support::source("b")];
    store
        .publish_voice_note("a", 1, minutes, |w| {
            let key = w.begin_analysis("a", AnalysisStage::Summarizing)?;
            w.complete_voice_note(&key, &read.aggregate, &sources, minutes)
        })
        .unwrap()
}

#[test]
fn changes_to_one_member_withdraw_the_whole_editions_pending_items_atomically() {
    let dir = support::Directory::new("withdraw");
    let mut store = dir.open();
    let minutes = seed(&mut store);
    let ids = publish(&mut store, &minutes);
    assert_eq!(ids.len(), 2);
    assert_eq!(store.state().items[&ids[0]].sources, [support::source("b")]);
    assert!(publish(&mut store, &minutes).is_empty());
    store
        .transact_records(&["a"], |w| w.rename_record("a", "新标题"))
        .unwrap();
    drop(store);
    let mut store = dir.open();
    assert_eq!(store.state().items.len(), 2);
    for (fault, committed) in [
        (FsFaultPoint::AtomicRename, false),
        (FsFaultPoint::StoreDirSync, true),
    ] {
        let guard = arm_fs_fault(fault, 0, "withdraw");
        let result = store.transact_records(&["b"], |w| {
            w.append_transcript("b", "取消验收", 900, 1000, "local")
        });
        assert!(result.is_err());
        drop(guard);
        drop(store);
        store = dir.open();
        assert_eq!(store.voice_note_edition("a").unwrap().is_none(), committed);
        assert_eq!(store.state().items.is_empty(), committed);
        assert_eq!(
            store.voice_note_input_version("a").unwrap(),
            Some(if committed { 2 } else { 1 })
        );
    }
    assert!(store
        .publish_voice_note("a", 1, &minutes, |_| Ok(()))
        .is_err());
    assert!(store.state().items.is_empty());
}

#[test]
fn trash_preserves_reviewed_edited_and_manually_created_items() {
    for decision in [
        Some(ReviewDecision::Accept),
        Some(ReviewDecision::Dismiss),
        None,
    ] {
        let dir = support::Directory::new("manual");
        let mut store = dir.open();
        let minutes = seed(&mut store);
        let manual = store
            .transact_records(&["a"], |w| {
                w.propose_item(
                    ItemKind::Memory,
                    "按70%灰度推进",
                    vec![support::source("a")],
                )
            })
            .unwrap();
        let ids = publish(&mut store, &minutes);
        assert_eq!(ids.len(), 1);
        store
            .transact_records(&["b"], |w| match decision {
                Some(d) => w.review_item(&ids[0], d),
                None => w.edit_item(&ids[0], "改为下周验收", None),
            })
            .unwrap();
        let before = store.state().items.clone();
        store
            .transact_records(&["a"], |w| w.trash_record("a", 2000))
            .unwrap();
        drop(store);
        let store = dir.open();
        assert_eq!(store.state().items, &before);
        assert!(store.state().items.contains_key(&manual));
    }
}

#[test]
fn replacement_with_fewer_actions_retires_only_removed_proposals() {
    let dir = support::Directory::new("replace");
    let mut store = dir.open();
    let mut minutes = seed(&mut store);
    let ids = publish(&mut store, &minutes);
    minutes.actions.clear();
    assert!(publish(&mut store, &minutes).is_empty());
    assert!(!store.state().items.contains_key(&ids[0]));
    assert!(store.state().items.contains_key(&ids[1]));
    store
        .transact_records(&["b"], |w| w.trash_record("b", 2000))
        .unwrap();
    assert!(store.state().items.is_empty());
}

#[test]
fn whole_note_cannot_reclaim_pending_edits_that_return_to_the_published_values() {
    let dir = support::Directory::new("pending-edits");
    let mut store = dir.open();
    let mut minutes = seed(&mut store);
    let ids = publish(&mut store, &minutes);
    store
        .transact_records(&["a", "b"], |w| {
            w.edit_item(&ids[0], "周五前完成压测验收", None)?;
            w.edit_item(&ids[0], "周五前完成压测验收", Some("周五".into()))?;
            w.edit_item(&ids[1], "待复核", None)?;
            w.edit_item(&ids[1], "按70%灰度推进", None)
        })
        .unwrap();
    drop(store);
    let mut store = dir.open();
    minutes.actions[0].due = None;
    minutes.decisions.clear();
    assert!(publish(&mut store, &minutes).is_empty());
    assert_eq!(store.state().items[&ids[0]].due.as_deref(), Some("周五"));
    assert_eq!(store.state().items[&ids[1]].text, "按70%灰度推进");
    minutes.actions.clear();
    assert!(publish(&mut store, &minutes).is_empty());
    assert_eq!(store.state().items.len(), 2);
}
