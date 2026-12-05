use super::DjiVolumeDescriptor;
use chrono::{FixedOffset, Local, TimeZone};
use koe_client_base::atomic_fs::reject_symlink_path;
use koe_client_services::recording_assets::{self, ImportedRecording};
use koe_engine::dji::import;
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::{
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

impl ImportCache {
    fn prepare(&mut self, root: &Path, path: &Path, now: u64) -> Option<Arc<ImportedRecording>> {
        let before = file_stamp(path);
        if let Some(cached) = self.0.get(path).filter(|cached| {
            before.as_ref() == Some(&cached.source)
                && recording_assets::audio_path(root, &cached.record.id)
                    .ok()
                    .and_then(|owned| fs::symlink_metadata(owned).ok())
                    .is_some_and(|meta| meta.is_file())
        }) {
            return Some(Arc::clone(&cached.record));
        }
        self.0.remove(path);
        let record = Arc::new(recording_assets::import_recording(root, path, now).ok()?);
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

pub(super) struct ImportWorker {
    results: Option<Receiver<ImportResult>>,
    thread: Option<JoinHandle<ImportCache>>,
}

impl ImportWorker {
    pub(super) fn start(
        root: PathBuf,
        descriptor: Arc<DjiVolumeDescriptor>,
        now: u64,
        offset: Option<i32>,
        mut cache: ImportCache,
    ) -> std::io::Result<Self> {
        let (send, receive) = mpsc::sync_channel(8);
        let thread = thread::Builder::new()
            .name("koe-dji-import".into())
            .spawn(move || {
                let mut paths: Vec<_> = descriptor
                    .relative_wav_paths
                    .iter()
                    .map(|relative| safe_wav(&descriptor.mount_path, relative).ok())
                    .collect();
                paths.sort_by_cached_key(|path| {
                    path.as_ref()
                        .map(|path| (recording_timestamp(path, offset), path.clone()))
                });
                for path in paths {
                    let result = path.and_then(|path| {
                        cache
                            .prepare(&root, &path, now)
                            .map(|record| (record, path))
                    });
                    if send.send(result).is_err() {
                        break;
                    }
                }
                cache
            })?;
        Ok(Self {
            results: Some(receive),
            thread: Some(thread),
        })
    }

    pub(super) fn try_recv(&self) -> Result<ImportResult, TryRecvError> {
        self.results
            .as_ref()
            .ok_or(TryRecvError::Disconnected)?
            .try_recv()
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
