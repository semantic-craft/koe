use crate::KoeRuntime;
use koe_engine::product::{AnalysisStage, ItemKind, RecordOrigin};
use serde_json::json;
use std::{fs, path::PathBuf};

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> (Sandbox, KoeRuntime) {
    let dir =
        Sandbox(std::env::temp_dir().join(format!("koe-markdown-{}-{name}", std::process::id())));
    fs::create_dir(&dir.0).unwrap();
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    use koe_engine::product::RecordMode;

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let parts = [("head", 0, "先整理表格"), ("tail", 5000, "再发给同事")];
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
        "schemaVersion": 2, "title":"表格", "overview":"整理表格再发给同事",
        "topics":[{"text":"表格","summary":"再发给同事","sources":["S2"]}],
        "decisions":[], "questions":[], "terms":[], "reviewItems":[],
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
    (dir, runtime)
}

#[test]
fn single_export_follows_alias_and_keeps_local_sources() {
    let (dir, mut runtime) = fixture("single");
    let path = dir.0.join("export.md");
    let mut export = |id, analysis, sources| {
        runtime
            .export_workspace_markdown(Some(id), None, &path, analysis, sources)
            .unwrap();
        fs::read_to_string(&path).unwrap()
    };
    let note = export("head", true, true);
    assert_eq!(note, export("tail", true, true));
    assert!(note.starts_with("# 表格\n"), "{note}");
    assert!(note.find("先整理表格").unwrap() < note.find("再发给同事").unwrap());
    for expected in ["整理表格再发给同事", "人工补记 [S2]", "head#S1", "tail#S1"] {
        assert!(note.contains(expected), "{note}");
    }
    let plain = export("tail", true, false);
    for hidden in ["head#S1", "tail#S1", "人工补记 [S2]"] {
        assert!(!plain.contains(hidden));
    }
    let raw = export("tail", false, true);
    assert!(raw.contains("先整理表格") && raw.contains("tail#S1"));
    assert!(!raw.contains("整理表格再发给同事") && !raw.contains("人工补记"));
}

#[test]
fn batch_exports_once_and_keeps_unassociated_records() {
    let (dir, mut runtime) = fixture("batch");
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
    let note = fs::read_to_string(target.join("表格.md")).unwrap();
    assert!(note.contains("先整理表格") && note.contains("再发给同事"));
}

#[test]
fn edited_source_withdraws_old_edition() {
    let (dir, mut runtime) = fixture("edited");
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
    assert!(!note.contains("[待办] 再发给同事"));
}
