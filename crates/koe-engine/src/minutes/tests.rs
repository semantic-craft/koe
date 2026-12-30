use super::*;
use crate::domain::*;


    fn minutes_with_claim(
        claim: &str,
        citations: Vec<SegmentId>,
        spine_revision: u64,
    ) -> MeetingMinutes {
        MeetingMinutes {
            version: 2,
            spine_revision,
            title: "核算".to_string(),
            overview: "核对结果".to_string(),
            topics: vec![MinuteTopic {
                title: "薪资".to_string(),
                summary: "讨论情况".to_string(),
                citations: citations.clone(),
                points: vec![MinutePoint {
                    claim: claim.to_string(),
                    speaker: None,
                    owner: None,
                    due: None,
                    citations,
                }],
                fishbone: None,
            }],
            decisions: Vec::new(),
            actions: Vec::new(),
            questions: Vec::new(),
            fishbones: Vec::new(),
            terms: Vec::new(),
            custom_sections: Vec::new(),
            chapters: vec![],
            organized: vec![],
            review_items: Vec::new(),
        }
    }

    #[test]
    fn rejects_cross_segment_wage_and_percentage_stitching_but_accepts_single_segment() {
        let mut spine = UtteranceSpine::new("rec-wage");
        let s1 = spine
            .append_segment("合同约定基本工资为3910元。", 0, 1_500, "zh", "qwen")
            .unwrap();
        let s2 = spine
            .append_segment("本月出勤率是80%。", 1_500, 3_000, "zh", "qwen")
            .unwrap();
        let s3 = spine
            .append_segment(
                "所以实发工资按3910元乘以80%折算。",
                3_000,
                4_500,
                "zh",
                "qwen",
            )
            .unwrap();

        let stitched = validate_minutes_grounding(
            &minutes_with_claim(
                "员工实发工资按3910元乘以80%计算",
                vec![s1, s2],
                spine.revision(),
            ),
            &spine,
        );
        assert_eq!(
            stitched,
            Err(MinutesValidationError::UngroundedWageCalculation {
                claim: "员工实发工资按3910元乘以80%计算".to_string(),
            })
        );

        let baseless_ratio = validate_minutes_grounding(
            &minutes_with_claim("社保缴费基数按80%计算", vec![s1, s2], spine.revision()),
            &spine,
        );
        assert_eq!(
            baseless_ratio,
            Err(MinutesValidationError::BaselessRatioCalculation {
                claim: "社保缴费基数按80%计算".to_string(),
            })
        );

        let uncited_pct = validate_minutes_grounding(
            &minutes_with_claim("本月出勤率达到85%", vec![s2], spine.revision()),
            &spine,
        );
        assert_eq!(
            uncited_pct,
            Err(MinutesValidationError::UncitedPercentageNumber {
                claim: "本月出勤率达到85%".to_string(),
                percentage: "85%".to_string(),
            })
        );

        let grounded = validate_minutes_grounding(
            &minutes_with_claim(
                "员工实发工资按3910元乘以80%计算",
                vec![s3],
                spine.revision(),
            ),
            &spine,
        );
        assert_eq!(grounded, Ok(()));
    }

    #[test]
    fn build_meeting_minutes_prompt_includes_custom_instructions_without_custom_sections() {
        for (locale, instruction) in [
            ("zh", "只写有来源的结论、行动和记忆。"),
            ("en", "Keep only cited outcomes."),
            ("ja", "出典のある結論のみ記載してください。"),
        ] {
            let prompt = build_meeting_minutes_prompt(
                "[S1] Example",
                locale,
                &[],
                Some(&format!("  {instruction}  ")),
                &[],
            );
            assert!(
                prompt.contains(&format!("\n- {instruction}")),
                "locale {locale} prompt missing custom instruction: {prompt}"
            );
            assert!(!prompt.contains("\"custom\":"));
        }

        let with_sections = build_meeting_minutes_prompt(
            "[S1] Example",
            "zh",
            &["风险与建议".to_string()],
            Some("仅输出高置信结论。"),
            &[],
        );
        assert!(with_sections.contains("\"custom\":"));
        assert!(with_sections.contains("\n- 仅输出高置信结论。"));
    }

fn source_spine(lines: &[&str]) -> UtteranceSpine {
    let mut spine = UtteranceSpine::new("quality");
    for (idx, line) in lines.iter().enumerate() {
        let start = idx as u64 * 100;
        spine
            .append_segment(*line, start, start + 100, "zh", "manual")
            .unwrap();
    }
    spine
}

#[test]
fn extracts_minutes_from_reasoning_and_braced_prose() {
    let raw = r#"<think>忽略 {"title":"推理用"} 和未闭合的 {</think>
前言 {说明} 还有 } {
```json
{"title":"报价 {draft}","overview":"引号 \"} 和反斜杠 \\，保留 <think>字面量</think>","topics":[],"decisions":[],"actions":[],"questions":[]}
```
后记 {更多}"#;
    let parsed = parse_meeting_minutes_json(raw, &source_spine(&[])).unwrap();
    assert_eq!(parsed.title, "报价 {draft}");
    assert_eq!(
        parsed.overview,
        "引号 \"} 和反斜杠 \\，保留 <think>字面量</think>"
    );
}

#[test]
fn minutes_accepts_bracketed_and_lowercase_segment_ids() {
    let raw = r#"{"title":"报价","overview":"复核","topics":[{"text":"报价","sources":["[S1]","s1"]}],"decisions":[],"actions":[],"questions":[]}"#;
    let spine = source_spine(&["复核报价"]);
    let parsed = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert_eq!(parsed.topics[0].citations, vec![SegmentId::new(1).unwrap()]);
    assert!(matches!(
        parse_meeting_minutes_json(&raw.replace("[S1]", "Note"), &spine),
        Err(MinutesValidationError::InvalidCitation { .. })
    ));
}

#[test]
fn minutes_accepts_omitted_and_null_point_lists() {
    for fields in ["", r#","decisions":null,"actions":null,"questions":null"#] {
        let raw = format!(r#"{{"title":"报价","overview":"复核","topics":[]{fields}}}"#);
        let parsed = parse_meeting_minutes_json(&raw, &source_spine(&[])).unwrap();
        assert!(
            parsed.decisions.is_empty() && parsed.actions.is_empty() && parsed.questions.is_empty()
        );
    }
}

#[test]
fn minutes_omits_empty_topic_fishbones() {
    for branches in ["[]", "null"] {
        let raw = format!(
            r#"{{"title":"报价","overview":"复核","topics":[{{"text":"复核报价","sources":["S1"],"fishbone":{{"question":"原因","branches":{branches}}}}}],"decisions":[],"actions":[],"questions":[]}}"#
        );
        let parsed = parse_meeting_minutes_json(&raw, &source_spine(&["复核报价"])).unwrap();
        assert!(parsed.topics[0].fishbone.is_none() && parsed.fishbones.is_empty());
    }
}

#[test]
fn minutes_keeps_the_cited_spelling_of_case_only_heard_variants() {
    let raw = r#"{"schemaVersion":2,"title":"报价","overview":"复核","topics":[],"decisions":[],"actions":[],"questions":[],"terms":[{"name":"GraphQL","note":"接口协议","heard":["GRAPH QL"],"sources":["S1"]}]}"#;
    let spine = source_spine(&["讨论了 Graph QL 接口"]);
    let parsed = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert_eq!(parsed.terms[0].heard, ["Graph QL"]);
    assert!(matches!(
        parse_meeting_minutes_json(&raw.replace("GRAPH QL", "Imagined"), &spine),
        Err(MinutesValidationError::UngroundedHeardVariant { .. })
    ));
}

#[test]
fn minutes_grounds_equivalent_percentages_across_notations() {
    for (source, claim) in [
        ("百分之零", "0%"),
        ("百分之〇点五", "0.5%"),
        ("百分之十", "10%"),
        ("百分之十五", "15%"),
        ("百分之二十五", "25%"),
        ("百分之三点五", "3.50%"),
        ("百分之0.5", "0.50%"),
        ("百分之百", "100%"),
        ("百分之一百零五", "105%"),
        ("百分之九百九十九", "999%"),
        ("80 percent", "80.0%"),
        ("80.0％", "80%"),
        ("180%", "80 percent"),
    ] {
        let spine = source_spine(&[source]);
        let result = validate_minutes_grounding(
            &minutes_with_claim(claim, vec![SegmentId::new(1).unwrap()], spine.revision()),
            &spine,
        );
        if source == "180%" {
            assert!(matches!(
                result,
                Err(MinutesValidationError::UncitedPercentageNumber { .. })
            ));
        } else {
            assert_eq!(result, Ok(()), "{source} vs {claim}");
        }
    }
}

#[test]
fn minutes_requires_the_same_ratio_and_calculation_in_a_single_source() {
    let cases = [
        ("基于95%分位计算延迟", "基于百分之九十五分位计算延迟"),
        ("按15%税率计算成本", "按15%税率计算成本"),
    ];
    for (claim, source) in cases {
        let spine = source_spine(&[
            source,
            "此前讨论了95%和15%的参考值。基于其他假设计算成本",
            "按25%税率计算其他成本",
            claim,
        ]);
        let validate = |ids: &[u32]| {
            validate_minutes_grounding(
                &minutes_with_claim(
                    claim,
                    ids.iter().map(|&id| SegmentId::new(id).unwrap()).collect(),
                    spine.revision(),
                ),
                &spine,
            )
        };
        assert_eq!(validate(&[1]), Ok(()));
        assert_eq!(validate(&[4]), Ok(()));
        assert!(matches!(
            validate(&[2, 3]),
            Err(MinutesValidationError::BaselessRatioCalculation { .. })
        ));
    }
}

#[test]
fn periodic_wage_ratio_is_grounded_verbatim() {
    let claim = "按工资的 15% 这一比例逐月缴纳";
    for source in [claim, "以工资的 15% 作为比例缴纳"] {
        let spine = source_spine(&[source]);
        let minutes = minutes_with_claim(claim, vec![SegmentId::new(1).unwrap()], spine.revision());
        assert_eq!(
            validate_minutes_grounding(&minutes, &spine),
            Ok(()),
            "{source}"
        );
    }
}

#[test]
fn calculation_nouns_do_not_support_a_ratio_formula() {
    for text in [
        "计算机的电量为 80%",
        "计算器的电量为 80%",
        "云计算的覆盖率为 80%",
        "超算的使用率为 80%",
        "按计划维护计算机，电量为 80%",
    ] {
        let spine = source_spine(&[text]);
        let claim = "按 80% 计算报销金额";
        let minutes = minutes_with_claim(claim, vec![SegmentId::new(1).unwrap()], spine.revision());
        assert!(
            matches!(
                validate_minutes_grounding(&minutes, &spine),
                Err(MinutesValidationError::BaselessRatioCalculation { .. })
            ),
            "{text}"
        );
    }

    let spine = source_spine(&["机票报销比例为80%"]);
    let minutes = minutes_with_claim(
        "按 80% 计算机票报销金额",
        vec![SegmentId::new(1).unwrap()],
        spine.revision(),
    );
    assert!(matches!(
        validate_minutes_grounding(&minutes, &spine),
        Err(MinutesValidationError::BaselessRatioCalculation { .. })
    ));
}

#[test]
fn mixed_decimal_percentages_keep_the_fraction() {
    let claim = "增长百分之3点5";
    let spine = source_spine(&["增长 3%"]);
    let minutes = minutes_with_claim(claim, vec![SegmentId::new(1).unwrap()], spine.revision());
    assert!(matches!(
        validate_minutes_grounding(&minutes, &spine),
        Err(MinutesValidationError::UncitedPercentageNumber { .. })
    ));
    for text in ["增长百分之3.5", "增长 ３．５０％", "增长百分之三点5"] {
        let spine = source_spine(&[text]);
        assert_eq!(
            validate_minutes_grounding(&minutes, &spine),
            Ok(()),
            "{text}"
        );
    }
}

#[test]
fn full_width_wage_ratio_cannot_bypass_grounding() {
    let claim = "工资按百分之８０计算";
    let spine = source_spine(&["工资待核"]);
    let minutes = minutes_with_claim(claim, vec![SegmentId::new(1).unwrap()], spine.revision());
    assert!(matches!(
        validate_minutes_grounding(&minutes, &spine),
        Err(MinutesValidationError::UngroundedWageCalculation { .. })
    ));
    let spine = source_spine(&["工资按80％计算"]);
    assert_eq!(validate_minutes_grounding(&minutes, &spine), Ok(()));
}

#[test]
fn ticket_reimbursement_ratio_allows_a_verb_immediately_before_ji() {
    let claim = "按票价的80%计算机票报销金额，随工资发放。";
    let spine = source_spine(&[claim]);
    let minutes = minutes_with_claim(claim, vec![SegmentId::new(1).unwrap()], spine.revision());
    assert_eq!(validate_minutes_grounding(&minutes, &spine), Ok(()));
}

#[test]
fn computing_capacity_does_not_support_reimbursement() {
    let spine = source_spine(&["集群的计算能力已恢复到80%"]);
    let minutes = minutes_with_claim(
        "按80%计算报销金额",
        vec![SegmentId::new(1).unwrap()],
        spine.revision(),
    );
    assert!(matches!(
        validate_minutes_grounding(&minutes, &spine),
        Err(MinutesValidationError::BaselessRatioCalculation { .. })
    ));
}

#[test]
fn spaced_or_incomplete_percent_prefix_cannot_bypass_wage_grounding() {
    for claim in [
        "工资按百分之 ８０计算",
        "工资按百分之\u{3000}８０计算",
        "工资按百分之 计算",
    ] {
        let spine = source_spine(&["工资待核", "工资按0%计算"]);
        let minutes = minutes_with_claim(
            claim,
            vec![SegmentId::new(1).unwrap(), SegmentId::new(2).unwrap()],
            spine.revision(),
        );
        assert!(
            matches!(
                validate_minutes_grounding(&minutes, &spine),
                Err(MinutesValidationError::UngroundedWageCalculation { .. })
            ),
            "{claim}"
        );
    }
    let claim = "工资按百分之\u{3000}８０计算";
    let spine = source_spine(&["工资按80%计算"]);
    let minutes = minutes_with_claim(claim, vec![SegmentId::new(1).unwrap()], spine.revision());
    assert_eq!(validate_minutes_grounding(&minutes, &spine), Ok(()));
}

#[test]
fn chapters_use_earliest_point_and_keep_topic_order_on_ties() {
    let mut spine = UtteranceSpine::new("reading");
    let first = spine
        .append_segment("引言", 0, 100, "zh", "manual")
        .unwrap();
    let second = spine
        .append_segment("结论", 100, 200, "zh", "manual")
        .unwrap();
    let missing = SegmentId::new(3).unwrap();
    let mut minutes = minutes_with_claim("结论", vec![second], spine.revision());
    let mut topic = minutes.topics[0].clone();
    topic.title = "引言".into();
    topic.points[0].citations = vec![missing, first];
    minutes.topics.push(topic.clone());
    topic.title = "复述".into();
    topic.citations = vec![first];
    topic.points.clear();
    minutes.topics.push(topic.clone());
    topic.citations = vec![missing];
    minutes.topics.push(topic);
    assert!(minutes
        .derive_chapters(&UtteranceSpine::default())
        .is_empty());
    let chapters = minutes.derive_chapters(&spine);
    assert_eq!(
        chapters
            .iter()
            .map(|c| (c.title.as_str(), c.start_ms, c.segment_id))
            .collect::<Vec<_>>(),
        [
            ("引言", 0, first),
            ("复述", 0, first),
            ("薪资", 100, second)
        ]
    );
}

#[test]
fn note_styles_preserve_json_and_grounding_rules() {
    for (style, marker) in [
        (MinutesStyle::Meeting, "会议"),
        (MinutesStyle::ReadingNote, "读书"),
        (MinutesStyle::AllDayOutline, "全天"),
    ] {
        let prompt = build_meeting_minutes_system_prompt("zh", &[], None, &[], style);
        assert!(prompt.contains(marker));
        assert!(prompt.contains("严格约束"));
        assert!(prompt.contains("\"schemaVersion\": 2"));
    }
    for (locale, verbatim_marker) in [
        ("zh", "概览每句沿用对应原句"),
        ("en", "copy its source transcript sentence verbatim"),
        ("ja", "元の発言文をそのまま転記"),
    ] {
        let meeting_prompt =
            build_meeting_minutes_system_prompt(locale, &[], None, &[], MinutesStyle::Meeting);
        assert!(meeting_prompt.contains(verbatim_marker), "{locale}");
        let note_prompt =
            build_meeting_minutes_system_prompt(locale, &[], None, &[], MinutesStyle::ReadingNote);
        assert!(!note_prompt.contains(verbatim_marker), "{locale}");
    }
}

#[test]
fn speculative_sources_cannot_publish_decisions_or_create_action_candidates() {
    let spine = source_spine(&[
        "发布可能推迟。",
        "也许可以做一个插件。",
        "我建议定期复盘。",
        "我先整理表格，再发给同事。",
    ]);
    let raw = r#"{
        "schemaVersion":2,"title":"发布已决定推迟","overview":"发布已决定推迟。先整理表格，再发给同事。",
        "topics":[{"text":"发布安排","summary":"发布已决定推迟。","sources":["S1"],
                   "points":[{"text":"发布可能推迟","sources":["S1"]}]}],
        "decisions":[{"text":"已决定推迟","sources":["S1"]},
                     {"text":"定期复盘","sources":["S3"]}],
        "actions":[{"text":"做一个插件","sources":["S2"]},
                   {"text":"整理表格","sources":["S4"]},{"text":"发给同事","sources":["S4"]}]
    }"#;
    let note = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert!(note.decisions.is_empty());
    assert_eq!(note.title, "发布可能推迟");
    assert_eq!(note.overview, "发布可能推迟。先整理表格，再发给同事。");
    assert_eq!(note.topics[0].summary, "发布可能推迟。");
    assert_eq!(note.topics[0].points[0].claim, "发布可能推迟");
    assert_eq!(note.actions.len(), 2);
    assert_eq!(note.actions[0].claim, "整理表格");
    assert_eq!(note.actions[1].claim, "发给同事");
    assert!(note.actions.iter().all(|a| a.due.is_none()));
    for (id, phrase) in [
        ("S1", "可能推迟"),
        ("S2", "也许可以做一个插件"),
        ("S3", "建议定期复盘"),
    ] {
        assert!(note
            .review_items
            .iter()
            .any(|s| s.contains(id) && s.contains(phrase)));
    }
    let saved = encode_meeting_minutes_json(&note);
    assert_eq!(parse_meeting_minutes_json(&saved, &spine).unwrap(), note);
    assert_eq!(
        parse_persisted_meeting_minutes_json(raw, &spine, true)
            .unwrap()
            .actions
            .len(),
        3
    );
}

#[test]
fn speculative_clause_does_not_cancel_a_separate_commitment() {
    let spine = source_spine(&[
        "也许改版，但我明天先查故障。",
        "我建议定期复盘。",
        "大家一致同意定期复盘。",
        "我决定尽可能提前提交。",
        "我要分析可能推迟的原因。",
        "我会按建议修改标题。",
    ]);
    let raw = r#"{
        "topics":[],"title":"跟进计划","overview":"大家一致同意定期复盘。",
        "decisions":[{"text":"定期复盘","sources":["S2","S3"]}],
        "actions":[{"text":"改版","sources":["S1"]},{"text":"查故障","sources":["S1"]},
                   {"text":"提前提交","sources":["S4"]},{"text":"分析可能推迟的原因","sources":["S5"]},{"text":"修改标题","sources":["S6"]}]
    }"#;
    let note = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert_eq!(note.decisions.len(), 1);
    assert_eq!(note.overview, "大家一致同意定期复盘。");
    assert_eq!(
        note.actions
            .iter()
            .map(|a| a.claim.as_str())
            .collect::<Vec<_>>(),
        ["查故障", "提前提交", "分析可能推迟的原因", "修改标题"]
    );
}

#[test]
fn published_commitment_survives_effort_qualifier() {
    let spine = source_spine(&["我会尽一切可能联系客户，也许可以改版，我先准备清单。"]);
    let raw = r#"{
        "topics":[],"title":"跟进计划","overview":"先准备清单。",
        "actions":[{"text":"联系客户","sources":["S1"]},{"text":"改版","sources":["S1"]},
                   {"text":"准备清单","sources":["S1"]}]
    }"#;
    let note = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert_eq!(
        note.actions
            .iter()
            .map(|a| a.claim.as_str())
            .collect::<Vec<_>>(),
        ["联系客户", "准备清单"]
    );
    assert_eq!(note.review_items, ["S1：也许可以改版"]);
}

#[test]
fn published_consensus_needs_more_than_a_personal_suggestion() {
    let spine = source_spine(&["我建议定期复盘。"]);
    let raw = r#"{
        "title":"大家一致同意定期复盘","overview":"大家一致同意定期复盘。",
        "topics":[{"text":"大家一致同意定期复盘","summary":"大家一致同意定期复盘。",
                   "sources":["S1"],"points":[{"text":"大家一致同意定期复盘","sources":["S1"]}]}],
        "decisions":[{"text":"大家一致同意定期复盘","sources":["S1"]}]
    }"#;
    let note = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert!(note.decisions.is_empty(), "{note:?}");
    assert_eq!(note.title, "我建议定期复盘");
    assert_eq!(note.overview, "我建议定期复盘。");
    assert_eq!(note.topics[0].title, "我建议定期复盘");
    assert_eq!(note.topics[0].summary, "我建议定期复盘。");
    assert_eq!(note.topics[0].points[0].claim, "我建议定期复盘");
    assert_eq!(note.topics[0].points[0].speaker, None);
    assert_eq!(note.review_items, ["S1：我建议定期复盘"]);
}

#[test]
fn published_outcome_follows_explicit_reply_without_reassigning_speakers() {
    let raw = r#"{
        "title":"大家一致同意分批交付","overview":"大家一致同意分批交付。",
        "topics":[{"text":"交付","sources":["S1","S2"],
                   "points":[{"text":"大家一致同意分批交付","speaker":"AI","sources":["S1"]},
                             {"text":"待核对交付方式","speaker":"说话人 2","sources":["S2"]}]}],
        "decisions":[{"text":"分批交付","sources":["S3","S2","S1"]}]
    }"#;
    let consent = "大家一致同意分批交付";
    let rejection = "我不同意分批交付";
    for (earlier, reply) in [(rejection, consent), (consent, rejection)] {
        let mut spine = source_spine(&["我建议分批交付。", earlier, reply]);
        let ids = spine.segment_ids();
        spine.set_speaker(ids[0], Some("AI".into()));
        spine.set_speaker(ids[1], Some("说话人 2".into()));
        let note = parse_meeting_minutes_json(raw, &spine).unwrap();
        assert_eq!(!note.decisions.is_empty(), reply == consent);
        assert_eq!(note.title, reply);
        assert_eq!(note.overview, format!("{reply}。"));
        let points = &note.topics[0].points;
        assert_eq!(points[0].claim, "我建议分批交付");
        assert_eq!(points[0].speaker.as_deref(), Some("AI"));
        assert_eq!(points[1].speaker.as_deref(), Some("说话人 2"));
    }
}

#[test]
fn action_survives_an_explicit_acceptance_without_repeating_the_proposal() {
    let proposal = "我建议定期复盘。";
    let consent = "同意，就按这个方案执行。";
    let raw = r#"{
        "title":"跟进计划","overview":"复盘安排","topics":[],
        "actions":[{"text":"定期复盘","sources":["S2","S1"]}]
    }"#;
    let mut spine = source_spine(&[proposal, consent]);
    let ids = spine.segment_ids();
    spine.set_speaker(ids[0], Some("甲".into()));
    spine.set_speaker(ids[1], Some("乙".into()));
    let note = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert_eq!(note.actions.len(), 1);
    assert_eq!(note.actions[0].claim, "定期复盘");
    assert_eq!(note.actions[0].citations.len(), 2);
    assert!(note.actions[0].owner.is_none());
    assert!(note.review_items.is_empty());

    spine.set_speaker(ids[1], Some("甲".into()));
    let note = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert!(note.actions.is_empty());
    let forward = raw.replace(r#""S2","S1""#, r#""S1","S2""#);
    for reply in [consent, "同意。就这么办。", "同意，按这个方案执行！"] {
        let spine = source_spine(&[proposal, reply]);
        let note = parse_meeting_minutes_json(&forward, &spine).unwrap();
        assert_eq!(note.actions.len(), 1, "{reply}");
    }
    for lines in [
        [consent, proposal],
        [proposal, "不同意，就按这个方案执行。"],
        [proposal, "同意，就按这个方案执行吗？"],
        [proposal, "同意，就按这个方案执行？"],
        [proposal, "同意，就按另一个方案执行。"],
        [proposal, "同意，就按这个方案执行。等等，先不做了。"],
        [proposal, "可以考虑。"],
        [proposal, "同意。"],
        ["也许可以定期复盘。", consent],
        ["我建议定期复盘。另一个方案是延期。", consent],
    ] {
        let note = parse_meeting_minutes_json(raw, &source_spine(&lines)).unwrap();
        assert!(note.actions.is_empty(), "{lines:?}");
    }
}

#[test]
fn acceptance_must_cite_the_immediately_preceding_proposal_and_survive_corrections() {
    let raw = r#"{
        "title":"跟进计划","overview":"复盘安排","topics":[],
        "actions":[{"text":"定期复盘","sources":["S1"]},
                   {"text":"定期复盘","sources":["S1","S4"]},
                   {"text":"定期复盘","sources":["S3","S2","S1"]}]
    }"#;
    let spine = source_spine(&[
        "我建议定期复盘。",
        "同意，就按这个方案执行。",
        "我不同意定期复盘。",
        "同意，就这么办。",
    ]);
    let note = parse_meeting_minutes_json(raw, &spine).unwrap();
    assert!(note.actions.is_empty());
    assert!(note
        .review_items
        .iter()
        .any(|s| s.contains("我不同意定期复盘")));
}

#[test]
fn short_retractions_and_date_changes_keep_both_turns() {
    let raw = r#"{"title":"分工","overview":"核对","topics":[],"actions":[
        {"text":"整理卷宗","owner":"甲","due":"周五","sources":["S1"]}]}"#;
    let mut mistakes = Vec::new();
    for (reply, withdrawn) in [
        ("我不做了。", true),
        ("我不会整理卷宗。", true),
        ("周五不行，改周一。", true),
        ("刚才的安排作废。", true),
        ("取消这项任务。", true),
        ("把这项取消。", true),
        ("取消打印材料。", false),
        ("取消这项打印任务。", false),
        ("不同意打印材料。", false),
        ("打印卷宗取消。", false),
        ("整理卷宗不会延期。", false),
        ("整理卷宗没有异议。", false),
        ("整理完把卷宗交给法官。", false),
        ("卷宗不要漏页。", false),
    ] {
        let mut spine = source_spine(&["我周五整理卷宗。", reply]);
        let ids = [SegmentId::new(1).unwrap(), SegmentId::new(2).unwrap()];
        for id in ids {
            spine.set_speaker(id, Some("甲".into()));
        }
        let mut note = parse_meeting_minutes_json(raw, &spine).unwrap();
        crate::minutes::review_actions(&mut note, &spine);
        if note.actions.is_empty() != withdrawn {
            mistakes.push(reply);
        } else if withdrawn {
            assert_eq!(note.questions[0].citations, ids);
        }
    }
    assert!(mistakes.is_empty(), "{mistakes:?}");
}

#[test]
fn english_commitments_support_clause_final_deadlines_case_folding_and_polarity() {
    for (utterance, claim, due) in [
        (
            "I will send the prototype to Mina tomorrow.",
            "send the prototype to Mina",
            Some("tomorrow"),
        ),
        (
            "I will send the prototype to Mina tomorrow.",
            "Send the prototype to Mina",
            Some("tomorrow"),
        ),
        (
            "I'll send checklist by Friday.",
            "Send checklist",
            Some("Friday"),
        ),
    ] {
        for (follow_up, withdrawn) in [
            ("Send the prototype to Mina will not be delayed.", false),
            ("No objection to send the prototype to Mina.", false),
            ("Send checklist without delay.", false),
            ("Cancel that.", true),
        ] {
            let mut spine = source_spine(&["We approved the schedule.", utterance, follow_up]);
            spine.set_speaker(SegmentId::new(1).unwrap(), Some("Bob".into()));
            spine.set_speaker(SegmentId::new(2).unwrap(), Some("Alice".into()));
            spine.set_speaker(SegmentId::new(3).unwrap(), Some("Bob".into()));
            let raw = format!(
                r#"{{"title":"Sync","overview":"We approved the schedule.","topics":[],"actions":[{{"text":"{claim}","owner":"Alice","due":{},"sources":["S2"]}}]}}"#,
                due.map_or_else(|| "null".to_string(), |d| format!(r#""{d}""#))
            );
            let mut note = parse_meeting_minutes_json(&raw, &spine).unwrap();
            crate::minutes::review_actions(&mut note, &spine);
            assert_eq!(
                note.actions.is_empty(),
                withdrawn,
                "{utterance} -> {follow_up}"
            );
            if withdrawn {
                assert_eq!(
                    note.questions[0].citations,
                    [SegmentId::new(2).unwrap(), SegmentId::new(3).unwrap()]
                );
            } else {
                assert_eq!(note.actions[0].owner.as_deref(), Some("Alice"));
                assert_eq!(note.actions[0].due.as_deref(), due);
            }
        }
    }

    let mut cross_turn = source_spine(&["Please send checklist.", "Agreed, I'll do it."]);
    cross_turn.set_speaker(SegmentId::new(1).unwrap(), Some("Bob".into()));
    cross_turn.set_speaker(SegmentId::new(2).unwrap(), Some("Alice".into()));
    let mut note = parse_meeting_minutes_json(
        r#"{"title":"Sync","overview":"Please send checklist.","topics":[],"actions":[{"text":"Send checklist","owner":"Alice","sources":["S1","S2"]}]}"#,
        &cross_turn,
    )
    .unwrap();
    crate::minutes::review_actions(&mut note, &cross_turn);
    assert_eq!(note.actions.len(), 1);
    assert_eq!(note.actions[0].owner.as_deref(), Some("Alice"));
}
