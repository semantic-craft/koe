#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "formal_models/checker.rs"]
mod checker;

use checker::{
    check_liveness, explore_bfs, format_trace, LivenessOutcome, ModelOutcome, ProtocolModel,
};
use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_runtime::{KoeRuntime, MicrophonePcmChunk, PcmIngestStatus};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Capturing,
    Paused,
    Sealing(Cut),
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Cut {
    Valley,
    HardCap,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct State {
    phase: Phase,
    age: u8,
    seen_speech: bool,
    quiet: u8,
}

impl State {
    const FRESH: Self = Self {
        phase: Phase::Capturing,
        age: 0,
        seen_speech: false,
        quiet: 0,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Speech,
    Quiet,
    Pause,
    Resume,
    Stop,
    SaveFails,
    SaveSucceeds,
}

#[derive(Clone, Copy)]
enum Mutant {
    None,
    EarlyValley,
    StaleSpeech,
    StuckSave,
}

struct AllDayVadRolloverModel(Mutant);

impl ProtocolModel for AllDayVadRolloverModel {
    type State = State;
    type Action = Action;

    fn init(&self) -> Vec<State> {
        vec![State::FRESH]
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        match state.phase {
            Phase::Capturing => vec![Action::Speech, Action::Quiet, Action::Pause, Action::Stop],
            Phase::Paused => vec![Action::Resume, Action::Stop],
            Phase::Sealing(Cut::Stop) => vec![Action::SaveFails, Action::SaveSucceeds],
            Phase::Sealing(_) => vec![Action::SaveFails, Action::SaveSucceeds, Action::Stop],
            Phase::Stopped => vec![],
        }
    }

    fn step(&self, state: &State, action: &Action) -> Vec<State> {
        let mut next = *state;
        match action {
            Action::Speech | Action::Quiet => {
                next.age += 1;
                if *action == Action::Speech {
                    next.seen_speech = true;
                    next.quiet = 0;
                } else {
                    next.quiet = (next.quiet + 1).min(2);
                }
                if next.age == 5 {
                    next.phase = Phase::Sealing(Cut::HardCap);
                } else if (next.age >= 4 || matches!(self.0, Mutant::EarlyValley))
                    && next.seen_speech
                    && next.quiet == 2
                {
                    next.phase = Phase::Sealing(Cut::Valley);
                }
            }
            Action::Pause => {
                next.phase = Phase::Paused;
                next.quiet = 0;
            }
            Action::Resume => next.phase = Phase::Capturing,
            Action::Stop => {
                next.phase = if next.age == 0 {
                    Phase::Stopped
                } else {
                    Phase::Sealing(Cut::Stop)
                };
            }
            Action::SaveFails => {}
            Action::SaveSucceeds if matches!(self.0, Mutant::StuckSave) => {}
            Action::SaveSucceeds => {
                next = State::FRESH;
                if state.phase == Phase::Sealing(Cut::Stop) {
                    next.phase = Phase::Stopped;
                } else if matches!(self.0, Mutant::StaleSpeech) {
                    next.seen_speech = state.seen_speech;
                }
            }
        }
        vec![next]
    }

    fn check_invariants(
        &self,
        prev: Option<&State>,
        action: Option<&Action>,
        next: &State,
    ) -> Result<(), String> {
        match next.phase {
            Phase::Sealing(Cut::Valley)
                if !(4..5).contains(&next.age) || !next.seen_speech || next.quiet < 2 =>
            {
                return Err("valley cut outside its post-speech window".into());
            }
            Phase::Sealing(Cut::HardCap) if next.age != 5 => return Err("invalid hard cap".into()),
            Phase::Capturing | Phase::Paused if next.age >= 5 => {
                return Err("missed hard cap".into())
            }
            _ => {}
        }
        if next.age == 0 && (next.seen_speech || next.quiet != 0) {
            return Err("speech evidence leaked into the next segment".into());
        }
        if let (Some(prev), Some(action)) = (prev, action) {
            match action {
                Action::Quiet
                    if next.age == 4
                        && next.seen_speech
                        && next.quiet == 2
                        && next.phase != Phase::Sealing(Cut::Valley) =>
                {
                    return Err("eligible valley did not request a cut".into());
                }
                Action::SaveFails if prev != next => {
                    return Err("save failure discarded segment state".into())
                }
                Action::Pause | Action::Resume
                    if prev.age != next.age
                        || prev.seen_speech != next.seen_speech
                        || next.quiet != 0 =>
                {
                    return Err("pause consumed audio or bridged quiet across epochs".into());
                }
                Action::Stop if prev.age > 0 && next.phase != Phase::Sealing(Cut::Stop) => {
                    return Err("stop lost the current segment".into());
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn is_live_goal(&self, state: &State) -> bool {
        state.phase == Phase::Stopped || *state == State::FRESH
    }

    fn is_fair_edge(&self, _state: &State, action: &Action, _next: &State) -> bool {
        // After a finite pause or storage outage, audio, resume and save can make progress.
        !matches!(action, Action::Pause | Action::SaveFails)
    }
}

#[test]
fn all_day_rollover_is_safe_and_live() {
    let model = AllDayVadRolloverModel(Mutant::None);
    let safety = explore_bfs(&model, 512);
    assert!(matches!(safety, ModelOutcome::Pass { .. }), "{safety:?}");
    let liveness = check_liveness(&model, 512);
    assert!(
        matches!(liveness, LivenessOutcome::Pass { .. }),
        "{liveness:?}"
    );
    println!("[MODEL] all-day rollover: {safety:?}; {liveness:?}");
}

#[test]
fn early_cut_and_stale_speech_have_counterexamples() {
    for (mutant, expected) in [
        (
            Mutant::EarlyValley,
            "valley cut outside its post-speech window",
        ),
        (
            Mutant::StaleSpeech,
            "speech evidence leaked into the next segment",
        ),
    ] {
        let result = explore_bfs(&AllDayVadRolloverModel(mutant), 512);
        let ModelOutcome::InvariantViolation {
            violation, trace, ..
        } = result
        else {
            panic!("mutant survived BFS: {result:?}");
        };
        assert_eq!(violation, expected);
        println!("[MUTANT] {violation}\n{}", format_trace(&trace));
    }
}

#[test]
fn a_permanently_stuck_save_has_a_terminal_scc() {
    let result = check_liveness(&AllDayVadRolloverModel(Mutant::StuckSave), 512);
    assert!(
        matches!(result, LivenessOutcome::TrappedScc { .. }),
        "{result:?}"
    );
    println!("[MUTANT] {result:?}");
}

#[test]
fn model_trace_refines_to_pause_retry_and_stop_on_koe_runtime() -> Result<(), String> {
    use Action::*;
    let model = AllDayVadRolloverModel(Mutant::None);
    let mut state = State::FRESH;
    let root = std::env::temp_dir().join(format!("koe-vad-refine-{}", std::process::id()));
    std::fs::create_dir(&root).map_err(|error| error.to_string())?;
    struct RemoveOnDrop(std::path::PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RemoveOnDrop(root.clone());
    let mut runtime = KoeRuntime::open(&root)?;
    let send = |runtime: &mut KoeRuntime, value: Value| -> Result<Value, String> {
        let reply: Value = serde_json::from_str(&runtime.dispatch_json(&value.to_string(), 100))
            .map_err(|error| error.to_string())?;
        assert!(reply["error"].is_null(), "{reply}");
        Ok(reply)
    };
    let ticket = send(
        &mut runtime,
        json!({"type":"start_all_day","source":"microphone"}),
    )?["microphone"]
        .clone();
    let record = ticket["recordId"].as_str().ok_or("missing record ID")?;
    let session = ticket["sessionId"].as_str().ok_or("missing session ID")?;
    send(
        &mut runtime,
        json!({
            "type":"microphone_prepared","recordId":record,"sessionId":session,"epoch":0,"clockNs":0
        }),
    )?;
    send(
        &mut runtime,
        json!({
            "type":"microphone_started","recordId":record,"sessionId":session,
            "lane":"microphone","sampleRate":16000
        }),
    )?;

    let voice: Vec<i16> = (0..16_000)
        .map(|i| (4800.0 * (std::f64::consts::TAU * 400.0 * f64::from(i) / 16_000.0).sin()) as i16)
        .collect();
    let quiet = vec![0; 16_000];
    let mut sequence = 0;
    let mut epoch = 0;
    let mut clock = 0;
    let ingest = |runtime: &mut KoeRuntime, sequence, epoch, clock, samples: &[i16]| {
        runtime
            .ingest_microphone_pcm(MicrophonePcmChunk {
                record_id: record,
                session_id: session,
                lane: "microphone",
                sequence,
                samples,
                timing: Some((epoch, clock)),
                last_projected_now_sec: 0,
                now: 100,
            })
            .status
    };
    let mut saved = 0;
    for (action, seconds) in [
        (Speech, 129),
        (Pause, 0),
        (Resume, 0),
        (Speech, 1),
        (Quiet, 1),
        (Quiet, 1),
        (SaveFails, 0),
        (SaveSucceeds, 1),
        (Quiet, 1),
        (Stop, 0),
        (SaveSucceeds, 0),
    ] {
        assert!(model.actions(&state).contains(&action));
        state = model.step(&state, &action)[0];
        match action {
            Quiet if state.phase == Phase::Sealing(Cut::Valley) => {
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..8000]),
                    PcmIngestStatus::Accepted
                );
                sequence += 1;
                clock += 500_000_000;
                let _fault = arm_fs_fault(
                    FsFaultPoint::CaptureAssetPublish,
                    0,
                    "refinement initial failure",
                );
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..8000]),
                    PcmIngestStatus::Rejected
                );
            }
            Speech | Quiet => {
                let pcm = if action == Speech { &voice } else { &quiet };
                for _ in 0..seconds {
                    for half in pcm.chunks(8000) {
                        assert_eq!(
                            ingest(&mut runtime, sequence, epoch, clock, half),
                            PcmIngestStatus::Accepted
                        );
                        sequence += 1;
                        clock += 500_000_000;
                    }
                }
            }
            Pause => {
                send(&mut runtime, json!({"type":"pause_microphone"}))?;
                send(
                    &mut runtime,
                    json!({
                        "type":"microphone_paused","recordId":record,"sessionId":session,
                        "lane":"microphone","sequence":sequence,"epoch":epoch
                    }),
                )?;
            }
            Resume => {
                epoch += 1;
                clock += 10_000_000_000;
                send(
                    &mut runtime,
                    json!({"type":"resume_microphone","clockNs":clock}),
                )?;
            }
            SaveFails => {
                let _fault = arm_fs_fault(
                    FsFaultPoint::CaptureAssetPublish,
                    0,
                    "refinement retry failure",
                );
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..8000]),
                    PcmIngestStatus::Rejected
                );
            }
            SaveSucceeds if seconds == 1 => {
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..8000]),
                    PcmIngestStatus::Accepted
                );
                sequence += 1;
                clock += 500_000_000;
                saved += 1;
            }
            Stop => {
                send(&mut runtime, json!({"type":"stop_all_day"}))?;
            }
            SaveSucceeds => {
                send(
                    &mut runtime,
                    json!({
                        "type":"microphone_stopped","recordId":record,"sessionId":session,
                        "lane":"microphone","sequence":sequence,"epoch":epoch
                    }),
                )?;
                saved += 1;
            }
        }
        assert_eq!(
            runtime
                .workspace()
                .records()
                .values()
                .filter(|r| r.aggregate.duration_ms > 0)
                .count(),
            saved,
            "{action:?}"
        );
        assert_eq!(
            runtime.snapshot(100)["workspaces"]["allDay"]["isActive"],
            state.phase != Phase::Stopped
        );
    }
    drop(runtime);
    let reopened = KoeRuntime::open(&root)?;
    let mut durations: Vec<_> = reopened
        .workspace()
        .records()
        .values()
        .map(|r| r.aggregate.duration_ms)
        .collect();
    durations.sort_unstable();
    assert_eq!(durations, [1000, 132_000]);
    Ok(())
}
