use std::time::{Duration, Instant};

use super::*;

fn root() -> PathBuf {
    std::env::temp_dir().join(format!("koe-offline-worker-{}", uuid::Uuid::new_v4()))
}

fn terminal(worker: &OfflineSpeechWorker) -> Vec<OfflineSpeechEvent> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let events = worker.poll();
        if events
            .iter()
            .any(|event| !matches!(event, OfflineSpeechEvent::Preparing { .. }))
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
        matches!(&terminal(&worker)[..], [OfflineSpeechEvent::TranscriptionFailed { operation_id: 42, error }] if error.contains("not ready"))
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
        OfflineSpeechEvent::PreparationFailed { ref model_id, ref error }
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
        let mut events = lock_unpoisoned(&worker.events);
        worker
            .commands
            .try_send(Command {
                epoch: stale_epoch,
                task: Task::Prepare("sensevoice-small".into()),
            })
            .unwrap();
        events.outstanding += 1;
    }
    assert!(matches!(
        &terminal(&worker)[..],
        [OfflineSpeechEvent::PreparationFailed { model_id, error }]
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
        OfflineSpeechEvent::PreparationFailed { ref model_id, ref error }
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
        OfflineSpeechEvent::PreparationFailed { ref model_id, ref error }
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
}

#[test]
fn select_and_load_session_prefers_metal_and_falls_back_to_cpu_on_any_metal_failure() {
    let candidates = [Backend::Metal, Backend::Cpu];
    let metal_mask = BackendMask::for_backend(Backend::Metal);
    let cpu_mask = BackendMask::for_backend(Backend::Cpu);

    let mut attempted = Vec::new();
    let mut fallbacks = Vec::new();
    let (chosen, session) = select_and_load_session(
        "qwen3-asr-0.6b",
        &candidates,
        metal_mask,
        |mask| {
            assert_eq!(mask, metal_mask);
            Ok(())
        },
        |backend| backend == Backend::Metal,
        |backend| {
            attempted.push(backend);
            Ok(format!("session-{backend:?}"))
        },
        |backend, reason| fallbacks.push((backend, reason.to_owned())),
    )
    .expect("metal happy path");
    assert_eq!(chosen, Backend::Metal);
    assert_eq!(session, "session-Metal");
    assert_eq!(attempted, vec![Backend::Metal]);
    assert!(fallbacks.is_empty());

    let mut attempted = Vec::new();
    let mut fallbacks = Vec::new();
    let (chosen, session) = select_and_load_session(
        "qwen3-asr-0.6b",
        &candidates,
        metal_mask,
        |_| Ok(()),
        |_| false,
        |backend| {
            attempted.push(backend);
            Ok(format!("session-{backend:?}"))
        },
        |backend, reason| fallbacks.push((backend, reason.to_owned())),
    )
    .expect("unavailable metal falls back to cpu");
    assert_eq!(chosen, Backend::Cpu);
    assert_eq!(session, "session-Cpu");
    assert_eq!(attempted, vec![Backend::Cpu]);
    assert_eq!(fallbacks.len(), 1);
    assert_eq!(fallbacks[0].0, Backend::Metal);

    let mut init_masks = Vec::new();
    let mut attempted = Vec::new();
    let mut fallbacks = Vec::new();
    let (chosen, _) = select_and_load_session(
        "sensevoice-small",
        &candidates,
        metal_mask,
        |mask| {
            init_masks.push(mask);
            if mask == metal_mask {
                Err("metal driver unavailable".into())
            } else {
                Ok(())
            }
        },
        |_| true,
        |backend| {
            attempted.push(backend);
            Ok("cpu-session")
        },
        |backend, reason| fallbacks.push((backend, reason.to_owned())),
    )
    .expect("metal init failure falls back to cpu");
    assert_eq!(chosen, Backend::Cpu);
    assert_eq!(init_masks, vec![metal_mask, cpu_mask]);
    assert_eq!(attempted, vec![Backend::Cpu]);
    assert_eq!(fallbacks.len(), 1);
    assert!(fallbacks[0].1.contains("metal driver unavailable"));

    let mut attempted = Vec::new();
    let mut fallbacks = Vec::new();
    let (chosen, session) = select_and_load_session(
        "qwen3-asr-0.6b",
        &candidates,
        metal_mask,
        |_| Ok(()),
        |_| true,
        |backend| {
            attempted.push(backend);
            if backend == Backend::Metal {
                Err("metal shader allocation failed".into())
            } else {
                Ok("cpu-fallback-session")
            }
        },
        |backend, reason| fallbacks.push((backend, reason.to_owned())),
    )
    .expect("metal load failure falls back to cpu");
    assert_eq!(chosen, Backend::Cpu);
    assert_eq!(session, "cpu-fallback-session");
    assert_eq!(attempted, vec![Backend::Metal, Backend::Cpu]);
    assert_eq!(fallbacks.len(), 1);
    assert!(fallbacks[0].1.contains("metal shader allocation failed"));

    let err = select_and_load_session::<()>(
        "qwen3-asr-0.6b",
        &candidates,
        metal_mask,
        |_| Ok(()),
        |_| true,
        |backend| Err(format!("load failed on {backend:?}")),
        |_, _| {},
    )
    .expect_err("both backends failing must error");
    assert!(err.contains("Cpu"), "unexpected error: {err}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_prefers_metal_then_cpu_and_registers_static_backends() {
    assert_eq!(preferred_backends(), &[Backend::Metal, Backend::Cpu]);
    assert_eq!(
        initial_backend_mask(),
        BackendMask::for_backend(Backend::Metal)
    );
    transcribe_cpp::init_backends_with(None::<&std::path::Path>, initial_backend_mask())
        .expect("initialize static macOS backends");
    assert!(
        transcribe_cpp::backend_available(Backend::Cpu),
        "CPU fallback backend must always be registered on macOS"
    );
}
