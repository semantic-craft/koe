use crate::KoeRuntime;
use koe_engine::product::{AnalysisStage, ItemKind, RecordOrigin, ReviewDecision};
use serde_json::json;
use std::{fs, path::PathBuf};

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str, ai_title: &str) -> (Sandbox, KoeRuntime) {
    let dir =
        Sandbox(std::env::temp_dir().join(format!("koe-markdown-{}-{name}", std::process::id())));
    fs::create_dir(&dir.0).unwrap();
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    use koe_engine::product::RecordMode;

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let parts = [
        ("head", 0, "先整理表格。谁来整理？"),
        ("tail", 5000, "再发给同事。发给谁？怎么发？"),
    ];
    let membership = VoiceNoteMembers::new(
        "batch".into(),
        10_000,
        parts
            .map(|(id, start_ms, _)| VoiceNoteMember {
                record_id: id.into(),
                start_ms,
                end_ms: start_ms + 5000,
                file_offset_ms: 0,
            })
            .into(),
        vec![],
    );
    runtime
        .store
        .transact_voice_note(&["head", "tail"], membership, |w| {
            for (id, start, text) in parts {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::Bean,
                    7,
                    1_700_000_000 + start / 1000,
                    5000,
                )?;
                w.set_record_mode(id, RecordMode::QuickNote)?;
                w.append_transcript(id, text, 0, 1000, "manual")?;
            }
            Ok(())
        })
        .unwrap();
    let read = runtime.store.voice_note_read("head").unwrap().unwrap();
    let version = runtime
        .store
        .voice_note_input_version("head")
        .unwrap()
        .unwrap();
    let raw = json!({
        "schemaVersion": 2, "title":ai_title, "overview":"整理表格再发给同事",
        "topics":[{"text":"表格","summary":"再发给同事","sources":["S2"],
                   "points":[{"text":"怎么发？","sources":["S2"]}]}],
        "decisions":[], "questions":[
            {"text":"谁来整理？","sources":["S1"]},
            {"text":"发给谁？","sources":["S2"]},
            {"text":"怎么发？","sources":["S2"]}
        ], "terms":[], "reviewItems":[],
        "actions":[{"text":"再发给同事","sources":["S2"]}]
    });
    let minutes =
        koe_engine::minutes::parse_meeting_minutes_json(&raw.to_string(), &read.aggregate.spine)
            .unwrap();
    let sources: Vec<_> = read
        .aggregate
        .spine
        .iter()
        .map(|line| read.source(line.id).unwrap().source.clone())
        .collect();
    runtime
        .store
        .publish_voice_note("head", version, &minutes, |w| {
            let key = w.begin_analysis("head", AnalysisStage::Summarizing)?;
            w.complete_voice_note(&key, &read.aggregate, &sources, &minutes)
        })
        .unwrap();
    runtime
        .commit(|w| {
            w.rename_record("head", "表格整理与发送")?;
            w.propose_item(ItemKind::Memory, "人工补记", vec![sources[1].clone()])?;
            w.insert_record(
                "solo".into(),
                "solo".into(),
                RecordOrigin::Bean,
                8,
                1_700_000_020,
                5000,
            )?;
            w.append_transcript("solo", "单独一条", 0, 1000, "manual")?;
            Ok(())
        })
        .unwrap();
    drop(runtime);
    let reopened = KoeRuntime::open(&dir.0).unwrap();
    (dir, reopened)
}

#[test]
fn single_export_follows_alias_and_keeps_local_sources() {
    let (dir, mut runtime) = fixture("single", "表格");
    let path = dir.0.join("export.md");
    let mut export = |id, analysis, sources| {
        runtime
            .export_workspace_markdown(Some(id), None, &path, analysis, sources)
            .unwrap();
        fs::read_to_string(&path).unwrap()
    };
    let note = export("head", true, true);
    assert_eq!(note, export("tail", true, true));
    assert!(note.starts_with("# 表格整理与发送\n"), "{note}");
    assert_eq!(note.matches("### 表格").count(), 1);
    assert!(note.contains("[记忆待确认] 人工补记 [S2]"));
    assert!(note.contains("### 表格 [S2]"));
    assert!(note.find("先整理表格").unwrap() < note.find("再发给同事").unwrap());
    for expected in ["整理表格再发给同事", "人工补记 [S2]", "head#S1", "tail#S1"] {
        assert!(note.contains(expected), "{note}");
    }
    let plain = export("tail", true, false);
    for hidden in ["head#S1", "tail#S1", "人工补记 [S2]"] {
        assert!(!plain.contains(hidden));
    }
    let raw = export("tail", false, true);
    assert!(raw.starts_with("# 表格整理与发送\n"));
    assert!(raw.contains("先整理表格") && raw.contains("tail#S1"));
    assert!(!raw.contains("整理表格再发给同事") && !raw.contains("人工补记"));
}

#[test]
fn batch_exports_once_and_keeps_unassociated_records() {
    let (dir, mut runtime) = fixture("batch", "表格");
    let target = dir.0.join("batch");
    fs::create_dir(&target).unwrap();
    runtime
        .export_records_markdown(
            &["tail".into(), "solo".into(), "head".into(), "tail".into()],
            &target,
            true,
            true,
        )
        .unwrap();
    let files: Vec<_> = fs::read_dir(&target)
        .unwrap()
        .map(|f| fs::read_to_string(f.unwrap().path()).unwrap())
        .collect();
    assert_eq!(files.len(), 2);
    assert!(files
        .iter()
        .any(|s| s.contains("单独一条") && !s.contains("先整理表格")));
    let note = fs::read_to_string(target.join("表格整理与发送.md")).unwrap();
    assert!(note.starts_with("# 表格整理与发送\n") && note.contains("### 表格 [S2]"));
    assert!(note.contains("先整理表格") && note.contains("再发给同事"));
}

#[test]
fn edited_source_withdraws_old_edition() {
    let (dir, mut runtime) = fixture("edited", "表格");
    runtime
        .commit(|w| {
            w.append_transcript("tail", "再等一等", 3000, 4000, "manual")?;
            Ok(())
        })
        .unwrap();
    let path = dir.0.join("edited.md");
    runtime
        .export_workspace_markdown(Some("head"), None, &path, true, true)
        .unwrap();
    let note = fs::read_to_string(path).unwrap();
    assert!(
        note.contains("再等一等") && note.contains("人工补记 [S2]"),
        "{note}"
    );
    assert!(!note.contains("整理表格再发给同事"));
    assert!(!note.contains("### 表格") && !note.contains("### 未决问题"));
    assert!(!note.contains("再发给同事 [S2]"));
}

#[test]
fn keeps_distinct_analysis_title_and_open_questions_with_sources_once() {
    let (dir, mut runtime) = fixture("questions", "表格分工");
    let path = dir.0.join("questions.md");
    for sources in [true, false] {
        runtime
            .export_workspace_markdown(Some("tail"), None, &path, true, sources)
            .unwrap();
        let note = fs::read_to_string(&path).unwrap();
        let analysis = note.split_once("## AI 整理").unwrap().1;
        assert!(analysis.contains("### 表格分工\n"), "{note}");
        assert!(analysis.contains("### 未决问题"));
        for (question, source) in [
            ("谁来整理？", "[S1]"),
            ("发给谁？", "[S2]"),
            ("怎么发？", "[S2]"),
        ] {
            assert_eq!(analysis.matches(question).count(), 1, "{note}");
            assert_eq!(analysis.contains(&format!("{question} {source}")), sources);
        }
    }
    runtime
        .export_workspace_markdown(Some("head"), None, &path, false, true)
        .unwrap();
    let raw = fs::read_to_string(path).unwrap();
    assert!(!raw.contains("表格分工") && !raw.contains("### 未决问题"));
}

#[test]
fn task_suggestions_keep_their_review_state() {
    let (dir, mut runtime) = fixture("suggestions", "表格");
    let path = dir.0.join("suggestions.md");
    for (decision, expected) in [
        (None, Some("[待确认] 再发给同事 [S2]")),
        (Some(ReviewDecision::Accept), Some("[待办] 再发给同事 [S2]")),
        (Some(ReviewDecision::Dismiss), None),
    ] {
        if let Some(decision) = decision {
            runtime
                .commit(|w| {
                    let id = w
                        .items()
                        .values()
                        .find(|item| item.kind == ItemKind::Task)
                        .unwrap()
                        .id
                        .clone();
                    w.review_item(&id, decision)
                })
                .unwrap();
        }
        runtime
            .export_workspace_markdown(Some("head"), None, &path, true, true)
            .unwrap();
        let note = fs::read_to_string(&path).unwrap();
        let items = note.split_once("### 待办与记忆").unwrap().1;
        if let Some(label) = expected {
            assert!(items.contains(label), "{items}");
        } else {
            assert!(!items.contains("再发给同事"));
        }
    }
}
