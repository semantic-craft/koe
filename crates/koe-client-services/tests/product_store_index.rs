#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::product_store::{
    ProductStore, RecordQuery, SearchFilter, StoreError, LEGACY_WORKSPACE_BACKUP_FILE,
    PRODUCT_WORKSPACE_FILE, WORKSPACE_DB_FILE,
};
use koe_engine::domain::SegmentId;
use koe_engine::hash::sha256;
use koe_engine::minutes::parse_meeting_minutes_json;
use koe_engine::product::{
    AnalysisStage, AnalysisState, ProductError, ProductWorkspace, RecordMode, RecordOrigin,
    SearchScope, SourceRef, TranscriptFinal,
};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "koe-store-index-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn open(&self) -> ProductStore {
        ProductStore::open(&self.0).unwrap()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reset_to_legacy_json(dir: &Path, json: &str) {
    for name in [
        WORKSPACE_DB_FILE,
        "workspace.db-wal",
        "workspace.db-shm",
        LEGACY_WORKSPACE_BACKUP_FILE,
    ] {
        let _ = fs::remove_file(dir.join(name));
    }
    fs::write(dir.join(PRODUCT_WORKSPACE_FILE), json).unwrap();
}

fn insert(workspace: &mut ProductWorkspace, id: &str) -> Result<(), ProductError> {
    workspace.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 100, 0)?;
    Ok(())
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        record_id: id.into(),
        segment_id: SegmentId::new(1).unwrap(),
    }
}

fn replace(store: &mut ProductStore, text: &str) -> Result<(), StoreError> {
    store.transact(|workspace| {
        workspace.edit_segment_text(&source("a"), text)?;
        Ok(())
    })
}

fn seed(dir: &Directory) -> ProductStore {
    let mut store = dir.open();
    store
        .transact(|workspace| {
            insert(workspace, "a")?;
            workspace.append_transcript("a", "alpha", 0, 100, "manual")?;
            Ok(())
        })
        .unwrap();
    store
}

fn assert_text(store: &ProductStore, present: &str, absent: &str) {
    let hits = store.search(&SearchScope::All, present, 10).unwrap();
    assert_eq!(hits.len(), 1, "expected 1 hit for {present:?}, got {hits:?}");
    assert_eq!(hits[0].quote, present);
    assert!(store
        .search(&SearchScope::All, absent, 10)
        .unwrap()
        .is_empty());
}

#[test]
fn damaged_sqlite_db_fails_closed_without_overwriting() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    replace(&mut store, "bravo").unwrap();
    drop(store);

    let db_path = dir.0.join(WORKSPACE_DB_FILE);
    assert!(db_path.exists());
    assert!(!dir.0.join("search-index.cache").exists());

    for damaged in [
        b"".as_slice(),
        b"corrupt sqlite header bytes",
        b"SQLite format 3\0truncated",
    ] {
        let _ = fs::remove_file(dir.0.join("workspace.db-wal"));
        let _ = fs::remove_file(dir.0.join("workspace.db-shm"));
        fs::write(&db_path, damaged).unwrap();
        assert!(
            matches!(ProductStore::open(&dir.0), Err(StoreError::InvalidData(_))),
            "damaged db must return InvalidData"
        );
        assert_eq!(
            fs::read(&db_path).unwrap(),
            damaged,
            "corrupt db must never be silently overwritten"
        );
    }
}

#[test]
fn primary_faults_and_dir_sync_preserve_commit_boundaries() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let initial_ptr = std::sync::Arc::as_ptr(&store.record("a").unwrap()) as usize;
    let initial_revision = store.state().revision;

    let rejected = store.transact(|workspace| {
        workspace.edit_segment_text(&source("a"), "rejected")?;
        Err::<(), _>(ProductError::UnknownRecord)
    });
    assert!(matches!(rejected, Err(StoreError::Domain(_))));
    assert_eq!(
        std::sync::Arc::as_ptr(&store.record("a").unwrap()) as usize,
        initial_ptr
    );
    assert_eq!(store.state().revision, initial_revision);
    assert_text(&store, "alpha", "rejected");

    for point in [
        FsFaultPoint::AtomicWrite,
        FsFaultPoint::AtomicSync,
        FsFaultPoint::AtomicRename,
    ] {
        let fault = arm_fs_fault(point, 0, "pre-commit io fault");
        assert!(matches!(
            replace(&mut store, "bravo"),
            Err(StoreError::Io(_))
        ));
        drop(fault);
        assert!(!store.requires_reopen());
        assert_eq!(
            std::sync::Arc::as_ptr(&store.record("a").unwrap()) as usize,
            initial_ptr
        );
        assert_eq!(store.state().revision, initial_revision);
        assert_text(&store, "alpha", "bravo");
    }

    replace(&mut store, "charlie").unwrap();
    assert!(!store.requires_reopen());
    assert_text(&store, "charlie", "bravo");
    drop(store);
    let mut store = dir.open();
    assert_text(&store, "charlie", "alpha");

    let fault = arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "primary directory sync");
    assert!(matches!(
        replace(&mut store, "delta"),
        Err(StoreError::CommitUncertain(_))
    ));
    drop(fault);
    assert!(store.requires_reopen());
    assert_text(&store, "charlie", "delta");
    assert!(matches!(
        replace(&mut store, "echo"),
        Err(StoreError::Unavailable)
    ));
    drop(store);

    let store = dir.open();
    assert!(!store.requires_reopen());
    assert_text(&store, "delta", "charlie");
}

#[test]
fn incremental_fts5_matches_fresh_rebuild_and_oracle_sets_after_seeded_mutations() {
    let dir = Directory::new();
    let mut store = dir.open();
    let mut oracle = ProductWorkspace::new();
    let mut random = 7u32;
    for step in 0..100 {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let id = ["a", "b", "c", "d", "e"][(random >> 16) as usize % 5];
        let mutate = |workspace: &mut ProductWorkspace| -> Result<(), ProductError> {
            let Some(record) = workspace.record(id) else {
                insert(workspace, id)?;
                workspace.append_transcript(id, "北京计划 Running alpha", 0, 100, "manual")?;
                return Ok(());
            };
            if !record.is_live() {
                if random.is_multiple_of(3) {
                    workspace.purge_record(id)?;
                } else {
                    workspace.restore_record(id)?;
                }
                return Ok(());
            }
            match random % 6 {
                0 => workspace.trash_record(id, 200)?,
                1 => {
                    workspace.edit_segment_text(&source(id), "上海计划 runs beta")?;
                }
                2 => {
                    workspace.set_segment_speaker(&source(id), Some("SpeakerAlice"))?;
                }
                3 => {
                    if record.aggregate.spine.first().unwrap().speaker.as_deref()
                        == Some("SpeakerAlice")
                    {
                        workspace.rename_speaker(id, "SpeakerAlice", "SpeakerBob")?;
                    }
                }
                4 => {
                    workspace.append_transcript(
                        id,
                        "计划 alpha alpha longer text",
                        0,
                        100,
                        "manual",
                    )?;
                }
                _ => workspace.rename_record(id, "updated title")?,
            }
            Ok(())
        };
        store.transact(mutate).unwrap();
        mutate(&mut oracle).unwrap();
        if step % 11 == 0 {
            drop(store);
            store = dir.open();
        }
        let fresh_dir = (step % 25 == 0).then(Directory::new);
        let fresh_store = fresh_dir.as_ref().map(|d| {
            let json = store.export_json().unwrap();
            fs::write(d.0.join(PRODUCT_WORKSPACE_FILE), json).unwrap();
            d.open()
        });
        for scope in [SearchScope::All, SearchScope::Record(id.into())] {
            for query in [
                "计划 alpha",
                "Running",
                "SpeakerAlice",
                "SpeakerBob",
                "updated title",
                "上海",
                "我们",
                "",
            ] {
                let actual = store.search(&scope, query, 100);
                let expected = oracle.search(&scope, query, 100);
                match (&actual, &expected) {
                    (Ok(a), Ok(e)) => {
                        let a_set: BTreeSet<_> = a.iter().map(|ev| ev.source.clone()).collect();
                        let e_set: BTreeSet<_> = e.iter().map(|ev| ev.source.clone()).collect();
                        assert_eq!(
                            a_set, e_set,
                            "step={step} scope={scope:?} query={query} FTS5 hit set must match oracle"
                        );
                    }
                    _ => assert_eq!(actual, expected, "step={step} scope={scope:?} query={query}"),
                }
                if let Some(fresh) = &fresh_store {
                    for limit in [0, 1, 8] {
                        assert_eq!(
                            store.search(&scope, query, limit),
                            fresh.search(&scope, query, limit),
                            "step={step} scope={scope:?} query={query} limit={limit} incremental must match fresh DB"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn one_record_written_in_ten_thousand_segment_workspace() {
    let dir = Directory::new();
    let mut store = dir.open();
    let seed_records = |workspace: &mut ProductWorkspace| -> Result<(), ProductError> {
        for n in 0..200 {
            let id = format!("record-{n:03}");
            insert(workspace, &id)?;
            for offset in 0..50 {
                workspace.append_transcript(
                    &id,
                    &format!("会议记录 budget plans team{n} segment{offset}"),
                    offset * 100,
                    offset * 100 + 100,
                    "manual",
                )?;
            }
        }
        Ok(())
    };
    let start = Instant::now();
    store.transact(seed_records).unwrap();
    let seed_time = start.elapsed();
    assert_eq!(store.last_record_write_count(), 200);

    let start = Instant::now();
    store
        .transact(|workspace| {
            workspace.edit_segment_text(&source("record-017"), "needle 稀有词")?;
            Ok(())
        })
        .unwrap();
    let update_time = start.elapsed();
    assert_eq!(store.last_record_write_count(), 1);

    let start = Instant::now();
    let hits = store.search(&SearchScope::All, "needle", 10).unwrap();
    let search_time = start.elapsed();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, source("record-017"));

    let cn_hits = store.search(&SearchScope::All, "稀有词", 10).unwrap();
    assert_eq!(cn_hits.len(), 1);
    assert_eq!(cn_hits[0].source, source("record-017"));

    eprintln!(
        "200 records / 10,000 segments; seed={seed_time:?}, update={update_time:?}, fts5 search={search_time:?}"
    );

    store
        .transact(|workspace| {
            workspace.set_ble_auto_connect(!workspace.ble_auto_connect());
            Ok(())
        })
        .unwrap();
    assert_eq!(store.last_record_write_count(), 0);

    drop(store);
    let reopened = dir.open();
    assert_text(&reopened, "needle 稀有词", "unmatched");
}

#[test]
fn replacing_workspace_with_a_same_revision_branch_updates_sqlite_and_fts5() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let mut branch = ProductWorkspace::new();
    insert(&mut branch, "a").unwrap();
    branch
        .append_transcript("a", "alpha", 0, 100, "manual")
        .unwrap();
    branch.edit_segment_text(&source("a"), "charlie").unwrap();
    replace(&mut store, "bravo").unwrap();
    assert_eq!(branch.revision(), store.state().revision);

    store
        .transact(|workspace| {
            *workspace = branch;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.last_record_write_count(), 1);
    assert_text(&store, "charlie", "bravo");
    drop(store);
    assert_text(&dir.open(), "charlie", "bravo");
}

#[cfg(unix)]
#[test]
fn workspace_db_starts_private_and_repairs_broad_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let seed_dir = Directory::new();
    let legacy_json = {
        let store = seed(&seed_dir);
        store.export_json().unwrap()
    };

    let dir = Directory::new();
    fs::write(dir.0.join(PRODUCT_WORKSPACE_FILE), &legacy_json).unwrap();
    let mut store = dir.open();
    let db_path = dir.0.join(WORKSPACE_DB_FILE);
    let wal_path = dir.0.join("workspace.db-wal");
    let bak_path = dir.0.join(LEGACY_WORKSPACE_BACKUP_FILE);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&db_path), 0o600);
    assert_eq!(mode(&bak_path), 0o600);

    replace(&mut store, "bravo").unwrap();
    assert!(wal_path.exists());
    assert_eq!(mode(&wal_path), 0o600);

    let ro = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let _: i64 = ro
        .query_row("SELECT revision FROM workspace_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    drop(store);
    drop(ro);
    assert!(wal_path.exists());

    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(&wal_path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(&bak_path, fs::Permissions::from_mode(0o644)).unwrap();

    let reopened = dir.open();
    assert_text(&reopened, "bravo", "alpha");
    assert_eq!(mode(&db_path), 0o600);
    assert_eq!(mode(&bak_path), 0o600);
    if wal_path.exists() {
        assert_eq!(mode(&wal_path), 0o600);
    }
    let shm_path = dir.0.join("workspace.db-shm");
    if shm_path.exists() {
        assert_eq!(mode(&shm_path), 0o600);
    }
}

#[test]
fn trash_restore_and_purge_maintain_exact_fts5_visibility() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    assert_text(&store, "alpha", "unmatched");

    store
        .transact(|workspace| workspace.trash_record("a", 100))
        .unwrap();
    assert!(store
        .search(&SearchScope::All, "alpha", 10)
        .unwrap()
        .is_empty());
    drop(store);

    let mut reopened = dir.open();
    assert!(reopened
        .search(&SearchScope::All, "alpha", 10)
        .unwrap()
        .is_empty());

    reopened
        .transact(|workspace| workspace.restore_record("a"))
        .unwrap();
    assert_text(&reopened, "alpha", "unmatched");

    reopened
        .transact(|workspace| {
            workspace.trash_record("a", 200)?;
            workspace.purge_record("a")?;
            Ok(())
        })
        .unwrap();
    assert!(reopened.record("a").is_none());
    assert!(reopened
        .search(&SearchScope::All, "alpha", 10)
        .unwrap()
        .is_empty());
    drop(reopened);

    let after_purge = dir.open();
    assert!(after_purge.record("a").is_none());
    assert!(after_purge
        .search(&SearchScope::All, "alpha", 10)
        .unwrap()
        .is_empty());
}

#[test]
fn analysis_recovery_updates_only_interrupted_record_in_sqlite() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    store
        .transact(|workspace| {
            insert(workspace, "b")?;
            workspace.append_transcript("b", "stable", 0, 100, "manual")?;
            workspace.begin_analysis("a", AnalysisStage::Transcribing)?;
            Ok(())
        })
        .unwrap();
    drop(store);

    let mut reopened = dir.open();
    assert!(matches!(
        reopened.record("a").unwrap().analysis,
        AnalysisState::Interrupted { .. }
    ));
    assert_eq!(reopened.last_record_write_count(), 1);
    reopened
        .transact(|workspace| {
            workspace.set_ble_auto_connect(!workspace.ble_auto_connect());
            Ok(())
        })
        .unwrap();
    assert_eq!(reopened.last_record_write_count(), 0);
    assert_text(&reopened, "stable", "unmatched");
}

#[test]
fn chinese_unigram_bigram_boundary_camelcase_stem_stop_pair_and_hostile_fts5_queries() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    store
        .transact(|workspace| workspace.rename_record("a", "A股 OrionQueries"))
        .unwrap();
    assert_eq!(
        store
            .search(&SearchScope::All, "A股 query", 10)
            .unwrap()
            .len(),
        1
    );
    store
        .transact(|workspace| workspace.rename_record("a", "B站 预算税"))
        .unwrap();
    assert_text(&store, "alpha", "A股 query");
    assert_eq!(store.search(&SearchScope::All, "B站", 10).unwrap().len(), 1);
    assert_eq!(
        store.search(&SearchScope::All, "税", 10).unwrap()[0].quote,
        "alpha"
    );
    assert!(store.search(&SearchScope::All, "我们", 10).unwrap().is_empty());
    assert!(store
        .search(&SearchScope::All, "AND OR NOT \"quoted\" (foo*) ^bar:baz", 10)
        .unwrap()
        .is_empty());
    drop(store);

    let reopened = dir.open();
    assert_eq!(
        reopened.search(&SearchScope::All, "税", 10).unwrap()[0].quote,
        "alpha"
    );
    assert_eq!(reopened.search(&SearchScope::All, "B站", 10).unwrap().len(), 1);
}

#[test]
fn existing_periodic_wage_ratio_minutes_migrate_and_reopen_cleanly() {
    assert_existing_ratio_minutes_migrate_cleanly("按工资的 15% 这一比例逐月缴纳");
}

#[test]
fn existing_ticket_reimbursement_minutes_migrate_and_reopen_cleanly() {
    assert_existing_ratio_minutes_migrate_cleanly("按票价的80%计算机票报销金额，随工资发放。");
}

fn assert_existing_ratio_minutes_migrate_cleanly(text: &str) {
    use koe_engine::minutes::parse_meeting_minutes_json;

    let dir = Directory::new();
    let mut store = seed(&dir);
    store
        .transact(|workspace| {
            let key = workspace.begin_analysis("a", AnalysisStage::Summarizing)?;
            let spine = &workspace.record("a").unwrap().aggregate.spine;
            let minutes = parse_meeting_minutes_json(
                r#"{"title":"核对","overview":"缴纳","topics":[{"text":"缴纳","sources":["S1"]}],"decisions":[],"actions":[],"questions":[]}"#,
                spine,
            )
            .unwrap();
            workspace.complete_summary(&key, minutes)
        })
        .unwrap();
    let raw = store.export_json().unwrap();
    drop(store);

    let mut snapshot: serde_json::Value = serde_json::from_str(&raw).unwrap();
    snapshot["records"][0]["segments"][0]["text"] = text.into();
    let mut minutes: serde_json::Value =
        serde_json::from_str(snapshot["records"][0]["minutes"].as_str().unwrap()).unwrap();
    minutes["topics"][0]["text"] = text.into();
    snapshot["records"][0]["minutes"] = minutes.to_string().into();
    reset_to_legacy_json(&dir.0, &serde_json::to_string(&snapshot).unwrap());

    let reopened = dir.open();
    assert_eq!(
        reopened
            .record("a")
            .unwrap()
            .aggregate
            .minutes
            .as_ref()
            .unwrap()
            .topics[0]
            .title,
        text
    );
    assert!(dir.0.join(WORKSPACE_DB_FILE).exists());
    assert!(dir.0.join(LEGACY_WORKSPACE_BACKUP_FILE).exists());
    assert!(!dir.0.join(PRODUCT_WORKSPACE_FILE).exists());
}

#[test]
fn title_only_match_does_not_fan_out_across_every_segment() {
    let dir = Directory::new();
    let mut store = dir.open();
    let setup = |workspace: &mut ProductWorkspace| -> Result<(), ProductError> {
        let title = format!(
            "needle {}",
            (0..999)
                .map(|n| format!("term{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        workspace.insert_record("a".into(), title, RecordOrigin::Note, 0, 100, 0)?;
        for n in 0..1000 {
            workspace.append_transcript("a", "same body", n * 100, n * 100 + 100, "manual")?;
        }
        Ok(())
    };
    store.transact(setup).unwrap();
    let hits = store.search(&SearchScope::All, "needle", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source.segment_id, SegmentId::new(1).unwrap());
    drop(store);
    assert_eq!(
        dir.open().search(&SearchScope::All, "needle", 10).unwrap(),
        hits
    );
}

#[test]
fn streaming_finals_append_and_correct_fts5_without_duplicates() {
    let dir = Directory::new();
    let mut store = dir.open();
    let mut oracle = ProductWorkspace::new();
    let begin = |workspace: &mut ProductWorkspace| -> Result<_, ProductError> {
        insert(workspace, "a")?;
        workspace.begin_analysis("a", AnalysisStage::Transcribing)
    };
    let key = store.transact(begin).unwrap();
    let oracle_key = begin(&mut oracle).unwrap();
    assert_eq!(key, oracle_key);
    for (final_id, text, speaker, start, title) in [
        ("f1", "alpha 北京计划", "Alice", 0, "originaltitle"),
        ("f2", "bravo 上海会议", "Bob", 100, "renamedtitle"),
        ("f2", "charlie 深圳预算", "Carol", 100, "renamedtitle"),
        ("f2", "charlie 深圳预算", "Diane", 101, "renamedtitle"),
        ("f3", "delta 新片段", "Frank", 200, "renamedtitle"),
    ] {
        let step = |workspace: &mut ProductWorkspace| -> Result<_, ProductError> {
            workspace.rename_record("a", title)?;
            if final_id == "f3" {
                workspace.accept_transcript_with_speaker(
                    &key,
                    TranscriptFinal {
                        final_id: "f1",
                        text: "alpha 北京计划",
                        start_ms: 0,
                        end_ms: 99,
                        provider: "manual",
                        speaker: Some("Eve"),
                    },
                )?;
            }
            workspace.accept_transcript_with_speaker(
                &key,
                TranscriptFinal {
                    final_id,
                    text,
                    start_ms: start,
                    end_ms: start + 100,
                    provider: "manual",
                    speaker: Some(speaker),
                },
            )
        };
        let id = store.transact(step).unwrap();
        let oracle_id = step(&mut oracle).unwrap();
        assert_eq!(id, oracle_id);
        let count = match final_id {
            "f1" => 1,
            "f2" => 2,
            _ => 3,
        };
        assert_eq!(id, SegmentId::new(count).unwrap());
        let spine = &store.record("a").unwrap().aggregate.spine;
        assert_eq!(spine.len(), count as usize);
        for query in [
            "alpha",
            "Alice",
            "bravo",
            "Bob",
            "charlie",
            "Carol",
            "Diane",
            "Eve",
            "Frank",
            "delta",
            "北京计划",
            "上海会议",
            "深圳预算",
            "originaltitle",
            "renamedtitle",
        ] {
            for scope in [SearchScope::All, SearchScope::Record("a".into())] {
                let actual: BTreeSet<_> = store
                    .search(&scope, query, 10)
                    .unwrap()
                    .into_iter()
                    .map(|e| e.source)
                    .collect();
                let expected: BTreeSet<_> = oracle
                    .search(&scope, query, 10)
                    .unwrap()
                    .into_iter()
                    .map(|e| e.source)
                    .collect();
                assert_eq!(actual, expected, "{final_id} {speaker} {scope:?} {query}");
            }
        }
        for query in [text, speaker] {
            let hits = store.search(&SearchScope::All, query, 10).unwrap();
            assert_eq!(hits.len(), 1, "{query}");
            assert_eq!(hits[0].source.segment_id, id);
        }
    }
    store
        .transact(|workspace| workspace.finish_transcription(&key))
        .unwrap();
    drop(store);
    let store = dir.open();
    for old in [
        "bravo",
        "上海会议",
        "Bob",
        "Carol",
        "Alice",
        "originaltitle",
    ] {
        assert!(
            store.search(&SearchScope::All, old, 10).unwrap().is_empty(),
            "{old}"
        );
    }
    for query in [
        "charlie",
        "Diane",
        "深圳预算",
        "renamedtitle",
        "Eve",
        "Frank",
        "delta",
    ] {
        assert_eq!(
            store.search(&SearchScope::All, query, 10).unwrap().len(),
            1,
            "{query}"
        );
    }
}

#[test]
fn legacy_migration_survives_crash_at_every_step_and_is_idempotent() {
    let seed_dir = Directory::new();
    let legacy_json = {
        let mut store = seed_dir.open();
        store
            .transact(|w| {
                insert(w, "live-1")?;
                w.rename_record("live-1", "季度复盘 A股")?;
                w.append_transcript("live-1", "北京计划 量子加密网关", 0, 1_000, "qwen")?;
                insert(w, "trashed-1")?;
                w.append_transcript("trashed-1", "隐藏内容", 0, 500, "manual")?;
                w.trash_record("trashed-1", 1_700_000_000_000)?;
                Ok(())
            })
            .unwrap();
        store.export_json().unwrap()
    };
    let legacy_sha = sha256(legacy_json.as_bytes());

    {
        let dir = Directory::new();
        fs::write(dir.0.join(PRODUCT_WORKSPACE_FILE), &legacy_json).unwrap();
        fs::write(dir.0.join("search-index.cache"), b"legacy-cache").unwrap();
        let fault = arm_fs_fault(FsFaultPoint::AtomicWrite, 0, "crash during step 1 backup");
        assert!(matches!(ProductStore::open(&dir.0), Err(StoreError::Io(_))));
        drop(fault);
        assert!(dir.0.join(PRODUCT_WORKSPACE_FILE).exists());
        assert!(!dir.0.join(WORKSPACE_DB_FILE).exists());
        assert!(!dir.0.join(LEGACY_WORKSPACE_BACKUP_FILE).exists());

        let store = dir.open();
        assert_eq!(store.export_json().unwrap(), legacy_json);
        assert!(dir.0.join(WORKSPACE_DB_FILE).exists());
        assert!(!dir.0.join(PRODUCT_WORKSPACE_FILE).exists());
        assert!(!dir.0.join("search-index.cache").exists());
        assert_eq!(
            sha256(&fs::read(dir.0.join(LEGACY_WORKSPACE_BACKUP_FILE)).unwrap()),
            legacy_sha
        );
        assert_eq!(
            store.search(&SearchScope::All, "量子加密", 10).unwrap().len(),
            1
        );
        assert!(store
            .search(&SearchScope::All, "隐藏内容", 10)
            .unwrap()
            .is_empty());
        drop(store);

        let reopened = dir.open();
        assert_eq!(reopened.export_json().unwrap(), legacy_json);
    }

    {
        let dir = Directory::new();
        fs::write(dir.0.join(PRODUCT_WORKSPACE_FILE), &legacy_json).unwrap();
        fs::write(dir.0.join(LEGACY_WORKSPACE_BACKUP_FILE), &legacy_json).unwrap();
        fs::write(dir.0.join(".workspace.db.migrating"), b"partial staging db").unwrap();
        fs::write(dir.0.join(".workspace.db.migrating-wal"), b"partial wal").unwrap();
        fs::write(
            dir.0.join(format!(".{LEGACY_WORKSPACE_BACKUP_FILE}.999.1.tmp")),
            b"partial bak",
        )
        .unwrap();

        let store = dir.open();
        assert_eq!(store.export_json().unwrap(), legacy_json);
        assert!(!dir.0.join(".workspace.db.migrating").exists());
        assert!(!dir.0.join(".workspace.db.migrating-wal").exists());
        assert!(!dir
            .0
            .join(format!(".{LEGACY_WORKSPACE_BACKUP_FILE}.999.1.tmp"))
            .exists());
        assert!(!dir.0.join(PRODUCT_WORKSPACE_FILE).exists());
        assert!(dir.0.join(WORKSPACE_DB_FILE).exists());
    }

    {
        let dir = Directory::new();
        fs::write(dir.0.join(PRODUCT_WORKSPACE_FILE), &legacy_json).unwrap();
        let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "crash before publish rename");
        assert!(matches!(ProductStore::open(&dir.0), Err(StoreError::Io(_))));
        drop(fault);
        assert!(dir.0.join(PRODUCT_WORKSPACE_FILE).exists());
        assert!(dir.0.join(LEGACY_WORKSPACE_BACKUP_FILE).exists());
        assert!(!dir.0.join(WORKSPACE_DB_FILE).exists());
        assert!(!dir.0.join(".workspace.db.migrating").exists());

        let store = dir.open();
        assert_eq!(store.export_json().unwrap(), legacy_json);
        assert!(!dir.0.join(PRODUCT_WORKSPACE_FILE).exists());
        assert!(dir.0.join(WORKSPACE_DB_FILE).exists());
    }

    {
        let dir = Directory::new();
        fs::write(dir.0.join(PRODUCT_WORKSPACE_FILE), &legacy_json).unwrap();
        drop(dir.open());
        fs::write(dir.0.join(PRODUCT_WORKSPACE_FILE), &legacy_json).unwrap();
        fs::write(dir.0.join("search-index.cache"), b"leftover").unwrap();

        let reopened = dir.open();
        assert_eq!(reopened.export_json().unwrap(), legacy_json);
        assert!(!dir.0.join(PRODUCT_WORKSPACE_FILE).exists());
        assert!(!dir.0.join("search-index.cache").exists());
        assert!(dir.0.join(LEGACY_WORKSPACE_BACKUP_FILE).exists());
    }
}

#[test]
fn product_store_begin_ask_supports_fts5_retrieval_and_followup_expansion() {
    let dir = Directory::new();
    let mut store = dir.open();
    store
        .transact(|w| {
            for (id, text) in [("a", "Orion 开工确认"), ("b", "下周例会照常")] {
                insert(w, id)?;
                w.append_transcript(id, text, 0, 100, "manual")?;
            }
            Ok(())
        })
        .unwrap();

    let first = store
        .begin_ask(SearchScope::All, "Orion", 1_800_000_000, false)
        .unwrap()
        .expect("first ask must produce grounded request");
    assert!(first.source_text.contains("Orion 开工确认"));
    store
        .transact(|w| w.complete_ask(first.operation, "已确认 [S1]。"))
        .unwrap();

    let followup = store
        .begin_ask(SearchScope::All, "那下周呢？", 1_800_000_001, false)
        .unwrap()
        .expect("follow-up ask must expand prior topic");
    assert!(followup.source_text.contains("Orion 开工确认"));
    assert!(followup.source_text.contains("下周例会照常"));
    store
        .transact(|w| w.complete_ask(followup.operation, "都已安排 [S1]。"))
        .unwrap();

    assert!(store
        .begin_ask(SearchScope::All, "Orion", 1_800_000_002, true)
        .unwrap()
        .is_none());
    let last_msg = store.state().ask_session.messages.last().unwrap();
    assert!(last_msg.text.contains("Orion 开工确认"));
}

#[test]
fn fresh_workspace_open_recovers_from_staging_faults_and_cleans_orphan_wal() {
    for point in [FsFaultPoint::AtomicWrite, FsFaultPoint::AtomicRename] {
        let dir = Directory::new();
        let fault = arm_fs_fault(point, 0, "fresh workspace staging fault");
        assert!(
            matches!(ProductStore::open(&dir.0), Err(StoreError::Io(_))),
            "fault at {point:?} must fail fresh open cleanly"
        );
        drop(fault);
        assert!(
            !dir.0.join(WORKSPACE_DB_FILE).exists(),
            "aborted fresh open at {point:?} must not leave workspace.db"
        );
        assert!(!dir.0.join(".workspace.db.migrating").exists());
        assert!(!dir.0.join(".workspace.db.migrating-wal").exists());

        let mut recovered = dir.open();
        recovered
            .transact(|w| {
                insert(w, "a")?;
                w.append_transcript("a", "recovered alpha", 0, 100, "manual")?;
                Ok(())
            })
            .unwrap();
        assert_text(&recovered, "recovered alpha", "missing");
    }

    let orphan_dir = Directory::new();
    fs::write(orphan_dir.0.join("workspace.db-wal"), b"corrupt orphan wal").unwrap();
    fs::write(orphan_dir.0.join("workspace.db-shm"), b"corrupt orphan shm").unwrap();
    let mut store = orphan_dir.open();
    store
        .transact(|w| {
            insert(w, "a")?;
            w.append_transcript("a", "clean start", 0, 100, "manual")?;
            Ok(())
        })
        .unwrap();
    assert_text(&store, "clean start", "corrupt");
    let exported = store.export_json().unwrap();
    drop(store);

    let legacy_orphan_dir = Directory::new();
    fs::write(legacy_orphan_dir.0.join(PRODUCT_WORKSPACE_FILE), &exported).unwrap();
    fs::write(
        legacy_orphan_dir.0.join("workspace.db-wal"),
        b"corrupt orphan wal",
    )
    .unwrap();
    fs::write(
        legacy_orphan_dir.0.join("workspace.db-shm"),
        b"corrupt orphan shm",
    )
    .unwrap();
    let migrated = legacy_orphan_dir.open();
    assert_eq!(migrated.export_json().unwrap(), exported);
}

#[test]
fn title_boost_attaches_to_best_matching_body_segment_beyond_fetch_limit() {
    let dir = Directory::new();
    let mut store = dir.open();
    store
        .transact(|w| {
            for i in 0..270 {
                let id = format!("r-{i:03}");
                w.insert_record(id.clone(), format!("filler {i}"), RecordOrigin::Note, 0, 100, 0)?;
                w.append_transcript(&id, "cobalt", 0, 100, "manual")?;
            }
            w.insert_record(
                "zzz-target".into(),
                "quarterly cobalt review".into(),
                RecordOrigin::Note,
                0,
                200,
                0,
            )?;
            w.append_transcript(
                "zzz-target",
                "unrelated opening remarks about weather and lunch schedule",
                0,
                100,
                "manual",
            )?;
            let long_padding = (0..60)
                .map(|n| format!("padding{n}"))
                .collect::<Vec<_>>()
                .join(" ");
            w.append_transcript(
                "zzz-target",
                &format!("detailed cobalt analysis {long_padding}"),
                100,
                200,
                "manual",
            )?;
            Ok(())
        })
        .unwrap();

    let hits = store
        .search(&SearchScope::All, "quarterly cobalt", 10)
        .unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0].source.record_id, "zzz-target");
    assert_eq!(
        hits[0].source.segment_id,
        SegmentId::new(2).unwrap(),
        "title-boosted record must cite matching body segment S2, not unrelated S1"
    );

    let scoped = store
        .search(&SearchScope::Record("zzz-target".into()), "cobalt", 10)
        .unwrap();
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0].source.segment_id, SegmentId::new(2).unwrap());

    store
        .transact(|w| w.trash_record("zzz-target", 500))
        .unwrap();
    assert!(matches!(
        store.search(&SearchScope::Record("zzz-target".into()), "cobalt", 10),
        Err(ProductError::RecordTrashed)
    ));
    assert!(matches!(
        store.begin_ask(
            SearchScope::Record("zzz-target".into()),
            "cobalt",
            600,
            false
        ),
        Err(StoreError::Domain(ProductError::RecordTrashed))
    ));
}

#[test]
fn contentless_fts5_supports_bm25_delete_vacuum_integrity_and_counts() {
    let dir = Directory::new();
    let mut store = dir.open();
    store
        .transact(|w| {
            w.insert_record(
                "rec-a".into(),
                "量子架构评审 Orion".into(),
                RecordOrigin::Note,
                0,
                100,
                0,
            )?;
            w.append_transcript("rec-a", "量子加密网关测试通过", 0, 100, "manual")?;
            w.insert_record(
                "rec-b".into(),
                "临时草稿".into(),
                RecordOrigin::Note,
                0,
                100,
                0,
            )?;
            w.append_transcript("rec-b", "我们", 0, 100, "manual")?;
            w.insert_record("rec-empty".into(), "空记录".into(), RecordOrigin::Note, 0, 100, 0)?;
            Ok(())
        })
        .unwrap();

    store
        .transact(|w| {
            w.trash_record("rec-empty", 100)?;
            w.purge_record("rec-empty")?;
            w.trash_record("rec-b", 100)?;
            w.purge_record("rec-b")?;
            Ok(())
        })
        .unwrap();
    drop(store);

    let db_path = dir.0.join(WORKSPACE_DB_FILE);
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    for table in ["record_search_fts", "record_title_fts"] {
        let ddl: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert!(ddl.contains("content=''"), "{table} ddl missing content=''");
        assert!(
            ddl.contains("contentless_delete=1"),
            "{table} ddl missing contentless_delete=1"
        );
        assert!(
            ddl.contains("contentless_unindexed=1"),
            "{table} ddl missing contentless_unindexed=1"
        );
        assert!(!ddl.contains("detail=column"));
        assert!(!ddl.contains("detail=none"));
    }

    let (body_bm25, body_neg_rank): (f64, f64) = conn
        .query_row(
            "SELECT bm25(record_search_fts), -rank \
             FROM record_search_fts WHERE record_search_fts MATCH '\"量子\"'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(body_bm25 < 0.0, "bm25 must be negative, got {body_bm25}");
    assert!(body_neg_rank > 0.0, "-rank must be positive, got {body_neg_rank}");

    let (title_bm25, title_neg_rank): (f64, f64) = conn
        .query_row(
            "SELECT bm25(record_title_fts), -rank \
             FROM record_title_fts WHERE record_title_fts MATCH '\"orion\"'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(title_bm25 < 0.0, "title bm25 must be negative, got {title_bm25}");
    assert!(title_neg_rank > 0.0, "title -rank must be positive, got {title_neg_rank}");

    let seg_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM record_search_fts", [], |r| r.get(0))
        .unwrap();
    let seg_docsize: i64 = conn
        .query_row("SELECT COUNT(*) FROM record_search_fts_docsize", [], |r| {
            r.get(0)
        })
        .unwrap();
    let title_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM record_title_fts", [], |r| r.get(0))
        .unwrap();
    let title_docsize: i64 = conn
        .query_row("SELECT COUNT(*) FROM record_title_fts_docsize", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!((seg_count, seg_docsize, title_count, title_docsize), (1, 1, 1, 1));

    conn.execute_batch("VACUUM;").unwrap();
    let integrity: Vec<String> = conn
        .prepare("PRAGMA integrity_check")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(integrity, vec!["ok"]);
    drop(conn);

    let reopened = dir.open();
    assert_eq!(
        reopened
            .search(&SearchScope::All, "量子加密", 10)
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn workspace_open_rejects_symlinks_in_db_family() {
    use std::os::unix::fs::symlink;

    for target_name in [WORKSPACE_DB_FILE, "workspace.db-wal", "workspace.db-shm"] {
        let dir = Directory::new();
        let decoy = dir.0.join("decoy.bin");
        fs::write(&decoy, b"decoy").unwrap();
        symlink(&decoy, dir.0.join(target_name)).unwrap();
        assert!(
            matches!(ProductStore::open(&dir.0), Err(StoreError::Io(_))),
            "symlink at {target_name} must be rejected"
        );
    }
}

#[test]
fn cold_open_hydrates_zero_records_and_lru_stays_bounded() {
    let dir = Directory::new();
    {
        let mut store = dir.open();
        store
            .transact(|w| {
                for i in 0..100 {
                    let id = format!("rec-{i:03}");
                    insert(w, &id)?;
                    w.append_transcript(&id, &format!("first segment {i}"), 0, 100, "manual")?;
                    w.append_transcript(&id, &format!("second segment {i}"), 100, 200, "manual")?;
                }
                Ok(())
            })
            .unwrap();
    }

    let store = dir.open();
    assert_eq!(store.hydrated_cache_len(), 0);
    let headers = store.query_headers(RecordQuery::All);
    assert_eq!(headers.len(), 100);
    assert_eq!(headers.iter().map(|h| h.segment_count()).sum::<usize>(), 200);
    assert_eq!(store.hydrated_cache_len(), 0);

    let first = store.record("rec-000").unwrap();
    assert_eq!(store.hydrated_cache_len(), 1);
    let first_again = store.record("rec-000").unwrap();
    assert!(std::sync::Arc::ptr_eq(&first, &first_again));
    assert_eq!(store.hydrated_cache_len(), 1);

    let mut latest = None;
    for i in 0..100 {
        let id = format!("rec-{i:03}");
        let rec = store.record(&id).unwrap();
        assert_eq!(rec.aggregate.spine.len(), 2);
        assert!(store.hydrated_cache_len() <= 64);
        if i == 99 {
            latest = Some(rec);
        }
    }
    assert_eq!(store.hydrated_cache_len(), 64);
    assert!(std::sync::Arc::ptr_eq(
        latest.as_ref().unwrap(),
        &store.record("rec-099").unwrap()
    ));

    let reloaded = store.record("rec-000").unwrap();
    assert!(!std::sync::Arc::ptr_eq(&first, &reloaded));
    assert_eq!(reloaded.aggregate.spine.len(), 2);
    assert_eq!(store.hydrated_cache_len(), 64);
}

#[test]
fn commit_uncertain_isolates_uncached_and_cached_records_across_reads_sources_and_search() {
    let dir = Directory::new();
    {
        let mut store = dir.open();
        store
            .transact(|w| {
                insert(w, "cached")?;
                w.append_transcript("cached", "applecache", 0, 100, "manual")?;
                insert(w, "uncached")?;
                w.append_transcript("uncached", "bananacold", 0, 100, "manual")?;
                insert(w, "to-delete")?;
                w.append_transcript("to-delete", "elderdelete", 0, 100, "manual")?;
                w.trash_record("to-delete", 200)?;
                Ok(())
            })
            .unwrap();
    }

    let mut store = dir.open();
    assert_eq!(store.hydrated_cache_len(), 0);
    let _cached = store.record("cached").unwrap();
    assert_eq!(store.hydrated_cache_len(), 1);
    {
        let _fault = arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "uncached dir sync");
        let err = store.transact_record("uncached", |w| {
            w.edit_segment_text(&source("uncached"), "cherryleak")?;
            Ok(())
        });
        assert!(matches!(err, Err(StoreError::CommitUncertain(_))));
    }
    assert!(store.requires_reopen());
    assert_eq!(
        store.record("uncached").unwrap().aggregate.spine.first().unwrap().text,
        "bananacold"
    );
    assert_eq!(
        store.resolve_live_source(&source("uncached")).unwrap().quote,
        "bananacold"
    );
    assert_text(&store, "bananacold", "cherryleak");
    drop(store);

    let mut store = dir.open();
    assert_text(&store, "cherryleak", "bananacold");

    {
        let _fault = arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "insert dir sync");
        let err = store.transact_record("brand-new", |w| {
            insert(w, "brand-new")?;
            w.append_transcript("brand-new", "duriannew", 0, 100, "manual")?;
            Ok(())
        });
        assert!(matches!(err, Err(StoreError::CommitUncertain(_))));
    }
    assert!(store.requires_reopen());
    assert!(store.record_header("brand-new").is_none());
    assert!(store.record("brand-new").is_none());
    assert_eq!(
        store.resolve_live_source(&source("brand-new")),
        Err(ProductError::InvalidSource)
    );
    assert!(store
        .search(&SearchScope::All, "duriannew", 10)
        .unwrap()
        .is_empty());
    drop(store);

    let mut store = dir.open();
    assert_text(&store, "duriannew", "bananacold");

    assert_eq!(store.hydrated_cache_len(), 0);
    {
        let _fault = arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "purge dir sync");
        let err = store.transact(|w| w.purge_record("to-delete"));
        assert!(matches!(err, Err(StoreError::CommitUncertain(_))));
    }
    assert!(store.requires_reopen());
    assert!(store.record_header("to-delete").is_some());
    assert_eq!(
        store.record("to-delete").unwrap().aggregate.spine.first().unwrap().text,
        "elderdelete"
    );
    drop(store);

    let store = dir.open();
    assert!(store.record_header("to-delete").is_none());
    assert!(store.record("to-delete").is_none());
}

#[test]
fn transact_record_preserves_domain_invariants_summary_items_and_rollbacks() {
    let dir = Directory::new();
    let mut store = dir.open();

    store
        .transact_record("rec-a", |w| {
            insert(w, "rec-a")?;
            w.append_transcript("rec-a", "alpha milestone release", 0, 1_000, "manual")?;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.last_record_write_count(), 1);
    store
        .transact_record("rec-b", |w| {
            insert(w, "rec-b")?;
            w.append_transcript("rec-b", "beta unrelated note", 0, 1_000, "manual")?;
            Ok(())
        })
        .unwrap();
    let rev_before = store.state().revision;

    let domain_err = store.transact_record("rec-a", |w| {
        w.edit_segment_text(&source("rec-a"), "rollbackdomain")?;
        Err::<(), _>(ProductError::Busy)
    });
    assert!(matches!(domain_err, Err(StoreError::Domain(ProductError::Busy))));
    assert_eq!(store.state().revision, rev_before);
    assert_text(&store, "alpha milestone release", "rollbackdomain");

    {
        let _fault = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "io rollback");
        let io_err = store.transact_record("rec-a", |w| {
            w.edit_segment_text(&source("rec-a"), "rollbackio")?;
            Ok(())
        });
        assert!(matches!(io_err, Err(StoreError::Io(_))));
    }
    assert!(!store.requires_reopen());
    assert_eq!(store.state().revision, rev_before);
    assert_text(&store, "alpha milestone release", "rollbackio");

    let ask_req = store
        .begin_ask(SearchScope::All, "alpha", 1_000, false)
        .unwrap()
        .expect("cloud ask should be started");
    store
        .transact_record("rec-a", |w| {
            w.edit_segment_text(&source("rec-a"), "alpha milestone revised")?;
            w.append_transcript("rec-a", "gamma follow-up action", 1_000, 2_000, "manual")?;
            Ok(())
        })
        .unwrap();
    let stale_err = store.transact(|w| w.complete_ask(ask_req.operation, "stale answer [S1]"));
    assert!(matches!(
        stale_err,
        Err(StoreError::Domain(ProductError::StaleRequest))
    ));
    store
        .transact(|w| w.fail_ask(ask_req.operation, "stale"))
        .unwrap();

    let summary_key = store
        .transact_record("rec-a", |w| w.begin_analysis("rec-a", AnalysisStage::Summarizing))
        .unwrap();
    let spine = store.record("rec-a").unwrap().aggregate.spine.clone();
    let minutes = parse_meeting_minutes_json(
        r#"{"schemaVersion":2,"title":"rec-a","overview":"完成里程碑发布","topics":[{"text":"发布","summary":"确认里程碑发布","sources":["S1"]}],"decisions":[{"text":"周五上线","sources":["S1"]}],"actions":[{"text":"提交发版单","owner":"我","due":"周五","sources":["S2"]}],"questions":[],"terms":[],"reviewItems":[]}"#,
        &spine,
    )
    .unwrap();
    store
        .transact_record("rec-a", |w| w.complete_summary(&summary_key, minutes))
        .unwrap();
    assert_eq!(store.state().items.len(), 2);
    assert!(store.record_header("rec-a").unwrap().has_minutes());

    let exported = store.export_json().unwrap();
    drop(store);
    let reopened = dir.open();
    assert_eq!(reopened.hydrated_cache_len(), 0);
    assert_eq!(reopened.state().items.len(), 2);
    assert!(reopened.record_header("rec-a").unwrap().has_minutes());
    assert_eq!(reopened.export_json().unwrap(), exported);
}

#[test]
fn resolve_live_source_uses_pk_lookup_without_hydrating_lru_cache() {
    let dir = Directory::new();
    {
        let mut store = dir.open();
        store
            .transact_record("pk-rec", |w| {
                insert(w, "pk-rec")?;
                for i in 1..=10u64 {
                    w.append_transcript(
                        "pk-rec",
                        &format!("utterance number {i}"),
                        i * 1_000,
                        i * 1_000 + 800,
                        "manual",
                    )?;
                }
                Ok(())
            })
            .unwrap();
    }

    let store = dir.open();
    assert_eq!(store.hydrated_cache_len(), 0);

    let evidence = store
        .resolve_live_source(&SourceRef {
            record_id: "pk-rec".into(),
            segment_id: SegmentId::new(7).unwrap(),
        })
        .unwrap();
    assert_eq!(evidence.title, "pk-rec");
    assert_eq!(evidence.quote, "utterance number 7");
    assert_eq!(evidence.start_ms, 7_000);
    assert_eq!(
        store.hydrated_cache_len(),
        0,
        "resolve_live_source must use PK segment lookup without hydrating the full record"
    );

    let first = store.first_segment("pk-rec").unwrap();
    assert_eq!(first.text, "utterance number 1");
    assert_eq!(
        store.hydrated_cache_len(),
        0,
        "first_segment must use PK lookup without hydrating the full record"
    );
}

#[test]
fn open_rejects_record_minutes_presence_and_segment_count_mismatch() {
    let missing_minutes_dir = Directory::new();
    {
        let mut store = missing_minutes_dir.open();
        store
            .transact_record("sum-rec", |w| {
                insert(w, "sum-rec")?;
                w.append_transcript("sum-rec", "alpha decision", 0, 1_000, "manual")?;
                let key = w.begin_analysis("sum-rec", AnalysisStage::Summarizing)?;
                let spine = w.record("sum-rec").unwrap().aggregate.spine.clone();
                let minutes = parse_meeting_minutes_json(
                    r#"{"schemaVersion":2,"title":"sum-rec","overview":"alpha decision","topics":[{"text":"alpha","summary":"alpha decision","sources":["S1"]}],"decisions":[{"text":"alpha decision","sources":["S1"]}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                    &spine,
                )
                .unwrap();
                w.complete_summary(&key, minutes)?;
                Ok(())
            })
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(missing_minutes_dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute("DELETE FROM record_minutes WHERE record_id = 'sum-rec'", [])
            .unwrap();
    }
    let err = ProductStore::open(&missing_minutes_dir.0).unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidData(ref msg) if msg.contains("record_minutes")),
        "expected record_minutes presence mismatch error, got {err:?}"
    );

    let extra_minutes_dir = Directory::new();
    {
        let mut store = extra_minutes_dir.open();
        store
            .transact_record("plain-rec", |w| {
                insert(w, "plain-rec")?;
                w.append_transcript("plain-rec", "plain utterance", 0, 1_000, "manual")?;
                Ok(())
            })
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(extra_minutes_dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute(
            "INSERT INTO record_minutes (record_id, minutes_json) VALUES ('plain-rec', '{}')",
            [],
        )
        .unwrap();
    }
    let err = ProductStore::open(&extra_minutes_dir.0).unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidData(ref msg) if msg.contains("record_minutes")),
        "expected unexpected record_minutes mismatch error, got {err:?}"
    );

    let seg_mismatch_dir = Directory::new();
    {
        let mut store = seg_mismatch_dir.open();
        store
            .transact_record("seg-rec", |w| {
                insert(w, "seg-rec")?;
                w.append_transcript("seg-rec", "first line", 0, 500, "manual")?;
                w.append_transcript("seg-rec", "second line", 500, 1_000, "manual")?;
                w.trash_record("seg-rec", 2_000)?;
                Ok(())
            })
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(seg_mismatch_dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute(
            "DELETE FROM record_segments WHERE record_id = 'seg-rec' AND segment_id = 2",
            [],
        )
        .unwrap();
    }
    let err = ProductStore::open(&seg_mismatch_dir.0).unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidData(ref msg) if msg.contains("record_segments")),
        "expected record_segments count mismatch error, got {err:?}"
    );
}

#[test]
fn first_segment_rejects_segment_exceeding_record_duration() {
    let dir = Directory::new();
    {
        let mut store = dir.open();
        store
            .transact_record("dur-rec", |w| {
                w.insert_record(
                    "dur-rec".into(),
                    "dur-rec".into(),
                    RecordOrigin::Note,
                    0,
                    100,
                    1_000,
                )?;
                w.append_transcript("dur-rec", "valid line", 0, 800, "manual")?;
                Ok(())
            })
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute(
            "UPDATE record_segments SET end_ms = 5000 WHERE record_id = 'dur-rec' AND segment_id = 1",
            [],
        )
        .unwrap();
    }
    let store = dir.open();
    assert!(
        store.first_segment("dur-rec").is_none(),
        "first_segment must reject segments with end_ms > record duration_ms"
    );
}

#[test]
fn try_record_surfaces_invalid_data_on_corrupted_minutes_json() {
    let dir = Directory::new();
    {
        let mut store = dir.open();
        store
            .transact_record("corrupt-min", |w| {
                insert(w, "corrupt-min")?;
                w.append_transcript("corrupt-min", "alpha decision", 0, 1_000, "manual")?;
                let key = w.begin_analysis("corrupt-min", AnalysisStage::Summarizing)?;
                let spine = w.record("corrupt-min").unwrap().aggregate.spine.clone();
                let minutes = parse_meeting_minutes_json(
                    r#"{"schemaVersion":2,"title":"corrupt-min","overview":"alpha decision","topics":[{"text":"alpha","summary":"alpha decision","sources":["S1"]}],"decisions":[{"text":"alpha decision","sources":["S1"]}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                    &spine,
                )
                .unwrap();
                w.complete_summary(&key, minutes)?;
                Ok(())
            })
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute(
            "UPDATE record_minutes SET minutes_json = '{corrupted json' WHERE record_id = 'corrupt-min'",
            [],
        )
        .unwrap();
    }
    let store = dir.open();
    assert_eq!(store.hydrated_cache_len(), 0);
    let err = store.try_record("corrupt-min").unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidData(_)),
        "expected StoreError::InvalidData from try_record, got {err:?}"
    );
    assert!(store.record("corrupt-min").is_none());
}

#[test]
fn minutes_summary_reads_without_hydrating_and_invalidates_on_update_delete_and_uncertain() {
    let dir = Directory::new();
    {
        let mut store = dir.open();
        store
            .transact_record("ms-rec", |w| {
                insert(w, "ms-rec")?;
                w.append_transcript("ms-rec", "first decision and second decision", 0, 1_000, "manual")?;
                let key = w.begin_analysis("ms-rec", AnalysisStage::Summarizing)?;
                let spine = w.record("ms-rec").unwrap().aggregate.spine.clone();
                let minutes = parse_meeting_minutes_json(
                    r#"{"schemaVersion":2,"title":"ms-rec","overview":"initial overview","topics":[{"text":"t","summary":"first decision","sources":["S1"]}],"decisions":[{"text":"first decision","sources":["S1"]},{"text":"second decision","sources":["S1"]}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                    &spine,
                )
                .unwrap();
                w.complete_summary(&key, minutes)?;
                Ok(())
            })
            .unwrap();
    }

    let mut store = dir.open();
    assert_eq!(store.hydrated_cache_len(), 0);
    let summary = store.minutes_summary("ms-rec").unwrap();
    assert_eq!(summary.overview(), "initial overview");
    assert_eq!(summary.decision_count(), 2);
    assert_eq!(store.hydrated_cache_len(), 0);

    store
        .transact_record("ms-rec", |w| {
            let key = w.begin_analysis("ms-rec", AnalysisStage::Summarizing)?;
            let spine = w.record("ms-rec").unwrap().aggregate.spine.clone();
            let minutes = parse_meeting_minutes_json(
                r#"{"schemaVersion":2,"title":"ms-rec","overview":"updated overview","topics":[{"text":"t","summary":"first decision","sources":["S1"]}],"decisions":[{"text":"first decision","sources":["S1"]}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                &spine,
            )
            .unwrap();
            w.complete_summary(&key, minutes)?;
            Ok(())
        })
        .unwrap();
    let updated = store.minutes_summary("ms-rec").unwrap();
    assert_eq!(updated.overview(), "updated overview");
    assert_eq!(updated.decision_count(), 1);

    {
        let _fault = arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "uncertain summary update");
        let err = store.transact_record("ms-rec", |w| {
            let key = w.begin_analysis("ms-rec", AnalysisStage::Summarizing)?;
            let spine = w.record("ms-rec").unwrap().aggregate.spine.clone();
            let minutes = parse_meeting_minutes_json(
                r#"{"schemaVersion":2,"title":"ms-rec","overview":"leaked overview","topics":[{"text":"t","summary":"first decision","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                &spine,
            )
            .unwrap();
            w.complete_summary(&key, minutes)?;
            Ok(())
        });
        assert!(matches!(err, Err(StoreError::CommitUncertain(_))));
    }
    let pinned = store.minutes_summary("ms-rec").unwrap();
    assert_eq!(pinned.overview(), "updated overview");
    assert_eq!(pinned.decision_count(), 1);
    drop(store);

    let mut reopened = dir.open();
    assert_eq!(reopened.hydrated_cache_len(), 0);
    let healed = reopened.minutes_summary("ms-rec").unwrap();
    assert_eq!(healed.overview(), "leaked overview");
    assert_eq!(healed.decision_count(), 0);
    assert_eq!(reopened.hydrated_cache_len(), 0);

    reopened
        .transact(|w| {
            w.trash_record("ms-rec", 2_000)?;
            w.purge_record("ms-rec")
        })
        .unwrap();
    assert!(reopened.minutes_summary("ms-rec").is_none());
}

#[test]
fn two_stage_and_first_fts5_ranks_conjunction_above_partial_or_and_preserves_fallback() {
    let dir = Directory::new();
    let mut store = dir.open();
    store
        .transact(|w| {
            w.insert_record("partial-short".into(), "短片段".into(), RecordOrigin::Note, 0, 100, 0)?;
            w.append_transcript("partial-short", "预算 预算 预算", 0, 100, "manual")?;

            w.insert_record("exact-both".into(), "综合评审".into(), RecordOrigin::Note, 0, 200, 0)?;
            let filler = (0..30).map(|i| format!("背景说明词{i}")).collect::<Vec<_>>().join(" ");
            w.append_transcript(
                "exact-both",
                &format!("本次讨论涵盖季度预算以及架构规划 {filler}"),
                0,
                100,
                "manual",
            )?;

            for i in 0..20 {
                let id = format!("arch-only-{i:02}");
                w.insert_record(id.clone(), id.clone(), RecordOrigin::Note, 0, 210 + i, 0)?;
                w.append_transcript(&id, "架构规划说明文档", 0, 100, "manual")?;
            }

            w.insert_record("unrelated-unigram".into(), "其他记录".into(), RecordOrigin::Note, 0, 300, 0)?;
            w.append_transcript("unrelated-unigram", "预习与算盘和架子与规律", 0, 100, "manual")?;

            w.insert_record("single-han".into(), "税务专项".into(), RecordOrigin::Note, 0, 400, 0)?;
            w.append_transcript("single-han", "确认税率变更细节", 0, 100, "manual")?;
            Ok(())
        })
        .unwrap();

    let hits = store.search(&SearchScope::All, "预算 架构", 10).unwrap();
    let ids: Vec<&str> = hits.iter().map(|h| h.source.record_id.as_str()).collect();
    assert_eq!(ids.first().copied(), Some("exact-both"), "Stage 1 AND hit must rank first: {ids:?}");
    assert!(ids.contains(&"partial-short"), "Stage 2 OR fallback must fill remaining slots: {ids:?}");
    assert!(!ids.contains(&"unrelated-unigram"), "multi-char CJK query must not match unigrams: {ids:?}");
    assert_eq!(
        ids.iter().filter(|&&id| id == "exact-both").count(),
        1,
        "Stage 1 hit must not be duplicated by Stage 2: {ids:?}"
    );
    assert_eq!(ids.len(), 10, "Stage 2 OR fallback should fill up to limit: {ids:?}");

    let grouped = store.search_records_grouped("预算 架构", 10).unwrap();
    let grouped_ids: Vec<&str> = grouped.iter().map(|h| h.source.record_id.as_str()).collect();
    assert_eq!(grouped_ids.first().copied(), Some("exact-both"));
    assert!(grouped_ids.contains(&"partial-short"));
    assert_eq!(grouped_ids.iter().filter(|&&id| id == "exact-both").count(), 1);

    let single = store.search(&SearchScope::All, "税", 10).unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].source.record_id, "single-han");
}

#[test]
fn corrupt_fts5_shadow_data_and_count_drift_self_heal_via_savepoint() {
    let dir = Directory::new();
    {
        let mut store = dir.open();
        store
            .transact(|w| {
                w.insert_record("r-live".into(), "架构规划评审".into(), RecordOrigin::Note, 0, 100, 0)?;
                w.append_transcript("r-live", "量子加密网关压力测试通过", 0, 1_000, "manual")?;
                w.insert_record("r-trashed".into(), "已删草稿".into(), RecordOrigin::Note, 0, 200, 0)?;
                w.append_transcript("r-trashed", "不应出现在检索中", 0, 1_000, "manual")?;
                w.trash_record("r-trashed", 5_000)?;
                Ok(())
            })
            .unwrap();
    }

    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute(
            "UPDATE record_search_fts_data SET block = X'deadbeefcafebabe' WHERE id > 1",
            [],
        )
        .unwrap();
    }

    let healed = dir.open();
    assert_eq!(healed.fts_self_heal_count(), 1);
    let hits = healed.search(&SearchScope::All, "量子加密", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source.record_id, "r-live");
    assert!(healed.search(&SearchScope::All, "不应出现", 10).unwrap().is_empty());
    assert_eq!(healed.search(&SearchScope::All, "架构规划", 10).unwrap().len(), 1);
    drop(healed);

    let clean_reopen = dir.open();
    assert_eq!(clean_reopen.fts_self_heal_count(), 0);
    drop(clean_reopen);

    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute("DELETE FROM record_search_fts", []).unwrap();
    }

    let healed_drift = dir.open();
    assert_eq!(healed_drift.fts_self_heal_count(), 1);
    let drift_hits = healed_drift.search(&SearchScope::All, "压力测试", 10).unwrap();
    assert_eq!(drift_hits.len(), 1);
    assert_eq!(drift_hits[0].source.record_id, "r-live");
}

#[test]
fn corrupt_authoritative_record_segments_page_fails_closed_preserving_bytes() {
    let dir = Directory::new();
    {
        let mut store = dir.open();
        store
            .transact(|w| {
                w.insert_record("auth-1".into(), "Authoritative".into(), RecordOrigin::Note, 0, 100, 0)?;
                for i in 0..80u64 {
                    w.append_transcript(
                        "auth-1",
                        &format!("authoritative segment payload number {i} with enough text to span pages"),
                        i * 100,
                        (i + 1) * 100,
                        "manual",
                    )?;
                }
                Ok(())
            })
            .unwrap();
    }

    let db_path = dir.0.join(WORKSPACE_DB_FILE);
    let (rootpage, page_size): (usize, usize) = {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")
            .unwrap();
        let rp: i64 = conn
            .query_row(
                "SELECT rootpage FROM sqlite_master WHERE type = 'table' AND name = 'record_segments'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let ps: i64 = conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap();
        (rp as usize, ps as usize)
    };
    let _ = fs::remove_file(dir.0.join("workspace.db-wal"));
    let _ = fs::remove_file(dir.0.join("workspace.db-shm"));

    let mut bytes = fs::read(&db_path).unwrap();
    let page_offset = (rootpage - 1) * page_size;
    for b in &mut bytes[page_offset..page_offset + 32] {
        *b = 0xFF;
    }
    fs::write(&db_path, &bytes).unwrap();
    let expected_corrupt_bytes = bytes;

    let err = ProductStore::open(&dir.0).unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidData(_)),
        "corrupted authoritative record_segments must fail closed with InvalidData, got {err:?}"
    );
    assert_eq!(
        fs::read(&db_path).unwrap(),
        expected_corrupt_bytes,
        "corrupted authoritative DB bytes must remain untouched"
    );
}

#[test]
fn early_high_relevance_record_ranks_in_top5_beyond_5000_recent_broad_matches() {
    let dir = Directory::new();
    let mut store = dir.open();
    store
        .transact(|w| {
            for r in 0..5_200usize {
                let id = format!("rec-{r:05}");
                let created_at = 1_750_000_000 + (r as u64) * 3_600;
                w.insert_record(id.clone(), format!("第{r}场例会"), RecordOrigin::Note, 0, created_at, 20_000)?;
                let text = if r == 100 {
                    "凤凰计划核心结论：凤凰计划上线排期锁定，凤凰计划预算审批全部通过。".to_string()
                } else if r >= 200 {
                    format!("第{r}场例会常规纪要：同步日常研发进展，顺带提及凤凰计划背景说明 filler{r}.")
                } else {
                    format!("第{r}场例会常规纪要：讨论日常运维巡检与环境维护 filler{r}.")
                };
                w.append_transcript(&id, &text, 0, 5_000, "manual")?;
            }
            Ok(())
        })
        .unwrap();

    let top5: Vec<_> = store.search(&SearchScope::All, "凤凰计划", 10).unwrap().into_iter().take(5).map(|h| h.source.record_id).collect();
    assert!(top5.iter().any(|id| id == "rec-00100"), "rec-00100 must rank in top 5; got {top5:?}");
    let grouped_top5: Vec<_> = store.search_records_grouped("凤凰计划", 10).unwrap().into_iter().take(5).map(|h| h.source.record_id).collect();
    assert!(grouped_top5.iter().any(|id| id == "rec-00100"), "grouped search must rank rec-00100 in top 5; got {grouped_top5:?}");
}

#[test]
fn stratified_broad_recall_surfaces_early_record_beyond_exact_bm25_cap() {
    let dir = Directory::new();
    let mut store = dir.open();
    store
        .transact(|w| {
            for r in 0..3_200usize {
                let id = format!("rec-{r:05}");
                let created_at = 1_750_000_000 + (r as u64) * 1_800;
                w.insert_record(id.clone(), format!("例会 #{r}"), RecordOrigin::Note, 0, created_at, 25_000)?;
                if r == 100 {
                    w.append_transcript(&id, "北极星方案核心决议：北极星方案上线窗口锁定，北极星方案验收通过。", 0, 4_000, "manual")?;
                } else if r >= 200 {
                    for s in 0..4u64 {
                        w.append_transcript(&id, &format!("第{r}场例会第{s}段常规同步，提及北极星方案背景对齐 filler{r}_{s}."), s * 5_000, s * 5_000 + 4_000, "manual")?;
                    }
                } else {
                    w.append_transcript(&id, "常规例会无关键词", 0, 4_000, "manual")?;
                }
            }
            Ok(())
        })
        .unwrap();

    let top5: Vec<_> = store.search(&SearchScope::All, "北极星方案", 10).unwrap().into_iter().take(5).map(|h| h.source.record_id).collect();
    assert!(top5.iter().any(|id| id == "rec-00100"), "stratified broad recall (>12k hits) must surface rec-00100 in top 5; got {top5:?}");
    let grouped_top5: Vec<_> = store.search_records_grouped("北极星方案", 10).unwrap().into_iter().take(5).map(|h| h.source.record_id).collect();
    assert!(grouped_top5.iter().any(|id| id == "rec-00100"), "grouped stratified recall must surface rec-00100 in top 5; got {grouped_top5:?}");
}

type SeedSegmentSpec = (Option<String>, String);
type SeedRecordSpec = (String, String, RecordMode, u64, Vec<SeedSegmentSpec>);

fn seed_bulk_records(store: &mut ProductStore, records: Vec<SeedRecordSpec>) {
    let mut records = records.into_iter();
    loop {
        let batch: Vec<_> = records.by_ref().take(256).collect();
        if batch.is_empty() {
            break;
        }
        store
            .transact(|w| {
                for (id, title, mode, created_at, segs) in batch {
                    w.insert_record(
                        id.clone(),
                        title,
                        RecordOrigin::Microphone,
                        0,
                        created_at,
                        10_000,
                    )?;
                    w.set_record_mode(&id, mode)?;
                    for (idx, (spk, text)) in segs.into_iter().enumerate() {
                        let seg_id = w.append_transcript(
                            &id,
                            &text,
                            (idx as u64) * 1_000,
                            (idx as u64 + 1) * 1_000,
                            "qwen",
                        )?;
                        if let Some(speaker) = spk {
                            w.set_segment_speaker(
                                &SourceRef {
                                    record_id: id.clone(),
                                    segment_id: seg_id,
                                },
                                Some(&speaker),
                            )?;
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn mid_bucket_historical_record_ranks_top5_in_search_and_grouped_above_2048_hits() {
    let dir = Directory::new();
    let mut store = dir.open();
    let records = (0..2_500usize)
        .map(|i| {
            let text = if i == 50 {
                "凤凰计划核心架构确认，凤凰计划关键里程碑对齐，凤凰计划下周正式封板".to_string()
            } else {
                format!(
                    "第{i}次例会背景纪要，顺带提了一下凤凰计划后续再看，其余均为日常杂项安排和待办确认"
                )
            };
            (
                format!("rec-{i:05}"),
                format!("记录 {i}"),
                RecordMode::Meeting,
                1_750_000_000 + i as u64 * 60,
                vec![(Some("Alice".to_string()), text)],
            )
        })
        .collect();
    seed_bulk_records(&mut store, records);

    let ungrouped = store.search(&SearchScope::All, "凤凰计划", 10).unwrap();
    let ungrouped_top5: Vec<&str> = ungrouped
        .iter()
        .take(5)
        .map(|h| h.source.record_id.as_str())
        .collect();
    assert!(
        ungrouped_top5.contains(&"rec-00050"),
        "repro 1 ungrouped: mid-bucket rec-00050 must rank in Top 5, got {ungrouped_top5:?}"
    );

    let grouped = store.search_records_grouped("凤凰计划", 10).unwrap();
    let grouped_top5: Vec<&str> = grouped
        .iter()
        .take(5)
        .map(|h| h.source.record_id.as_str())
        .collect();
    assert!(
        grouped_top5.contains(&"rec-00050"),
        "repro 1 grouped: mid-bucket rec-00050 must rank in Top 5, got {grouped_top5:?}"
    );
}

#[test]
fn single_record_weak_segment_crowding_does_not_starve_high_relevance_neighbor_in_grouped_search() {
    for total_records in [2_500usize, 7_000usize] {
        let dir = Directory::new();
        let mut store = dir.open();
        let records = (0..total_records)
            .map(|i| {
                let segs = if i == 0 {
                    (0..25)
                        .map(|s| {
                            (
                                Some("Bob".to_string()),
                                format!(
                                    "杂项闲聊第{s}段，末尾顺口提了一句北极星方案待定，无实质结论和细节"
                                ),
                            )
                        })
                        .collect()
                } else if i == 1 {
                    vec![(
                        Some("Alice".to_string()),
                        "北极星方案核心结论：北极星方案正式定稿，北极星方案本月落地验收".to_string(),
                    )]
                } else {
                    vec![(
                        Some("Carol".to_string()),
                        format!("第{i}条日常同步，顺带提到北极星方案后续再议"),
                    )]
                };
                (
                    format!("rec-{i:05}"),
                    format!("记录 {i}"),
                    RecordMode::Meeting,
                    1_750_000_000 + i as u64 * 60,
                    segs,
                )
            })
            .collect();
        seed_bulk_records(&mut store, records);

        let grouped = store.search_records_grouped("北极星方案", 10).unwrap();
        let top5: Vec<&str> = grouped
            .iter()
            .take(5)
            .map(|h| h.source.record_id.as_str())
            .collect();
        assert!(
            top5.contains(&"rec-00001"),
            "repro 2 ({total_records} recs): rec-00000 25-segment crowding starved rec-00001; got {top5:?}"
        );
    }
}

#[test]
fn broad_speaker_filter_ignores_body_mentions_and_handles_single_char_speakers() {
    let dir_3b = Directory::new();
    let mut store_3b = dir_3b.open();
    let records_3b = (0..2_600usize)
        .map(|i| {
            let is_alice = (500..532).contains(&i);
            let (spk, text) = if is_alice {
                ("Alice".to_string(), format!("第{i}条预算审批通过"))
            } else {
                (
                    "Bob".to_string(),
                    format!("第{i}条记录提到Alice之前说过预算要控制"),
                )
            };
            (
                format!("rec-{i:05}"),
                format!("记录 {i}"),
                RecordMode::Meeting,
                1_750_000_000 + i as u64 * 60,
                vec![(Some(spk), text)],
            )
        })
        .collect();
    seed_bulk_records(&mut store_3b, records_3b);

    let alice_filter = SearchFilter {
        speaker: Some("Alice".into()),
        ..SearchFilter::default()
    };
    let alice_hits = store_3b
        .search_filtered(&SearchScope::All, "预算", &alice_filter, 50)
        .unwrap();
    assert_eq!(
        alice_hits.len(),
        32,
        "repro 3b: expected all 32 Alice segments despite 2,568 Bob mentions of Alice"
    );
    drop(store_3b);
    let conn_3b = rusqlite::Connection::open(dir_3b.0.join(WORKSPACE_DB_FILE)).unwrap();
    conn_3b
        .execute("DROP INDEX idx_record_segments_speaker", [])
        .unwrap();
    drop(conn_3b);
    let legacy_3b = dir_3b.open();
    assert_eq!(
        legacy_3b
            .search_filtered(&SearchScope::All, "预算", &alice_filter, 50)
            .unwrap()
            .len(),
        32,
        "repro 3b legacy DB without speaker index must still return all 32 Alice segments"
    );

    let dir_3c = Directory::new();
    let mut store_3c = dir_3c.open();
    let records_3c = (0..2_500usize)
        .map(|i| {
            let spk = if i == 50 { "A" } else { "Bob" };
            (
                format!("rec-{i:05}"),
                format!("记录 {i}"),
                RecordMode::Meeting,
                1_750_000_000 + i as u64 * 60,
                vec![(Some(spk.to_string()), format!("第{i}条年度预算同步"))],
            )
        })
        .collect();
    seed_bulk_records(&mut store_3c, records_3c);

    let a_filter = SearchFilter {
        speaker: Some("A".into()),
        ..SearchFilter::default()
    };
    let a_hits = store_3c
        .search_filtered(&SearchScope::All, "预算", &a_filter, 10)
        .unwrap();
    assert_eq!(
        a_hits.len(),
        1,
        "repro 3c: 1-char speaker 'A' must not be dropped"
    );
    assert_eq!(a_hits[0].source.record_id, "rec-00050");
}

#[test]
fn broad_mode_filter_and_stage1_and_precedence_survive_beyond_direct_record_cap() {
    for (qn_count, mtg_count) in [(2_200usize, 301usize), (4_600usize, 600usize)] {
        let dir = Directory::new();
        let mut store = dir.open();
        let mut records = Vec::with_capacity(qn_count + mtg_count);
        for i in 0..qn_count {
            records.push((
                format!("qn-{i:05}"),
                format!("闪记 {i}"),
                RecordMode::QuickNote,
                1_750_000_000 + i as u64 * 60,
                vec![(
                    Some("Bob".to_string()),
                    format!("闪记{i}提到星河预算与星河项目预算安排"),
                )],
            ));
        }
        for i in 0..mtg_count {
            let text = if i == 30 {
                "星河预算最终锁定，星河项目预算全面审批通过".to_string()
            } else {
                format!("第{i}次例会只讨论了常规预算，未涉及目标代号")
            };
            records.push((
                format!("mtg-{i:05}"),
                format!("会议 {i}"),
                RecordMode::Meeting,
                1_750_400_000 + i as u64 * 60,
                vec![(Some("Alice".to_string()), text)],
            ));
        }
        seed_bulk_records(&mut store, records);

        let mtg_filter = SearchFilter {
            mode: Some("meeting".into()),
            ..SearchFilter::default()
        };
        let exact_hits = store
            .search_filtered(&SearchScope::All, "星河预算", &mtg_filter, 10)
            .unwrap();
        assert_eq!(
            exact_hits.first().map(|h| h.source.record_id.as_str()),
            Some("mtg-00030"),
            "repro 4 ({mtg_count} meetings): early mtg-00030 must be found under mode=meeting"
        );

        let two_term_hits = store
            .search_filtered(&SearchScope::All, "星河 预算", &mtg_filter, 5)
            .unwrap();
        assert_eq!(
            two_term_hits.first().map(|h| h.source.record_id.as_str()),
            Some("mtg-00030"),
            "repro 8 ({mtg_count} meetings): Stage-1 AND mtg-00030 must outrank partial-OR recent meetings; got {:?}",
            two_term_hits
                .iter()
                .map(|h| h.source.record_id.as_str())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn filtered_title_only_match_beyond_256_ranks_is_not_truncated() {
    let dir = Directory::new();
    let mut store = dir.open();
    let records = (0..300usize)
        .map(|i| {
            let (spk, mode) = if i == 299 {
                ("Alice", RecordMode::Meeting)
            } else {
                ("Bob", RecordMode::QuickNote)
            };
            (
                format!("rec-{i:05}"),
                "星河例会".to_string(),
                mode,
                1_750_000_000 + i as u64 * 60,
                vec![(Some(spk.to_string()), format!("正文内容第{i}条完全不含标题词"))],
            )
        })
        .collect();
    seed_bulk_records(&mut store, records);

    let spk_filter = SearchFilter {
        speaker: Some("Alice".into()),
        ..SearchFilter::default()
    };
    let spk_hits = store
        .search_filtered(&SearchScope::All, "星河例会", &spk_filter, 10)
        .unwrap();
    assert_eq!(
        spk_hits
            .iter()
            .map(|h| h.source.record_id.as_str())
            .collect::<Vec<_>>(),
        vec!["rec-00299"],
        "repro 7 speaker: title-only match rec-00299 past LIMIT 256 must not be dropped"
    );

    let mode_filter = SearchFilter {
        mode: Some("meeting".into()),
        ..SearchFilter::default()
    };
    let mode_hits = store
        .search_filtered(&SearchScope::All, "星河例会", &mode_filter, 10)
        .unwrap();
    assert_eq!(
        mode_hits
            .iter()
            .map(|h| h.source.record_id.as_str())
            .collect::<Vec<_>>(),
        vec!["rec-00299"],
        "repro 7 mode: title-only match rec-00299 past LIMIT 256 must not be dropped"
    );
    drop(store);
    let conn_7 = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    conn_7
        .execute("DROP INDEX idx_record_segments_speaker", [])
        .unwrap();
    drop(conn_7);
    let legacy_7 = dir.open();
    assert_eq!(
        legacy_7
            .search_filtered(&SearchScope::All, "星河例会", &spk_filter, 10)
            .unwrap()
            .iter()
            .map(|h| h.source.record_id.as_str())
            .collect::<Vec<_>>(),
        vec!["rec-00299"],
        "repro 7 legacy DB without speaker index must still push speaker EXISTS before title LIMIT"
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexRecordState {
    Absent,
    Live(&'static str),
    Trashed(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexStep {
    Insert,
    Edit(&'static str),
    Trash,
    Restore,
    Purge,
    Preference,
    Reopen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepOutcome {
    Success,
    Reject,
    PreCommitIo,
    Uncertain,
}

struct IndexTraceStep {
    step: IndexStep,
    outcome: StepOutcome,
    expected_record: IndexRecordState,
    expected_fts: Option<&'static str>,
    expected_writes: usize,
    expected_uncertain: bool,
}

fn append_store_record(
    workspace: &mut ProductWorkspace,
    id: &str,
    text: &str,
) -> Result<(), ProductError> {
    workspace.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 1, 0)?;
    workspace.append_transcript(id, text, 0, 100, "manual")?;
    Ok(())
}

fn run_store_index_failure_and_restart_sequence(narrow: bool) {
    let dir = Directory::new();
    let mut store = if narrow {
        {
            let mut seed_store = dir.open();
            seed_store
                .transact(|workspace| {
                    for idx in 0..80 {
                        append_store_record(workspace, &format!("filler-{idx:02}"), "background")?;
                    }
                    Ok(())
                })
                .unwrap();
        }
        let mut store = dir.open();
        assert_eq!(store.hydrated_cache_len(), 0);
        assert_eq!(store.full_hydration_count(), 0);
        store
            .transact_records(&["a", "stable"], |workspace| {
                append_store_record(workspace, "a", "alpha")?;
                append_store_record(workspace, "stable", "anchor")
            })
            .unwrap();
        assert_eq!(store.full_hydration_count(), 0);
        assert_eq!(store.hydrated_cache_len(), 2);
        store
    } else {
        let mut store = dir.open();
        store
            .transact(|workspace| {
                append_store_record(workspace, "a", "alpha")?;
                append_store_record(workspace, "stable", "anchor")
            })
            .unwrap();
        store
    };

    let sequence = [
        IndexTraceStep {
            step: IndexStep::Edit("bravo"),
            outcome: StepOutcome::Reject,
            expected_record: IndexRecordState::Live("alpha"),
            expected_fts: Some("alpha"),
            expected_writes: 2,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Edit("bravo"),
            outcome: StepOutcome::PreCommitIo,
            expected_record: IndexRecordState::Live("alpha"),
            expected_fts: Some("alpha"),
            expected_writes: 2,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Edit("bravo"),
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Live("bravo"),
            expected_fts: Some("bravo"),
            expected_writes: 1,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Reopen,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Live("bravo"),
            expected_fts: Some("bravo"),
            expected_writes: 0,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Trash,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Trashed("bravo"),
            expected_fts: None,
            expected_writes: 1,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Reopen,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Trashed("bravo"),
            expected_fts: None,
            expected_writes: 0,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Restore,
            outcome: StepOutcome::Uncertain,
            expected_record: IndexRecordState::Trashed("bravo"),
            expected_fts: None,
            expected_writes: 0,
            expected_uncertain: true,
        },
        IndexTraceStep {
            step: IndexStep::Reopen,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Live("bravo"),
            expected_fts: Some("bravo"),
            expected_writes: 0,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Trash,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Trashed("bravo"),
            expected_fts: None,
            expected_writes: 1,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Purge,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Absent,
            expected_fts: None,
            expected_writes: 1,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Insert,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Live("alpha"),
            expected_fts: Some("alpha"),
            expected_writes: 1,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Reopen,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Live("alpha"),
            expected_fts: Some("alpha"),
            expected_writes: 0,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Preference,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Live("alpha"),
            expected_fts: Some("alpha"),
            expected_writes: 0,
            expected_uncertain: false,
        },
        IndexTraceStep {
            step: IndexStep::Edit("bravo"),
            outcome: StepOutcome::Uncertain,
            expected_record: IndexRecordState::Live("alpha"),
            expected_fts: Some("alpha"),
            expected_writes: 0,
            expected_uncertain: true,
        },
        IndexTraceStep {
            step: IndexStep::Reopen,
            outcome: StepOutcome::Success,
            expected_record: IndexRecordState::Live("bravo"),
            expected_fts: Some("bravo"),
            expected_writes: 0,
            expected_uncertain: false,
        },
    ];

    for (idx, trace) in sequence.iter().enumerate() {
        let label = format!("narrow={narrow} step#{idx} {:?}/{:?}", trace.step, trace.outcome);
        if matches!(trace.step, IndexStep::Reopen) {
            drop(store);
            store = dir.open();
            if narrow {
                assert_eq!(store.full_hydration_count(), 0, "{label}");
            }
        } else {
            let hydrations_before = store.full_hydration_count();
            let fault = match trace.outcome {
                StepOutcome::PreCommitIo => Some(FsFaultPoint::AtomicRename),
                StepOutcome::Uncertain => Some(FsFaultPoint::StoreDirSync),
                StepOutcome::Success | StepOutcome::Reject => None,
            };
            let _guard = fault.map(|point| arm_fs_fault(point, 0, "store index sequence"));
            let mutate = |workspace: &mut ProductWorkspace| -> Result<(), ProductError> {
                match trace.step {
                    IndexStep::Insert => append_store_record(workspace, "a", "alpha")?,
                    IndexStep::Edit(text) => {
                        workspace.edit_segment_text(&source("a"), text)?;
                    }
                    IndexStep::Trash => workspace.trash_record("a", 1)?,
                    IndexStep::Restore => workspace.restore_record("a")?,
                    IndexStep::Purge => {
                        workspace.purge_record("a")?;
                    }
                    IndexStep::Preference => {
                        workspace.set_ble_auto_connect(!workspace.ble_auto_connect());
                    }
                    IndexStep::Reopen => unreachable!(),
                }
                if trace.outcome == StepOutcome::Reject {
                    return Err(ProductError::UnknownRecord);
                }
                Ok(())
            };
            let result = if narrow {
                match trace.step {
                    IndexStep::Preference => store.transact_meta_and_items(mutate),
                    IndexStep::Purge => store.transact_purge(&["a"], mutate),
                    IndexStep::Insert
                    | IndexStep::Edit(_)
                    | IndexStep::Trash
                    | IndexStep::Restore => store.transact_records(&["a"], mutate),
                    IndexStep::Reopen => unreachable!(),
                }
            } else {
                store.transact(mutate)
            };
            if narrow {
                assert_eq!(
                    store.full_hydration_count(),
                    hydrations_before,
                    "narrow transaction must never trigger full hydration: {label}"
                );
            }
            match trace.outcome {
                StepOutcome::Success => result.unwrap(),
                StepOutcome::Reject => assert!(matches!(result, Err(StoreError::Domain(_))), "{label}"),
                StepOutcome::PreCommitIo => {
                    assert!(matches!(result, Err(StoreError::Io(_))), "{label}")
                }
                StepOutcome::Uncertain => {
                    assert!(
                        matches!(result, Err(StoreError::CommitUncertain(_))),
                        "{label}"
                    );
                    let toggle = |w: &mut ProductWorkspace| {
                        w.set_ble_auto_connect(!w.ble_auto_connect());
                        Ok(())
                    };
                    let blocked = if narrow {
                        store.transact_meta_and_items(toggle)
                    } else {
                        store.transact(toggle)
                    };
                    assert!(matches!(blocked, Err(StoreError::Unavailable)), "{label}");
                }
            }
        }

        assert_eq!(store.requires_reopen(), trace.expected_uncertain, "{label}");
        assert_eq!(
            store.last_record_write_count(),
            trace.expected_writes,
            "{label}"
        );
        let hydrations_before_reads = store.full_hydration_count();
        let actual_record = store
            .record("a")
            .map(|record| {
                let text = record.aggregate.spine.first().unwrap().text.as_str();
                let word = match text {
                    "alpha" => "alpha",
                    "bravo" => "bravo",
                    other => panic!("{label}: unexpected text {other:?}"),
                };
                if record.is_live() {
                    IndexRecordState::Live(word)
                } else {
                    IndexRecordState::Trashed(word)
                }
            })
            .unwrap_or(IndexRecordState::Absent);
        assert_eq!(actual_record, trace.expected_record, "{label}");
        for word in ["alpha", "bravo"] {
            let hits = store.search(&SearchScope::All, word, 10).unwrap();
            assert_eq!(
                !hits.is_empty(),
                trace.expected_fts == Some(word),
                "{label} word={word}"
            );
        }
        assert_eq!(
            store.search(&SearchScope::All, "anchor", 10).unwrap().len(),
            1,
            "{label}"
        );
        if narrow && !trace.expected_uncertain {
            assert_eq!(store.full_hydration_count(), hydrations_before_reads, "{label}");
        }
    }
}

#[test]
fn product_store_refines_index_model_through_failures_and_restart() {
    run_store_index_failure_and_restart_sequence(false);
}

#[test]
fn narrow_transactions_refine_index_model_with_zero_full_hydration_when_healthy() {
    run_store_index_failure_and_restart_sequence(true);
}
