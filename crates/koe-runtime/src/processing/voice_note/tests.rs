use super::*;

fn recording() -> RecordingAggregate {
    let mut rec = RecordingAggregate::new("a", 0, 0, 1_200_000);
    for (at, text) in [(0, "准备出发"), (600_000, "改成明天走")] {
        assert!(rec
            .spine
            .append_segment(text, at, at + 1000, "zh", "test")
            .is_some());
    }
    rec
}

fn plan(rec: &RecordingAggregate) -> Plan<'_> {
    Plan::build(rec, 5, false, "test", "prompt", None).unwrap()
}

#[test]
fn restart_does_not_resubmit_an_unknown_request() {
    let rec = recording();
    let p = plan(&rec);
    let Step::Request { user, progress } = p.start(None, Grant::Note, false).unwrap() else {
        panic!()
    };
    assert!(user.contains("准备出发") && !user.contains("改成明天走"));
    assert!(plan(&rec)
        .start(Some(&progress), Grant::Note, false)
        .is_err());
}

fn request(step: Step) -> (String, Value) {
    let Step::Request { user, progress } = step else {
        panic!("expected request")
    };
    (user, progress)
}

fn reply(text: &str, source: &str) -> String {
    serde_json::json!({
        "schemaVersion": 2, "title": text, "overview": text,
        "topics": [{"text":text,"sources":[source]}]
    })
    .to_string()
}

#[test]
fn once_saves_the_verified_block_and_requires_new_consent() {
    let rec = recording();
    let p = plan(&rec);
    let (_, first) = request(p.start(None, Grant::Once, false).unwrap());
    assert!(matches!(p.retry_invalid(&first), Err(Error::NeedsRetry)));
    let response = reply("准备出发", "S1");
    assert!(p.accept(&first, Grant::Note, &response).is_err());
    assert!(p.accept(&first, Grant::Once, &reply("准备", "S2")).is_err());
    let Step::Paused(saved) = p.accept(&first, Grant::Once, &response).unwrap() else {
        panic!()
    };
    assert!(p.start(Some(&saved), Grant::Once, false).is_err());
    assert!(p.accept(&saved, Grant::Once, &response).is_err());
    let (next, second) = request(p.start(Some(&saved), Grant::Note, true).unwrap());
    assert!(next.contains("前情") && next.contains("[S1] 改成明天走"));
    let (edit, last) = request(
        p.accept(&second, Grant::Note, &reply("改成明天走", "S1"))
            .unwrap(),
    );
    assert!(edit.contains("[S2]") && edit.contains("准备出发"));
    assert!(p.fallback(&second).is_none());
    assert!(!p.fallback(&last).unwrap().review_items.is_empty());
    let Step::Complete(note) = p
        .accept(&last, Grant::Note, &reply("改成明天走", "S2"))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(note.title, "改成明天走");
}

#[test]
fn stale_or_modified_checkpoints_are_not_reused() {
    let mut rec = recording();
    let p = plan(&rec);
    let (_, first) = request(p.start(None, Grant::Note, false).unwrap());
    let (_, saved) = request(
        p.accept(&first, Grant::Note, &reply("准备出发", "S1"))
            .unwrap(),
    );
    assert!(!saved.to_string().contains("prompt"));
    for (version, provider, system) in [
        (6, "test", "prompt"),
        (5, "other", "prompt"),
        (5, "test", "new"),
    ] {
        let other = Plan::build(&rec, version, false, provider, system, None).unwrap();
        assert!(other.accept(&saved, Grant::Note, "{}").is_err());
        assert!(
            request(other.start(Some(&saved), Grant::Note, true).unwrap())
                .0
                .contains("[S1] 准备出发")
        );
    }
    rec.bookmarks.push(10);
    assert!(
        request(plan(&rec).start(Some(&saved), Grant::Note, true).unwrap())
            .0
            .contains("重点标记")
    );
    let mut corrupt = saved;
    corrupt["drafts"][0] = Value::String(reply("替换", "S1"));
    rec.bookmarks.clear();
    assert!(
        request(plan(&rec).start(Some(&corrupt), Grant::Note, true).unwrap())
            .0
            .contains("[S1] 准备出发")
    );
}

#[test]
fn single_block_calls_once_and_untimed_requires_explicit_request() {
    let mut rec = RecordingAggregate::new("a", 0, 0, 0);
    rec.spine
        .append_segment("读完这本书", 0, 0, "zh", "test")
        .unwrap();
    assert!(Plan::build(&rec, 1, false, "test", "", None).is_none());
    let p = Plan::build(&rec, 1, true, "test", "", None).unwrap();
    let (_, first) = request(p.start(None, Grant::Once, false).unwrap());
    let Step::Complete(note) = p
        .accept(&first, Grant::Once, &reply("读完这本书", "S1"))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(note.spine_revision, rec.spine.revision());
}

#[test]
fn dense_recording_is_split_and_retry_changes_attempt_without_skipping() {
    let mut rec = RecordingAggregate::new("a", 0, 0, 5_000);
    let text = "好".repeat(BLOCK_CHARS) + "明天";
    rec.spine
        .append_segment(&text, 0, 4_000, "zh", "test")
        .unwrap();
    let p = plan(&rec);
    let (first, saved) = request(p.start(None, Grant::Note, false).unwrap());
    assert!(!first.contains("明天"));
    let (retry, again) = request(p.start(Some(&saved), Grant::Note, true).unwrap());
    assert_eq!(first, retry);
    assert_ne!(saved["attempt"], again["attempt"]);
    let (second, _) = request(p.accept(&again, Grant::Note, &reply("好", "S1")).unwrap());
    assert!(second.contains("[S1] 明天") && second.chars().count() <= USER_CHARS);
}
