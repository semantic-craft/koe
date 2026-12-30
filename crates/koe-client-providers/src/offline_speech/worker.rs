use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use tokio::sync::watch;
use transcribe_cpp::{Backend, BackendMask, CancelToken, Feature, Model, ModelOptions, RunOptions, Session};

use super::artifacts::{artifact_for, ensure_artifact};
use super::{OfflineSpeechEvent as OperationEvent, OfflineSpeechSegment};
use crate::wakeup::WakeupSignal;

const MAX_OUTSTANDING: usize = 4;
const IDLE_TTL: Duration = Duration::from_secs(300);

struct ExitWakeup {
    exited: Arc<AtomicBool>,
    wakeup: WakeupSignal,
}

impl Drop for ExitWakeup {
    fn drop(&mut self) {
        self.exited.store(true, Ordering::Release);
        self.wakeup.notify();
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Control {
    unload_enabled: fn() -> bool,
    epoch: watch::Sender<u64>,
    stopped: AtomicBool,
    inference: Mutex<Option<CancelToken>>,
    state: Mutex<WorkerState>,
    command_ready: Condvar,
}

impl Control {
    pub(super) fn new() -> Self {
        Self {
            unload_enabled: || true,
            epoch: watch::channel(0).0,
            stopped: AtomicBool::new(false),
            inference: Mutex::new(None),
            state: Mutex::new(WorkerState::default()),
            command_ready: Condvar::new(),
        }
    }

    fn receive(&self, ttl: Option<Duration>) -> Option<Command> {
        let idle = |state: &mut WorkerState| {
            state.commands.is_empty()
                && state.unload != UnloadState::Pending
                && !self.stopped.load(Ordering::Acquire)
        };
        let state = lock_unpoisoned(&self.state);
        let mut state = match ttl {
            Some(ttl) => {
                self.command_ready
                    .wait_timeout_while(state, ttl, idle)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            None => self
                .command_ready
                .wait_while(state, idle)
                .unwrap_or_else(PoisonError::into_inner),
        };
        // Finish work submitted before a switch. Newer work cancels the
        // pending release under this same lock before it can be observed.
        if let Some(command) = state.commands.pop_front() {
            return Some(command);
        }
        state.unload = UnloadState::Idle;
        None
    }

    pub(super) fn cancel(&self) {
        self.epoch
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        if let Some(token) = lock_unpoisoned(&self.inference).as_ref() {
            token.cancel();
        }
    }

    pub(super) fn check(&self, epoch: u64) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) || *self.epoch.borrow() != epoch {
            Err("offline speech operation cancelled".into())
        } else {
            Ok(())
        }
    }

    pub(super) async fn cancelled(&self, epoch: u64) {
        let mut receiver = self.epoch.subscribe();
        loop {
            if self.check(epoch).is_err() {
                return;
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }
}

// Residency changes are independent of the public, slot-counted operation results.
enum OfflineSpeechEvent {
    Unloaded { model_id: String },
    Reloaded { model_id: String },
}

#[derive(Default, PartialEq, Eq)]
enum UnloadState {
    #[default]
    Idle,
    Pending,
    Cancelled,
}

#[derive(Default)]
struct WorkerState {
    // Bounded by outstanding, which also counts running and unpolled operations.
    commands: VecDeque<Command>,
    unload: UnloadState,
    residency: Option<OfflineSpeechEvent>,
    events: VecDeque<OperationEvent>,
    outstanding: usize,
}

impl WorkerState {
    fn push(&mut self, event: OperationEvent) {
        if matches!(event, OperationEvent::Preparing { .. })
            && matches!(self.events.back(), Some(OperationEvent::Preparing { .. }))
        {
            self.events.pop_back();
        }
        if matches!(event, OperationEvent::Ready { .. }) {
            self.residency = None;
        }
        self.events.push_back(event);
    }

    fn drain(&mut self) -> (Vec<OperationEvent>, Option<(String, bool)>) {
        let result: Vec<_> = self.events.drain(..).collect();
        let completed = result
            .iter()
            .filter(|event| !matches!(event, OperationEvent::Preparing { .. }))
            .count();
        self.outstanding -= completed;
        let change = self.residency.take().map(|event| match event {
            OfflineSpeechEvent::Unloaded { model_id } => (model_id, false),
            OfflineSpeechEvent::Reloaded { model_id } => (model_id, true),
        });
        (result, change)
    }
}

enum Task {
    Prepare(String),
    Transcribe(u64, Vec<i16>, Vec<String>),
}

struct Command {
    epoch: u64,
    task: Task,
}

/// Owns one background inference thread and at most four outstanding operations.
///
/// The thread owns the model and session. Dropping the worker requests cancellation
/// and detaches the thread, so native model loading never blocks the caller's drop.
pub struct OfflineSpeechWorker {
    thread: thread::JoinHandle<()>,
    control: Arc<Control>,
    exited: Arc<AtomicBool>,
}

impl OfflineSpeechWorker {
    /// Creates a worker storing only model artifacts beneath `root` and firing `wakeup` on events or exit.
    pub fn new(root: PathBuf, wakeup: WakeupSignal) -> Result<Self, String> {
        Self::with_unload_policy(root, wakeup, || true)
    }

    /// Creates a worker that rechecks the host policy before timing out or unloading.
    pub fn with_unload_policy(
        root: PathBuf,
        wakeup: WakeupSignal,
        unload_enabled: fn() -> bool,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(&root)
            .map_err(|error| format!("create model directory: {error}"))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("create model download runtime: {error}"))?;
        let client = crate::http_client::validated_download_client(
            Duration::from_secs(30),
            Duration::from_secs(30),
            false,
        )
        .map_err(|error| format!("create model download client: {error}"))?;
        Self::spawn(wakeup, unload_enabled, move |control, wakeup| {
            run_worker(
                control,
                wakeup,
                |ttl| control.receive(ttl),
                |id, epoch| fetch_artifact(&root, id, &runtime, &client, control, epoch, wakeup),
                load_session,
                transcribe,
            );
        })
    }

    fn spawn(
        wakeup: WakeupSignal,
        unload_enabled: fn() -> bool,
        run: impl FnOnce(&Control, &WakeupSignal) + Send + 'static,
    ) -> Result<Self, String> {
        let control = Arc::new(Control {
            unload_enabled,
            ..Control::new()
        });
        let exited = Arc::new(AtomicBool::new(false));
        let worker_control = Arc::clone(&control);
        let worker_exited = Arc::clone(&exited);
        let thread = thread::Builder::new()
            .name("koe-offline-speech".into())
            .spawn(move || {
                let _exit_wakeup = ExitWakeup {
                    exited: worker_exited,
                    wakeup: wakeup.clone(),
                };
                run(&worker_control, &wakeup);
            })
            .map_err(|error| format!("start offline speech worker: {error}"))?;
        Ok(Self {
            thread,
            control,
            exited,
        })
    }

    /// Queues verified download and loading of a catalog model.
    pub fn prepare(&self, model_id: &str) -> Result<(), String> {
        artifact_for(model_id)?;
        self.submit(Task::Prepare(model_id.into()))
    }

    /// Queues nonempty 16 kHz mono PCM16 audio for the prepared model.
    pub fn transcribe(&self, operation_id: u64, pcm16: Vec<i16>) -> Result<(), String> {
        self.transcribe_with_vocabulary(operation_id, pcm16, Vec::new())
    }

    /// Queues nonempty 16 kHz mono PCM16 audio with optional hot-word vocabulary hints.
    pub fn transcribe_with_vocabulary(
        &self,
        operation_id: u64,
        pcm16: Vec<i16>,
        vocabulary: Vec<String>,
    ) -> Result<(), String> {
        if pcm16.is_empty() {
            return Err("offline transcription requires nonempty 16 kHz mono PCM16 audio".into());
        }
        let vocabulary = crate::sanitize_asr_vocabulary(&vocabulary);
        self.submit(Task::Transcribe(operation_id, pcm16, vocabulary))
    }

    fn submit(&self, task: Task) -> Result<(), String> {
        let mut state = lock_unpoisoned(&self.control.state);
        if self.control.stopped.load(Ordering::Acquire) || !self.is_alive() {
            return Err("offline speech worker stopped".into());
        }
        if state.outstanding >= MAX_OUTSTANDING {
            return Err(
                "offline speech queue is full; poll completed operations before retrying".into(),
            );
        }
        if state.unload == UnloadState::Pending {
            // The host already marked this model as nonresident on switch.
            state.unload = UnloadState::Cancelled;
        }
        state.commands.push_back(Command {
            epoch: *self.control.epoch.borrow(),
            task,
        });
        state.outstanding += 1;
        self.control.command_ready.notify_one();
        Ok(())
    }

    /// Reports whether the worker thread has not exited.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        !self.exited.load(Ordering::Acquire) && !self.thread.is_finished()
    }

    /// Returns the number of operations currently occupying worker queue slots.
    #[must_use]
    pub fn outstanding(&self) -> usize {
        lock_unpoisoned(&self.control.state).outstanding
    }

    /// Cancels current and queued operations without waiting for native code.
    /// Cancellation leaves a prepared model available for subsequent audio.
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// Requests release after queued work, coalescing switches until the next submission.
    pub fn unload(&self) -> bool {
        if !(self.control.unload_enabled)() {
            return false;
        }
        let mut state = lock_unpoisoned(&self.control.state);
        if self.control.stopped.load(Ordering::Acquire) || !self.is_alive() {
            return false;
        }
        state.unload = UnloadState::Pending;
        self.control.command_ready.notify_one();
        true
    }

    /// Requests shutdown without joining the worker.
    pub fn request_stop(&self) {
        let state = lock_unpoisoned(&self.control.state);
        if !self.control.stopped.swap(true, Ordering::AcqRel) {
            self.control.command_ready.notify_one();
            drop(state);
            self.cancel();
        }
    }

    /// Reports whether any progress or terminal event is queued for [`OfflineSpeechWorker::poll`].
    #[must_use]
    pub fn has_pending_events(&self) -> bool {
        let state = lock_unpoisoned(&self.control.state);
        !state.events.is_empty() || state.residency.is_some()
    }

    /// Takes current progress and terminal events and releases their queue slots.
    #[must_use]
    pub fn poll(&self) -> Vec<OperationEvent> {
        self.poll_with_residency().0
    }

    /// Drains operations and the latest residency change (model ID, currently loaded).
    #[must_use]
    pub fn poll_with_residency(&self) -> (Vec<OperationEvent>, Option<(String, bool)>) {
        lock_unpoisoned(&self.control.state).drain()
    }
}

impl Drop for OfflineSpeechWorker {
    fn drop(&mut self) {
        self.request_stop();
    }
}

fn run_worker<S>(
    control: &Control,
    wakeup: &WakeupSignal,
    mut receive: impl FnMut(Option<Duration>) -> Option<Command>,
    fetch: impl Fn(&str, u64) -> Result<PathBuf, String>,
    load: impl Fn(&str, PathBuf) -> Result<LoadedSession<S>, String>,
    recognize: impl Fn(
        &mut Option<LoadedSession<S>>,
        &[i16],
        &[String],
        &Control,
        u64,
    ) -> Result<(String, Vec<OfflineSpeechSegment>), String>,
) {
    let mut loaded: Option<LoadedSession<S>> = None;
    let mut unloaded: Option<String> = None;
    loop {
        let ttl = (loaded.is_some() && (control.unload_enabled)()).then_some(IDLE_TTL);
        let command = receive(ttl);
        if control.stopped.load(Ordering::Acquire) {
            break;
        }
        // An idle timeout and an explicit release both wake us without a command.
        let Some(Command { task, epoch }) = command else {
            if (control.unload_enabled)() {
                if let Some(model_id) = loaded.take().map(|entry| entry.model_id) {
                    unloaded = Some(model_id.clone());
                    lock_unpoisoned(&control.state).residency =
                        Some(OfflineSpeechEvent::Unloaded { model_id });
                    wakeup.notify();
                }
            }
            continue;
        };
        let fetch = |id: &str| fetch(id, epoch);
        let event = match task {
            Task::Prepare(id) => {
                let event = handle_prepare(&mut loaded, control, epoch, id, fetch, &load);
                if matches!(event, OperationEvent::Ready { .. }) {
                    unloaded = None;
                }
                event
            }
            Task::Transcribe(operation_id, pcm16, vocabulary) => {
                // A window may already be queued when the host learns about the timeout.
                let reload = match unloaded.as_deref() {
                    Some(id) => prepare_session(&mut loaded, control, epoch, id, fetch, &load),
                    None => Ok(()),
                };
                let result = reload.and_then(|()| {
                    if let Some(model_id) = unloaded.take() {
                        lock_unpoisoned(&control.state).residency =
                            Some(OfflineSpeechEvent::Reloaded { model_id });
                    }
                    recognize(&mut loaded, &pcm16, &vocabulary, control, epoch)
                });
                match result {
                    Ok((text, segments)) => OperationEvent::Transcribed {
                        operation_id,
                        text,
                        segments,
                    },
                    Err(error) => OperationEvent::TranscriptionFailed {
                        operation_id,
                        error,
                    },
                }
            }
        };
        let mut state = lock_unpoisoned(&control.state);
        if state.unload == UnloadState::Cancelled {
            state.unload = UnloadState::Idle;
            if let Some(entry) = &loaded {
                state.residency = Some(OfflineSpeechEvent::Reloaded {
                    model_id: entry.model_id.clone(),
                });
            }
        }
        state.push(event);
        drop(state);
        wakeup.notify();
    }
}

fn handle_prepare<P, S>(
    loaded: &mut Option<S>,
    control: &Control,
    epoch: u64,
    model_id: String,
    fetch: impl FnOnce(&str) -> Result<P, String>,
    load: impl FnOnce(&str, P) -> Result<S, String>,
) -> OperationEvent {
    match prepare_session(loaded, control, epoch, &model_id, fetch, load) {
        Ok(()) => OperationEvent::Ready { model_id },
        Err(error) => OperationEvent::PreparationFailed { model_id, error },
    }
}

fn prepare_session<P, S>(
    loaded: &mut Option<S>,
    control: &Control,
    epoch: u64,
    model_id: &str,
    fetch: impl FnOnce(&str) -> Result<P, String>,
    load: impl FnOnce(&str, P) -> Result<S, String>,
) -> Result<(), String> {
    control.check(epoch)?;
    let artifact = fetch(model_id)?;
    control.check(epoch)?;
    *loaded = None;
    let session = load(model_id, artifact)?;
    control.check(epoch)?;
    *loaded = Some(session);
    Ok(())
}

fn fetch_artifact(
    root: &std::path::Path,
    model_id: &str,
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    control: &Control,
    epoch: u64,
    wakeup: &WakeupSignal,
) -> Result<PathBuf, String> {
    control.check(epoch)?;
    let artifact = artifact_for(model_id)?;
    runtime.block_on(ensure_artifact(
        root,
        &artifact,
        client,
        || control.check(epoch),
        control.cancelled(epoch),
        |downloaded_bytes| {
            lock_unpoisoned(&control.state).push(OperationEvent::Preparing {
                model_id: model_id.into(),
                downloaded_bytes,
                total_bytes: artifact.bytes,
            });
            wakeup.notify();
        },
    ))
}

struct LoadedSession<S = Session> {
    model_id: String,
    path: PathBuf,
    backend: Backend,
    session: S,
}

static PROCESS_BACKENDS_INIT: OnceLock<Result<bool, String>> = OnceLock::new();

const fn preferred_backends() -> &'static [Backend] {
    #[cfg(target_os = "macos")]
    {
        &[Backend::Metal, Backend::Cpu]
    }
    #[cfg(not(target_os = "macos"))]
    {
        &[Backend::Cpu]
    }
}

const fn initial_backend_mask() -> BackendMask {
    #[cfg(target_os = "macos")]
    {
        BackendMask::for_backend(Backend::Metal)
    }
    #[cfg(not(target_os = "macos"))]
    {
        BackendMask::for_backend(Backend::Cpu)
    }
}

fn initialize_backend_selection(
    primary: Backend,
    init_mask: BackendMask,
    mut init_backends: impl FnMut(BackendMask) -> Result<(), String>,
    mut is_available: impl FnMut(Backend) -> bool,
    mut on_fallback: impl FnMut(Backend, &str),
) -> Result<bool, String> {
    let cpu_mask = BackendMask::for_backend(Backend::Cpu);
    match init_backends(init_mask) {
        Ok(()) => Ok(true),
        Err(error) if init_mask != cpu_mask => {
            on_fallback(primary, &format!("backend init failed: {error}"));
            match init_backends(cpu_mask) {
                Ok(()) => Ok(false),
                Err(_) if is_available(Backend::Cpu) => Ok(false),
                Err(cpu_err) => Err(format!("initialize CPU speech backend: {cpu_err}")),
            }
        }
        Err(_) if is_available(Backend::Cpu) => Ok(false),
        Err(error) => Err(format!("initialize CPU speech backend: {error}")),
    }
}

fn load_session_from_candidates<S>(
    model_id: &str,
    candidates: &[Backend],
    allow_non_cpu: bool,
    mut is_available: impl FnMut(Backend) -> bool,
    mut load_for_backend: impl FnMut(Backend) -> Result<S, String>,
    mut on_fallback: impl FnMut(Backend, &str),
) -> Result<(Backend, S), String> {
    let mut last_error: Option<String> = None;
    for &backend in candidates {
        if backend != Backend::Cpu && !allow_non_cpu {
            continue;
        }
        if backend != Backend::Cpu && !is_available(backend) {
            on_fallback(backend, "backend unavailable at runtime");
            continue;
        }
        match load_for_backend(backend) {
            Ok(session) => return Ok((backend, session)),
            Err(error) => {
                if backend != Backend::Cpu {
                    on_fallback(backend, &error);
                }
                last_error = Some(error);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| format!("load {model_id}: no speech backend available")))
}

#[cfg(test)]
fn select_and_load_session<S>(
    model_id: &str,
    candidates: &[Backend],
    init_mask: BackendMask,
    init_backends: impl FnMut(BackendMask) -> Result<(), String>,
    mut is_available: impl FnMut(Backend) -> bool,
    load_for_backend: impl FnMut(Backend) -> Result<S, String>,
    mut on_fallback: impl FnMut(Backend, &str),
) -> Result<(Backend, S), String> {
    let primary = candidates.first().copied().unwrap_or(Backend::Cpu);
    let allow_non_cpu = initialize_backend_selection(
        primary,
        init_mask,
        init_backends,
        &mut is_available,
        &mut on_fallback,
    )?;
    load_session_from_candidates(
        model_id,
        candidates,
        allow_non_cpu,
        is_available,
        load_for_backend,
        on_fallback,
    )
}

fn ensure_process_backends_initialized(model_id: &str) -> Result<bool, String> {
    PROCESS_BACKENDS_INIT
        .get_or_init(|| {
            let primary = preferred_backends().first().copied().unwrap_or(Backend::Cpu);
            initialize_backend_selection(
                primary,
                initial_backend_mask(),
                |mask| {
                    transcribe_cpp::init_backends_with(None::<&Path>, mask)
                        .map_err(|error| error.to_string())
                },
                transcribe_cpp::backend_available,
                |backend, reason| {
                    eprintln!(
                        "koe-offline-speech: {backend:?} unavailable for {model_id} ({reason}); falling back to Cpu"
                    );
                },
            )
        })
        .clone()
}

fn open_session(model_id: &str, path: &Path, backend: Backend) -> Result<Session, String> {
    let model = Model::load_with(
        path,
        &ModelOptions {
            backend,
            ..Default::default()
        },
    )
    .map_err(|error| format!("load {model_id}: {error}"))?;
    model
        .session()
        .map_err(|error| format!("create {model_id} session: {error}"))
}

fn load_session(model_id: &str, path: PathBuf) -> Result<LoadedSession, String> {
    let allow_non_cpu = ensure_process_backends_initialized(model_id)?;
    let (backend, session) = load_session_from_candidates(
        model_id,
        preferred_backends(),
        allow_non_cpu,
        transcribe_cpp::backend_available,
        |backend| open_session(model_id, &path, backend),
        |backend, reason| {
            eprintln!(
                "koe-offline-speech: {backend:?} unavailable for {model_id} ({reason}); falling back to Cpu"
            );
        },
    )?;
    Ok(LoadedSession {
        model_id: model_id.to_owned(),
        path,
        backend,
        session,
    })
}

fn build_run_options(vocabulary: &[String], supports_vocabulary: bool) -> RunOptions {
    if !supports_vocabulary {
        return RunOptions::default();
    }
    RunOptions {
        vocabulary: crate::sanitize_asr_vocabulary(vocabulary),
        ..Default::default()
    }
}

fn is_metal_fallback_error(error: &transcribe_cpp::Error) -> bool {
    matches!(
        error,
        transcribe_cpp::Error::Backend(_) | transcribe_cpp::Error::OutOfMemory(_)
    )
}

fn run_with_vocab_retry<S, T>(
    session: &mut S,
    run_options: &RunOptions,
    run_once: &mut impl FnMut(&mut S, &RunOptions) -> Result<T, transcribe_cpp::Error>,
) -> Result<T, transcribe_cpp::Error> {
    match run_once(session, run_options) {
        Ok(transcript) => Ok(transcript),
        // A term matching a model-specific control token triggers InvalidArgument;
        // retry without vocabulary hints so offline transcription still completes.
        Err(transcribe_cpp::Error::InvalidArgument(_)) if !run_options.vocabulary.is_empty() => {
            run_once(session, &RunOptions::default())
        }
        Err(error) => Err(error),
    }
}

fn run_chunk_with_fallback<S, T>(
    loaded: &mut Option<LoadedSession<S>>,
    run_options: &RunOptions,
    control: &Control,
    epoch: u64,
    mut run_once: impl FnMut(&mut S, &RunOptions) -> Result<T, transcribe_cpp::Error>,
    mut reload_cpu: impl FnMut(&str, &Path) -> Result<S, String>,
    mut on_fallback: impl FnMut(&str, &transcribe_cpp::Error),
) -> Result<T, String> {
    let first_attempt = {
        let entry = loaded
            .as_mut()
            .ok_or("offline speech model is not ready; prepare a model first")?;
        run_with_vocab_retry(&mut entry.session, run_options, &mut run_once)
    };
    match first_attempt {
        Ok(transcript) => Ok(transcript),
        Err(error)
            if loaded
                .as_ref()
                .is_some_and(|entry| entry.backend == Backend::Metal)
                && is_metal_fallback_error(&error) =>
        {
            control.check(epoch)?;
            let entry = loaded
                .take()
                .ok_or("offline speech model is not ready; prepare a model first")?;
            on_fallback(&entry.model_id, &error);
            let LoadedSession {
                model_id,
                path,
                session,
                ..
            } = entry;
            // Free Metal GPU/unified memory before reloading the CPU model on OOM.
            drop(session);
            let cpu_session = reload_cpu(&model_id, &path)?;
            let entry = loaded.insert(LoadedSession {
                model_id,
                path,
                backend: Backend::Cpu,
                session: cpu_session,
            });
            run_with_vocab_retry(&mut entry.session, run_options, &mut run_once)
                .map_err(|cpu_err| format!("offline transcription failed: {cpu_err}"))
        }
        Err(error) => Err(format!("offline transcription failed: {error}")),
    }
}

fn transcribe(
    loaded: &mut Option<LoadedSession>,
    pcm16: &[i16],
    vocabulary: &[String],
    control: &Control,
    epoch: u64,
) -> Result<(String, Vec<OfflineSpeechSegment>), String> {
    control.check(epoch)?;
    let token = CancelToken::new();
    {
        let entry = loaded
            .as_mut()
            .ok_or("offline speech model is not ready; prepare a model first")?;
        entry.session.set_cancel_token(&token);
    }
    *lock_unpoisoned(&control.inference) = Some(token.clone());
    let result = recognize(loaded, pcm16, vocabulary, control, epoch, &token);
    *lock_unpoisoned(&control.inference) = None;
    if let Some(entry) = loaded.as_mut() {
        entry.session.clear_cancel_token();
    }
    result
}

fn recognize(
    loaded: &mut Option<LoadedSession>,
    pcm16: &[i16],
    vocabulary: &[String],
    control: &Control,
    epoch: u64,
    token: &CancelToken,
) -> Result<(String, Vec<OfflineSpeechSegment>), String> {
    let (chunk_samples, supports_vocabulary) = {
        let entry = loaded
            .as_ref()
            .ok_or("offline speech model is not ready; prepare a model first")?;
        let limits = entry
            .session
            .limits()
            .map_err(|error| format!("read model audio limits: {error}"))?;
        let mut chunk_samples = 30 * 16_000;
        if limits.effective_max_audio_ms > 0 {
            chunk_samples =
                chunk_samples.min((limits.effective_max_audio_ms as usize).saturating_mul(16));
        }
        (chunk_samples, entry.session.model().supports(Feature::Vocabulary))
    };
    let run_options = build_run_options(vocabulary, supports_vocabulary);
    let mut texts = Vec::new();
    let mut segments = Vec::new();
    for (index, chunk) in pcm16.chunks(chunk_samples).enumerate() {
        control.check(epoch)?;
        let samples: Vec<_> = chunk
            .iter()
            .map(|sample| f32::from(*sample) / 32768.0)
            .collect();
        let transcript = run_chunk_with_fallback(
            loaded,
            &run_options,
            control,
            epoch,
            |session, opts| session.run(&samples, opts),
            |model_id, path| {
                let mut cpu_session = open_session(model_id, path, Backend::Cpu)?;
                cpu_session.set_cancel_token(token);
                Ok(cpu_session)
            },
            |model_id, error| {
                eprintln!(
                    "koe-offline-speech: Metal inference failed for {model_id} ({error}); reloading on Cpu"
                );
            },
        )?;
        control.check(epoch)?;
        let text = transcript.text.trim();
        if !text.is_empty() {
            texts.push(text.to_owned());
        }
        let offset = (index * chunk_samples) as u64 / 16;
        segments.extend(transcript.segments.into_iter().filter_map(|segment| {
            let text = segment.text.trim().to_owned();
            (!text.is_empty()).then(|| OfflineSpeechSegment {
                start_ms: offset + segment.t0_ms.max(0) as u64,
                end_ms: offset + segment.t1_ms.max(segment.t0_ms).max(0) as u64,
                text,
            })
        }));
    }
    Ok((texts.join(" "), segments))
}

#[cfg(test)]
mod tests;
