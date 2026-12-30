//! Private DeepSeek recovery data. The provider verifies the original PCM and
//! route; the runtime owns track identity, absolute offsets and file lifetime.
use super::DualTranscriptionPlan;
use koe_client_base::atomic_fs::{
    read_private_regular_file, reject_symlink_path, write_atomic_private,
};
use koe_client_providers::{AsrCheckpoint, AsrChunk, ProviderConfig};
use koe_engine::hash::{is_valid_sha256_hex, sha256_hex, Sha256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

const DIRECTORY: &str = "cloud-asr-checkpoints";
const MAX_RECORDS: usize = 16;
const MAX_CHUNKS: usize = 2_048;
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const STORAGE_ERROR: &str = "无法安全保存转写进度，已停止后续上传。请检查本机存储后手动重试。";

// A provider's blocking write can outlive cancellation. Serialize it with
// deletion, and reject late results once this window has been superseded.
static ACTIVE: Mutex<BTreeMap<PathBuf, Weak<Window>>> = Mutex::new(BTreeMap::new());

struct Window {
    path: PathBuf,
    track: usize,
    offset_ms: u64,
    binding: String,
}

#[derive(Serialize, Deserialize)]
struct SavedChunk {
    track: usize,
    offset_ms: u64,
    index: usize,
    start_ms: u64,
    end_ms: u64,
    source: String,
    text: String,
    checksum: String,
}

impl SavedChunk {
    fn checksum(&self, record: &str) -> String {
        let mut digest = Sha256::new();
        digest.update(b"koe-deepseek-result-v1");
        digest.update(record.as_bytes());
        digest.update(self.source.as_bytes());
        for value in [
            self.track as u64,
            self.offset_ms,
            self.index as u64,
            self.start_ms,
            self.end_ms,
        ] {
            digest.update(&value.to_le_bytes());
        }
        digest.update(self.text.as_bytes());
        digest.finalize_hex()
    }
}

fn checkpoint_path(root: &Path, id: &str) -> PathBuf {
    root.join(DIRECTORY)
        .join(format!("{}.jsonl", sha256_hex(id.as_bytes())))
}

pub(in crate::processing) fn attach(
    root: &Path,
    id: &str,
    config: ProviderConfig,
    plan: Option<&DualTranscriptionPlan>,
) -> ProviderConfig {
    if config.asr_source() != "deepseek" {
        return config;
    }
    config.with_asr_checkpoint(bind_window(root, id, plan))
}

fn bind_window(root: &Path, id: &str, plan: Option<&DualTranscriptionPlan>) -> Arc<Window> {
    let (track, spec, window_ms) = plan.map_or((0, None, 0), DualTranscriptionPlan::asr_window);
    let (asset, speaker, track_ms) = spec.map_or((id, "", 0), |t| {
        (t.asset_id.as_str(), t.speaker.as_str(), t.offset_ms)
    });
    let binding = serde_json::json!([id, track, asset, speaker, track_ms, window_ms]).to_string();
    let window = Arc::new(Window {
        path: checkpoint_path(root, id),
        track,
        offset_ms: track_ms.saturating_add(window_ms),
        binding: sha256_hex(binding.as_bytes()),
    });
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    active.retain(|_, w| w.strong_count() > 0);
    active.insert(window.path.clone(), Arc::downgrade(&window));
    window
}

fn private_directory(dir: &Path, create: bool) -> io::Result<()> {
    reject_symlink_path(dir)?;
    if create {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(dir) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
    }
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

fn file_record(path: &Path) -> &str {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

fn read_chunks(path: &Path) -> io::Result<Vec<SavedChunk>> {
    reject_symlink_path(path)?;
    let bytes = match read_private_regular_file(path, MAX_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err)
            if err.kind() == io::ErrorKind::InvalidData
                && fs::symlink_metadata(path)?.is_file() =>
        {
            return Ok(Vec::new())
        }
        Err(err) => return Err(err),
    };
    // Independent lines keep all other paid results usable if one is corrupt.
    let mut total = 0usize;
    let mut chunks = Vec::new();
    for line in bytes.split(|b| *b == b'\n').take(MAX_CHUNKS) {
        let Ok(chunk) = serde_json::from_slice::<SavedChunk>(line) else {
            continue;
        };
        if chunk.offset_ms <= chunk.start_ms
            && chunk.start_ms <= chunk.end_ms
            && is_valid_sha256_hex(&chunk.source)
            && total.saturating_add(chunk.text.len()) <= MAX_TEXT_BYTES
            && chunk.checksum(file_record(path)) == chunk.checksum
        {
            total += chunk.text.len();
            chunks.push(chunk);
        }
    }
    Ok(chunks)
}

impl Window {
    fn source(&self, chunk: &AsrChunk) -> String {
        sha256_hex(format!("{}{}", self.binding, chunk.source_sha256).as_bytes())
    }

    fn with_chunks<T>(
        &self,
        chunk: &AsrChunk,
        run: impl FnOnce(Vec<SavedChunk>, String) -> io::Result<T>,
    ) -> Result<T, String> {
        let active = ACTIVE.lock().map_err(|_| STORAGE_ERROR)?;
        if !active
            .get(&self.path)
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            return Err("这次转写已取消".into());
        }
        let dir = self.path.parent().ok_or(STORAGE_ERROR)?;
        private_directory(dir, true)
            .and_then(|()| read_chunks(&self.path))
            .and_then(|mut saved| {
                let source = self.source(chunk);
                // A replacement for this window must never inherit the previous
                // window's results or be blocked by its storage consumption.
                saved.retain(|s| {
                    s.track != self.track || s.offset_ms != self.offset_ms || s.source == source
                });
                run(saved, source)
            })
            .map_err(|err| match err.kind() {
                io::ErrorKind::FileTooLarge => "转写进度已达上限，已停止后续上传。".to_owned(),
                _ => STORAGE_ERROR.to_owned(),
            })
    }
}

impl AsrCheckpoint for Window {
    fn load(&self, chunk: &AsrChunk) -> Result<Option<String>, String> {
        self.with_chunks(chunk, |saved, _| {
            let full = saved.len() >= MAX_CHUNKS
                || saved.iter().map(|s| s.text.len()).sum::<usize>() >= MAX_TEXT_BYTES;
            let found = saved
                .into_iter()
                .find(|s| {
                    s.track == self.track
                        && s.offset_ms == self.offset_ms
                        && s.index == chunk.index
                        && s.start_ms == self.offset_ms.saturating_add(chunk.start_ms)
                        && s.end_ms == self.offset_ms.saturating_add(chunk.end_ms)
                })
                .map(|s| s.text);
            if found.is_none() && full {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            Ok(found)
        })
    }

    fn save(&self, chunk: &AsrChunk, text: &str) -> Result<(), String> {
        self.with_chunks(chunk, |mut saved, source| {
            let mut next = SavedChunk {
                track: self.track,
                offset_ms: self.offset_ms,
                index: chunk.index,
                start_ms: self.offset_ms.saturating_add(chunk.start_ms),
                end_ms: self.offset_ms.saturating_add(chunk.end_ms),
                source,
                text: text.to_owned(),
                checksum: String::new(),
            };
            next.checksum = next.checksum(file_record(&self.path));
            saved.retain(|s| {
                s.track != self.track || s.offset_ms != self.offset_ms || s.index != chunk.index
            });
            saved.push(next);
            if saved.len() > MAX_CHUNKS
                || saved.iter().map(|s| s.text.len()).sum::<usize>() > MAX_TEXT_BYTES
            {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            let mut bytes = Vec::new();
            for result in saved {
                serde_json::to_writer(&mut bytes, &result)?;
                bytes.push(b'\n');
            }
            if bytes.len() > MAX_FILE_BYTES {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            write_atomic_private(&self.path, &bytes)?;
            prune(&self.path)
        })
    }
}

fn temp_record(name: &str) -> Option<&str> {
    let stem = name.strip_prefix('.')?.strip_suffix(".tmp")?;
    let (hash, suffix) = stem.split_once(".jsonl.")?;
    let (pid, seq) = suffix.split_once('.')?;
    (is_valid_sha256_hex(hash) && pid.parse::<u32>().is_ok() && seq.parse::<u64>().is_ok())
        .then_some(hash)
}

fn prune(current: &Path) -> io::Result<()> {
    let dir = current.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path == current || !entry.file_type()?.is_file() {
            continue;
        }
        // ACTIVE serializes atomic writes. Only abandoned temp files can remain.
        if entry.file_name().to_str().and_then(temp_record).is_some() {
            fs::remove_file(path)?;
        } else if path.extension().is_some_and(|s| s == "jsonl")
            && is_valid_sha256_hex(file_record(&path))
        {
            files.push((entry.metadata()?.modified()?, path));
        }
    }
    files.sort_unstable();
    let remove = files.len().saturating_sub(MAX_RECORDS - 1);
    for (_, path) in files.into_iter().take(remove) {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(crate) fn completed_chunks(root: &Path, id: &str) -> usize {
    private_directory(&root.join(DIRECTORY), false)
        .and_then(|()| read_chunks(&checkpoint_path(root, id)))
        .map_or(0, |chunks| chunks.len())
}

pub(crate) fn clear(root: &Path, id: &str) {
    let path = checkpoint_path(root, id);
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    active.remove(&path);
    let dir = root.join(DIRECTORY);
    if private_directory(&dir, false).is_err() {
        return;
    }
    if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        let _ = fs::remove_file(&path);
    }
    // An interrupted atomic rename may have left a private sibling behind.
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_str().and_then(temp_record) == Some(file_record(&path))
                && entry.file_type().is_ok_and(|ty| ty.is_file())
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("koe-deepseek-{tag}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn chunk(index: usize) -> AsrChunk {
        AsrChunk {
            source_sha256: sha256_hex(b"pcm"),
            index,
            start_ms: index as u64 * 1_000,
            end_ms: (index as u64 + 1) * 1_000,
        }
    }

    #[test]
    fn deepseek_checkpoint_atomic_fault_corrupt_line_and_late_write_are_isolated() {
        let dir = TestDir::new("fault");
        let id = "../forged-track";
        let first = bind_window(&dir.0, id, None);
        first.save(&chunk(0), "first").unwrap();
        for point in [
            FsFaultPoint::AtomicWrite,
            FsFaultPoint::AtomicSync,
            FsFaultPoint::AtomicRename,
        ] {
            let _guard = arm_fs_fault(point, 0, "private path must not leak");
            assert_eq!(first.save(&chunk(1), "next").unwrap_err(), STORAGE_ERROR);
            assert_eq!(first.load(&chunk(0)).unwrap().as_deref(), Some("first"));
            assert_eq!(first.load(&chunk(1)).unwrap(), None);
        }
        first.save(&chunk(1), "next").unwrap();
        let file = &first.path;
        assert_eq!(file.parent().unwrap(), dir.0.join(DIRECTORY));
        let saved = fs::read_to_string(file).unwrap();
        assert!(!saved.contains(id));
        write_atomic_private(file, saved.replace("first", "forged").as_bytes()).unwrap();
        let current = bind_window(&dir.0, id, None);
        assert_eq!(completed_chunks(&dir.0, id), 1);
        assert_eq!(current.load(&chunk(0)).unwrap(), None);
        assert_eq!(current.load(&chunk(1)).unwrap().as_deref(), Some("next"));
        let mut changed = chunk(1);
        changed.end_ms += 1;
        assert_eq!(current.load(&changed).unwrap(), None);
        assert!(first.save(&chunk(1), "late").is_err());
        fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_len(MAX_FILE_BYTES as u64 + 1)
            .unwrap();
        assert_eq!(current.load(&chunk(1)).unwrap(), None);
        current.save(&chunk(0), "new").unwrap();
        let abandoned = file.with_file_name(format!(".{}.jsonl.1.2.tmp", file_record(file)));
        fs::write(&abandoned, b"unfinished private content").unwrap();
        clear(&dir.0, id);
        assert!(!abandoned.exists());
        assert!(current.save(&chunk(1), "late").is_err());
        assert!(!file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn deepseek_checkpoint_private_files_never_follow_links_or_touch_foreign_paths() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = TestDir::new("permissions");
        let other = TestDir::new("foreign");
        let id = "rec";
        let window = bind_window(&dir.0, id, None);
        let folder = dir.0.join(DIRECTORY);
        symlink(&other.0, &folder).unwrap();
        assert!(window.load(&chunk(0)).is_err());
        assert!(window.save(&chunk(0), "text").is_err());
        clear(&dir.0, id);
        assert_eq!(fs::read_dir(&other.0).unwrap().count(), 0);
        fs::remove_file(&folder).unwrap();
        let window = bind_window(&dir.0, id, None);
        window.save(&chunk(0), "text").unwrap();
        assert_eq!(
            fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&window.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let target = other.0.join("untouched");
        fs::rename(&window.path, &target).unwrap();
        symlink(&target, &window.path).unwrap();
        assert!(window.load(&chunk(0)).is_err());
        assert!(window.save(&chunk(0), "replacement").is_err());
        clear(&dir.0, id);
        assert!(window.path.is_symlink());
        assert!(fs::read_to_string(target).unwrap().contains("text"));
    }

    #[test]
    fn deepseek_checkpoint_full_store_reuses_existing_but_rejects_new_uploads() {
        let dir = TestDir::new("full");
        let window = bind_window(&dir.0, "full", None);
        window.save(&chunk(0), &"x".repeat(MAX_TEXT_BYTES)).unwrap();
        assert_eq!(
            window.load(&chunk(0)).unwrap().unwrap().len(),
            MAX_TEXT_BYTES
        );
        assert!(window.load(&chunk(1)).is_err());
        let mut replaced = chunk(0);
        replaced.source_sha256 = sha256_hex(b"different");
        assert_eq!(window.load(&replaced).unwrap(), None);
    }

    #[test]
    fn deepseek_checkpoint_retention_limits_only_owned_files() {
        let dir = TestDir::new("retention");
        let folder = dir.0.join(DIRECTORY);
        private_directory(&folder, true).unwrap();
        let unrelated = folder.join("other.jsonl");
        let abandoned = folder.join(format!(".{}.jsonl.7.1.tmp", sha256_hex(b"old")));
        fs::write(&unrelated, b"unrelated").unwrap();
        fs::write(&abandoned, b"abandoned progress").unwrap();
        for index in 0..=MAX_RECORDS {
            let window = bind_window(&dir.0, &format!("record-{index}"), None);
            window.save(&chunk(0), "text").unwrap();
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), MAX_RECORDS + 1);
        assert_eq!(
            completed_chunks(&dir.0, &format!("record-{MAX_RECORDS}")),
            1
        );
        assert!(unrelated.exists());
        assert!(!abandoned.exists());
    }
}
