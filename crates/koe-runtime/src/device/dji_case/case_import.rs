use crate::command::DjiVolumeDescriptor;
use chrono::{FixedOffset, Local, TimeZone};
use koe_client_base::atomic_fs::reject_symlink_path;
use koe_client_providers::WakeupSignal;
use koe_client_services::recording_assets::{self, ImportedRecording};
use koe_engine::dji::import;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    thread::{self, JoinHandle},
};

type ImportResult = Option<(Arc<ImportedRecording>, PathBuf)>;

#[derive(Default)]
pub(super) struct ImportCache(BTreeMap<PathBuf, CachedWav>);

struct CachedWav {
    source: FileStamp,
    record: Arc<ImportedRecording>,
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[cfg(unix)]
fn file_stamp(path: &Path) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;

    let meta = fs::symlink_metadata(path).ok()?;
    (meta.is_file() && meta.ino() != 0).then(|| FileStamp {
        device: meta.dev(),
        inode: meta.ino(),
        bytes: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}

#[cfg(not(unix))]
fn file_stamp(_path: &Path) -> Option<FileStamp> {
    None
}

#[derive(Clone)]
pub(super) struct MountedCase {
    path: PathBuf,
    identity: MountIdentity,
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone, PartialEq, Eq)]
struct MountIdentity {
    #[cfg(unix)]
    filesystem: (u64, u64),
    #[cfg(not(unix))]
    created: std::time::SystemTime,
}

impl MountIdentity {
    fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self {
            #[cfg(unix)]
            filesystem: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
            #[cfg(not(unix))]
            created: metadata.created()?,
        })
    }
}

impl MountedCase {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            identity: MountIdentity::read(path)?,
            cancelled: Arc::default(),
        })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    fn is_current(&self) -> bool {
        !self.cancelled.load(Ordering::Acquire)
            && MountIdentity::read(&self.path).is_ok_and(|identity| identity == self.identity)
    }

    fn check_source(&self, file: &File) -> io::Result<()> {
        if !self.is_current() {
            return Err(io::Error::other("DJI 充电仓已拔出或更换"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if file.metadata()?.dev() != self.identity.filesystem.0 {
                return Err(io::Error::other("DJI 录音不在当前充电仓上"));
            }
        }
        #[cfg(not(unix))]
        let _ = file;
        Ok(())
    }
}

impl ImportCache {
    fn prepare(
        &mut self,
        root: &Path,
        path: &Path,
        now: u64,
        mounted: &MountedCase,
    ) -> Option<Arc<ImportedRecording>> {
        let before = file_stamp(path);
        if let Some(cached) = self.0.get(path).filter(|cached| {
            before.as_ref() == Some(&cached.source)
                && mounted.is_current()
                && recording_assets::audio_path(root, &cached.record.id)
                    .ok()
                    .and_then(|owned| fs::symlink_metadata(owned).ok())
                    .is_some_and(|meta| meta.is_file())
        }) {
            return Some(Arc::clone(&cached.record));
        }
        self.0.remove(path);
        let record = Arc::new(
            recording_assets::import_recording_checked(root, path, now, &|file| {
                mounted.check_source(file)
            })
            .ok()?,
        );
        if let Some(before) = before.filter(|stamp| file_stamp(path).as_ref() == Some(stamp)) {
            if self.0.len() >= 4096 {
                self.0.pop_first();
            }
            self.0.insert(
                path.to_owned(),
                CachedWav {
                    source: before,
                    record: Arc::clone(&record),
                },
            );
        }
        Some(record)
    }
}

struct ExitGuard {
    finished: Arc<AtomicBool>,
    wakeup: WakeupSignal,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
        self.wakeup.notify();
    }
}

pub(super) struct ImportWorker {
    mounted: MountedCase,
    results: Option<Receiver<ImportResult>>,
    pending: Arc<AtomicUsize>,
    finished: Arc<AtomicBool>,
    thread: Option<JoinHandle<ImportCache>>,
}

impl ImportWorker {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start(
        root: PathBuf,
        descriptor: Arc<DjiVolumeDescriptor>,
        named_only: bool,
        mounted: MountedCase,
        now: u64,
        offset: Option<i32>,
        mut cache: ImportCache,
        wakeup: WakeupSignal,
    ) -> std::io::Result<Self> {
        if !mounted.is_current() {
            return Err(io::Error::other("DJI 充电仓已拔出或更换"));
        }
        let active_mount = mounted.clone();
        let (send, receive) = mpsc::sync_channel(8);
        let pending = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicBool::new(false));
        let worker_pending = Arc::clone(&pending);
        let worker_finished = Arc::clone(&finished);
        let thread = thread::Builder::new()
            .name("koe-dji-import".into())
            .spawn(move || {
                // Declared before `send` so the sender drops first, making `Disconnected` visible
                // before `finished` and `wakeup.notify()` fire on exit or panic.
                let _exit_guard = ExitGuard {
                    finished: worker_finished,
                    wakeup: wakeup.clone(),
                };
                let send = send;
                let mut paths: Vec<_> = descriptor.relative_wav_paths.iter()
                    .filter(|path| !named_only || koe_engine::dji::import::is_dji_recording_path(path))
                    .collect();
                paths.sort_by_cached_key(|path| {
                    (recording_timestamp(Path::new(path), offset), *path)
                });
                for relative in paths {
                    if !active_mount.is_current() {
                        break;
                    }
                    let result = safe_wav(&descriptor.mount_path, relative)
                        .ok()
                        .and_then(|path| {
                            cache
                                .prepare(&root, &path, now, &active_mount)
                                .map(|record| (record, path))
                        });
                    if !active_mount.is_current() {
                        break;
                    }
                    worker_pending.fetch_add(1, Ordering::AcqRel);
                    if send.send(result).is_err() {
                        worker_pending.fetch_sub(1, Ordering::AcqRel);
                        break;
                    }
                    wakeup.notify();
                }
                cache
            })?;
        Ok(Self {
            mounted,
            results: Some(receive),
            pending,
            finished,
            thread: Some(thread),
        })
    }

    pub(super) fn cancel(&self) {
        self.mounted.cancel();
    }

    pub(super) fn source_is_current(&self) -> bool {
        self.mounted.is_current()
    }

    pub(super) fn has_ready_events(&self) -> bool {
        self.pending.load(Ordering::Acquire) > 0 || self.finished.load(Ordering::Acquire)
    }

    pub(super) fn try_recv(&self) -> Result<ImportResult, TryRecvError> {
        let result = self
            .results
            .as_ref()
            .ok_or(TryRecvError::Disconnected)?
            .try_recv();
        if result.is_ok() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
        result
    }

    pub(super) fn finish(mut self) -> Result<ImportCache, String> {
        self.join().ok_or_else(|| "DJI 后台导入意外停止".into())
    }

    fn join(&mut self) -> Option<ImportCache> {
        self.results.take();
        self.thread.take()?.join().ok()
    }
}

impl Drop for ImportWorker {
    fn drop(&mut self) {
        self.cancel();
        self.join();
    }
}

pub(super) fn recording_timestamp(path: &Path, offset: Option<i32>) -> Option<u64> {
    let (y, m, d, h, min, s) =
        import::parse_dji_filename_timestamp(path.file_stem()?.to_str()?)?.components();
    let epoch = if let Some(offset) = offset {
        FixedOffset::east_opt(offset)?
            .with_ymd_and_hms(y.into(), m.into(), d.into(), h.into(), min.into(), s.into())
            .earliest()?
            .timestamp()
    } else {
        Local
            .with_ymd_and_hms(y.into(), m.into(), d.into(), h.into(), min.into(), s.into())
            .earliest()?
            .timestamp()
    };
    epoch.try_into().ok()
}
fn safe_wav(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative = Path::new(relative);
    if !root.is_absolute()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || !relative
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
    {
        return Err("DJI 录音路径无效".into());
    }
    reject_symlink_path(root).map_err(|e| e.to_string())?;
    let mut path = root.to_path_buf();
    for component in relative.components() {
        path.push(component);
        reject_symlink_path(&path).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

pub(super) fn clean_verified_volume_files(
    root: &Path,
    descriptor: &DjiVolumeDescriptor,
    expected_count: Option<usize>,
    cache: &mut ImportCache,
    expected_local_sha256: impl Fn(&str, &str) -> Option<String>,
) -> Result<(std::collections::BTreeSet<String>, usize), String> {
    let mount = MountedCase::open(&descriptor.mount_path)
        .map_err(|e| format!("无法访问 DJI 充电仓：{e}"))?;
    let mut deleted_relatives = std::collections::BTreeSet::new();
    let mut preserved_count = 0usize;

    for relative in &descriptor.relative_wav_paths {
        if expected_count.is_some_and(|limit| deleted_relatives.len() >= limit) {
            preserved_count += 1;
            continue;
        }
        if !mount.is_current() {
            return Err("清理期间 DJI 充电仓已拔出或更换，已立即中止".into());
        }
        // Check (a): anti-symlink & path-confinement validation.
        let Ok(path) = safe_wav(&descriptor.mount_path, relative) else {
            preserved_count += 1;
            continue;
        };
        let Some(before_stamp) = file_stamp(&path) else {
            preserved_count += 1;
            continue;
        };
        // Check (b): stream-compute SHA-256 while verifying mount continuity.
        let Ok(digest) =
            recording_assets::hash_checked_wav(&path, &|file| mount.check_source(file))
        else {
            preserved_count += 1;
            continue;
        };
        let expected_id = format!("import-{digest}");
        // Check (c): live Koe record (or attached dji_backup lane) AND valid local WAV matching persisted SHA-256.
        let Some(expected_local_hash) = expected_local_sha256(&expected_id, &digest) else {
            preserved_count += 1;
            continue;
        };
        if recording_assets::verify_persisted_wav(root, &expected_id, &expected_local_hash).is_err()
        {
            preserved_count += 1;
            continue;
        }
        // Re-verify mount, symlink, and file stamp immediately prior to unlinking.
        if !mount.is_current()
            || reject_symlink_path(&path).is_err()
            || file_stamp(&path).as_ref() != Some(&before_stamp)
        {
            preserved_count += 1;
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => {
                deleted_relatives.insert(relative.clone());
                cache.0.remove(&path);
            }
            Err(_) => {
                preserved_count += 1;
            }
        }
    }

    Ok((deleted_relatives, preserved_count))
}
