use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use tokio::sync::watch;
use transcribe_cpp::{Backend, BackendMask, CancelToken, Feature, Model, ModelOptions, RunOptions, Session};

use super::artifacts::{artifact_for, ensure_artifact};
use super::{OfflineSpeechEvent, OfflineSpeechSegment};
use crate::wakeup::WakeupSignal;

const MAX_OUTSTANDING: usize = 4;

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
    epoch: watch::Sender<u64>,
    stopped: AtomicBool,
    inference: Mutex<Option<CancelToken>>,
}

impl Control {
    pub(super) fn new() -> Self {
        Self {
            epoch: watch::channel(0).0,
            stopped: AtomicBool::new(false),
            inference: Mutex::new(None),
        }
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

#[derive(Default)]
struct Events {
    queue: VecDeque<OfflineSpeechEvent>,
    outstanding: usize,
}

impl Events {
    fn push(&mut self, event: OfflineSpeechEvent) {
        if matches!(event, OfflineSpeechEvent::Preparing { .. })
            && matches!(
                self.queue.back(),
                Some(OfflineSpeechEvent::Preparing { .. })
            )
        {
            self.queue.pop_back();
        }
        self.queue.push_back(event);
    }
}

enum Task {
    Prepare(String),
    Transcribe(u64, Vec<i16>, Vec<String>),
    Stop,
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
    commands: mpsc::SyncSender<Command>,
    control: Arc<Control>,
    events: Arc<Mutex<Events>>,
    exited: Arc<AtomicBool>,
}

impl OfflineSpeechWorker {
    /// Creates a worker storing only model artifacts beneath `root` and firing `wakeup` on events or exit.
    pub fn new(root: PathBuf, wakeup: WakeupSignal) -> Result<Self, String> {
        std::fs::create_dir_all(&root)
            .map_err(|error| format!("create model directory: {error}"))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("create model download runtime: {error}"))?;
        let client = crate::http_client::validated_download_client(
            std::time::Duration::from_secs(30),
            std::time::Duration::from_secs(30),
            false,
        )
        .map_err(|error| format!("create model download client: {error}"))?;
        let (commands, receiver) = mpsc::sync_channel::<Command>(MAX_OUTSTANDING);
        let control = Arc::new(Control::new());
        let events = Arc::new(Mutex::new(Events::default()));
        let exited = Arc::new(AtomicBool::new(false));
        let worker_control = Arc::clone(&control);
        let worker_events = Arc::clone(&events);
        let worker_exited = Arc::clone(&exited);
        let thread = thread::Builder::new()
            .name("koe-offline-speech".into())
            .spawn(move || {
                let _exit_wakeup = ExitWakeup {
                    exited: worker_exited,
                    wakeup: wakeup.clone(),
                };
                let mut loaded: Option<Session> = None;
                while let Ok(command) = receiver.recv() {
                    if worker_control.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let event = match command.task {
                        Task::Stop => break,
                        Task::Prepare(model_id) => handle_prepare(
                            &mut loaded,
                            &worker_control,
                            command.epoch,
                            model_id,
                            |id| {
                                fetch_artifact(
                                    &root,
                                    id,
                                    &runtime,
                                    &client,
                                    &worker_control,
                                    command.epoch,
                                    &worker_events,
                                    &wakeup,
                                )
                            },
                            load_session,
                        ),
                        Task::Transcribe(operation_id, pcm16, vocabulary) => {
                            match transcribe(
                                loaded.as_mut(),
                                &pcm16,
                                &vocabulary,
                                &worker_control,
                                command.epoch,
                            ) {
                                Ok((text, segments)) => OfflineSpeechEvent::Transcribed {
                                    operation_id,
                                    text,
                                    segments,
                                },
                                Err(error) => OfflineSpeechEvent::TranscriptionFailed {
                                    operation_id,
                                    error,
                                },
                            }
                        }
                    };
                    lock_unpoisoned(&worker_events).push(event);
                    wakeup.notify();
                }
            })
            .map_err(|error| format!("start offline speech worker: {error}"))?;
        Ok(Self {
            thread,
            commands,
            control,
            events,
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
        if self.control.stopped.load(Ordering::Acquire) {
            return Err("offline speech worker stopped".into());
        }
        let mut events = lock_unpoisoned(&self.events);
        if events.outstanding >= MAX_OUTSTANDING {
            return Err(
                "offline speech queue is full; poll completed operations before retrying".into(),
            );
        }
        let command = Command {
            epoch: *self.control.epoch.borrow(),
            task,
        };
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "offline speech queue is full".to_owned(),
                mpsc::TrySendError::Disconnected(_) => "offline speech worker stopped".to_owned(),
            })?;
        events.outstanding += 1;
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
        lock_unpoisoned(&self.events).outstanding
    }

    /// Cancels current and queued operations without waiting for native code.
    /// The loaded model remains available for subsequently submitted audio.
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// Requests shutdown without joining the worker.
    pub fn request_stop(&self) {
        if !self.control.stopped.swap(true, Ordering::AcqRel) {
            self.cancel();
            // Wake an idle receiver. If the queue is full, its next command wakes it.
            let _ = self.commands.try_send(Command {
                epoch: *self.control.epoch.borrow(),
                task: Task::Stop,
            });
        }
    }

    /// Reports whether any progress or terminal event is queued for [`OfflineSpeechWorker::poll`].
    #[must_use]
    pub fn has_pending_events(&self) -> bool {
        !lock_unpoisoned(&self.events).queue.is_empty()
    }

    /// Takes current progress and terminal events and releases their queue slots.
    #[must_use]
    pub fn poll(&self) -> Vec<OfflineSpeechEvent> {
        let mut events = lock_unpoisoned(&self.events);
        let result: Vec<_> = events.queue.drain(..).collect();
        let completed = result
            .iter()
            .filter(|event| !matches!(event, OfflineSpeechEvent::Preparing { .. }))
            .count();
        events.outstanding -= completed;
        result
    }
}

impl Drop for OfflineSpeechWorker {
    fn drop(&mut self) {
        self.request_stop();
    }
}

fn handle_prepare<P, S>(
    loaded: &mut Option<S>,
    control: &Control,
    epoch: u64,
    model_id: String,
    fetch: impl FnOnce(&str) -> Result<P, String>,
    load: impl FnOnce(&str, P) -> Result<S, String>,
) -> OfflineSpeechEvent {
    let artifact = match control.check(epoch).and_then(|()| fetch(&model_id)) {
        Ok(artifact) => artifact,
        Err(error) => return OfflineSpeechEvent::PreparationFailed { model_id, error },
    };
    if let Err(error) = control.check(epoch) {
        return OfflineSpeechEvent::PreparationFailed { model_id, error };
    }
    *loaded = None;
    match load(&model_id, artifact).and_then(|session| {
        control.check(epoch)?;
        Ok(session)
    }) {
        Ok(session) => {
            *loaded = Some(session);
            OfflineSpeechEvent::Ready { model_id }
        }
        Err(error) => OfflineSpeechEvent::PreparationFailed { model_id, error },
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_artifact(
    root: &std::path::Path,
    model_id: &str,
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    control: &Control,
    epoch: u64,
    events: &Mutex<Events>,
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
            lock_unpoisoned(events).push(OfflineSpeechEvent::Preparing {
                model_id: model_id.into(),
                downloaded_bytes,
                total_bytes: artifact.bytes,
            });
            wakeup.notify();
        },
    ))
}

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

fn select_and_load_session<S>(
    model_id: &str,
    candidates: &[Backend],
    init_mask: BackendMask,
    mut init_backends: impl FnMut(BackendMask) -> Result<(), String>,
    mut is_available: impl FnMut(Backend) -> bool,
    mut load_for_backend: impl FnMut(Backend) -> Result<S, String>,
    mut on_fallback: impl FnMut(Backend, &str),
) -> Result<(Backend, S), String> {
    let cpu_mask = BackendMask::for_backend(Backend::Cpu);
    let mut allow_non_cpu = true;
    if let Err(error) = init_backends(init_mask) {
        if init_mask != cpu_mask {
            let primary = candidates.first().copied().unwrap_or(Backend::Cpu);
            on_fallback(primary, &format!("backend init failed: {error}"));
            init_backends(cpu_mask)
                .map_err(|cpu_err| format!("initialize CPU speech backend: {cpu_err}"))?;
            allow_non_cpu = false;
        } else {
            return Err(format!("initialize CPU speech backend: {error}"));
        }
    }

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

fn load_session(model_id: &str, path: PathBuf) -> Result<Session, String> {
    let (_, session) = select_and_load_session(
        model_id,
        preferred_backends(),
        initial_backend_mask(),
        |mask| {
            transcribe_cpp::init_backends_with(None::<&std::path::Path>, mask)
                .map_err(|error| error.to_string())
        },
        transcribe_cpp::backend_available,
        |backend| {
            let model = Model::load_with(
                &path,
                &ModelOptions {
                    backend,
                    ..Default::default()
                },
            )
            .map_err(|error| format!("load {model_id}: {error}"))?;
            model
                .session()
                .map_err(|error| format!("create {model_id} session: {error}"))
        },
        |backend, reason| {
            eprintln!(
                "koe-offline-speech: {backend:?} unavailable for {model_id} ({reason}); falling back to Cpu"
            );
        },
    )?;
    Ok(session)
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

fn transcribe(
    session: Option<&mut Session>,
    pcm16: &[i16],
    vocabulary: &[String],
    control: &Control,
    epoch: u64,
) -> Result<(String, Vec<OfflineSpeechSegment>), String> {
    control.check(epoch)?;
    let session = session.ok_or("offline speech model is not ready; prepare a model first")?;
    let token = CancelToken::new();
    session.set_cancel_token(&token);
    *lock_unpoisoned(&control.inference) = Some(token);
    let result = recognize(session, pcm16, vocabulary, control, epoch);
    *lock_unpoisoned(&control.inference) = None;
    session.clear_cancel_token();
    result
}

fn recognize(
    session: &mut Session,
    pcm16: &[i16],
    vocabulary: &[String],
    control: &Control,
    epoch: u64,
) -> Result<(String, Vec<OfflineSpeechSegment>), String> {
    let limits = session
        .limits()
        .map_err(|error| format!("read model audio limits: {error}"))?;
    let mut chunk_samples = 30 * 16_000;
    if limits.effective_max_audio_ms > 0 {
        chunk_samples =
            chunk_samples.min((limits.effective_max_audio_ms as usize).saturating_mul(16));
    }
    let supports_vocabulary = session.model().supports(Feature::Vocabulary);
    let run_options = build_run_options(vocabulary, supports_vocabulary);
    let mut texts = Vec::new();
    let mut segments = Vec::new();
    for (index, chunk) in pcm16.chunks(chunk_samples).enumerate() {
        control.check(epoch)?;
        let samples: Vec<_> = chunk
            .iter()
            .map(|sample| f32::from(*sample) / 32768.0)
            .collect();
        let transcript = match session.run(&samples, &run_options) {
            Ok(transcript) => transcript,
            // A term matching a model-specific control token triggers InvalidArgument;
            // retry without vocabulary hints so offline transcription still completes.
            Err(transcribe_cpp::Error::InvalidArgument(_)) if !run_options.vocabulary.is_empty() => {
                session
                    .run(&samples, &RunOptions::default())
                    .map_err(|error| format!("offline transcription failed: {error}"))?
            }
            Err(error) => return Err(format!("offline transcription failed: {error}")),
        };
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
