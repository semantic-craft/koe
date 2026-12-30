use std::time::{Duration, Instant};

use super::*;

fn root() -> PathBuf {
    std::env::temp_dir().join(format!("koe-offline-worker-{}", uuid::Uuid::new_v4()))
}

fn terminal(worker: &OfflineSpeechWorker) -> Vec<OperationEvent> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let events = worker.poll();
        if events
            .iter()
            .any(|event| !matches!(event, OperationEvent::Preparing { .. }))
        {
            return events;
        }
        assert!(
            Instant::now() < deadline,
            "worker did not return a terminal event"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn transcription_without_preparation_reports_the_original_operation() {
    let root = root();
    let worker = OfflineSpeechWorker::new(root.clone(), WakeupSignal::new()).unwrap();
    worker.transcribe(42, vec![123; 16_000]).unwrap();
    assert!(
        matches!(&terminal(&worker)[..], [OperationEvent::TranscriptionFailed { operation_id: 42, error }] if error.contains("not ready"))
    );
    drop(worker);
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn invalid_requests_fail_without_claiming_readiness() {
    let root = root();
    let worker = OfflineSpeechWorker::new(root.clone(), WakeupSignal::new()).unwrap();
    assert!(worker.prepare("missing-model").is_err());
    assert!(worker.transcribe(5, Vec::new()).is_err());
    assert!(worker.poll().is_empty());
    drop(worker);
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn unpolled_completions_apply_backpressure() {
    let root = root();
    let worker = OfflineSpeechWorker::new(root.clone(), WakeupSignal::new()).unwrap();
    assert_eq!(worker.outstanding(), 0);
    for id in 0..4 {
        worker.transcribe(id, vec![0; 100]).unwrap();
        assert_eq!(worker.outstanding(), id as usize + 1);
    }
    assert!(worker.transcribe(5, vec![0; 100]).is_err());
    assert_eq!(worker.outstanding(), 4);
    let completed = terminal(&worker);
    assert!(!completed.is_empty());
    assert_eq!(worker.outstanding(), 4 - completed.len());
    worker.transcribe(6, vec![0; 100]).unwrap();
    assert_eq!(worker.outstanding(), 5 - completed.len());
    drop(worker);
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn model_directory_creation_failure_is_reported() {
    let root = root();
    std::fs::write(&root, b"not a directory").unwrap();
    assert!(OfflineSpeechWorker::new(root.clone(), WakeupSignal::new()).is_err());
    std::fs::remove_file(root).unwrap();
}

#[test]
fn cancelled_queued_prepare_preserves_previously_loaded_session() {
    let control = Control::new();
    let queued_epoch = *control.epoch.borrow();
    let mut loaded = Some("existing-session");
    control.cancel();

    let event = handle_prepare(
        &mut loaded,
        &control,
        queued_epoch,
        "sensevoice-small".into(),
        |_| panic!("cancelled prepare must not invoke artifact fetch"),
        |_, _: ()| panic!("cancelled prepare must not invoke model load"),
    );

    assert!(matches!(
        event,
        OperationEvent::PreparationFailed { ref model_id, ref error }
            if model_id == "sensevoice-small" && error.contains("cancelled")
    ));
    assert_eq!(
        loaded,
        Some("existing-session"),
        "cancelled queued prepare must not unload an already-loaded session"
    );

    let root = root();
    let worker = OfflineSpeechWorker::new(root.clone(), WakeupSignal::new()).unwrap();
    let stale_epoch = *worker.control.epoch.borrow();
    worker.cancel();
    {
        let mut state = lock_unpoisoned(&worker.control.state);
        state.commands.push_back(Command {
            epoch: stale_epoch,
            task: Task::Prepare("sensevoice-small".into()),
        });
        state.outstanding += 1;
        worker.control.command_ready.notify_one();
    }
    assert!(matches!(
        &terminal(&worker)[..],
        [OperationEvent::PreparationFailed { model_id, error }]
            if model_id == "sensevoice-small" && error.contains("cancelled")
    ));
    assert!(std::fs::read_dir(&root).unwrap().next().is_none());
    drop(worker);
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn failed_or_mid_download_cancelled_prepare_preserves_previously_loaded_session() {
    let control = Control::new();
    let epoch = *control.epoch.borrow();
    let mut loaded = Some("existing-session");

    let failed = handle_prepare(
        &mut loaded,
        &control,
        epoch,
        "qwen3-asr-0.6b".into(),
        |_| Err::<PathBuf, _>("download failed".into()),
        |_, _| panic!("failed fetch must not invoke model load"),
    );
    assert!(matches!(
        failed,
        OperationEvent::PreparationFailed { ref model_id, ref error }
            if model_id == "qwen3-asr-0.6b" && error == "download failed"
    ));
    assert_eq!(
        loaded,
        Some("existing-session"),
        "download failure must not unload an already-loaded session"
    );

    let cancelled_mid_download = handle_prepare(
        &mut loaded,
        &control,
        epoch,
        "qwen3-asr-0.6b".into(),
        |_| {
            control.cancel();
            Ok(PathBuf::from("/tmp/fake.gguf"))
        },
        |_, _| panic!("cancelled prepare after fetch must not invoke model load"),
    );
    assert!(matches!(
        cancelled_mid_download,
        OperationEvent::PreparationFailed { ref model_id, ref error }
            if model_id == "qwen3-asr-0.6b" && error.contains("cancelled")
    ));
    assert_eq!(
        loaded,
        Some("existing-session"),
        "mid-download cancellation must not unload an already-loaded session"
    );
}

#[test]
fn exit_wakeup_observes_worker_not_alive_immediately() {
    use std::sync::{mpsc, OnceLock};

    let root = root();
    let wakeup = WakeupSignal::new();
    let worker_slot: Arc<OnceLock<OfflineSpeechWorker>> = Arc::new(OnceLock::new());
    let observed_alive = Arc::new(AtomicBool::new(true));
    let (tx, rx) = mpsc::channel();

    let cb_worker = Arc::clone(&worker_slot);
    let cb_alive = Arc::clone(&observed_alive);
    assert!(wakeup.set(Arc::new(move || {
        if let Some(worker) = cb_worker.get() {
            cb_alive.store(worker.is_alive(), Ordering::SeqCst);
            let _ = tx.send(());
        }
    })));

    let worker = OfflineSpeechWorker::new(root.clone(), wakeup).unwrap();
    assert!(worker.is_alive());
    assert!(worker_slot.set(worker).is_ok());

    worker_slot.get().unwrap().request_stop();
    rx.recv_timeout(Duration::from_secs(5))
        .expect("expected ExitWakeup callback on worker stop");
    assert!(
        !observed_alive.load(Ordering::SeqCst),
        "worker.is_alive() must already be false when ExitWakeup fires"
    );
    drop(worker_slot);
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn build_run_options_populates_sanitized_vocabulary_only_when_model_supports_it() {
    let mut raw = vec![
        "  Qwen3  ".to_owned(),
        String::new(),
        "Qwen3".to_owned(),
        "bad\0nul".to_owned(),
        "Antigravity".to_owned(),
    ];
    raw.extend((0..220).map(|i| format!("Hotword-{i:03}")));

    let enabled = build_run_options(&raw, true);
    assert_eq!(enabled.vocabulary.len(), 200);
    assert_eq!(enabled.vocabulary[0], "Qwen3");
    assert_eq!(enabled.vocabulary[1], "Antigravity");
    assert_eq!(enabled.vocabulary[2], "Hotword-000");

    let disabled = build_run_options(&raw, false);
    assert!(disabled.vocabulary.is_empty());

    let empty = build_run_options(&[], true);
    assert!(empty.vocabulary.is_empty());

    let local_long_terms = vec![
        "十六个中文字符超出了千问热词长度".to_owned(),
        "one two three four five six seven eight".to_owned(),
    ];
    let local_opts = build_run_options(&local_long_terms, true);
    assert_eq!(local_opts.vocabulary, local_long_terms);
}

#[test]
fn select_and_load_session_falls_back_to_cpu_when_process_backend_mask_is_already_fixed() {
    let candidates = [Backend::Metal, Backend::Cpu];
    let metal_mask = BackendMask::for_backend(Backend::Metal);
    let cpu_mask = BackendMask::for_backend(Backend::Cpu);

    let mut init_masks = Vec::new();
    let mut attempted = Vec::new();
    let mut fallbacks = Vec::new();
    let (chosen, session) = select_and_load_session(
        "qwen3-asr-0.6b",
        &candidates,
        metal_mask,
        |mask| {
            init_masks.push(mask);
            Err("allowed-backend mask is already fixed".into())
        },
        |backend| backend == Backend::Cpu,
        |backend| {
            attempted.push(backend);
            Ok(format!("session-{backend:?}"))
        },
        |backend, reason| fallbacks.push((backend, reason.to_owned())),
    )
    .expect("already-fixed process mask must still fall back to available Cpu");
    assert_eq!(chosen, Backend::Cpu);
    assert_eq!(session, "session-Cpu");
    assert_eq!(init_masks, vec![metal_mask, cpu_mask]);
    assert_eq!(attempted, vec![Backend::Cpu]);
    assert_eq!(fallbacks.len(), 1);
    assert_eq!(fallbacks[0].0, Backend::Metal);

    let (chosen_cpu_only, _) = select_and_load_session(
        "qwen3-asr-0.6b",
        &[Backend::Cpu],
        cpu_mask,
        |_| Err("allowed-backend mask is already fixed".into()),
        |backend| backend == Backend::Cpu,
        |backend| Ok(format!("session-{backend:?}")),
        |_, _| {},
    )
    .expect("cpu-only init error must still succeed when Cpu is already available");
    assert_eq!(chosen_cpu_only, Backend::Cpu);

    let err = select_and_load_session::<()>(
        "qwen3-asr-0.6b",
        &candidates,
        metal_mask,
        |_| Err("no backend".into()),
        |_| false,
        |_| panic!("must not attempt load when Cpu is unavailable"),
        |_, _| {},
    )
    .expect_err("must fail when neither init succeeds nor Cpu is available");
    assert!(err.contains("initialize CPU speech backend"), "unexpected: {err}");
}

#[test]
fn select_and_load_session_prefers_metal_and_falls_back_to_cpu_on_any_metal_failure() {
    let candidates = [Backend::Metal, Backend::Cpu];
    let metal_mask = BackendMask::for_backend(Backend::Metal);
    let cpu_mask = BackendMask::for_backend(Backend::Cpu);
    struct SessionCase<'a>(&'a str, &'a str, Option<&'a str>, bool, Option<&'a str>, Option<&'a str>, &'a [BackendMask], &'a [Backend], Result<Backend, &'a str>, Option<&'a str>);
    let cases = [
        SessionCase("metal happy path", "qwen3-asr-0.6b", None, true, None, None, &[metal_mask], &[Backend::Metal], Ok(Backend::Metal), None),
        SessionCase("unavailable metal falls back to cpu", "qwen3-asr-0.6b", None, false, None, None, &[metal_mask], &[Backend::Cpu], Ok(Backend::Cpu), Some("")),
        SessionCase("metal init failure falls back to cpu", "sensevoice-small", Some("metal driver unavailable"), true, None, None, &[metal_mask, cpu_mask], &[Backend::Cpu], Ok(Backend::Cpu), Some("metal driver unavailable")),
        SessionCase("metal load failure falls back to cpu", "qwen3-asr-0.6b", None, true, Some("metal shader allocation failed"), None, &[metal_mask], &[Backend::Metal, Backend::Cpu], Ok(Backend::Cpu), Some("metal shader allocation failed")),
        SessionCase("both backends failing must error", "qwen3-asr-0.6b", None, true, Some("load failed on Metal"), Some("load failed on Cpu"), &[metal_mask], &[Backend::Metal, Backend::Cpu], Err("Cpu"), Some("load failed on Metal")),
    ];
    for SessionCase(label, model, metal_init_err, metal_avail, metal_load_err, cpu_load_err, exp_masks, exp_attempts, exp_choice, exp_fb) in cases {
        let (mut masks, mut attempts, mut fallbacks) = (Vec::new(), Vec::new(), Vec::new());
        let res = select_and_load_session(
            model,
            &candidates,
            metal_mask,
            |m| {
                masks.push(m);
                if m == metal_mask { metal_init_err.map_or(Ok(()), |e| Err(e.into())) } else { Ok(()) }
            },
            |b| b != Backend::Metal || metal_avail,
            |b| {
                attempts.push(b);
                let err = match b { Backend::Metal => metal_load_err, Backend::Cpu => cpu_load_err, _ => None };
                err.map_or_else(|| Ok(format!("session-{b:?}")), |e| Err(e.into()))
            },
            |b, reason| fallbacks.push((b, reason.to_owned())),
        );
        assert_eq!(masks.as_slice(), exp_masks, "{label}");
        assert_eq!(attempts.as_slice(), exp_attempts, "{label}");
        match exp_choice {
            Ok(b) => assert_eq!(res.expect(label), (b, format!("session-{b:?}")), "{label}"),
            Err(substr) => assert!(res.expect_err(label).contains(substr), "{label}"),
        }
        match exp_fb {
            None => assert!(fallbacks.is_empty(), "{label}"),
            Some(substr) => {
                assert_eq!(fallbacks.len(), 1, "{label}");
                assert_eq!(fallbacks[0].0, Backend::Metal, "{label}");
                assert!(fallbacks[0].1.contains(substr), "{label}: {fallbacks:?}");
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_prefers_metal_then_cpu_and_registers_static_backends() {
    assert_eq!(preferred_backends(), &[Backend::Metal, Backend::Cpu]);
    assert_eq!(
        initial_backend_mask(),
        BackendMask::for_backend(Backend::Metal)
    );
    let allow_non_cpu = ensure_process_backends_initialized("qwen3-asr-0.6b")
        .expect("initialize static macOS backends once");
    assert!(allow_non_cpu, "static macOS build must allow Metal backend");
    assert_eq!(
        ensure_process_backends_initialized("sensevoice-small")
            .expect("repeat init must reuse OnceLock"),
        allow_non_cpu
    );
    assert!(
        transcribe_cpp::backend_available(Backend::Cpu),
        "CPU fallback backend must always be registered on macOS"
    );
}

#[test]
fn runtime_metal_backend_or_oom_error_reloads_cpu_and_retries_once() {
    struct FakeSession {
        backend: Backend,
        dropped: Option<Arc<AtomicBool>>,
    }
    impl Drop for FakeSession {
        fn drop(&mut self) {
            if let Some(flag) = &self.dropped {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    let control = Control::new();
    let epoch = *control.epoch.borrow();
    let run_options = build_run_options(&["Koe".into()], true);

    for (label, metal_err) in [
        (
            "Backend",
            transcribe_cpp::Error::Backend("metal command buffer failed".into()),
        ),
        (
            "OutOfMemory",
            transcribe_cpp::Error::OutOfMemory("metal buffer allocation failed".into()),
        ),
    ] {
        let metal_dropped = Arc::new(AtomicBool::new(false));
        let mut loaded = Some(LoadedSession {
            model_id: "qwen3-asr-0.6b".into(),
            path: PathBuf::from("/tmp/qwen3.gguf"),
            backend: Backend::Metal,
            session: FakeSession {
                backend: Backend::Metal,
                dropped: Some(Arc::clone(&metal_dropped)),
            },
        });
        let mut reload_calls = 0usize;
        let mut fallback_reasons = Vec::new();
        let mut err_once = Some(metal_err);

        let result = run_chunk_with_fallback(
            &mut loaded,
            &run_options,
            &control,
            epoch,
            |session, opts| {
                assert_eq!(opts.vocabulary, vec!["Koe".to_owned()]);
                if session.backend == Backend::Metal {
                    Err(err_once.take().expect("metal error"))
                } else {
                    Ok(format!("cpu-ok-{label}"))
                }
            },
            |model_id, path| {
                reload_calls += 1;
                assert_eq!(model_id, "qwen3-asr-0.6b");
                assert_eq!(path, Path::new("/tmp/qwen3.gguf"));
                assert!(
                    metal_dropped.load(Ordering::SeqCst),
                    "broken Metal session must be dropped before reloading Cpu ({label})"
                );
                Ok(FakeSession {
                    backend: Backend::Cpu,
                    dropped: None,
                })
            },
            |model_id, err| fallback_reasons.push((model_id.to_owned(), err.to_string())),
        )
        .unwrap_or_else(|e| panic!("Metal {label} error must reload Cpu and succeed: {e}"));

        assert_eq!(result, format!("cpu-ok-{label}"));
        assert_eq!(reload_calls, 1);
        assert_eq!(fallback_reasons.len(), 1);
        assert_eq!(fallback_reasons[0].0, "qwen3-asr-0.6b");
        assert_eq!(
            loaded.as_ref().map(|entry| entry.backend),
            Some(Backend::Cpu),
            "cached session backend must update to Cpu after {label} fallback"
        );

        let second_err = run_chunk_with_fallback(
            &mut loaded,
            &run_options,
            &control,
            epoch,
            |_, _| Err::<String, _>(transcribe_cpp::Error::Backend("cpu compute error".into())),
            |_, _| panic!("Cpu session failure must not trigger another reload"),
            |_, _| panic!("Cpu session failure must not log Metal fallback"),
        )
        .expect_err("Cpu failure must surface directly");
        assert!(second_err.contains("cpu compute error"), "{second_err}");
    }

    let mut loaded_non_fallback = Some(LoadedSession {
        model_id: "qwen3-asr-0.6b".into(),
        path: PathBuf::from("/tmp/qwen3.gguf"),
        backend: Backend::Metal,
        session: FakeSession {
            backend: Backend::Metal,
            dropped: None,
        },
    });
    let err = run_chunk_with_fallback(
        &mut loaded_non_fallback,
        &run_options,
        &control,
        epoch,
        |_, _| {
            Err::<String, _>(transcribe_cpp::Error::Aborted {
                message: "cancelled".into(),
                partial: None,
            })
        },
        |_, _| panic!("Aborted must not reload on Cpu"),
        |_, _| panic!("Aborted must not trigger Metal fallback"),
    )
    .expect_err("Aborted must surface");
    assert!(err.contains("cancelled"), "{err}");
    assert_eq!(
        loaded_non_fallback.as_ref().map(|entry| entry.backend),
        Some(Backend::Metal),
        "Aborted must preserve healthy Metal session"
    );

    let mut loaded_reload_fail = Some(LoadedSession {
        model_id: "qwen3-asr-0.6b".into(),
        path: PathBuf::from("/tmp/qwen3.gguf"),
        backend: Backend::Metal,
        session: FakeSession {
            backend: Backend::Metal,
            dropped: None,
        },
    });
    let reload_err = run_chunk_with_fallback(
        &mut loaded_reload_fail,
        &run_options,
        &control,
        epoch,
        |_, _| Err::<String, _>(transcribe_cpp::Error::Backend("metal crashed".into())),
        |_, _| Err("cpu load failed".into()),
        |_, _| {},
    )
    .expect_err("failed Cpu reload must surface error");
    assert_eq!(reload_err, "cpu load failed");
    assert!(
        loaded_reload_fail.is_none(),
        "failed Cpu reload must not leave broken Metal session cached"
    );
}

#[test]
fn cancelled_prepare_after_idle_timeout_reloads_previous_model() {
    for stale_at_submit in [true, false] {
        let control = Control::new();
        lock_unpoisoned(&control.state).outstanding = 3;
        let mut steps = [
            Some(Task::Prepare("A".into())),
            None,
            Some(Task::Prepare("B".into())),
            Some(Task::Transcribe(42, vec![123], vec![])),
        ]
        .into_iter();
        run_worker(
            &control,
            &WakeupSignal::new(),
            |ttl| {
                let Some(step) = steps.next() else {
                    control.stopped.store(true, Ordering::Release);
                    return None;
                };
                let Some(task) = step else {
                    assert_eq!(ttl, Some(IDLE_TTL));
                    return control.receive(Some(Duration::ZERO));
                };
                if matches!(&task, Task::Prepare(id) if id == "B") {
                    let (ready, change) = lock_unpoisoned(&control.state).drain();
                    assert_eq!(
                        ready,
                        [OperationEvent::Ready {
                            model_id: "A".into()
                        }]
                    );
                    assert_eq!(change, Some(("A".into(), false)));
                    if stale_at_submit {
                        control.cancel();
                    }
                    return Some(Command { task, epoch: 0 });
                }
                Some(Command {
                    task,
                    epoch: *control.epoch.borrow(),
                })
            },
            |id, _| Ok(PathBuf::from(id)),
            |id, path| {
                if id == "B" {
                    assert!(!stale_at_submit);
                    control.cancel();
                }
                Ok(LoadedSession {
                    model_id: id.into(),
                    path,
                    backend: Backend::Cpu,
                    session: (),
                })
            },
            |loaded, _, _, control, epoch| {
                control.check(epoch)?;
                let entry = loaded.as_ref().ok_or("model is not ready")?;
                Ok((entry.model_id.clone(), vec![]))
            },
        );
        let (results, residency) = lock_unpoisoned(&control.state).drain();
        assert!(
            matches!(
                &results[..],
                [OperationEvent::PreparationFailed { model_id, error },
                 OperationEvent::Transcribed { operation_id: 42, text, .. }]
                    if model_id == "B" && error.contains("cancelled") && text == "A"
            ),
            "{results:?}"
        );
        assert_eq!(residency, Some(("A".into(), true)));
    }
}

#[test]
fn repeated_engine_switches_after_ready_preserve_four_audio_windows() {
    use std::sync::mpsc;

    let (notified, notifications) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let timeout = Duration::from_secs(5);
    let wakeup = WakeupSignal::new();
    let paused = Mutex::new(Some(paused));
    assert!(wakeup.set(Arc::new(move || {
        let _ = notified.send(());
        // Hold the worker inside its Ready notification until all four submissions.
        if let Some(wait) = lock_unpoisoned(&paused).take() {
            let _ = wait.recv();
        }
    })));
    let worker = OfflineSpeechWorker::spawn(
        wakeup,
        || true,
        |control, wakeup| {
            run_worker(
                control,
                wakeup,
                |ttl| control.receive(ttl),
                |id, _| Ok(PathBuf::from(id)),
                |id, path| {
                    Ok(LoadedSession {
                        model_id: id.into(),
                        path,
                        backend: Backend::Cpu,
                        session: (),
                    })
                },
                |loaded, pcm, _, control, epoch| {
                    control.check(epoch)?;
                    let entry = loaded.as_ref().ok_or("model is not ready")?;
                    assert_eq!(pcm.len(), 15 * 16_000);
                    Ok((format!("{}-{}", entry.model_id, pcm[0]), vec![]))
                },
            );
        },
    )
    .unwrap();
    worker.prepare("sensevoice-small").unwrap();
    notifications.recv_timeout(timeout).unwrap();
    assert!(matches!(&worker.poll()[..], [OperationEvent::Ready { .. }]));
    // Each downloaded -> cloud -> downloaded requests unload on departure
    // and reuses the same prepared model on return.
    for _ in 0..2 {
        assert!(worker.unload());
    }
    for id in 1..=4 {
        assert_eq!(worker.outstanding(), id - 1);
        worker
            .transcribe(id as u64, vec![id as i16; 15 * 16_000])
            .unwrap();
    }
    resume.send(()).unwrap();
    for _ in 0..4 {
        notifications.recv_timeout(timeout).unwrap();
    }
    let (results, residency) = worker.poll_with_residency();
    assert_eq!(results.len(), 4);
    for (id, event) in (1..=4).zip(results) {
        assert_eq!(
            event,
            OperationEvent::Transcribed {
                operation_id: id,
                text: format!("sensevoice-small-{id}"),
                segments: vec![],
            }
        );
    }
    assert_eq!(residency, Some(("sensevoice-small".into(), true)));
    assert_eq!(worker.outstanding(), 0);

    // A subsequent switch without new work must still wake and unload.
    assert!(worker.unload());
    notifications.recv_timeout(timeout).unwrap();
    assert_eq!(
        worker.poll_with_residency(),
        (vec![], Some(("sensevoice-small".into(), false)))
    );
}

#[test]
fn offline_residency_rollback_parity() {
    measure_residency(true);
}

#[test]
fn offline_residency_drops_idle_and_switched_models() {
    measure_residency(false);
}

fn measure_residency(rollback: bool) {
    use std::cell::Cell;

    const BYTES: usize = 64 * 1024 * 1024;
    struct MockSession<'a>(&'a Cell<usize>);
    impl Drop for MockSession<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }

    let live = Cell::new(0);
    let loads = Cell::new(0);
    let control = Control {
        unload_enabled: if rollback { || false } else { || true },
        ..Control::new()
    };
    let mut samples = Vec::new();
    let mut empty_timers = 0;
    let mut timeouts = 0;
    let model = "sensevoice-small";
    let mut changes = Vec::new();
    enum Step {
        Work(Task),
        Idle,
        Switch,
    }
    let mut steps = [
        Step::Work(Task::Prepare(model.into())),
        Step::Idle,
        Step::Work(Task::Transcribe(1, vec![123], vec![])),
        Step::Switch,
        Step::Work(Task::Transcribe(2, vec![123], vec![])),
    ]
    .into_iter();
    run_worker(
        &control,
        &WakeupSignal::new(),
        |ttl| {
            let mut events = lock_unpoisoned(&control.state);
            let (results, change) = events.drain();
            assert_eq!(events.outstanding, 0);
            assert!(results.iter().all(|e| matches!(
                e,
                OperationEvent::Ready { .. } | OperationEvent::Transcribed { .. }
            )));
            if let Some((id, resident)) = change {
                assert_eq!(id, model);
                changes.push(resident);
            }
            if live.get() == 0 && ttl.is_some() {
                empty_timers += 1;
            }
            loop {
                samples.push((live.get(), live.get() * BYTES));
                match steps.next() {
                    Some(Step::Work(task)) => {
                        events.outstanding += 1;
                        return Some(Command {
                            task,
                            epoch: *control.epoch.borrow(),
                        });
                    }
                    Some(Step::Switch) => return None,
                    Some(Step::Idle) => {}
                    None => {
                        control.stopped.store(true, Ordering::Release);
                        return None;
                    }
                }
                control.cancel();
                if let Some(ttl) = ttl {
                    assert_eq!(ttl, Duration::from_secs(300));
                    timeouts += 1;
                    return None;
                }
            }
        },
        |_, _| Ok(PathBuf::from("fixture.gguf")),
        |id, path| {
            live.set(live.get() + 1);
            loads.set(loads.get() + 1);
            Ok(LoadedSession {
                model_id: id.into(),
                path,
                backend: Backend::Metal,
                session: MockSession(&live),
            })
        },
        |loaded, pcm, _, _, _| {
            assert_eq!(loaded.as_ref().unwrap().model_id, model);
            assert_eq!(pcm, [123]);
            Ok((String::new(), Vec::new()))
        },
    );
    println!("rollback={rollback} (sessions, bytes)={samples:?} loads={} timeouts={timeouts} empty_timers={empty_timers}", loads.get());
    let hot = (1, BYTES);
    let cold = if rollback { hot } else { (0, 0) };
    assert_eq!(samples, [(0, 0), hot, cold, hot, cold, hot]);
    assert_eq!(loads.get(), if rollback { 1 } else { 3 });
    assert_eq!(timeouts, usize::from(!rollback));
    if rollback {
        assert!(changes.is_empty());
    } else {
        assert_eq!(changes, [false, true, false, true]);
    }
    assert_eq!(empty_timers, 0);
    assert_eq!(live.get(), 0);
}
