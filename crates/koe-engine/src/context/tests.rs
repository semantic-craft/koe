use super::*;
use crate::domain::SegmentId;

#[test]
fn bm25_400k_corpus_ranking_and_ask_session() {
    let filler_templates = [
        "上午产品周会讨论了客户端界面布局与深色模式细节。",
        "下午和供应链核对了包装盒打样进度以及发货排期。",
        "傍晚散步记录了周末家庭聚餐菜单和超市采购备忘。",
        "周三技术评审分析了蓝牙重连间隔与固件校验流程。",
    ];
    let mut docs: Vec<String> = Vec::with_capacity(16_000);
    let mut total_chars = 0usize;
    let mut idx = 0usize;
    while total_chars < 400_000 || docs.len() < 16_000 {
        let base = filler_templates[idx % filler_templates.len()];
        let sentence = format!("{idx}:{base}");
        total_chars += sentence.chars().count();
        docs.push(sentence);
        idx += 1;
    }
    docs[3_210] = "张工在架构会上确认：心力豆离线检索必须在五毫秒内完成四十几万字的倒排查询，并采用中文双字切分。".to_string();
    docs[9_876] =
        "李姐承诺下周五之前把第三季度海外渠道的财务对账单和税务发票寄给财务部。".to_string();
    docs[14_200] =
        "我们在调试 rust bindings 和 opus encodings 的时候发现流式解码延迟很低。".to_string();

    let doc_refs: Vec<&str> = docs.iter().map(String::as_str).collect();
    let index = ContextSearchIndex::build(&doc_refs);
    assert!(index.total_chars() >= 400_000);
    assert_eq!(index.doc_count(), docs.len());

    let queries = [
        "心力豆离线检索的中文双字切分是谁确认的？",
        "第三季度海外渠道的财务对账单什么时候寄？",
        "rust binding and opus encoding latency",
        "蓝牙连接重连与固件升级",
        "什么怎么我们你们他们",
    ];

    for q in queries {
        let idf_indices: Vec<usize> = index
            .search(q, 30, ScoringMode::IdfSum)
            .into_iter()
            .map(|h| h.doc_index)
            .collect();
        let ranked = rank_texts(q, &doc_refs, 30);
        assert_eq!(ranked, idf_indices, "rank_texts must match ContextSearchIndex IdfSum for {q:?}");
    }

    assert!(index.search(queries[4], 10, ScoringMode::default()).is_empty());
    assert!(rank_texts(queries[4], &doc_refs, 10).is_empty());

    let hits_q1 = index.search(queries[0], 5, ScoringMode::default());
    assert_eq!(hits_q1[0].doc_index, 3_210);
    assert!(hits_q1[0].score > 0.0);
    let ranked_q1 = rank_texts(queries[0], &doc_refs, 5);
    assert_eq!(ranked_q1[0], 3_210);

    let hits_q2 = index.search(queries[1], 5, ScoringMode::default());
    assert_eq!(hits_q2[0].doc_index, 9_876);
    assert_eq!(rank_texts(queries[1], &doc_refs, 5)[0], 9_876);

    let hits_q3 = index.search(queries[2], 5, ScoringMode::default());
    assert_eq!(hits_q3[0].doc_index, 14_200);
    assert_eq!(rank_texts(queries[2], &doc_refs, 5)[0], 14_200);

    assert!(!index.search(queries[3], 5, ScoringMode::default()).is_empty());

    assert!(!is_delegation_request(
        "他说「帮我发邮件给客户」这句话是在哪段录音？"
    ));
    assert!(is_delegation_request("帮我发邮件给李总确认合同"));

    let mut session = AskSession::new("ask-1", 1_000);
    let corpus = vec![SourceLine {
        label: "S1".to_string(),
        title: "架构会".to_string(),
        text: docs[3_210].clone(),
        source: SourcePointer {
            recording_key: "file:1".to_string(),
            path: None,
            start_ms: 0,
            end_ms: Some(5_000),
            segment_id: SegmentId::new(1).unwrap(),
        },
        at_epoch_sec: Some(1_000),
    }];
    let scope = AskScope {
        with_text: 1,
        without_text: 1,
        processing: 1,
    };

    let notice_out =
        session.submit_question("把这个任务交给代理处理", false, 1_010, &corpus, scope);
    assert_eq!(notice_out, AskStepOutcome::NoticeReplyEmitted);
    assert!(session.messages.last().unwrap().notice);

    let ungrounded = session.submit_question(
        "量子计算机的制冷剂配方是什么？",
        false,
        1_020,
        &corpus,
        scope,
    );
    assert_eq!(ungrounded, AskStepOutcome::UngroundedShortCircuit);
    assert!(!session.messages.last().unwrap().grounded);

    let dispatch =
        session.submit_question("心力豆离线检索是谁确认的？", false, 1_030, &corpus, scope);
    assert!(matches!(dispatch, AskStepOutcome::DispatchLlm(_)));
    assert!(session.in_flight);

    let done = session.complete_answer("张工确认了心力豆离线检索方案 [S1]。".to_string());
    assert_eq!(done, AskStepOutcome::AnswerCompleted { cited_count: 1 });
    assert!(!session.in_flight);
}

#[test]
fn bm25_tf_length_normalization_stemming_and_tie_breaking() {
    let docs = [
        "opus streaming decoder latency tuning with long extra filler words padding document length",
        "opus opus opus streaming",
        "opus streaming",
        "unrelated hardware battery note",
    ];
    let mut index = ContextSearchIndex::build(&docs);

    let bm25_hits = index.search("opus", 10, ScoringMode::default());
    assert_eq!(
        bm25_hits.iter().map(|h| h.doc_index).collect::<Vec<_>>(),
        vec![1, 2, 0]
    );
    assert!(bm25_hits[0].score > bm25_hits[1].score);
    assert!(bm25_hits[1].score > bm25_hits[2].score);

    let idf_hits = index.search("opus", 10, ScoringMode::IdfSum);
    assert_eq!(
        idf_hits.iter().map(|h| h.doc_index).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(rank_texts("opus", &docs, 10), vec![0, 1, 2]);
    assert_eq!(rank_texts("opus", &docs, 2), vec![0, 1]);
    assert!(rank_texts("opus", &docs, 0).is_empty());
    assert!(rank_texts("opus", &[], 5).is_empty());

    let stemmed = index.query_indices("streams tuned", 5);
    assert_eq!(index.last_hit_count(), stemmed.len());
    assert!(stemmed.contains(&0));
    assert!(stemmed.contains(&1));
    assert!(stemmed.contains(&2));

    for empty_q in ["", "   ", "！？...", "a", "什么怎么我们你们他们"] {
        assert!(rank_texts(empty_q, &docs, 10).is_empty());
        assert!(index.search(empty_q, 10, ScoringMode::IdfSum).is_empty());
    }

    let case_docs = [
        "RUST binding only",
        "Rust BINDINGS repeated bindings bindings",
        "no match here",
    ];
    let case_index = ContextSearchIndex::build(&case_docs);
    for q in ["rust bindings", "RUST BINDING", "Bindings"] {
        let expected: Vec<usize> = case_index
            .search(q, 10, ScoringMode::IdfSum)
            .into_iter()
            .map(|h| h.doc_index)
            .collect();
        assert_eq!(rank_texts(q, &case_docs, 10), expected, "parity mismatch for {q:?}");
    }
    assert_eq!(rank_texts("bindings", &case_docs, 10), vec![1, 0]);
}

#[test]
fn incremental_index_matches_full_scores_and_deterministic_encoding() {
    use std::collections::BTreeMap;

    let mut index = WorkspaceSearchIndex::default();
    let mut corpus = BTreeMap::new();
    let mut random = 19u32;
    for _ in 0..72 {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let record_id = ["a", "b", "c", "d"][(random >> 15) as usize % 4];
        if random.is_multiple_of(4) {
            index.remove_record(record_id);
            corpus.remove(record_id);
        } else {
            let first = ["北京计划 running", "上海计划 RUNS alpha", "alpha alpha", ""]
                [(random >> 8) as usize % 4];
            let segments = [
                (SegmentId::new(3).unwrap(), "alpha"),
                (SegmentId::new(2).unwrap(), "计划 alpha"),
                (SegmentId::new(1).unwrap(), first),
            ];
            index.upsert_record(record_id, &segments);
            corpus.insert(record_id, segments.into_iter().rev().collect::<Vec<_>>());
        }

        let bytes = index.try_to_bytes(&[7; 32]).unwrap();
        index = WorkspaceSearchIndex::from_bytes(&bytes, &[7; 32]).unwrap();
        let mut rebuilt = WorkspaceSearchIndex::default();
        for (id, segments) in corpus.iter().rev() {
            rebuilt.upsert_record(id, segments);
        }
        assert_eq!(bytes, rebuilt.try_to_bytes(&[7; 32]).unwrap());

        for scope in [None, Some(record_id), Some("missing")] {
            let documents: Vec<_> = corpus
                .iter()
                .filter(|(id, _)| scope.is_none_or(|scope| **id == scope))
                .flat_map(|(&id, segments)| {
                    segments.iter().map(move |&(seg, text)| (id, seg, text))
                })
                .collect();
            let texts: Vec<_> = documents.iter().map(|&(_, _, text)| text).collect();
            let full = ContextSearchIndex::build(&texts);
            for query in ["计划 alpha", "RUNNING", "北京上海", "我们", "alpha", ""] {
                for mode in [
                    ScoringMode::IdfSum,
                    ScoringMode::default(),
                    ScoringMode::Bm25 { k1: 2.0, b: 0.4 },
                ] {
                    for limit in [0, 1, 100] {
                        let expected = full.search(query, limit, mode);
                        let actual = index.search_scoped(scope, query, limit, mode);
                        assert_eq!(actual.len(), expected.len());
                        for (actual, expected) in actual.iter().zip(expected) {
                            let (id, segment, _) = documents[expected.doc_index];
                            assert_eq!(
                                (actual.record_id.as_str(), actual.segment_id),
                                (id, segment)
                            );
                            assert!((actual.score - expected.score).abs() <= 1e-12);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn index_decoder_rejects_structurally_invalid_payload_with_valid_checksum() {
    use crate::hash::sha256;

    let index = WorkspaceSearchIndex::default();
    let valid = index.try_to_bytes(&[0; 32]).unwrap();
    let mut oversized_count = valid[..valid.len() - 32].to_vec();
    let last = oversized_count.len() - 4;
    oversized_count[last..].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut trailing = valid[..valid.len() - 32].to_vec();
    trailing.push(0);
    for mut data in [oversized_count, trailing] {
        data.extend_from_slice(&sha256(&data));
        assert!(WorkspaceSearchIndex::from_bytes(&data, &[0; 32]).is_err());
    }
    assert!(WorkspaceSearchIndex::from_bytes(&valid, &[1; 32]).is_err());
}

#[test]
fn encoder_rejects_record_count_above_decoder_limit() {
    let mut index = WorkspaceSearchIndex::default();
    let segment = SegmentId::new(1).unwrap();
    for id in 0..100_000 {
        index.upsert_record(&format!("{id:06}"), &[(segment, "!")]);
    }
    let bytes = index.try_to_bytes(&[0; 32]).unwrap();
    assert!(WorkspaceSearchIndex::from_bytes(&bytes, &[0; 32]).is_ok());
    index.upsert_record("100000", &[(segment, "!")]);
    assert!(index.try_to_bytes(&[0; 32]).is_none());
}

#[test]
fn decoded_cache_must_cover_the_live_corpus() {
    let first = SegmentId::new(1).unwrap();
    let second = SegmentId::new(2).unwrap();
    let corpus = [(first, "", "alpha"), (second, "", "second")];
    let digest = [3; 32];

    for (segments, matches) in [
        (&[][..], false),
        (&[(first, "alpha")][..], false),
        (&[(first, "alpha"), (second, "!")][..], false),
        (&[(first, "!!!!!"), (second, "!!!!!!")][..], false),
        (&[(first, "alpha"), (second, "!!!!!!")][..], false),
        (&[(first, "alpha"), (second, "second")][..], true),
    ] {
        let mut index = WorkspaceSearchIndex::default();
        index.upsert_record("a", segments);
        let bytes = index.try_to_bytes(&digest).unwrap();
        let decoded = WorkspaceSearchIndex::from_bytes(&bytes, &digest).unwrap();
        assert_eq!(
            decoded.matches_corpus(std::iter::once(("a", corpus.into_iter()))),
            matches,
            "{segments:?}"
        );
    }
}

#[test]
fn search_matches_mixed_boundaries_han_camelcase_and_plural_stems() {
    for (query, text, distractor) in [
        ("A股", "今天复盘A股行情", "海外B股行情"),
        ("B站", "发到b站", "到A站集合"),
        ("C端", "讨论C端工具", "内部B端工具"),
        ("B端", "讨论B端工具", "内部C端工具"),
        ("U盘", "借来U盘", "硬盘已满"),
        ("X光", "申请X光", "讨论光学"),
        ("税", "讨论所得税方案", "报销方案"),
        ("payload", "decodePayload", "decoding"),
        ("server", "HTTPServer", "HTTPClient"),
        ("decodePayload", "decodePayload", "unrelated"),
        ("query", "queries", "question"),
    ] {
        let index = ContextSearchIndex::build(&[distractor, text]);
        let hits = index.search(query, 2, ScoringMode::default());
        assert_eq!(
            hits.iter().map(|hit| hit.doc_index).collect::<Vec<_>>(),
            [1],
            "{query}"
        );
    }
}

#[test]
fn citation_groups_extract_and_relabel_only_valid_brackets() {
    let lines: Vec<_> = (1..=3)
        .map(|n| SourceLine {
            label: format!("S{n}"),
            title: "记录".into(),
            text: "原话".into(),
            source: SourcePointer {
                recording_key: "file:1".into(),
                path: None,
                start_ms: n as u64,
                end_ms: None,
                segment_id: SegmentId::new(n).unwrap(),
            },
            at_epoch_sec: None,
        })
        .collect();
    let mut retained = vec![lines[1].clone()];
    retained[0].label = "S9".into();
    for group in ["[S1, S2]", "[S1,S2]", "[S1、S2]", "[S1; S2]"] {
        let answer = format!("得到 {group} [Note] [S1, note] [S3]");
        assert_eq!(cited_labels(&answer), ["S1", "S2", "S3"]);
        assert_eq!(
            relabel_citations(&answer, &lines, &retained),
            "得到 [S9] [Note] [S1, note] "
        );
        let mut reordered = vec![lines[1].clone(), lines[0].clone()];
        reordered[0].label = "S7".into();
        reordered[1].label = "S8".into();
        assert_eq!(relabel_citations(group, &lines, &reordered), "[S8, S7]");
    }
}

#[test]
fn high_hit_workspace_bm25_matches_sparse_reference_bit_for_bit() {
    use std::collections::BTreeMap;

    let mut corpus = BTreeMap::new();
    for (id, first, stride, title) in [
        ("a", 7, 1, "alpha 预算会议"),
        ("b", 1, 2, "alpha budget 预算计划"),
    ] {
        let segments: Vec<_> = (0..256)
            .map(|n| {
                let text = match (id, n) {
                    ("b", 255) => "alpha budget 预算会议计划",
                    (_, 0) => "alpha alpha budget 预算会议计划 boundary",
                    (_, 1) => "alpha alpha budget 预算会议计划 boundary",
                    _ => "alpha budget 预算会议计划 boundary",
                };
                let ordinal = if id == "b" && n == 255 {
                    u32::MAX
                } else {
                    first + stride * n
                };
                (SegmentId::new(ordinal).unwrap(), text)
            })
            .collect();
        corpus.insert(id, (title, segments));
    }
    corpus.insert(
        "title-only",
        (
            "alpha budget 预算计划 boundary",
            vec![
                (SegmentId::new(9).unwrap(), "other"),
                (SegmentId::new(u32::MAX).unwrap(), "different"),
            ],
        ),
    );

    let mut index = WorkspaceSearchIndex::default();
    index.upsert_titled_record("deleted", "alpha", &[(SegmentId::new(1).unwrap(), "alpha")]);
    index.remove_record("deleted");
    index.upsert_record("b", &[(SegmentId::new(1).unwrap(), "obsolete")]);
    for (&id, (title, segments)) in &corpus {
        index.upsert_titled_record(id, title, segments);
    }

    // Independent sparse reference: flatten the sorted corpus, search body and
    // title separately, then boost only each title's best body hit (or first ID).
    for scope in [None, Some("a"), Some("b"), Some("title-only")] {
        let records: Vec<_> = corpus
            .iter()
            .filter(|(id, _)| scope.is_none_or(|scope| **id == scope))
            .collect();
        let documents: Vec<_> = records
            .iter()
            .flat_map(|(&id, (_, segments))| {
                segments.iter().map(move |&(seg, text)| (id, seg, text))
            })
            .collect();
        let body =
            ContextSearchIndex::build(&documents.iter().map(|&(_, _, t)| t).collect::<Vec<_>>());
        let titles =
            ContextSearchIndex::build(&records.iter().map(|(_, (t, _))| *t).collect::<Vec<_>>());
        // "boundary" hits exactly 511 body segments; "alpha" hits 512.
        for query in [
            "boundary",
            "alpha",
            "budget",
            "budget alpha",
            "预算会议计划",
            "alpha 预算计划",
            "obsolete",
        ] {
            for mode in [
                ScoringMode::default(),
                ScoringMode::IdfSum,
                ScoringMode::Bm25 { k1: 2.0, b: 0.4 },
            ] {
                let mut scores = BTreeMap::new();
                for hit in body.search(query, usize::MAX, mode) {
                    let (id, segment, _) = documents[hit.doc_index];
                    scores.insert((id, segment), hit.score);
                }
                for hit in titles.search(query, usize::MAX, mode) {
                    let (&id, (_, segments)) = records[hit.doc_index];
                    let mut best = (segments[0].0, 0.0);
                    for (&(record_id, seg), &score) in &scores {
                        if record_id == id && score > best.1 {
                            best = (seg, score);
                        }
                    }
                    *scores.entry((id, best.0)).or_default() += hit.score;
                }
                let mut expected: Vec<_> = scores.into_iter().collect();
                expected.sort_by(|(a_key, a_score), (b_key, b_score)| {
                    b_score
                        .partial_cmp(a_score)
                        .unwrap()
                        .then_with(|| a_key.cmp(b_key))
                });
                for limit in [0, 1, 10, 256, 511, 512, 513, usize::MAX] {
                    let actual: Vec<_> = index
                        .search_scoped(scope, query, limit, mode)
                        .into_iter()
                        .map(|h| ((h.record_id, h.segment_id), h.score.to_bits()))
                        .collect();
                    let want: Vec<_> = expected
                        .iter()
                        .take(limit)
                        .map(|&((id, segment), score)| ((id.to_owned(), segment), score.to_bits()))
                        .collect();
                    assert_eq!(actual, want, "{scope:?} {query} {mode:?} limit={limit}");
                }
            }
        }
    }
}

#[test]
fn append_transcript_suffix_matches_rebuild_and_rejects_invalid_suffix_atomically() {
    use crate::domain::UtteranceSpine;

    let mut spine = UtteranceSpine::default();
    for (text, speaker) in [
        ("zebra 预算", Some("Alice")),
        ("Running running 计划", None),
        ("alpha 预算会议", Some("张工")),
        ("zebra alpha alpha", Some("Bob")),
        ("!", None),
        ("queries 新项目", Some("")),
    ] {
        let id = spine
            .append_segment(text, 0, 100, "auto", "manual")
            .unwrap();
        spine.set_speaker(id, speaker.map(str::to_owned));
    }
    let mut segments: Vec<_> = spine.iter().cloned().collect();
    segments[5].speaker = Some(String::new());
    for (segment, ordinal) in segments.iter_mut().zip([2, 3, 5, 6, 9, u32::MAX]) {
        segment.id = SegmentId::new(ordinal).unwrap();
    }

    let digest = [19; 32];
    let mut incremental = WorkspaceSearchIndex::default();
    incremental.upsert_record("other", &[(SegmentId::new(1).unwrap(), "alpha Alice 预算")]);
    incremental.upsert_transcript("live", "alpha 预算主题", &segments[..2]);
    incremental.upsert_transcript("empty", "alpha", &[]);
    let before = incremental.try_to_bytes(&digest).unwrap();
    let before_hits = incremental.search_scoped(None, "alpha 预算", 20, ScoringMode::default());

    for (id, suffix) in [
        ("missing", &segments[2..3]),
        ("empty", &segments[2..3]),
        ("live", &segments[2..2]),
        ("live", &segments[..1]),
        ("live", &segments[1..3]),
        ("live", &[segments[2].clone(), segments[2].clone()][..]),
        ("live", &[segments[3].clone(), segments[2].clone()][..]),
    ] {
        assert!(!incremental.append_transcript_suffix(id, suffix));
        assert_eq!(incremental.try_to_bytes(&digest).unwrap(), before);
        assert_eq!(
            incremental.search_scoped(None, "alpha 预算", 20, ScoringMode::default()),
            before_hits
        );
    }

    for (start, end) in [(2, 4), (4, 6)] {
        assert!(incremental.append_transcript_suffix("live", &segments[start..end]));
        let mut rebuilt = WorkspaceSearchIndex::default();
        rebuilt.upsert_record("other", &[(SegmentId::new(1).unwrap(), "alpha Alice 预算")]);
        rebuilt.upsert_transcript("live", "alpha 预算主题", &segments[..end]);
        assert_eq!(
            incremental.try_to_bytes(&digest).unwrap(),
            rebuilt.try_to_bytes(&digest).unwrap()
        );
        for scope in [None, Some("live"), Some("other")] {
            for query in [
                "alpha 预算",
                "Alice",
                "张工",
                "Bob",
                "run",
                "query",
                "主题",
                "项目",
                "zebra",
            ] {
                for limit in [0, 1, 20] {
                    let bits = |index: &WorkspaceSearchIndex| {
                        index
                            .search_scoped(scope, query, limit, ScoringMode::default())
                            .into_iter()
                            .map(|hit| (hit.record_id, hit.segment_id, hit.score.to_bits()))
                            .collect::<Vec<_>>()
                    };
                    assert_eq!(bits(&incremental), bits(&rebuilt), "{scope:?} {query}");
                }
            }
        }
    }

    let full = incremental.try_to_bytes(&digest).unwrap();
    assert!(!incremental.append_transcript_suffix("live", &segments[5..]));
    assert_eq!(incremental.try_to_bytes(&digest).unwrap(), full);
    incremental.remove_record("live");
    let mut rebuilt = WorkspaceSearchIndex::default();
    rebuilt.upsert_record("other", &[(SegmentId::new(1).unwrap(), "alpha Alice 预算")]);
    assert_eq!(
        incremental.try_to_bytes(&digest),
        rebuilt.try_to_bytes(&digest)
    );
}

#[test]
fn sync_transcript_ignores_empty_spines() {
    let mut index = WorkspaceSearchIndex::default();
    let empty = crate::UtteranceSpine::default();
    assert!(!index.sync_transcript("rec-1", None, Some(("Empty", &empty))));
    assert!(!index.sync_transcript("rec-1", Some(("Empty", &empty)), None));
    assert!(!index.sync_transcript("rec-1", Some(("Old", &empty)), Some(("New", &empty))));
    assert!(index
        .search_scoped(None, "Empty", 10, ScoringMode::default())
        .is_empty());
}

#[test]
fn workspace_index_and_ask_session_enforce_structured_filters_and_title_speaker_bounds() {
    let mut index = WorkspaceSearchIndex::default();
    let mut s1 = crate::UtteranceSpine::new("rec-old");
    let id1 = s1
        .append_segment("季度预算评审通过", 0, 1_000, "zh", "qwen")
        .unwrap();
    s1.set_speaker(id1, Some("Alice".into()));
    let id2 = s1
        .append_segment("补充说明时间表", 1_000, 2_000, "zh", "qwen")
        .unwrap();
    s1.set_speaker(id2, Some("Bob".into()));
    index.upsert_spine_with_metadata("rec-old", "架构评审", &s1, 1_700_000_000, "meeting");

    let mut s2 = crate::UtteranceSpine::new("rec-new");
    let n1 = s2
        .append_segment("季度预算追加讨论", 0, 1_000, "zh", "qwen")
        .unwrap();
    s2.set_speaker(n1, Some("Alice".into()));
    index.upsert_spine_with_metadata("rec-new", "日常随记", &s2, 1_710_000_000, "quick_note");

    let mode_filter = SearchFilter {
        mode: Some("meeting".into()),
        ..SearchFilter::default()
    };
    let mode_hits = index.search_scoped_filtered(None, "季度预算", &mode_filter, 10, ScoringMode::default());
    assert_eq!(mode_hits.len(), 1);
    assert_eq!(mode_hits[0].record_id, "rec-old");

    let date_filter = SearchFilter {
        date_from: Some(1_705_000_000),
        date_to: Some(1_715_000_000),
        ..SearchFilter::default()
    };
    let date_hits = index.search_scoped_filtered(None, "季度预算", &date_filter, 10, ScoringMode::default());
    assert_eq!(date_hits.len(), 1);
    assert_eq!(date_hits[0].record_id, "rec-new");

    let title_bob = SearchFilter {
        speaker: Some("bob".into()),
        ..SearchFilter::default()
    };
    let bob_hits = index.search_scoped_filtered(None, "架构评审", &title_bob, 10, ScoringMode::default());
    assert_eq!(bob_hits.len(), 1);
    assert_eq!(bob_hits[0].record_id, "rec-old");
    assert_eq!(bob_hits[0].segment_id, id2);

    let title_carol = SearchFilter {
        speaker: Some("Carol".into()),
        ..SearchFilter::default()
    };
    assert!(index
        .search_scoped_filtered(None, "架构评审", &title_carol, 10, ScoringMode::default())
        .is_empty());

    let inverted = SearchFilter {
        date_from: Some(1_720_000_000),
        date_to: Some(1_700_000_000),
        ..SearchFilter::default()
    };
    assert!(index
        .search_scoped_filtered(None, "季度预算", &inverted, 10, ScoringMode::default())
        .is_empty());

    let corpus = vec![
        SourceLine {
            label: "S1".into(),
            title: "架构评审".into(),
            text: "Alice：季度预算评审通过".into(),
            source: SourcePointer {
                recording_key: "rec-old".into(),
                path: None,
                start_ms: 0,
                end_ms: Some(1_000),
                segment_id: id1,
            },
            at_epoch_sec: Some(1_700_000_000),
        },
        SourceLine {
            label: "S2".into(),
            title: "架构评审".into(),
            text: "Bob：季度预算延后评估".into(),
            source: SourcePointer {
                recording_key: "rec-old".into(),
                path: None,
                start_ms: 1_000,
                end_ms: Some(2_000),
                segment_id: id2,
            },
            at_epoch_sec: Some(1_700_000_001),
        },
    ];
    let scope = AskScope {
        with_text: 1,
        without_text: 0,
        processing: 0,
    };
    let mut session = AskSession::new("ask-filtered", 1_720_000_000);
    let out = session.submit_question_filtered(
        "季度预算怎么决定？",
        &SearchFilter {
            date_from: Some(1_699_000_000),
            date_to: Some(1_701_000_000),
            speaker: Some("Bob".into()),
            mode: None,
        },
        false,
        1_720_000_001,
        &corpus,
        scope,
    );
    match out {
        AskStepOutcome::DispatchLlm(plan) => {
            assert_eq!(plan.candidate_sources.len(), 1);
            assert!(plan.candidate_sources[0].text.contains("Bob：季度预算延后评估"));
            assert!(!plan.source_text.contains("Alice"));
        }
        other => panic!("expected DispatchLlm, got {other:?}"),
    }
}
