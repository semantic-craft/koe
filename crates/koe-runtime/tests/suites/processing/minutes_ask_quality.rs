#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use koe_client_services::product_store::ProductStore;
use koe_engine::product::{AnalysisState, ProductWorkspace, RecordOrigin, SearchScope};
use koe_runtime::KoeRuntime;
use serde_json::{json, Value};

const NOW: u64 = 100;
const WAIT: Duration = Duration::from_secs(5);

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "koe-minutes-ask-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn send(runtime: &mut KoeRuntime, command: Value) -> Value {
    let result: Value =
        serde_json::from_str(&runtime.dispatch_json(&command.to_string(), NOW)).unwrap();
    assert!(result["error"].is_null(), "{result}");
    result
}

fn wait_for(runtime: &mut KoeRuntime, done: impl Fn(&KoeRuntime) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        runtime.poll_timers(5, NOW);
        if done(runtime) {
            return;
        }
        assert!(Instant::now() < deadline, "{}", runtime.snapshot(NOW));
        thread::sleep(Duration::from_millis(5));
    }
}

fn chat_fixture(answers: Vec<String>) -> (String, Receiver<Value>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat", listener.local_addr().unwrap());
    let (send_request, requests) = mpsc::channel();
    let worker = thread::spawn(move || {
        for answer in answers {
            let deadline = Instant::now() + WAIT;
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "no chat request");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(WAIT)).unwrap();
            socket.set_write_timeout(Some(WAIT)).unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut length = None;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; length.unwrap()];
            reader.read_exact(&mut body).unwrap();
            send_request
                .send(serde_json::from_slice(&body).unwrap())
                .unwrap();
            let body = json!({"choices":[{"message":{"content":answer}}]}).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    (endpoint, requests, worker)
}

fn minutes(overview: &str, text: &str, source: &str) -> String {
    json!({
        "schemaVersion":2,"title":"复核","overview":overview,
        "topics":[{"text":"要点","points":[{"text":text,"sources":[source]}],"sources":["S1"]}],
        "decisions":[],"actions":[],"questions":[]
    })
    .to_string()
}

fn assert_single_copy(request: &Value, transcript: &str) {
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["role"], "user");
    assert!(
        !messages[0]["content"]
            .as_str()
            .unwrap()
            .contains(transcript),
        "the system message contains the meeting transcript"
    );
    assert_eq!(
        messages[1]["content"]
            .as_str()
            .unwrap()
            .matches(transcript)
            .count(),
        1
    );
    assert!(request.get("max_tokens").is_none());
}

fn summarize_fixture(
    runtime: &mut KoeRuntime,
    requests: &Receiver<Value>,
    text: &str,
) -> (String, Value) {
    let note = send(
        runtime,
        json!({"type":"create_note","title":"复核","text":text}),
    );
    let id = note["selectedRecordId"].as_str().unwrap().to_owned();
    send(runtime, json!({"type":"summarize","recordId":id}));
    let request = requests.recv_timeout(WAIT).unwrap();
    wait_for(runtime, |runtime| {
        !matches!(
            runtime.record(&id).unwrap().analysis,
            AnalysisState::Pending { .. }
        )
    });
    (id, request)
}

#[test]
fn saved_minutes_send_each_transcript_once_and_share_the_system_prefix() {
    let dir = Directory::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let first = "First meeting exact transcript";
    let second = "Second meeting exact transcript";
    let (endpoint, requests, worker) = chat_fixture(vec![
        minutes(first, first, "S1"),
        minutes(second, second, "S1"),
    ]);
    send(
        &mut runtime,
        json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint}),
    );
    let (_, first_request) = summarize_fixture(&mut runtime, &requests, first);
    let (_, second_request) = summarize_fixture(&mut runtime, &requests, second);
    worker.join().unwrap();
    assert_single_copy(&first_request, first);
    assert_single_copy(&second_request, second);
    assert_eq!(first_request["messages"][0], second_request["messages"][0]);
}

#[test]
fn summary_rejection_reports_a_safe_grounding_category() {
    let dir = Directory::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let (endpoint, requests, worker) =
        chat_fixture(vec![minutes("核对记录", "private claim 85%", "S1")]);
    send(
        &mut runtime,
        json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint}),
    );
    let (id, _) = summarize_fixture(&mut runtime, &requests, "private transcript 80%");
    worker.join().unwrap();
    assert!(matches!(
        runtime.record(&id).unwrap().analysis,
        AnalysisState::Failed { .. }
    ));
    let error = runtime.snapshot(NOW)["error"].as_str().unwrap().to_owned();
    assert!(error.contains("百分比缺少来源"), "{error}");
    assert!(!error.contains("private"));
}

#[test]
fn ask_recovers_title_hits_neighbors_and_combined_citations() {
    let dir = Directory::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|workspace| {
            workspace.insert_record(
                "a".into(),
                "Orion review".into(),
                RecordOrigin::Note,
                0,
                100,
                0,
            )?;
            workspace.append_transcript("a", "何时交付？", 0, 100, "manual")?;
            workspace.append_transcript("a", "周五下午。", 100, 200, "manual")?;
            workspace.insert_record("b".into(), "Other".into(), RecordOrigin::Note, 0, 100, 0)?;
            workspace.append_transcript("b", "毫不相干", 0, 100, "manual")?;
            Ok(())
        })
        .unwrap();
    drop(store);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let (endpoint, requests, worker) = chat_fixture(vec![
        "周五下午交付 [S1, S2]。".into(),
        "周五下午交付 [S1, S999]。".into(),
    ]);
    send(
        &mut runtime,
        json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint}),
    );
    for (question, phase) in [("Orion", "ready"), ("交付", "failed")] {
        send(
            &mut runtime,
            json!({"type":"ask","question":question,"scope":"all"}),
        );
        assert!(
            runtime.store_state().pending_ask.is_some(),
            "no provider request for {question}"
        );
        let request = requests.recv_timeout(WAIT).unwrap();
        let prompt = request["messages"][1]["content"].as_str().unwrap();
        let first = prompt.find("何时交付？").unwrap();
        let second = prompt.find("周五下午。").unwrap();
        assert!(first < second);
        assert_eq!(prompt.matches("周五下午。").count(), 1);
        assert!(!prompt.contains("毫不相干"));
        wait_for(&mut runtime, |runtime| {
            runtime.snapshot(NOW)["ask"]["phase"] == phase
        });
        let last = runtime.store_state().ask_session.messages.last().unwrap();
        assert_eq!(last.sources.len(), if phase == "ready" { 2 } else { 0 });
    }
    worker.join().unwrap();
}

#[test]
fn workspace_ask_supplements_weak_followups_with_prior_user_topics() {
    let mut workspace = ProductWorkspace::default();
    for (id, text) in [("a", "Orion 开工确认"), ("b", "下周例会照常")] {
        workspace
            .insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 100, 0)
            .unwrap();
        workspace
            .append_transcript(id, text, 0, 100, "manual")
            .unwrap();
    }
    let first = workspace
        .begin_ask(SearchScope::All, "Orion", NOW)
        .unwrap()
        .unwrap();
    workspace
        .complete_ask(first.operation, "已确认 [S1]。")
        .unwrap();
    let followup = workspace
        .begin_ask(SearchScope::All, "那下周呢？", NOW + 1)
        .unwrap()
        .unwrap();
    assert!(followup.source_text.contains("Orion 开工确认"));
    assert!(followup.source_text.contains("下周例会照常"));
}

#[test]
fn workspace_ask_uses_bm25_to_keep_the_best_hit_within_its_budget() {
    let mut workspace = ProductWorkspace::default();
    let filler = format!("quasar {}", "无关原话".repeat(150));
    for index in 0..30 {
        let id = format!("a{index:02}");
        workspace
            .insert_record(id.clone(), "例会".into(), RecordOrigin::Note, 0, 100, 0)
            .unwrap();
        workspace
            .append_transcript(&id, &filler, 0, 100, "manual")
            .unwrap();
    }
    workspace
        .insert_record("z".into(), "专项".into(), RecordOrigin::Note, 0, 100, 0)
        .unwrap();
    workspace
        .append_transcript("z", "quasar quasar quasar", 0, 100, "manual")
        .unwrap();
    let request = workspace
        .begin_ask(SearchScope::All, "quasar", NOW)
        .unwrap()
        .unwrap();
    assert_eq!(request.evidence.len(), 30);
    assert!(request
        .evidence
        .iter()
        .any(|line| line.source.record_id == "z"));
}

#[test]
fn live_minutes_send_each_transcript_once_and_share_the_system_prefix() {
    let dir = Directory::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let first = "开始核对独立纪要";
    let second = "增量核对独立纪要";
    let (endpoint, requests, worker) = chat_fixture(vec![
        minutes(first, first, "S1"),
        minutes(second, second, "S2"),
    ]);
    send(
        &mut runtime,
        json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint}),
    );
    send(
        &mut runtime,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    send(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    let mic = send(
        &mut runtime,
        json!({"type":"start_capture_mode","mode":"meeting"}),
    )["microphone"]
        .clone();
    let id = mic["recordId"].as_str().unwrap();
    let session = mic["sessionId"].as_str().unwrap();
    send(
        &mut runtime,
        json!({"type":"microphone_started","recordId":id,"sessionId":session,"lane":"microphone","sampleRate":16000}),
    );
    runtime.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
        record_id: id,
        session_id: session,
        lane: "microphone",
        sequence: 0,
        samples: &[100; 3200],
        timing: None,
        last_projected_now_sec: 0,
        now: NOW,
    });
    let operation = runtime
        .drain_local_asr_effects()
        .iter()
        .find_map(|effect| match effect {
            koe_runtime::LocalAsrEffect::Start { operation_id, .. } => Some(*operation_id),
            _ => None,
        })
        .unwrap();
    let mut payloads = Vec::new();
    for (index, (text, ticks)) in [(first, 4), (second, 9)].into_iter().enumerate() {
        send(
            &mut runtime,
            json!({"type":"local_asr_result","operationId":operation,"text":text,"startMs":index*20,"endMs":index*20+20,"isFinal":true}),
        );
        for _ in 0..ticks {
            send(
                &mut runtime,
                json!({"type":"local_asr_result","operationId":operation,"text":"暂存草稿","startMs":100,"endMs":120,"isFinal":false}),
            );
            runtime.poll_timers(5_000, NOW);
        }
        payloads.push(requests.recv_timeout(WAIT).unwrap());
        wait_for(&mut runtime, |runtime| {
            runtime.snapshot(NOW)["workspaces"]["liveMinutes"]["liveSections"][0]["text"] == text
        });
    }
    worker.join().unwrap();
    assert_single_copy(&payloads[0], first);
    assert_single_copy(&payloads[1], first);
    assert_single_copy(&payloads[1], second);
    assert_eq!(payloads[0]["messages"][0], payloads[1]["messages"][0]);
}

#[test]
fn workspace_ask_packs_only_adjacent_sources_within_scope_and_budget() {
    let mut workspace = ProductWorkspace::default();
    for id in ["primary", "other"] {
        workspace
            .insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 100, 0)
            .unwrap();
    }
    let oversized = "孤".repeat(koe_engine::context::ASK_MAX_CORPUS_CHARS);
    for (index, text) in [
        oversized.as_str(),
        "previous clarification",
        "handoff question",
        "Friday afternoon",
        "outside the neighborhood",
    ]
    .into_iter()
    .enumerate()
    {
        let start = index as u64 * 100;
        workspace
            .append_transcript("primary", text, start, start + 100, "manual")
            .unwrap();
    }
    workspace
        .append_transcript("other", "handoff clarification", 0, 100, "manual")
        .unwrap();
    let scope = SearchScope::Record("primary".into());
    for (question, expected) in [("handoff", &[2, 3, 4][..]), ("clarification", &[2, 3][..])] {
        let request = workspace
            .begin_ask(scope.clone(), question, NOW)
            .unwrap()
            .unwrap();
        assert_eq!(
            request
                .evidence
                .iter()
                .map(|ev| ev.source.segment_id.ordinal())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(request
            .evidence
            .iter()
            .all(|ev| ev.source.record_id == "primary"));
        assert!(request.source_text.chars().count() <= koe_engine::context::ASK_MAX_CORPUS_CHARS);
        workspace
            .complete_ask(request.operation, "已找到 [S1]。")
            .unwrap();
    }
}

#[test]
fn scoped_cloud_ask_excludes_prior_local_turns_from_other_records() {
    let dir = Directory::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    let private = "private neighbor crimson";
    store
        .transact(|workspace| {
            for id in ["a", "b"] {
                workspace.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 100, 0)?;
                workspace.append_transcript(id, "delivery Friday", 0, 100, "manual")?;
            }
            workspace.append_transcript("a", private, 100, 200, "manual")?;
            Ok(())
        })
        .unwrap();
    drop(store);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    for (id, question, contains_private) in [
        ("a", "delivery amber question", true),
        ("b", "Friday", false),
    ] {
        send(
            &mut runtime,
            json!({"type":"ask","scope":"record","recordId":id,"question":question}),
        );
        let answer = runtime.store_state().ask_session.messages.last().unwrap();
        assert_eq!(answer.text.contains(private), contains_private);
        assert!(answer
            .sources
            .iter()
            .all(|line| line.source.recording_key == id));
    }
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let (endpoint, requests, worker) = chat_fixture(vec!["Friday [S1]".into()]);
    send(
        &mut runtime,
        json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint}),
    );
    send(
        &mut runtime,
        json!({"type":"ask","scope":"record","recordId":"b","question":"那 delivery 呢"}),
    );
    let request = requests.recv_timeout(WAIT).unwrap();
    wait_for(&mut runtime, |runtime| {
        runtime.snapshot(NOW)["ask"]["phase"] == "ready"
    });
    worker.join().unwrap();
    let prompt = request["messages"][1]["content"].as_str().unwrap();
    assert!(
        !prompt.contains(private),
        "prior local neighbor was sent to cloud"
    );
    assert!(!prompt.contains("delivery amber question"));
    assert!(prompt.contains("用户：Friday"));
}

#[test]
fn workspace_ask_normalizes_zero_padded_grouped_citations() {
    let mut workspace = ProductWorkspace::default();
    workspace
        .insert_record("a".into(), "Delivery".into(), RecordOrigin::Note, 0, 100, 0)
        .unwrap();
    workspace
        .append_transcript("a", "delivery Friday", 0, 100, "manual")
        .unwrap();
    workspace
        .append_transcript("a", "before lunch", 100, 200, "manual")
        .unwrap();
    let request = workspace
        .begin_ask(SearchScope::All, "delivery", NOW)
        .unwrap()
        .unwrap();
    workspace
        .complete_ask(request.operation, "周五午前 [S01, S02]。")
        .unwrap();
    let answer = workspace.ask_session().messages.last().unwrap();
    assert_eq!(
        answer
            .sources
            .iter()
            .map(|s| s.label.as_str())
            .collect::<Vec<_>>(),
        ["S1", "S2"]
    );
}

#[test]
fn workspace_ask_orders_cross_record_evidence_by_time() {
    let mut workspace = ProductWorkspace::default();
    for (id, created) in [("a", 200), ("z", 100)] {
        workspace
            .insert_record(
                id.into(),
                "Delivery".into(),
                RecordOrigin::Note,
                0,
                created,
                0,
            )
            .unwrap();
        workspace
            .append_transcript(id, "delivery Friday", 0, 100, "manual")
            .unwrap();
    }
    let request = workspace
        .begin_ask(SearchScope::All, "delivery", NOW)
        .unwrap()
        .unwrap();
    assert_eq!(
        request
            .evidence
            .iter()
            .map(|ev| ev.source.record_id.as_str())
            .collect::<Vec<_>>(),
        ["z", "a"]
    );
}

#[test]
fn scoped_cloud_ask_does_not_send_purged_quotes_from_local_all_history() {
    let dir = Directory::new();
    let private = "delivery cinnabar secret";
    let retained = "delivery Friday afternoon";
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|workspace| {
            for (id, text) in [("a", private), ("b", retained)] {
                workspace.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 100, 0)?;
                workspace.append_transcript(id, text, 0, 100, "manual")?;
            }
            Ok(())
        })
        .unwrap();
    drop(store);

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    send(
        &mut runtime,
        json!({"type":"ask","scope":"all","question":"delivery"}),
    );
    let original = runtime.store_state().ask_session.messages.last().unwrap();
    assert_eq!(original.sources.len(), 2);
    assert!(original.text.contains(private) && original.text.contains(retained));
    send(&mut runtime, json!({"type":"trash_record","recordId":"a"}));
    send(&mut runtime, json!({"type":"purge_record","recordId":"a"}));
    assert!(runtime.record("a").is_none());
    assert_eq!(
        runtime.store_state().ask_session.messages[1].sources[0]
            .source
            .recording_key,
        "b"
    );
    drop(runtime);

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let (endpoint, requests, worker) = chat_fixture(vec!["Friday [S1]".into()]);
    send(
        &mut runtime,
        json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint}),
    );
    send(
        &mut runtime,
        json!({"type":"ask","scope":"record","recordId":"b","question":"那 Friday 呢"}),
    );
    let request = requests.recv_timeout(WAIT).unwrap();
    wait_for(&mut runtime, |runtime| {
        runtime.snapshot(NOW)["ask"]["phase"] == "ready"
    });
    worker.join().unwrap();
    let prompt = request["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains(retained));
    assert!(prompt.contains("用户：delivery"));
    assert!(!prompt.contains(private), "purged quote was sent to cloud");
}

#[test]
fn workspace_ask_orders_cross_record_evidence_within_the_same_second() {
    let mut workspace = ProductWorkspace::default();
    for (id, offset) in [("a", 900), ("z", 100)] {
        workspace
            .insert_record(id.into(), "Delivery".into(), RecordOrigin::Note, 0, 100, 0)
            .unwrap();
        workspace
            .append_transcript(id, "delivery Friday", offset, offset + 50, "manual")
            .unwrap();
    }
    let request = workspace
        .begin_ask(SearchScope::All, "delivery", NOW)
        .unwrap()
        .unwrap();
    assert_eq!(
        request
            .evidence
            .iter()
            .map(|ev| ev.source.record_id.as_str())
            .collect::<Vec<_>>(),
        ["z", "a"]
    );
}

#[test]
fn a1_percentage_grounding_distinguishes_signs_and_preserves_ranges() {
    use koe_engine::domain::UtteranceSpine;
    use koe_engine::minutes::{parse_meeting_minutes_json, MinutesValidationError};

    let mut mismatches = Vec::new();
    for (spoken, claim, grounded) in [
        ("同比 -5%", "同比 5%", false),
        ("同比 −5%", "同比 +5%", false),
        ("同比 －５％", "同比 5%", false),
        ("同比负百分之五", "同比 5%", false),
        ("同比 5%", "同比负百分之五", false),
        ("同比 -5.00%", "同比负百分之五", true),
        ("同比负百分之五点二", "同比 −5.20%", true),
        ("同比 +5%", "同比 5%", true),
        ("同比 -0%", "同比 0%", true),
        ("范围 5%-10%", "上限 10%", true),
        ("范围 5%-10%", "上限 -10%", false),
        ("范围 5-10%", "上限 10%", true),
    ] {
        let mut spine = UtteranceSpine::new("percentage");
        spine.append_segment(spoken, 0, 100, "zh", "manual");
        let result = parse_meeting_minutes_json(&minutes("核对记录", claim, "S1"), &spine);
        if grounded {
            if result.is_err() {
                mismatches.push((spoken, claim, result));
            }
        } else if !matches!(
            result,
            Err(MinutesValidationError::UncitedPercentageNumber { .. })
        ) {
            mismatches.push((spoken, claim, result));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

#[test]
fn next_steps_sends_only_the_selected_transcript_and_keeps_imported_notes_visible() {
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::{AnalysisStage, ImportedSummary, MigrationReceipt};

    let dir = Directory::new();
    let mut store = ProductStore::open(&dir.0).unwrap();
    store
        .transact(|w| {
            w.insert_record(
                "note".into(),
                "读书笔记".into(),
                RecordOrigin::Note,
                0,
                NOW,
                0,
            )?;
            w.append_transcript("note", "先读目录。", 0, 100, "manual")?;
            w.append_transcript("note", "再梳理各章论据。", 100, 200, "manual")?;
            let key = w.begin_analysis("note", AnalysisStage::Summarizing)?;
            let summary = parse_meeting_minutes_json(
                &minutes("先读目录。", "先读目录。", "S1"),
                &w.record("note").unwrap().aggregate.spine,
            )
            .unwrap();
            w.complete_summary(&key, summary)?;
            let mut state = w.export_state();
            let fingerprint = "a".repeat(64);
            state.migrations.push(MigrationReceipt {
                archive: format!("legacy-imports/{fingerprint}"),
                fingerprint,
                record_ids: vec!["note".into()],
                pending: vec![],
                summaries: vec![ImportedSummary {
                    record_id: "note".into(),
                    slot: "notes".into(),
                    text: "迁移原稿".into(),
                }],
            });
            *w = ProductWorkspace::restore(state)?;
            Ok(())
        })
        .unwrap();
    drop(store);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let state = send(
        &mut runtime,
        json!({"type":"select_record","recordId":"note"}),
    );
    let detail = &state["detail"];
    assert_eq!(detail["structuredMinutes"]["overview"], "先读目录。");
    assert_eq!(detail["summary"][0]["text"], "迁移原稿");
    assert_eq!(detail["summary"][0]["sources"], json!([]));
    assert_eq!(detail["summary"][0]["imported"], true);
    assert_ne!(detail["summary"][1]["imported"], true);

    let (endpoint, requests, worker) =
        chat_fixture(vec!["先读目录 [S1]，再梳理论据 [S2]。".into()]);
    send(
        &mut runtime,
        json!({"type":"configure_provider","model":"fixture","chatEndpoint":endpoint}),
    );
    send(
        &mut runtime,
        json!({"type":"ask","scope":"record","recordId":"note",
        "question":"根据这条记录，下一步最值得做什么？请列出具体行动并引用原文。"}),
    );
    let request = requests.recv_timeout(WAIT).unwrap();
    let prompt = request["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("[S1]") && prompt.contains("先读目录。"));
    assert!(prompt.contains("[S2]") && prompt.contains("再梳理各章论据。"));
    assert!(!prompt.contains("迁移原稿"));
    wait_for(&mut runtime, |rt| {
        rt.snapshot(NOW)["ask"]["phase"] == "ready"
    });
    worker.join().unwrap();
    assert_eq!(
        runtime
            .store_state()
            .ask_session
            .messages
            .last()
            .unwrap()
            .sources
            .len(),
        2
    );
}
