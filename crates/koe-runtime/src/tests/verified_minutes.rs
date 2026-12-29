use super::common::{Sandbox, NOW};
use crate::KoeRuntime;
use koe_engine::{
    domain::SegmentId,
    minutes::parse_meeting_minutes_json,
    product::{
        AnalysisStage, ProductWorkspace, RecordMode, RecordOrigin, ReviewDecision, SourceRef,
    },
};
use serde_json::json;

fn reference(record: &str, n: u32) -> SourceRef {
    SourceRef {
        record_id: record.into(),
        segment_id: SegmentId::new(n).unwrap(),
    }
}

fn meeting(w: &mut ProductWorkspace, id: &str, lines: &[(&str, &str)]) {
    w.insert_record(
        id.into(),
        id.into(),
        RecordOrigin::ImportedAudio,
        0,
        NOW,
        9_000_000,
    )
    .unwrap();
    w.set_record_mode(id, RecordMode::Meeting).unwrap();
    for (i, &(speaker, text)) in lines.iter().enumerate() {
        let start = i as u64 * 8_100_000 / (lines.len() - 1) as u64;
        let segment_id = w
            .append_transcript(id, text, start, start + 2_000, "synthetic")
            .unwrap();
        w.set_segment_speaker(
            &SourceRef {
                record_id: id.into(),
                segment_id,
            },
            Some(speaker),
        )
        .unwrap();
    }
}

#[test]
fn overview_and_detail_follow_each_sentence_after_reopen() {
    let dir = Sandbox::new("overview");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        for id in ["first", "second"] {
            meeting(w,id,&[("甲","不采纳该假设。"),("乙","先讨论例外。"),("丙","暂缓表决。")]);
            let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
            let raw = json!({"schemaVersion":2,"title":"表决","overview":"暂缓表决。不采纳该假设。通过预算。",
                "topics":[{"text":"假设","summary":"不采纳该假设","sources":["S1"]}],
                "decisions":[{"text":"暂缓表决","sources":["S3"]}]});
            let minutes = parse_meeting_minutes_json(&raw.to_string(), &w.record(id).unwrap().aggregate.spine).unwrap();
            w.complete_summary(&key,minutes)?;
        }
        Ok(())
    }).unwrap();
    drop(rt);
    let rt = KoeRuntime::open(&dir.0).unwrap();
    for id in ["second", "first"] {
        let detail = rt.record_detail_json(id).unwrap();
        let sections = &detail["summary"];
        for (index, sid, speaker, quote, ms) in [
            (0usize, "S3", "丙", "暂缓表决。", 8_100_000),
            (1, "S1", "甲", "不采纳该假设。", 0),
        ] {
            let source = &sections[index]["sources"][0];
            assert_eq!(source["recordId"], id, "{sections}");
            assert_eq!(source["segmentId"], sid);
            assert_eq!(source["startMs"], ms);
            assert_eq!(source["speaker"], speaker);
            assert_eq!(source["quote"], quote);
            assert_eq!(
                detail["structuredMinutes"]["overviewPoints"][index]["citations"],
                json!([sid])
            );
        }
        assert_eq!(sections[2]["sources"], json!([]));
        assert!(sections[2]["text"].as_str().unwrap().contains("待核"));
    }
}

// Pre-labelled model candidates, independent of the expected answers.
// Each tuple is (predicate, proposed assignee, due, citation ordinals, still valid).
type Label<'a> = (&'a str, &'a str, &'a str, &'a [u32], bool);
type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a [Label<'a>]);
const CASES: &[Case] = &[
    (
        "law",
        &[
            ("甲", "我负责核对法条。"),
            ("乙", "我建议补写案例。"),
            ("丙", "甲说他会联系法院。"),
            ("乙", "我会周五提交意见。"),
            ("甲", "我来整理卷宗。"),
            ("丙", "我负责复核译文。"),
            ("甲", "请补充注释。"),
            ("乙", "同意，我来做。"),
            ("丙", "我承诺发送清单。"),
            ("乙", "我先检查引文。"),
            ("甲", "我撤回整理卷宗的承诺。"),
            ("乙", "提交意见改到下周。"),
            ("乙", "我下周提交意见。"),
        ],
        &[
            ("核对法条", "甲", "", &[1], true),
            ("补写案例", "乙", "", &[2], false),
            ("联系法院", "甲", "", &[3], false),
            ("提交意见", "乙", "周五", &[4], false),
            ("整理卷宗", "甲", "", &[5], false),
            ("复核译文", "丙", "", &[6], true),
            ("补充注释", "乙", "", &[8, 7], true),
            ("发送清单", "丙", "", &[9], true),
            ("检查引文", "乙", "", &[10], true),
            ("提交意见", "乙", "下周", &[13], true),
        ],
    ),
    (
        "paper",
        &[
            ("林", "我来收集判例。"),
            ("陈", "我负责撰写摘要。"),
            ("周", "我会校对脚注。"),
            ("林", "我会周二交稿。"),
            ("陈", "能否修改标题？"),
            ("周", "我来准备讲义。"),
            ("陈", "我明天上传附件。"),
            ("周", "我负责修订图表。"),
            ("林", "我来核实数据。"),
            ("林", "收集判例转交给周。"),
            ("周", "我接手收集判例。"),
            ("陈", "我反对准备讲义。"),
        ],
        &[
            ("收集判例", "林", "", &[1], false),
            ("撰写摘要", "陈", "", &[2], true),
            ("校对脚注", "林", "", &[3], false),
            ("交稿", "林", "周三", &[4], false),
            ("修改标题", "陈", "", &[5], false),
            ("准备讲义", "周", "", &[6], false),
            ("上传附件", "陈", "明天", &[7], true),
            ("修订图表", "周", "", &[8], true),
            ("核实数据", "林", "", &[9], true),
            ("收集判例", "周", "", &[11], true),
        ],
    ),
    (
        "review",
        &[
            ("A", "我负责比对版本。"),
            ("B", "我来访谈作者。"),
            ("C", "我会草拟邮件。"),
            ("A", "我明天整理笔记。"),
            ("B", "我来审查合同。"),
            ("C", "我建议询问编辑。"),
            ("A", "同意。"),
            ("B", "我负责下载附件。"),
            ("C", "我会翻译结论。"),
            ("A", "我来打印材料。"),
            ("B", "访谈作者取消。"),
            ("C", "草拟邮件先不做了。"),
        ],
        &[
            ("比对版本", "A", "", &[1], true),
            ("访谈作者", "B", "", &[2], false),
            ("草拟邮件", "C", "", &[3], false),
            ("整理笔记", "A", "明天", &[4], true),
            ("审查合同", "B", "", &[5], true),
            ("询问编辑", "A", "", &[6, 7], false),
            ("下载附件", "B", "", &[8], true),
            ("翻译结论", "C", "", &[9], true),
            ("打印材料", "A", "", &[10], true),
            ("支付费用", "C", "", &[9], false),
        ],
    ),
];

#[test]
fn prelabelled_long_meetings() {
    let mut w = ProductWorkspace::new();
    let mut expected = 0;
    let mut recalled = 0;
    let mut wrong = vec![];
    for &(id, lines, labels) in CASES {
        meeting(&mut w, id, lines);
        let actions = labels
            .iter()
            .map(|&(text, owner, date, ids, _)| {
                json!({
                    "text":text,"owner":owner,"due":(!date.is_empty()).then_some(date),
                    "sources":ids.iter().map(|i|format!("S{i}")).collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        let key = w.begin_analysis(id, AnalysisStage::Summarizing).unwrap();
        let raw = json!({"schemaVersion":2,"title":"复核","overview":"复核","topics":[],"actions":actions});
        let minutes =
            parse_meeting_minutes_json(&raw.to_string(), &w.record(id).unwrap().aggregate.spine)
                .unwrap();
        w.complete_summary(&key, minutes).unwrap();
        for &(text, owner, date, ids, valid) in labels {
            expected += usize::from(valid);
            let item = w
                .items()
                .values()
                .find(|item| item.sources.contains(&reference(id, ids[0])) && item.text == text);
            if item.is_some() != valid {
                wrong.push((id, text, ids, valid));
            }
            if let Some(item) = item {
                recalled += usize::from(valid);
                assert_eq!(item.due.as_deref().unwrap_or(""), date);
                assert_eq!(item.sources.len(), ids.len());
                for &n in ids {
                    let source = reference(id, n);
                    assert!(item.sources.contains(&source));
                    let e = w.resolve_source(&source).unwrap();
                    assert_eq!(e.quote, lines[n as usize - 1].1);
                    assert_eq!(
                        e.start_ms,
                        (n as u64 - 1) * 8_100_000 / (lines.len() - 1) as u64
                    );
                }
                let point = w
                    .record(id)
                    .unwrap()
                    .aggregate
                    .minutes
                    .as_ref()
                    .unwrap()
                    .actions
                    .iter()
                    .find(|a| {
                        a.claim == text && a.citations.contains(&reference(id, ids[0]).segment_id)
                    })
                    .unwrap();
                assert_eq!(point.owner.as_deref(), Some(owner));
                if valid {
                    assert_eq!(lines[*ids.iter().max().unwrap() as usize - 1].0, owner);
                }
            }
        }
    }
    eprintln!(
        "recalled {recalled}/{expected}, tasks {}, errors {wrong:?}",
        w.items().len()
    );
    assert!(wrong.is_empty());
    assert_eq!(w.items().len(), expected);
}

#[test]
fn meeting_revision_retires_only_untouched_proposals() {
    let mut w = ProductWorkspace::new();
    meeting(
        &mut w,
        "r",
        &[
            ("甲", "我来联系作者。"),
            ("乙", "我会准备材料。"),
            ("丙", "我来发送邮件。"),
        ],
    );
    let raw = json!({"title":"安排","overview":"安排","topics":[],"actions":[
        {"text":"联系作者","sources":["S1"]},{"text":"准备材料","sources":["S2"]},{"text":"发送邮件","sources":["S3"]}]});
    let key = w.begin_analysis("r", AnalysisStage::Summarizing).unwrap();
    let minutes =
        parse_meeting_minutes_json(&raw.to_string(), &w.record("r").unwrap().aggregate.spine)
            .unwrap();
    w.complete_summary(&key, minutes).unwrap();
    let mut saved = vec![];
    for item in w.items().clone().values() {
        match item.text.as_str() {
            "准备材料" => w.edit_item(&item.id, "自行调整", None).unwrap(),
            "发送邮件" => w.review_item(&item.id, ReviewDecision::Accept).unwrap(),
            _ => continue,
        }
        saved.push(w.items()[&item.id].clone());
    }
    w.edit_segment_text(&reference("r", 1), "我不联系作者。")
        .unwrap();
    w.rename_speaker("r", "乙", "发言人 2").unwrap();
    assert_eq!(w.items().len(), 2);
    for item in saved {
        assert_eq!(w.items()[&item.id], item);
    }
}

#[test]
fn revision_provenance_and_change_links() {
    let dir = Sandbox::new("revision-proof");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        meeting(
            w,
            "discussion",
            &[
                ("甲", "王力谈合理使拥。"),
                ("乙", "我负责核对判决。"),
                ("丙", "无关内容。"),
                ("乙", "核对判决改由丙。"),
            ],
        );
        w.edit_segment_text(&reference("discussion", 1), "王立谈合理使用。")?;
        w.rename_speaker("discussion", "甲", "说话人 1")?;
        let key = w.begin_analysis("discussion", AnalysisStage::Summarizing)?;
        let raw = json!({"schemaVersion":2,"title":"讨论","overview":"王立谈合理使用。",
            "topics":[{"text":"著作权","summary":"讨论合理使用","sources":["S1"],
            "points":[{"text":"合理使用的条件","speaker":"王立","sources":["S1"]}]}],
            "actions":[{"text":"核对判决","owner":"乙","sources":["S2"]}]});
        let note = parse_meeting_minutes_json(
            &raw.to_string(),
            &w.record("discussion").unwrap().aggregate.spine,
        )
        .unwrap();
        w.complete_summary(&key, note)?;
        Ok(())
    })
    .unwrap();
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let detail = rt.record_detail_json("discussion").unwrap();
    let source = &detail["summary"][0]["sources"][0];
    assert_eq!(source["originalText"], "王力谈合理使拥。");
    assert_eq!(source["speaker"], "说话人 1");
    assert_eq!(source["quote"], "王立谈合理使用。");
    assert_eq!(detail["segments"][0]["revision"], source["revision"]);
    assert_eq!(
        detail["structuredMinutes"]["questions"][0]["citations"],
        json!(["S2", "S4"])
    );
    let opened: serde_json::Value = serde_json::from_str(&rt.dispatch_json(
        &json!({"type":"open_source","recordId":"discussion","segmentId":"S4"}).to_string(),
        NOW,
    ))
    .unwrap();
    assert_eq!(opened["focusSegmentId"], "S4");
    assert_eq!(opened["playback"]["positionMs"], 8_100_000);
    assert_eq!(opened["detail"]["segments"][3]["startMs"], 8_100_000);
}

#[test]
fn split_responses_and_replacement_drafts() {
    let mut w = ProductWorkspace::new();
    meeting(
        &mut w,
        "panel",
        &[
            ("甲", "周四前我会上传校样。"),
            ("乙", "由我负责"),
            ("乙", "核验出处。"),
            ("丙", "我建议整理问卷。"),
            ("甲", "好，我来。"),
            ("丙", "我来审核版权。"),
            ("乙", "我会复核补充材料。"),
            ("甲", "我负责更新目录。"),
            ("丙", "我会和乙说让他改标题。"),
            ("乙", "我会提交声明吗？"),
            ("甲", "我会周五发送通知。"),
            ("甲", "改到下周一。"),
            ("丙", "我来补充说明。"),
            ("丙", "不用了，我撤回。"),
            ("乙", "我来核实裁判日期。"),
            ("甲", "裁判日期有异议，先停。"),
        ],
    );
    let raw = json!({"schemaVersion":2,"title":"复核","overview":"由我负责核验出处。",
    "topics":[{"text":"出处","summary":"由我负责核验出处","sources":["S3","S2"]}],
    "actions":[
      {"text":"上传校样","due":"周四前","sources":["S1"]},
      {"text":"核验出处","sources":["S2","S3"]},
      {"text":"整理问卷","sources":["S4","S5"]},
      {"text":"审核版权","sources":["S6"]},
      {"text":"复核补充材料","sources":["S7"]},
      {"text":"更新目录","sources":["S8"]},
      {"text":"改标题","sources":["S9"]},
      {"text":"提交声明","sources":["S10"]},
      {"text":"发送通知","due":"周五","sources":["S11"]},
      {"text":"补充说明","sources":["S13"]},
      {"text":"核实裁判日期","sources":["S15"]}
    ]});
    let key = w
        .begin_analysis("panel", AnalysisStage::Summarizing)
        .unwrap();
    let draft = parse_meeting_minutes_json(
        &raw.to_string(),
        &w.record("panel").unwrap().aggregate.spine,
    )
    .unwrap();
    w.complete_summary(&key, draft.clone()).unwrap();
    w.complete_summary(&key, draft).unwrap();
    let note = w
        .record("panel")
        .unwrap()
        .aggregate
        .minutes
        .as_ref()
        .unwrap();
    let actual = note
        .actions
        .iter()
        .map(|a| {
            (
                a.claim.as_str(),
                a.owner.as_deref(),
                a.due.as_deref(),
                a.citations.iter().map(|s| s.ordinal()).collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            ("上传校样", Some("甲"), Some("周四前"), vec![1]),
            ("核验出处", Some("乙"), None, vec![2, 3]),
            ("整理问卷", Some("甲"), None, vec![4, 5]),
            ("审核版权", Some("丙"), None, vec![6]),
            ("复核补充材料", Some("乙"), None, vec![7]),
            ("更新目录", Some("甲"), None, vec![8]),
        ]
    );
    assert_eq!(w.items().len(), 6);
    for item in w.items().values() {
        for s in &item.sources {
            let e = w.resolve_source(s).unwrap();
            assert_eq!(e.start_ms, 540_000 * (s.segment_id.ordinal() as u64 - 1));
            assert_eq!(
                e.quote,
                w.record("panel")
                    .unwrap()
                    .aggregate
                    .spine
                    .get(s.segment_id)
                    .unwrap()
                    .text
            );
        }
    }
    let key = w
        .begin_analysis("panel", AnalysisStage::Summarizing)
        .unwrap();
    let replacement = parse_meeting_minutes_json(
        r#"{"title":"待核","overview":"待核","topics":[],"actions":[]}"#,
        &w.record("panel").unwrap().aggregate.spine,
    )
    .unwrap();
    w.complete_summary(&key, replacement).unwrap();
    assert!(w.items().is_empty());
}

#[test]
fn non_meeting_modes_omit_overview_points_and_english_meeting_verifies_commitments() {
    let dir = Sandbox::new("mode-scoped-overview-and-en-meeting");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        w.insert_record(
            "short-note".into(),
            "购物".into(),
            RecordOrigin::Microphone,
            0,
            NOW,
            3_000,
        )?;
        w.set_record_mode("short-note", RecordMode::QuickNote)?;
        w.append_transcript("short-note", "订书。", 0, 2_000, "synthetic")?;
        let key = w.begin_analysis("short-note", AnalysisStage::Summarizing)?;
        let note_minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"购物","overview":"订书","topics":[],"decisions":[],"actions":[{"text":"联系书店","owner":"我","due":"明天","sources":["S1"]}],"questions":[]}"#,
            &w.record("short-note").unwrap().aggregate.spine,
        )
        .unwrap();
        w.complete_summary(&key, note_minutes)?;

        w.insert_record(
            "day-slice".into(),
            "全天".into(),
            RecordOrigin::Bean,
            1,
            NOW,
            60_000,
        )?;
        w.set_record_mode("day-slice", RecordMode::AllDay)?;
        w.append_transcript("day-slice", "上午完成接口联调。", 0, 5_000, "synthetic")?;
        let day_key = w.begin_analysis("day-slice", AnalysisStage::Summarizing)?;
        let day_minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"全天记录","overview":"归纳上午联调进展","topics":[{"text":"联调","summary":"上午完成接口联调","sources":["S1"]}],"decisions":[],"actions":[],"questions":[]}"#,
            &w.record("day-slice").unwrap().aggregate.spine,
        )
        .unwrap();
        w.complete_summary(&day_key, day_minutes)?;

        meeting(
            w,
            "en-meeting",
            &[
                ("Bob", "We approved the release schedule."),
                ("Alice", "I will send the prototype to Mina tomorrow."),
                ("Bob", "Send the prototype to Mina will not be delayed."),
            ],
        );
        let en_key = w.begin_analysis("en-meeting", AnalysisStage::Summarizing)?;
        let en_minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"Release Sync","overview":"We approved the release schedule. I will send the prototype to Mina tomorrow.","topics":[{"text":"Schedule","summary":"We approved the release schedule.","sources":["S1"]}],"decisions":[{"text":"We approved the release schedule","sources":["S1"]}],"actions":[{"text":"Send the prototype to Mina","owner":"Alice","due":"tomorrow","sources":["S2"]}],"questions":[]}"#,
            &w.record("en-meeting").unwrap().aggregate.spine,
        )
        .unwrap();
        w.complete_summary(&en_key, en_minutes)?;
        Ok(())
    })
    .unwrap();

    for (id, expected_overview) in [("short-note", "订书"), ("day-slice", "归纳上午联调进展")]
    {
        let detail = rt.record_detail_json(id).unwrap();
        assert_eq!(detail["structuredMinutes"]["overviewPoints"], json!([]));
        assert_eq!(detail["summary"][0]["title"], "摘要");
        assert_eq!(detail["summary"][0]["text"], expected_overview);
        assert!(!detail["summary"][0]["text"]
            .as_str()
            .unwrap()
            .contains("待核"));
    }
    let short_detail = rt.record_detail_json("short-note").unwrap();
    assert_eq!(
        short_detail["structuredMinutes"]["actions"][0]["owner"],
        "我"
    );

    let en_detail = rt.record_detail_json("en-meeting").unwrap();
    assert_eq!(
        en_detail["structuredMinutes"]["overviewPoints"],
        json!([
            {"text":"We approved the release schedule.","owner":null,"due":null,"citations":["S1"]},
            {"text":"I will send the prototype to Mina tomorrow.","owner":null,"due":null,"citations":["S2"]}
        ])
    );
    assert_eq!(
        en_detail["structuredMinutes"]["actions"],
        json!([
            {"text":"Send the prototype to Mina","owner":"Alice","due":"tomorrow","citations":["S2"]}
        ])
    );
    assert_eq!(en_detail["structuredMinutes"]["questions"], json!([]));
}

#[test]
fn adopt_minute_term_corrects_transcript_and_persists_glossary() {
    let dir = Sandbox::new("adopt-minute-term");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        meeting(
            w,
            "glossary-sync",
            &[
                ("甲", "我们用格罗克斯来整理检索结果。"),
                ("乙", "格罗克斯在另一段未被引用的原文里保持原样。"),
            ],
        );
        let key = w.begin_analysis("glossary-sync", AnalysisStage::Summarizing)?;
        let mut minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"检索架构同步","overview":"讨论 Glaux 检索流程。","topics":[{"text":"检索方案","summary":"使用 Glaux 整理检索结果","sources":["S1"]}],"decisions":[],"actions":[],"questions":[]}"#,
            &w.record("glossary-sync").unwrap().aggregate.spine,
        )
        .unwrap();
        minutes.terms.push(koe_engine::domain::MinuteTerm {
            term: "Glaux".into(),
            definition: "内部文献检索编排器".into(),
            heard: vec!["格罗克斯".into()],
            adoption: koe_engine::domain::MinuteTermAdoption::Suggested,
            citations: vec![koe_engine::domain::SegmentId::new(1).unwrap()],
        });
        w.complete_summary(&key, minutes)?;
        Ok(())
    })
    .unwrap();

    let before = rt.record_detail_json("glossary-sync").unwrap();
    assert_eq!(
        before["structuredMinutes"]["terms"],
        json!([{
            "term": "Glaux",
            "definition": "内部文献检索编排器",
            "heard": ["格罗克斯"],
            "adoption": "suggested",
            "citations": ["S1"]
        }])
    );

    let after: serde_json::Value = serde_json::from_str(&rt.dispatch_json(
        &json!({"type":"adopt_minute_term","recordId":"glossary-sync","term":"Glaux"}).to_string(),
        NOW,
    ))
    .unwrap();
    assert!(after["notice"].as_str().unwrap().contains("Glaux"));
    assert_eq!(
        rt.store_state().provider.minutes_vocabulary,
        vec!["Glaux".to_string()]
    );

    // Reopen from SQLite to confirm atomic persistence of both vocabulary and transcript edit.
    drop(rt);
    let mut reopened = KoeRuntime::open(&dir.0).unwrap();
    let detail = reopened.record_detail_json("glossary-sync").unwrap();
    assert_eq!(detail["segments"][0]["text"], "我们用Glaux来整理检索结果。");
    assert_eq!(
        detail["segments"][0]["originalText"],
        "我们用格罗克斯来整理检索结果。"
    );
    assert_eq!(
        detail["segments"][1]["text"],
        "格罗克斯在另一段未被引用的原文里保持原样。"
    );
    assert_eq!(
        reopened.store_state().provider.minutes_vocabulary,
        vec!["Glaux".to_string()]
    );

    // Repeating adoption is idempotent and does not bump content revision or re-edit segments.
    let rev_before = detail["contentRevision"].as_u64().unwrap();
    let second: serde_json::Value = serde_json::from_str(&reopened.dispatch_json(
        &json!({"type":"adopt_minute_term","recordId":"glossary-sync","term":"Glaux"}).to_string(),
        NOW + 1,
    ))
    .unwrap();
    assert!(second["notice"].as_str().unwrap().contains("已在热词中"));
    let detail_after = reopened.record_detail_json("glossary-sync").unwrap();
    assert_eq!(detail_after["contentRevision"].as_u64().unwrap(), rev_before);
}

#[test]
fn sourced_item_projection_attaches_non_destructive_related_hints() {
    let dir = Sandbox::new("related-hints");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        meeting(
            w,
            "week-1",
            &[
                ("甲", "我来周五提交季度报告。"),
                ("乙", "我会周六提交季度报告。"),
                ("丙", "我来联系张三签合同。"),
            ],
        );
        let key = w.begin_analysis("week-1", AnalysisStage::Summarizing)?;
        let minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"周会","overview":"讨论报告与合同。","topics":[],"decisions":[],"actions":[{"text":"周五提交季度报告","due":"周五","sources":["S1"]},{"text":"周六提交季度报告","due":"周六","sources":["S2"]},{"text":"联系张三签合同","sources":["S3"]}],"questions":[]}"#,
            &w.record("week-1").unwrap().aggregate.spine,
        )
        .unwrap();
        w.complete_summary(&key, minutes)?;
        let accepted_id = w
            .items()
            .values()
            .find(|item| item.text == "周五提交季度报告")
            .unwrap()
            .id
            .clone();
        w.review_item(&accepted_id, ReviewDecision::Accept)?;
        Ok(())
    })
    .unwrap();

    let (tasks, _) = rt.tasks_and_memories_json();
    let rescheduled = tasks
        .iter()
        .find(|t| t["text"] == "周六提交季度报告")
        .unwrap();
    assert_eq!(
        rescheduled["relatedHint"]["relation"],
        json!("possible_update")
    );
    assert_eq!(
        rescheduled["relatedHint"]["existingText"],
        json!("周五提交季度报告")
    );
    let unrelated = tasks
        .iter()
        .find(|t| t["text"] == "联系张三签合同")
        .unwrap();
    assert!(unrelated.get("relatedHint").is_none());
}
