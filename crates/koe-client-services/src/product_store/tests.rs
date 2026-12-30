use super::*;
use koe_engine::product::RecordOrigin;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-store-unit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn seed_pair(store: &mut ProductStore) {
    store
        .transact(|w| {
            for (id, text) in [("a", "alpha decision"), ("b", "beta report")] {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::Note,
                    0,
                    1_800_000_000,
                    0,
                )?;
                w.append_transcript(id, text, 0, 1000, "manual")?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn workspace_transaction_shares_untouched_records_and_preserves_snapshots() {
    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    seed_pair(&mut store);
    let before_a = store.record("a").unwrap();
    let before_b = store.record("b").unwrap();
    let a_version = store.record_header("a").unwrap().record_version();
    let b_version = store.record_header("b").unwrap().record_version();

    store.transact(|_| Ok(())).unwrap();
    assert!(Arc::ptr_eq(&before_a, &store.record("a").unwrap()));
    store.transact_record("a", |w| w.rename_record("a", "a")).unwrap();
    assert_eq!(
        store.record_header("a").unwrap().record_version(),
        a_version
    );
    assert!(Arc::ptr_eq(&before_a, &store.record("a").unwrap()));

    store
        .transact_record("a", |w| w.rename_record("a", "renamed"))
        .unwrap();
    let after_a = store.record("a").unwrap();
    let after_b = store.record("b").unwrap();
    assert!(Arc::ptr_eq(&before_b, &after_b));
    assert!(!Arc::ptr_eq(&before_a, &after_a));
    assert_eq!(before_a.title, "a");
    assert_eq!(after_a.title, "renamed");
    assert_ne!(
        store.record_header("a").unwrap().record_version(),
        a_version
    );
    assert_eq!(
        store.record_header("b").unwrap().record_version(),
        b_version
    );

    drop(store);
    let reopened = ProductStore::open(&dir.0).unwrap();
    assert_eq!(reopened.hydrated_cache_len(), 0);
    assert_eq!(reopened.record_header("a").unwrap().title(), "renamed");
    assert_eq!(reopened.hydrated_cache_len(), 0);
    assert_eq!(reopened.record("a").unwrap().title, "renamed");
    assert_eq!(reopened.hydrated_cache_len(), 1);
}

#[test]
#[ignore = "release benchmark: 3000 records x 100 segments, writes a large disposable workspace"]
fn wave_b1_workspace_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;

    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            for i in 0..3000 {
                let id = format!("record-{i:04}");
                w.insert_record(
                    id.clone(),
                    id.clone(),
                    RecordOrigin::Note,
                    0,
                    1_800_000_000,
                    100_000,
                )?;
                for j in 0..100 {
                    w.append_transcript(
                        &id,
                        &format!(
                            "Record {i} segment {j}: meeting transcript and decision evidence"
                        ),
                        j * 1000,
                        (j + 1) * 1000,
                        "manual",
                    )?;
                }
            }
            Ok(())
        })
        .unwrap();
    let all = store.query_headers(RecordQuery::All);
    assert_eq!(all.len(), 3000);
    assert_eq!(
        all.iter().map(|r| r.segment_count()).sum::<usize>(),
        300_000
    );

    fn measure(case: &str, iterations: usize, mut action: impl FnMut(usize)) {
        let mut samples = Vec::with_capacity(iterations);
        for i in 0..iterations {
            let start = Instant::now();
            action(i);
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "{case} n={iterations} p50_ms={:.3} p95_ms={:.3} samples_ms={samples:?}",
            samples[(iterations * 50).div_ceil(100) - 1],
            samples[(iterations * 95).div_ceil(100) - 1]
        );
    }

    measure("store_rename_single_record", 30, |i| {
        store
            .transact_record("record-1500", |w| {
                w.rename_record("record-1500", &format!("disk {i}"))
            })
            .unwrap();
    });
    let revision = store.state().revision;
    measure("store_noop_single_record", 30, |_| {
        black_box(&mut store)
            .transact_record("record-1500", |_| Ok(()))
            .unwrap();
    });
    assert_eq!(store.state().revision, revision);
}

#[test]
fn structured_filter_pushdown_covers_date_speaker_mode_ask_title_and_uncertain_fallback() {
    use koe_client_base::fault_injection::arm_fs_fault;
    use koe_engine::domain::SegmentId;
    use koe_engine::product::RecordMode;

    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            w.insert_record("r-meet-early".into(), "星辰架构评审".into(), RecordOrigin::Microphone, 0, 1_700_000_000, 20_000)?;
            w.set_record_mode("r-meet-early", RecordMode::Meeting)?;
            let m1 = w.append_transcript("r-meet-early", "量子网关预算确认通过", 0, 3_000, "qwen")?;
            w.set_segment_speaker(&SourceRef { record_id: "r-meet-early".into(), segment_id: m1 }, Some("Alice"))?;
            let m2 = w.append_transcript("r-meet-early", "普通跟进说明无关键词", 3_000, 6_000, "qwen")?;
            w.set_segment_speaker(&SourceRef { record_id: "r-meet-early".into(), segment_id: m2 }, Some("Bob"))?;

            w.insert_record("r-quick-mid".into(), "日常随记".into(), RecordOrigin::Note, 0, 1_710_000_000, 20_000)?;
            w.set_record_mode("r-quick-mid", RecordMode::QuickNote)?;
            let q1 = w.append_transcript("r-quick-mid", "量子网关预算二次核对", 0, 3_000, "qwen")?;
            w.set_segment_speaker(&SourceRef { record_id: "r-quick-mid".into(), segment_id: q1 }, Some("Alice"))?;

            w.insert_record("r-allday-late".into(), "全天记录".into(), RecordOrigin::Bean, 0, 1_720_000_000, 20_000)?;
            w.set_record_mode("r-allday-late", RecordMode::AllDay)?;
            let a1 = w.append_transcript("r-allday-late", "Alice之前说量子网关预算需要复查", 0, 3_000, "qwen")?;
            w.set_segment_speaker(&SourceRef { record_id: "r-allday-late".into(), segment_id: a1 }, Some("Carol"))?;

            for i in 0..300u64 {
                let id = format!("r-bulk-{i:03}");
                w.insert_record(id.clone(), format!("批量会议 {i}"), RecordOrigin::Microphone, 0, 1_730_000_000 + i * 60, 10_000)?;
                w.set_record_mode(&id, RecordMode::Meeting)?;
                let seg = w.append_transcript(&id, "常规例会量子网关同步", 0, 2_000, "qwen")?;
                w.set_segment_speaker(&SourceRef { record_id: id, segment_id: seg }, Some("Dave"))?;
            }
            Ok(())
        })
        .unwrap();

    let mode_and_speaker = SearchFilter { mode: Some("meeting".into()), speaker: Some("alice".into()), ..SearchFilter::default() };
    let hits = store.search_filtered(&SearchScope::All, "量子网关", &mode_and_speaker, 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source.record_id, "r-meet-early");
    assert_eq!(hits[0].source.segment_id, SegmentId::new(1).unwrap());

    let spk_ids: BTreeSet<String> = store
        .search_filtered(&SearchScope::All, "量子网关", &SearchFilter { speaker: Some("Alice".into()), ..SearchFilter::default() }, 10)
        .unwrap()
        .into_iter()
        .map(|h| h.source.record_id)
        .collect();
    assert_eq!(spk_ids, BTreeSet::from(["r-meet-early".to_string(), "r-quick-mid".to_string()]));

    let date_hits = store
        .search_records_grouped_filtered("量子网关", &SearchFilter { date_from: Some(1_705_000_000), date_to: Some(1_715_000_000), ..SearchFilter::default() }, 10)
        .unwrap();
    assert_eq!(date_hits.len(), 1);
    assert_eq!(date_hits[0].source.record_id, "r-quick-mid");

    let title_hits = store
        .search_filtered(&SearchScope::All, "星辰架构评审", &SearchFilter { speaker: Some("Bob".into()), ..SearchFilter::default() }, 10)
        .unwrap();
    assert_eq!(title_hits.len(), 1);
    assert_eq!(title_hits[0].source.record_id, "r-meet-early");
    assert_eq!(title_hits[0].source.segment_id, SegmentId::new(2).unwrap());
    assert!(store.search_filtered(&SearchScope::All, "星辰架构评审", &SearchFilter { speaker: Some("Carol".into()), ..SearchFilter::default() }, 10).unwrap().is_empty());

    let broad_hits = store
        .search_filtered(&SearchScope::All, "量子网关", &SearchFilter { mode: Some("meeting".into()), speaker: Some("Dave".into()), date_from: Some(1_730_000_000), date_to: Some(1_740_000_000) }, 10)
        .unwrap();
    assert_eq!(broad_hits.len(), 10);
    assert!(broad_hits.iter().all(|h| h.source.record_id.starts_with("r-bulk-")));
    assert!(store.search_filtered(&SearchScope::Record("r-meet-early".into()), "量子网关", &SearchFilter { mode: Some("quick_note".into()), ..SearchFilter::default() }, 10).unwrap().is_empty());

    let ask_req = store
        .begin_ask_filtered(
            SearchScope::All,
            "量子网关预算怎么样了？",
            &SearchFilter { date_from: Some(1_705_000_000), date_to: Some(1_715_000_000), speaker: Some("Alice".into()), mode: Some("quick_note".into()) },
            1_750_000_000,
            false,
        )
        .unwrap()
        .unwrap();
    assert!(ask_req.source_text.contains("量子网关预算二次核对"));
    assert!(!ask_req.source_text.contains("预算确认通过"));
    store.complete_ask(ask_req.operation, "已完成二次核对 [S1]。").unwrap();
    assert!(store.begin_ask_filtered(SearchScope::Record("r-meet-early".into()), "量子网关预算", &SearchFilter { mode: Some("all_day".into()), ..SearchFilter::default() }, 1_750_000_010, false).unwrap().is_none());

    let _fault = arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "uncertain filtered search");
    assert!(matches!(store.transact_record("r-quick-mid", |w| w.rename_record("r-quick-mid", "未确认标题")), Err(StoreError::CommitUncertain(_))));
    drop(_fault);
    let uncertain_hits = store.search_filtered(&SearchScope::All, "量子网关", &mode_and_speaker, 10).unwrap();
    assert_eq!(uncertain_hits.len(), 1);
    assert_eq!(uncertain_hits[0].source.record_id, "r-meet-early");
}

#[test]
fn idle_fts_optimize_respects_threshold_cooldown_idempotency_and_integrity() {
    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    let t0 = 1_800_000_000u64;
    assert_eq!(store.fts_optimize_count(), 0);
    assert!(!store.maybe_optimize_fts_idle(t0).unwrap().optimized);

    store
        .transact(|w| {
            w.insert_record("opt-seed".into(), "opt-seed".into(), RecordOrigin::Note, 0, t0, 100_000)?;
            for i in 0..10u64 {
                w.append_transcript("opt-seed", &format!("小批量写入 {i}"), i * 100, i * 100 + 50, "manual")?;
            }
            Ok(())
        })
        .unwrap();
    let below = store.maybe_optimize_fts_idle(t0).unwrap();
    assert!(!below.optimized && below.pending_writes_before < FTS_OPTIMIZE_WRITE_THRESHOLD);

    store
        .transact(|w| {
            for i in 10..150u64 {
                w.append_transcript("opt-seed", &format!("增量写入第{i}段 量子检索优化验证"), i * 100, i * 100 + 50, "manual")?;
            }
            Ok(())
        })
        .unwrap();
    assert!(!store.maybe_optimize_fts_idle(0).unwrap().optimized);
    let first_opt = store.maybe_optimize_fts_idle(t0).unwrap();
    assert!(first_opt.optimized && first_opt.pending_writes_before >= FTS_OPTIMIZE_WRITE_THRESHOLD && first_opt.optimize_count == 1);
    let repeat = store.maybe_optimize_fts_idle(t0 + 60).unwrap();
    assert!(!repeat.optimized && repeat.pending_writes_before == 0 && repeat.optimize_count == 1);

    store
        .transact(|w| {
            for i in 150..300u64 {
                w.append_transcript("opt-seed", &format!("冷却期内写入第{i}段 量子检索"), i * 100, i * 100 + 50, "manual")?;
            }
            Ok(())
        })
        .unwrap();
    assert!(!store.maybe_optimize_fts_idle(t0 + FTS_OPTIMIZE_COOLDOWN_SEC - 1).unwrap().optimized);
    let second_opt = store.maybe_optimize_fts_idle(t0 + FTS_OPTIMIZE_COOLDOWN_SEC).unwrap();
    assert!(second_opt.optimized && second_opt.optimize_count == 2);
    drop(store);

    let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    conn.execute_batch(
        "INSERT INTO record_search_fts(record_search_fts) VALUES('integrity-check');
         INSERT INTO record_title_fts(record_title_fts) VALUES('integrity-check');",
    )
    .unwrap();
    drop(conn);

    let reopened = ProductStore::open(&dir.0).unwrap();
    assert_eq!(reopened.fts_optimize_count(), 2);
    assert!(!reopened.search(&SearchScope::All, "量子检索优化验证", 10).unwrap().is_empty());
    drop(reopened);

    let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    conn.execute("DROP TABLE fts_maintenance_meta", []).unwrap();
    drop(conn);
    let mut legacy = ProductStore::open(&dir.0).unwrap();
    assert_eq!(legacy.fts_optimize_count(), 0);
    assert!(!legacy.maybe_optimize_fts_idle(t0 + 100_000).unwrap().optimized);
    legacy
        .transact(|w| {
            for i in 300..440u64 {
                w.append_transcript("opt-seed", &format!("遗留升级第{i}段"), i * 100, i * 100 + 50, "manual")?;
            }
            Ok(())
        })
        .unwrap();
    let upgraded = legacy.maybe_optimize_fts_idle(t0 + 100_000).unwrap();
    assert!(upgraded.optimized && upgraded.optimize_count == 1);
}

#[test]
fn begin_ask_filtered_blocks_neighbor_speaker_leak_and_matches_colon_and_mode_case_parity() {
    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    let t0 = 1_760_000_000u64;
    store
        .transact(|w| {
            w.insert_record("rec-ask".into(), "评审会".into(), RecordOrigin::Microphone, 0, t0, 30_000)?;
            w.set_record_mode("rec-ask", koe_engine::product::RecordMode::Meeting)?;
            let s1 = w.append_transcript("rec-ask", "星河预算最终评审通过", 0, 2_000, "qwen")?;
            let s2 = w.append_transcript("rec-ask", "私密报价细节不要外传给客户", 2_000, 4_000, "qwen")?;
            let s3 = w.append_transcript("rec-ask", "星河预算执行节奏下周一启动", 4_000, 6_000, "qwen")?;
            w.set_segment_speaker(&SourceRef { record_id: "rec-ask".into(), segment_id: s1 }, Some("Alice"))?;
            w.set_segment_speaker(&SourceRef { record_id: "rec-ask".into(), segment_id: s2 }, Some("Bob"))?;
            w.set_segment_speaker(&SourceRef { record_id: "rec-ask".into(), segment_id: s3 }, Some("Alice"))?;
            Ok(())
        })
        .unwrap();

    let alice_filter = SearchFilter {
        speaker: Some("Alice".into()),
        ..SearchFilter::default()
    };
    for scope in [SearchScope::All, SearchScope::Record("rec-ask".into())] {
        let req = store
            .begin_ask_filtered(scope, "星河预算怎么安排", &alice_filter, t0 + 100, false)
            .unwrap()
            .expect("Alice ask should produce request");
        assert!(
            !req.source_text.contains("Bob") && !req.source_text.contains("私密报价"),
            "repro 5: neighbor expansion leaked Bob segment: {}",
            req.source_text
        );
        assert!(
            req.evidence.iter().all(|e| e.source.segment_id != koe_engine::domain::SegmentId::new(2).unwrap()),
            "repro 5: Bob S2 leaked into ask evidence: {:?}",
            req.evidence
        );
        store
            .transact(|w| w.fail_ask(req.operation, "reset for next scope"))
            .unwrap();
    }
    drop(store);

    let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    conn.execute(
        "UPDATE record_segments SET speaker = 'Alice：' WHERE record_id = 'rec-ask' AND segment_id = 1",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE record_segments SET speaker = 'Alice:' WHERE record_id = 'rec-ask' AND segment_id = 3",
        [],
    )
    .unwrap();
    drop(conn);

    let store = ProductStore::open(&dir.0).unwrap();
    let colon_all = store
        .search_filtered(&SearchScope::All, "星河预算", &alice_filter, 10)
        .unwrap();
    let colon_rec = store
        .search_filtered(&SearchScope::Record("rec-ask".into()), "星河预算", &alice_filter, 10)
        .unwrap();
    assert_eq!(
        colon_all.iter().map(|e| e.source.segment_id).collect::<Vec<_>>(),
        colon_rec.iter().map(|e| e.source.segment_id).collect::<Vec<_>>(),
        "repro 6: SQLite SearchScope::All must strip trailing speaker colons identically to SearchScope::Record"
    );
    assert_eq!(colon_all.len(), 2, "repro 6: expected both colon-suffixed Alice segments");

    let mixed_mode_filter = SearchFilter {
        mode: Some("Meeting".into()),
        ..SearchFilter::default()
    };
    let mode_all = store
        .search_filtered(&SearchScope::All, "星河预算", &mixed_mode_filter, 10)
        .unwrap();
    let mode_rec = store
        .search_filtered(&SearchScope::Record("rec-ask".into()), "星河预算", &mixed_mode_filter, 10)
        .unwrap();
    assert_eq!(mode_all.len(), mode_rec.len(), "mixed-case mode must match identically across scopes");
    assert_eq!(mode_all.len(), 2);
}

#[test]
fn open_readonly_fast_and_load_all_minutes_summaries_work_concurrently_and_survive_corrupt_fts() {
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::AnalysisStage;

    let dir = TempDir::new();
    {
        let mut store = ProductStore::open(&dir.0).unwrap();
        store
            .transact(|w| {
                for (id, text, with_min) in [
                    ("r1", "量子网关预算评审通过", true),
                    ("r2", "项目排期在下周一确认", true),
                    ("r3", "纯原文记录无纪要", false),
                ] {
                    w.insert_record(id.into(), format!("标题 {id}"), RecordOrigin::Note, 0, 1_800_000_000, 5_000)?;
                    w.append_transcript(id, text, 0, 2_000, "manual")?;
                    if with_min {
                        let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
                        let spine = w.record(id).unwrap().aggregate.spine.clone();
                        let json = format!(
                            r#"{{"schemaVersion":2,"title":"纪要 {id}","overview":"概览 {id}","topics":[{{"text":"t","summary":"{text}","sources":["S1"]}}],"decisions":[{{"text":"{text}","sources":["S1"]}}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}}"#
                        );
                        let minutes = parse_meeting_minutes_json(&json, &spine).unwrap();
                        w.complete_summary(&key, minutes)?;
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    // Open while an exclusive writer holds `.koe-workspace.lock`!
    let writer = ProductStore::open(&dir.0).unwrap();
    let mut ro = ProductStore::open_readonly_fast(&dir.0).unwrap();
    assert_eq!(ro.query_headers(RecordQuery::All).len(), 3);
    assert_eq!(ro.hydrated_cache_len(), 0);

    let batch = ro.load_all_minutes_summaries().unwrap();
    assert_eq!(batch.len(), 2);
    assert_eq!(batch["r1"].overview(), "概览 r1");
    assert_eq!(batch["r2"].overview(), "概览 r2");
    assert_eq!(batch["r1"].decision_count(), 1);
    assert_eq!(ro.minutes_summary("r1").as_ref(), Some(&batch["r1"]));
    assert!(ro.minutes_summary("r3").is_none());
    assert_eq!(ro.hydrated_cache_len(), 0);

    let hits = ro.search(&SearchScope::All, "量子网关", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source.record_id, "r1");

    // Mutating operations must fail closed on readonly store.
    assert!(matches!(
        ro.transact_meta_and_items(|_| Ok(())),
        Err(StoreError::Unavailable)
    ));
    drop(ro);
    drop(writer);

    // Corrupt FTS5 shadow data: open_readonly_fast must skip eager count/health checks and
    // cleanly fall back to read-only table scan on search without attempting SQLITE_READONLY writes.
    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute("DROP TABLE record_search_fts", []).unwrap();
    }
    let ro_corrupt = ProductStore::open_readonly_fast(&dir.0).unwrap();
    assert_eq!(ro_corrupt.fts_self_heal_count(), 0);
    let fallback_hits = ro_corrupt.search(&SearchScope::All, "量子网关", 10).unwrap();
    assert_eq!(fallback_hits.len(), 1);
    assert_eq!(fallback_hits[0].source.record_id, "r1");
}

#[test]
fn open_readonly_fast_succeeds_on_empty_uninitialized_dir_with_zero_disk_writes() {
    let dir = TempDir::new();
    let mut ro = ProductStore::open_readonly_fast(&dir.0).unwrap();
    assert!(ro.query_headers(RecordQuery::All).is_empty());
    assert!(ro.load_all_minutes_summaries().unwrap().is_empty());
    assert!(ro.search(&SearchScope::All, "anything", 10).unwrap().is_empty());
    assert!(ro
        .search_records_grouped("anything", 10)
        .unwrap()
        .is_empty());
    assert!(matches!(
        ro.transact_meta_and_items(|_| Ok(())),
        Err(StoreError::Unavailable)
    ));
    drop(ro);
    // Must leave the directory completely untouched (zero files written).
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);

    // Also works when target directory does not exist yet without creating it.
    let missing = dir.0.join("not-created-yet");
    let ro_missing = ProductStore::open_readonly_fast(&missing).unwrap();
    assert!(ro_missing.query_headers(RecordQuery::All).is_empty());
    assert!(!missing.exists());
}

#[test]
fn set_hydrated_cache_capacity_bounds_memory_and_title_heavy_search_ranks_body_matches_first() {
    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            for i in 0..30u64 {
                let id = format!("rec-{i:02}");
                w.insert_record(
                    id.clone(),
                    format!("Architecture Sync #{i}"),
                    RecordOrigin::Note,
                    0,
                    1_800_000_000 + i,
                    10_000,
                )?;
                let body = if i < 3 {
                    format!("Detailed architecture blueprint note {i}")
                } else {
                    format!("General meeting transcript note {i}")
                };
                w.append_transcript(&id, &body, 0, 2_000, "manual")?;
            }
            Ok(())
        })
        .unwrap();

    for i in 0..30u64 {
        let _ = store.record(&format!("rec-{i:02}")).unwrap();
    }
    assert_eq!(store.hydrated_cache_len(), 30);
    store.set_hydrated_cache_capacity(16);
    assert_eq!(store.hydrated_cache_len(), 16);

    let hits = store.search(&SearchScope::All, "architecture", 10).unwrap();
    assert_eq!(hits.len(), 10);
    let top3: BTreeSet<String> = hits[..3]
        .iter()
        .map(|h| h.source.record_id.clone())
        .collect();
    assert_eq!(
        top3,
        BTreeSet::from([
            "rec-00".to_string(),
            "rec-01".to_string(),
            "rec-02".to_string(),
        ])
    );

    let grouped = store.search_records_grouped("architecture", 10).unwrap();
    assert_eq!(grouped.len(), 10);
    let grouped_top3: BTreeSet<String> = grouped[..3]
        .iter()
        .map(|h| h.source.record_id.clone())
        .collect();
    assert_eq!(grouped_top3, top3);
}

#[test]
fn old_sqlite_segments_stay_readonly_until_first_write_open_and_keep_revisions() {
    use koe_engine::domain::SegmentId;
    use koe_engine::product::SourceRef;
    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    seed_pair(&mut store);
    drop(store);
    let path = dir.0.join(WORKSPACE_DB_FILE);
    let has_revision = || {
        rusqlite::Connection::open(&path).unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('record_segments') WHERE name = 'segment_revision')",
            [], |row| row.get::<_, bool>(0),
        ).unwrap()
    };
    if has_revision() {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE record_segments DROP COLUMN segment_revision")
            .unwrap();
    }
    let readonly = ProductStore::open_readonly_fast(&dir.0).unwrap();
    assert_eq!(
        readonly
            .record("a")
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .revision,
        1
    );
    drop(readonly);
    assert!(!has_revision());
    let mut store = ProductStore::open(&dir.0).unwrap();
    let source = SourceRef {
        record_id: "a".into(),
        segment_id: SegmentId::new(1).unwrap(),
    };
    for text in ["edited twice", "alpha decision"] {
        store
            .transact_record("a", |w| w.edit_segment_text(&source, text))
            .unwrap();
    }
    let before = store
        .record("a")
        .unwrap()
        .aggregate
        .spine
        .first()
        .unwrap()
        .revision;
    assert_eq!(before, 3);
    drop(store);
    let store = ProductStore::open(&dir.0).unwrap();
    assert_eq!(
        store
            .record("a")
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .revision,
        before
    );
    let portable = codec::decode(&store.export_json().unwrap()).unwrap();
    assert_eq!(
        portable
            .record("a")
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .revision,
        before
    );
    assert!(has_revision());
}

#[test]
fn legacy_item_edits_survive_sqlite_upgrade_and_json_restore() {
    use koe_engine::domain::SegmentId;
    use koe_engine::product::ItemKind;
    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    seed_pair(&mut store);
    let source = SourceRef {
        record_id: "a".into(),
        segment_id: SegmentId::new(1).unwrap(),
    };
    let id = store
        .transact_record("a", |w| {
            w.propose_item(ItemKind::Task, "alpha", vec![source])
        })
        .unwrap();
    let published = store.state().items[&id].clone();
    drop(store);
    let path = dir.0.join(WORKSPACE_DB_FILE);
    let has_marker = || {
        rusqlite::Connection::open(&path).unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sourced_items') WHERE name = 'user_edited')",
            [], |row| row.get::<_, bool>(0),
        ).unwrap()
    };
    if has_marker() {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE sourced_items DROP COLUMN user_edited")
            .unwrap();
    }
    let readonly = ProductStore::open_readonly_fast(&dir.0).unwrap();
    assert_eq!(readonly.state().items[&id], published);
    drop(readonly);
    assert!(!has_marker());
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact_item(&id, |w| {
            w.edit_item(&id, "beta", None)?;
            w.edit_item(&id, "alpha", None)
        })
        .unwrap();
    drop(store);
    let store = ProductStore::open(&dir.0).unwrap();
    let mut restored = codec::decode(&store.export_json().unwrap()).unwrap();
    restored.withdraw_voice_note_proposals(&[published]);
    assert_eq!(restored.items()[&id].text, "alpha");
}

fn check_pre_upgrade_edits(legacy_json: bool) {
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::AnalysisStage;
    let dir = TempDir::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    seed_pair(&mut store);
    let (renamed, rescheduled, untouched) = store
        .transact_record("a", |w| {
            let old = parse_meeting_minutes_json(
                r#"{"schemaVersion":2,"title":"安排","overview":"核对任务","topics":[],
                    "actions":[{"text":"收集材料","sources":["S1"]},
                               {"text":"交报告","due":"周一","sources":["S1"]},
                               {"text":"整理归档","sources":["S1"]}]}"#,
                &w.record("a").unwrap().aggregate.spine,
            )
            .unwrap();
            let key = w.begin_analysis("a", AnalysisStage::Summarizing)?;
            w.complete_summary(&key, old)?;
            let id = |name| {
                w.items()
                    .values()
                    .find(|i| i.text == name)
                    .unwrap()
                    .id
                    .clone()
            };
            let ids = (id("收集材料"), id("交报告"), id("整理归档"));
            w.edit_item(&ids.0, "收集原始材料", None)?;
            w.edit_item(&ids.1, "交报告", Some("周三".into()))?;
            Ok(ids)
        })
        .unwrap();
    // The old app persisted the edited fields but had no ownership marker.
    if legacy_json {
        let mut legacy: serde_json::Value =
            serde_json::from_str(&store.export_json().unwrap()).unwrap();
        for item in legacy["items"].as_array_mut().unwrap() {
            item.as_object_mut().unwrap().remove("user_edited");
        }
        drop(store);
        fs::remove_file(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        fs::write(dir.0.join(PRODUCT_WORKSPACE_FILE), legacy.to_string()).unwrap();
    } else {
        drop(store);
        rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE))
            .unwrap()
            .execute_batch("ALTER TABLE sourced_items DROP COLUMN user_edited")
            .unwrap();
    }
    for remove in [false, true] {
        let mut store = ProductStore::open(&dir.0).unwrap();
        store
            .transact_record("a", |w| {
                let mut next = w.record("a").unwrap().published_minutes().unwrap().clone();
                if remove {
                    next.actions.clear();
                } else {
                    next.actions[0].claim = "收集原始材料".into();
                    next.actions[1].due = Some("周三".into());
                    next.actions[2].due = Some("周四".into());
                }
                let key = w.begin_analysis("a", AnalysisStage::Summarizing)?;
                w.stage_summary_review(&key, None, next.clone())?;
                w.resolve_summary_draft("a", key.attempt, key.input_revision, Some(&next))?;
                let key = w.begin_analysis("a", AnalysisStage::Summarizing)?;
                w.complete_summary(&key, next)
            })
            .unwrap();
        if !remove {
            assert_eq!(store.state().items[&untouched].due.as_deref(), Some("周四"));
        }
    }
    let store = ProductStore::open(&dir.0).unwrap();
    let items = store.state().items;
    assert!(!items.contains_key(&untouched));
    assert_eq!(
        items.get(&renamed).map(|i| i.text.as_str()),
        Some("收集原始材料")
    );
    assert_eq!(
        items.get(&rescheduled).and_then(|i| i.due.as_deref()),
        Some("周三")
    );
    assert_eq!(items.len(), 2);
}

#[test]
fn pre_upgrade_sqlite_edits_survive_matching_then_withdrawn_suggestions() {
    check_pre_upgrade_edits(false);
}

#[test]
fn pre_upgrade_json_edits_survive_matching_then_withdrawn_suggestions() {
    check_pre_upgrade_edits(true);
}
