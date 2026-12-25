#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/mod.rs"]
mod support;

use std::fs;
use std::path::Path;

use koe_client_services::product_store::{
    ProductStore, RecordQuery, StoreError, WORKSPACE_DB_FILE,
};
use koe_engine::minutes::parse_meeting_minutes_json;
use koe_engine::product::{AnalysisStage, RecordOrigin, SearchScope};
use support::Directory;

fn dir_entry_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn open_readonly_fast_empty_dir_creates_zero_files_and_rejects_mutations() {
    let dir = Directory::new("koe-ro-fast-empty");
    assert!(dir_entry_names(&dir.0).is_empty());

    let mut store = ProductStore::open_readonly_fast(&dir.0).unwrap();
    assert!(store.query_headers(RecordQuery::All).is_empty());
    assert_eq!(store.state().revision, 0);
    assert_eq!(store.hydrated_cache_len(), 0);
    assert!(
        dir_entry_names(&dir.0).is_empty(),
        "open_readonly_fast on empty dir must create zero files, found: {:?}",
        dir_entry_names(&dir.0)
    );
    assert!(!dir.0.join(WORKSPACE_DB_FILE).exists());
    assert!(!dir.0.join(".koe-workspace.lock").exists());

    assert!(matches!(
        store.transact_meta_and_items(|w| {
            w.set_ble_auto_connect(false);
            Ok(())
        }),
        Err(StoreError::Unavailable)
    ));
    assert!(matches!(
        store.transact_record("rec-1", |w| {
            w.insert_record(
                "rec-1".into(),
                "title".into(),
                RecordOrigin::Note,
                0,
                100,
                0,
            )
        }),
        Err(StoreError::Unavailable)
    ));
    assert!(matches!(
        store.transact_records(&["rec-1"], |_| Ok(())),
        Err(StoreError::Unavailable)
    ));
    assert!(matches!(
        store.begin_ask(SearchScope::All, "test", 1_800_000_000, true),
        Err(StoreError::Unavailable)
    ));
    assert!(matches!(
        store.maybe_optimize_fts_idle(1_800_000_000),
        Err(StoreError::Unavailable)
    ));
    assert!(
        dir_entry_names(&dir.0).is_empty(),
        "rejected readonly mutations must leave zero files on disk, found: {:?}",
        dir_entry_names(&dir.0)
    );
}

#[test]
fn open_readonly_fast_fts_corruption_fallback_vs_strict_open_tamper_and_heal() {
    let dir = Directory::new("koe-ro-fast-fts");
    {
        let mut store = dir.open();
        store
            .transact_record("rec-a", |w| {
                w.insert_record(
                    "rec-a".into(),
                    "架构评审".into(),
                    RecordOrigin::Note,
                    0,
                    1_000,
                    2_000,
                )?;
                w.append_transcript(
                    "rec-a",
                    "量子加密网关压力测试与吞吐验证",
                    0,
                    1_000,
                    "manual",
                )?;
                w.append_transcript(
                    "rec-a",
                    "secondary distributed ledger verification",
                    1_000,
                    2_000,
                    "manual",
                )?;
                Ok(())
            })
            .unwrap();
    }

    // Corrupt FTS5 shadow data.
    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute(
            "UPDATE record_search_fts_data SET block = X'deadbeefcafebabe' WHERE id > 1",
            [],
        )
        .unwrap();
    }

    let db_bytes_before = fs::read(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    let ro_corrupt = ProductStore::open_readonly_fast(&dir.0).unwrap();
    assert_eq!(ro_corrupt.fts_self_heal_count(), 0);
    let hits = ro_corrupt.search(&SearchScope::All, "量子加密", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source.record_id, "rec-a");
    let grouped = ro_corrupt
        .search_records_grouped("distributed ledger", 10)
        .unwrap();
    assert_eq!(grouped.len(), 1);
    assert_eq!(grouped[0].source.record_id, "rec-a");
    assert_eq!(ro_corrupt.fts_self_heal_count(), 0);
    drop(ro_corrupt);
    assert_eq!(
        fs::read(dir.0.join(WORKSPACE_DB_FILE)).unwrap(),
        db_bytes_before,
        "readonly fast fallback must not modify workspace.db"
    );

    // Drop FTS5 virtual table completely: open_readonly_fast still succeeds and falls back cleanly.
    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute("DROP TABLE record_search_fts", []).unwrap();
    }
    let ro_missing = ProductStore::open_readonly_fast(&dir.0).unwrap();
    assert_eq!(ro_missing.fts_self_heal_count(), 0);
    let fallback_hits = ro_missing.search(&SearchScope::All, "量子加密", 10).unwrap();
    assert_eq!(fallback_hits.len(), 1);
    assert_eq!(fallback_hits[0].source.record_id, "rec-a");
    drop(ro_missing);

    // Strict ProductStore::open self-heals FTS5 automatically.
    let strict_healed = dir.open();
    assert_eq!(strict_healed.fts_self_heal_count(), 1);
    let healed_hits = strict_healed
        .search(&SearchScope::All, "量子加密", 10)
        .unwrap();
    assert_eq!(healed_hits.len(), 1);
    assert_eq!(healed_hits[0].source.record_id, "rec-a");
    drop(strict_healed);

    // Strict ProductStore::open continues rejecting tampered authoritative structural counts.
    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute(
            "DELETE FROM record_segments WHERE record_id = 'rec-a' AND segment_id = 2",
            [],
        )
        .unwrap();
    }
    let tamper_err = ProductStore::open(&dir.0).unwrap_err();
    assert!(
        matches!(tamper_err, StoreError::InvalidData(ref msg) if msg.contains("record_segments")),
        "expected structural count tamper error, got {tamper_err:?}"
    );
}

#[test]
fn large_corpus_1000_records_5000_segments_summaries_fts_and_bounded_lru() {
    let dir = Directory::new("koe-large-corpus");
    {
        let mut store = dir.open();
        store
            .transact(|w| {
                for i in 0..1_000usize {
                    let id = format!("rec-{i:04}");
                    let title = format!("工作会议记录 {i:04}");
                    let created_at = 1_800_000_000 + (i as u64) * 60;
                    w.insert_record(id.clone(), title, RecordOrigin::Note, 0, created_at, 5_000)?;
                    for seg in 0..5u64 {
                        let text = if i % 50 == 0 && seg == 2 {
                            format!(
                                "第{seg}段：量子加密网关共识协议 milestone-{i} distributed consensus"
                            )
                        } else if i % 25 == 0 && seg == 1 {
                            format!("第{seg}段：distributed storage benchmark shard-{i}")
                        } else {
                            format!("第{seg}段：常规会议讨论纪要内容条目-{i}-{seg}")
                        };
                        w.append_transcript(
                            &id,
                            &text,
                            seg * 1_000,
                            (seg + 1) * 1_000,
                            "SpeakerA",
                        )?;
                    }
                    if i < 200 {
                        let key = w.begin_analysis(&id, AnalysisStage::Summarizing)?;
                        let spine = w.record(&id).unwrap().aggregate.spine.clone();
                        let minutes_json = format!(
                            r#"{{"schemaVersion":2,"title":"工作会议记录 {i:04}","overview":"概览 {i:04}","topics":[{{"text":"主题","summary":"讨论条目","sources":["S1"]}}],"decisions":[{{"text":"确认推进","sources":["S1"]}}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}}"#
                        );
                        let minutes = parse_meeting_minutes_json(&minutes_json, &spine).unwrap();
                        w.complete_summary(&key, minutes)?;
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    for readonly in [true, false] {
        let store = if readonly {
            ProductStore::open_readonly_fast(&dir.0).unwrap()
        } else {
            dir.open()
        };

        assert_eq!(store.query_headers(RecordQuery::Live).len(), 1_000);
        assert_eq!(store.hydrated_cache_len(), 0);

        let summaries = store.load_all_minutes_summaries().unwrap();
        assert_eq!(summaries.len(), 200);
        assert_eq!(summaries.get("rec-0042").unwrap().overview(), "概览 0042");
        assert_eq!(
            store.hydrated_cache_len(),
            0,
            "load_all_minutes_summaries must not hydrate full records"
        );

        let zh_hits = store
            .search(&SearchScope::All, "量子加密网关", 20)
            .unwrap();
        assert_eq!(zh_hits.len(), 20);
        assert!(zh_hits
            .iter()
            .all(|hit| hit.quote.contains("量子加密网关")));

        let en_hits = store
            .search_records_grouped("distributed consensus", 20)
            .unwrap();
        assert_eq!(en_hits.len(), 20);
        assert!(en_hits
            .iter()
            .all(|hit| hit.quote.contains("distributed consensus")));

        store.set_hydrated_cache_capacity(16);
        for i in 0..48usize {
            let id = format!("rec-{i:04}");
            let rec = store.record(&id).unwrap();
            assert_eq!(rec.aggregate.spine.len(), 5);
            assert!(
                store.hydrated_cache_len() <= 16,
                "hydrated LRU exceeded cap 16: {}",
                store.hydrated_cache_len()
            );
        }
        assert_eq!(store.hydrated_cache_len(), 16);
    }
}
