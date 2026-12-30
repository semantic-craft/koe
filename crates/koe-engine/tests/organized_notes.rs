#![allow(clippy::unwrap_used)]
use koe_engine::domain::UtteranceSpine;
use koe_engine::minutes::{encode_meeting_minutes_json, parse_meeting_minutes_json};

const NOTE: &str = r#"{
    "schemaVersion":2,"title":"选址与预算","overview":"预算需要再核实。",
    "topics":[{"text":"预算","sources":["S1","S3"]},{"text":"选址","sources":["S2"]}],
    "chapters":[{"title":"预算初稿","start":"S1"},{"title":"选址","start":"S2"},{"title":"预算更正","start":"S3"}],
    "organized":[{"text":"先讨论预算，选址之后更正预算。","sources":["S1","S2","S3"]}]
}"#;

fn transcript() -> UtteranceSpine {
    let mut spine = UtteranceSpine::new("reading");
    for (index, text) in ["预算初稿是五万。", "选址要再看。", "预算更正为四万。"]
        .into_iter()
        .enumerate()
    {
        let start = index as u64 * 1000;
        spine
            .append_segment(text, start, start + 950, "zh", "manual")
            .unwrap();
    }
    spine
}

#[test]
fn preserves_a_b_a_anchors_and_cited_prose_independently_of_topic_order() {
    let spine = transcript();
    let before = spine.clone();
    let note = parse_meeting_minutes_json(NOTE, &spine).unwrap();
    assert_eq!(note.topics.len(), 2);
    assert_eq!(before, spine);
    let encoded = encode_meeting_minutes_json(&note);
    assert!(encoded.contains("预算更正"));
    assert!(encoded.contains("先讨论预算"));
    assert_eq!(parse_meeting_minutes_json(&encoded, &spine).unwrap(), note);
}

#[test]
fn invalid_or_unordered_anchor_sets_fall_back_without_losing_valid_prose() {
    for incorrect in [
        NOTE.replace(r#""start":"S1""#, r#""start":"S2""#),
        NOTE.replace(r#""start":"S3""#, r#""start":"S1""#),
        NOTE.replace(r#""start":"S2""#, r#""start":"S9""#),
        NOTE.replace("选址\",\"start", "  \",\"start"),
    ] {
        let note = parse_meeting_minutes_json(&incorrect, &transcript()).unwrap();
        let encoded = encode_meeting_minutes_json(&note);
        assert!(!encoded.contains("预算更正"));
        assert!(encoded.contains("先讨论预算"));
    }
}

#[test]
fn invalid_prose_evidence_never_enters_storage() {
    for invalid in [
        NOTE.replace("\"S1\",\"S2\",\"S3\"", "\"S0\""),
        NOTE.replace("先讨论预算", "预算增加了93%"),
    ] {
        assert!(parse_meeting_minutes_json(&invalid, &transcript()).is_err());
    }
}
