use super::*;
use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
use serde_json::Value;

const MINUTE: u64 = 60_000;
const LINES: [(u64, &str); 6] = [
    (5, "我打算跳读末章。"),
    (13, "换个话题，读书会何时开始？"),
    (26, "说回读书顺序，反对跳读，概念在前面定义。"),
    (36, "下一件事，导读由谁负责？"),
    (44, "读书会在哪里办？"),
    (50, "说回读书顺序，改为先读前两章。"),
];

fn record_hour(rt: &mut KoeRuntime, cuts: [u64; 4]) {
    let members: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .zip(cuts.windows(2))
        .map(|(id, bounds)| VoiceNoteMember {
            record_id: id.into(),
            start_ms: bounds[0] * MINUTE,
            end_ms: bounds[1] * MINUTE,
            file_offset_ms: 0,
        })
        .collect();
    rt.store
        .transact_voice_note(
            &["a", "b", "c"],
            VoiceNoteMembers::new(
                "reading".into(),
                60 * MINUTE,
                members.clone(),
                vec![50 * MINUTE + 1000, 50 * MINUTE + 3000],
            ),
            |w| {
                for member in members {
                    let id = &member.record_id;
                    w.insert_record(
                        id.clone(),
                        id.clone(),
                        RecordOrigin::ImportedAudio,
                        0,
                        1_800_000_000 + member.start_ms / 1000,
                        member.end_ms - member.start_ms,
                    )?;
                    w.set_record_mode(id, RecordMode::QuickNote)?;
                    let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                    for (minute, line) in LINES {
                        let time = minute * MINUTE;
                        if (member.start_ms..member.end_ms).contains(&time) {
                            let start = time - member.start_ms;
                            w.accept_transcript(
                                &key,
                                &format!("line-{minute}"),
                                line,
                                start,
                                start + 4000,
                                "test",
                            )?;
                        }
                    }
                    w.finish_transcription(&key)?;
                }
                Ok(())
            },
        )
        .unwrap();
}

// One utterance per ten-minute window. The model is scripted, including its
// superseded action in the first draft. The runtime owns assembly and storage.
fn summarize_hour(rt: &mut KoeRuntime) {
    rt.start_summary("a").unwrap();
    for (minute, line) in LINES {
        let points = json!([{"text":line,"sources":["S1"]}]);
        let mut draft = json!({"schemaVersion":2, "title":line, "overview":line, "topics":points});
        match minute {
            5 | 50 => draft["actions"] = points,
            26 => (),
            _ => draft["questions"] = points,
        }
        reply_note(rt, Ok(draft.to_string()));
    }
    let edition = json!({
        "schemaVersion":2, "title":"读书顺序", "overview":"改为先读前两章",
        "topics":[
            {"text":"读书顺序","summary":"改为先读前两章","sources":["S1","S3","S6"]},
            {"text":"读书会","summary":"读书会何时开始？","sources":["S2","S5"]},
            {"text":"导读","summary":"导读由谁负责？","sources":["S4"]}
        ],
        "questions":[
            {"text":"读书会何时开始？","sources":["S2"]},
            {"text":"导读由谁负责？","sources":["S4"]},
            {"text":"读书会在哪里办？","sources":["S5"]}
        ],
        "actions":[{"text":"先读前两章","sources":["S6"]}]
    });
    reply_note(rt, Ok(edition.to_string()));
    assert!(rt.processing.pending.is_empty());
}

fn tomorrow(rt: &mut KoeRuntime, cmd: Value) -> Value {
    let snap: Value =
        serde_json::from_str(&rt.dispatch_json(&cmd.to_string(), 1_800_086_400)).unwrap();
    assert!(snap["error"].is_null(), "{}", snap["error"]);
    snap
}

#[test]
fn same_hour_keeps_corrections_questions_and_chapters_across_physical_cuts() {
    for cuts in [[0, 29, 46, 60], [0, 9, 27, 60]] {
        let dir = TempDir::new("reading-hour");
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        configure_voice_test(&mut rt);
        record_hour(&mut rt, cuts);
        summarize_hour(&mut rt);
        drop(rt);

        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        rt.processing.capture_requests = true;
        let snap = tomorrow(&mut rt, json!({"type":"select_record","recordId":"a"}));
        let cards = snap["workspaces"]["quickNote"]["cards"].as_array().unwrap();
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(card["durationMs"], 60 * MINUTE);
        assert_eq!(card["status"], "已整理");
        let minutes = &snap["detail"]["structuredMinutes"];
        assert_eq!(minutes["title"], "读书顺序");
        assert_eq!(minutes["overview"], "改为先读前两章");
        let chapters = minutes["chapters"].as_array().unwrap();
        assert_eq!(
            chapters
                .iter()
                .map(|c| c["startMs"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [5, 13, 26, 36, 50].map(|minute| minute * MINUTE)
        );
        let questions = minutes["questions"].as_array().unwrap();
        assert_eq!(questions.len(), 3);
        for (q, index) in questions.iter().zip([1, 3, 4]) {
            assert_eq!(q["citations"], json!([format!("S{}", index + 1)]));
            assert_eq!(q["text"], LINES[index].1.rsplit('，').next().unwrap());
        }
        let actions = card["nextSteps"].as_array().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["text"], "先读前两章");
        assert_eq!(minutes["actions"].as_array().unwrap().len(), 1);
        assert_eq!(minutes["actions"][0]["text"], actions[0]["text"]);
        assert_eq!(minutes["actions"][0]["citations"], json!(["S6"]));

        let topics = card["topics"].as_array().unwrap();
        assert_eq!(topics.len(), 3);
        let last = &topics[0]["sources"][2];
        let highlight = &snap["detail"]["highlights"][0];
        assert_eq!(
            highlight["marksMs"],
            json!([50 * MINUTE + 1000, 50 * MINUTE + 3000])
        );
        for source in [
            last,
            &snap["detail"]["summary"][1]["sources"][2],
            &actions[0]["sources"][0],
            highlight,
        ] {
            assert_eq!(source["recordId"], "c");
            assert_eq!(source["segmentId"], last["segmentId"]);
            assert_eq!(source["startMs"], 50 * MINUTE);
        }
        for (topic, indices) in topics.iter().zip([&[0, 2, 5][..], &[1, 4], &[3]]) {
            let sources = topic["sources"].as_array().unwrap();
            assert_eq!(sources.len(), indices.len());
            for key in ["title", "summary"] {
                let text = topic[key].as_str().unwrap();
                assert!(!text.is_empty() && indices.iter().any(|&i| LINES[i].1.contains(text)));
            }
            for (source, &index) in sources.iter().zip(indices) {
                let (minute, line) = LINES[index];
                let part = cuts.windows(2).position(|w| minute < w[1]).unwrap();
                let record_id = ["a", "b", "c"][part];
                assert_eq!(source["recordId"], record_id);
                assert_eq!(source["quote"], line);
                assert_eq!(source["startMs"], minute * MINUTE);
                let opened = tomorrow(
                    &mut rt,
                    json!({
                        "type":"open_voice_source", "recordId":source["recordId"],
                        "segmentId":source["segmentId"],"inputVersion":card["inputVersion"]
                    }),
                );
                assert_eq!(opened["focusSegmentId"], format!("S{}", index + 1));
                assert_eq!(
                    opened["detail"]["segments"][index]["startMs"],
                    minute * MINUTE
                );
                assert_eq!(opened["playback"]["recordId"], record_id);
                assert_eq!(
                    opened["playback"]["positionMs"],
                    (minute - cuts[part]) * MINUTE
                );
                assert_eq!(opened["playback"]["isPlaying"], false);
                let back = tomorrow(&mut rt, json!({"type":"back"}));
                assert!(back["focusSegmentId"].is_null());
                assert_eq!(back["detail"]["id"], "a");
                assert_eq!(back["playback"]["isPlaying"], false);
            }
        }
        rt.poll_timers(5, 1_800_086_400);
        assert!(rt.processing.pending.is_empty());
    }
}
