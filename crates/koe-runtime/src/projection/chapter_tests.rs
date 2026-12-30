#![allow(clippy::unwrap_used)]

use super::*;

fn summary(spine: &UtteranceSpine, citations: &[u32]) -> MeetingMinutes {
    MeetingMinutes {
        version: 2,
        spine_revision: spine.revision(),
        title: "录音".into(),
        overview: String::new(),
        topics: citations
            .iter()
            .map(|&id| MinuteTopic {
                title: format!("主题{id}"),
                summary: String::new(),
                citations: vec![SegmentId::new(id).unwrap()],
                points: vec![],
                fishbone: None,
            })
            .collect(),
        decisions: vec![],
        actions: vec![],
        questions: vec![],
        fishbones: vec![],
        terms: vec![],
        custom_sections: vec![],
        chapters: vec![],
        organized: vec![],
        review_items: vec![],
    }
}

#[test]
fn three_topics_five_chapters_keep_uncited_opening_and_final_correction() {
    let mut spine = UtteranceSpine::new("reading");
    for (start, line) in [
        (0, "今天有三件事。"),
        (2, "预算先定五万。"),
        (4, "换个话题，说说选址。"),
        (6, "去北区。"),
        (40, "报名周一截止。"),
        (42, "说回预算，五万可能不够。"),
        (44, "得先问报价。"),
        (90, "选址还需要再看看。"),
        (130, "不对，刚才说的北区先别定。"),
    ] {
        spine
            .append_segment(line, start * 1000, (start + 1) * 1000, "zh", "manual")
            .unwrap();
    }
    let minutes = summary(&spine, &[5, 2, 4]);
    let view = StructuredMinutesDto::from_grounded(&minutes, &spine, true, false);
    assert_eq!(view.topics.len(), 3);
    assert_eq!(view.topics[0].citations, ["S5"]);
    assert_eq!(
        view.chapters
            .iter()
            .map(|chapter| chapter.segment_id.as_str())
            .collect::<Vec<_>>(),
        ["S1", "S3", "S5", "S6", "S8"]
    );
    for chapter in &view.chapters {
        let line = spine
            .get(SegmentId::parse_citation(&chapter.segment_id).unwrap())
            .unwrap();
        assert_eq!(chapter.start_ms, line.start_ms);
        assert!(!chapter.title.is_empty() && line.text.contains(&chapter.title));
    }
    let meeting = StructuredMinutesDto::from_grounded(&minutes, &spine, false, true);
    assert_eq!(meeting.chapters.len(), 3);
    assert_eq!(meeting.chapters[0].segment_id, "S2");
    assert_eq!(meeting.chapters[0].title, "主题2");
}

#[test]
fn two_topics_share_one_chapter_across_continuous_slices() {
    let mut spine = UtteranceSpine::new("reading");
    spine
        .append_segment("地址和时间一起定。", 178_000, 180_000, "zh", "manual")
        .unwrap();
    spine
        .append_segment("周三在北区。", 180_000, 181_000, "zh", "manual")
        .unwrap();
    let minutes = summary(&spine, &[1, 2]);
    let view = StructuredMinutesDto::from_grounded(&minutes, &spine, true, false);
    assert_eq!(view.topics.len(), 2);
    assert_eq!(view.chapters.len(), 1);
    assert_eq!(view.chapters[0].segment_id, "S1");
}

#[test]
fn missing_timing_unfinished_sentences_and_answers_do_not_create_boundaries() {
    let mut spine = UtteranceSpine::new("reading");
    for (start, end, line) in [
        (0, 0, "这句没有时间。"),
        (60, 61, "还要考虑"),
        (120, 121, "交通问题。"),
        (122, 123, "你怎么想？"),
        (180, 181, "地铁方便。"),
        (240, 241, "不过步行得十分钟。"),
    ] {
        spine
            .append_segment(line, start * 1000, end * 1000, "zh", "manual")
            .unwrap();
    }
    let minutes = summary(&spine, &[3, 5]);
    let view = StructuredMinutesDto::from_grounded(&minutes, &spine, true, false);
    assert_eq!(view.chapters.len(), 1);
    assert_eq!(view.chapters[0].segment_id, "S1");
}
