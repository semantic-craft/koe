//! Recovery runs under the existing workspace lock, before migrations or
//! orphan cleanup. Until the staging directory is atomically renamed, an
//! interrupted replacement always rolls back. No archive controls these paths.
use super::{
    invalid, sync_directory, ProductStore, SqliteBackend, StoreError, VerifiedRestore,
    WORKSPACE_DB_FILE,
};
use koe_client_base::atomic_fs::{
    read_regular_file_nofollow, reject_symlink_path, write_atomic_private,
};
use koe_client_base::fault_injection::{check, FsFaultPoint};
use koe_engine::product::ProductWorkspace;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const WORK: &str = ".koe-library-restore";
const RETIRED: &str = ".koe-library-retired";
const OWNER: &[u8] = b"koe-library-v1";
pub(super) const INBOX: &str = "inbox-bridge.json";
pub(super) const RETENTION: &str = "retention-settings.json";
const PARTS: [&str; 7] = [
    WORKSPACE_DB_FILE,
    "audio",
    "daily-rollups.json",
    "listening-position.json",
    "cloud-asr-checkpoints",
    RETENTION,
    INBOX,
];
const SIDECARS: [&str; 3] = [
    "workspace.db-shm",
    "workspace.db-wal",
    "workspace.db-journal",
];
const STALE: &str = "预检后录音库已变化，请重新校验备份";

#[derive(PartialEq)]
pub(super) struct MediaState(Vec<(PathBuf, u64, SystemTime)>);
pub(super) fn media_state(root: &Path) -> Result<MediaState, StoreError> {
    let dir = root.join("audio");
    reject_symlink_path(&dir)?;
    let mut files = Vec::new();
    if dir.try_exists()? {
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let path = item.path();
            if !item.file_type()?.is_file()
                || !path
                    .extension()
                    .is_some_and(|ext| ext == "wav" || ext == "opus")
            {
                return Err(invalid(
                    "音频目录中有未结束的录音或无法识别的文件，请稍后重试",
                ));
            }
            let meta = item.metadata()?;
            files.push((item.file_name().into(), meta.len(), meta.modified()?));
        }
    }
    // These files can change without advancing the workspace revision.
    for name in [RETENTION, "daily-rollups.json", INBOX] {
        let path = root.join(name);
        reject_symlink_path(&path)?;
        if path.try_exists()? {
            let meta = fs::metadata(&path)?;
            files.push((name.into(), meta.len(), meta.modified()?));
        }
    }
    files.sort_unstable();
    Ok(MediaState(files))
}

pub(super) fn candidate(root: &Path) -> Result<PathBuf, StoreError> {
    let work = root.join(WORK);
    owned(&work)?;
    let new = work.join("new");
    reject_symlink_path(&new)?;
    Ok(new)
}

pub(super) fn verify_paths(
    root: &Path,
    expected: &[(PathBuf, String)],
) -> Result<MediaState, StoreError> {
    let new = candidate(root)?;
    let mut files = Vec::with_capacity(expected.len());
    let mut allowed: BTreeSet<&Path> = expected.iter().map(|(path, _)| path.as_path()).collect();
    for folder in [&new, &new.join("audio")] {
        reject_symlink_path(folder)?;
        for item in fs::read_dir(folder)? {
            let item = item?;
            let path = item.path();
            if path == new.join("audio") && item.file_type()?.is_dir() {
                continue;
            }
            if !item.file_type()?.is_file()
                || (!allowed.remove(path.as_path()) && path != new.join(".koe-workspace.lock"))
            {
                return Err(invalid("预检后出现了额外文件，请重新校验"));
            }
            let meta = item.metadata()?;
            files.push((path, meta.len(), meta.modified()?));
        }
    }
    if !allowed.is_empty() {
        return Err(invalid("预检后缺少文件，请重新校验"));
    }
    files.sort_unstable();
    Ok(MediaState(files))
}

fn owned(path: &Path) -> Result<(), StoreError> {
    reject_symlink_path(path)?;
    if read_regular_file_nofollow(&path.join("owner"), 64)? != OWNER {
        return Err(invalid("无法确认恢复目录归属，已保留原文件"));
    }
    Ok(())
}

fn clean_retired(root: &Path) -> Result<(), StoreError> {
    let retired = root.join(RETIRED);
    reject_symlink_path(&retired)?;
    if !retired.try_exists()? {
        return Ok(());
    }
    // Delete the ownership marker last. If interrupted at any point the next
    // open sees either an owned directory or an empty one, never an orphan.
    if fs::read_dir(&retired)?.next().is_some() {
        owned(&retired)?;
        for item in fs::read_dir(&retired)? {
            let item = item?;
            if item.file_name() == "owner" {
                continue;
            }
            if item.file_type()?.is_dir() {
                fs::remove_dir_all(item.path())?;
            } else {
                fs::remove_file(item.path())?;
            }
        }
        sync_directory(&retired)?;
        fs::remove_file(retired.join("owner"))?;
    }
    fs::remove_dir(retired)?;
    Ok(())
}

// The only gap before the ownership marker is published is an empty
// directory or an interrupted atomic write of that marker.
fn clean_unstarted(work: &Path) -> Result<(), StoreError> {
    for entry in fs::read_dir(work)? {
        let entry = entry?;
        let name = entry.file_name();
        let tmp = name
            .to_str()
            .and_then(|s| s.strip_prefix(".owner."))
            .and_then(|s| s.strip_suffix(".tmp"))
            .and_then(|s| s.split_once('.'))
            .is_some_and(|(pid, seq)| pid.parse::<u32>().is_ok() && seq.parse::<u64>().is_ok());
        if !tmp
            || !entry.file_type()?.is_file()
            || !OWNER.starts_with(&read_regular_file_nofollow(&entry.path(), OWNER.len())?)
        {
            return Err(invalid("无法确认恢复目录归属，已保留原文件"));
        }
        fs::remove_file(entry.path())?;
    }
    fs::remove_dir(work)?;
    Ok(())
}

pub(super) fn stage(root: &Path) -> Result<PathBuf, StoreError> {
    clean_retired(root)?;
    let work = root.join(WORK);
    reject_symlink_path(&work)?;
    fs::create_dir(&work)?;
    let dir = work.join("new");
    let result = (|| -> io::Result<()> {
        write_atomic_private(&work.join("owner"), OWNER)?;
        fs::create_dir(&dir)?;
        fs::create_dir(work.join("previous"))?;
        sync_directory(&work)?;
        sync_directory(root)
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(work);
        return Err(error.into());
    }
    Ok(dir)
}

pub(super) fn discard(root: &Path) -> Result<(), StoreError> {
    let work = root.join(WORK);
    owned(&work)?;
    if work.join("installing").try_exists()? {
        return Err(StoreError::Unavailable);
    }
    fs::rename(&work, root.join(RETIRED))?;
    sync_directory(root)?;
    clean_retired(root)
}

fn remove_sidecars(root: &Path) -> io::Result<()> {
    for name in SIDECARS {
        let path = root.join(name);
        reject_symlink_path(&path)?;
        if path.try_exists()? {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

pub(in crate::product_store) fn recover(root: &Path) -> Result<(), StoreError> {
    super::archive::clean_abandoned_writes(root);
    clean_retired(root)?;
    let work = root.join(WORK);
    reject_symlink_path(&work)?;
    if !work.try_exists()? {
        return Ok(());
    }
    if !work.join("owner").try_exists()? {
        return clean_unstarted(&work);
    }
    owned(&work)?;
    let journal = work.join("installing");
    if journal.try_exists()? {
        let was_present: BTreeSet<String> =
            serde_json::from_slice(&read_regular_file_nofollow(&journal, 1024)?)
                .map_err(|_| invalid("恢复日志损坏，已保留原库"))?;
        if !was_present.contains(WORKSPACE_DB_FILE)
            || !was_present.iter().all(|s| PARTS.contains(&s.as_str()))
        {
            return Err(invalid("恢复日志与录音库不匹配"));
        }
        let old = work.join("previous");
        let new = work.join("new");
        reject_symlink_path(&old)?;
        reject_symlink_path(&new)?;
        if !old.is_dir() || !new.is_dir() {
            return Err(invalid("恢复日志缺少工作目录"));
        }
        for name in PARTS {
            // Older journals never owned the inbox. A new switch can only
            // replace an existing ledger, so absence always means untouched.
            if name == INBOX && !was_present.contains(name) {
                continue;
            }
            let previous = old.join(name);
            let active = root.join(name);
            let candidate = new.join(name);
            reject_symlink_path(&previous)?;
            reject_symlink_path(&active)?;
            reject_symlink_path(&candidate)?;
            let moved = previous.try_exists()?;
            if !moved && was_present.contains(name) {
                if !active.try_exists()? {
                    return Err(invalid("恢复日志所指的原文件缺失，已停止恢复"));
                }
                continue;
            }
            if name == WORKSPACE_DB_FILE {
                remove_sidecars(root)?;
            }
            if active.try_exists()? && !candidate.try_exists()? {
                fs::rename(&active, &candidate)?;
            }
            if moved {
                fs::rename(&previous, &active)?;
            }
        }
        sync_directory(root)?;
        sync_directory(&old)?;
        fs::remove_file(journal)?;
        sync_directory(&work)?;
    }
    discard(root)
}

fn swap_parts(root: &Path) -> Result<(), StoreError> {
    let work = root.join(WORK);
    let new = work.join("new");
    let old = work.join("previous");
    owned(&work)?;
    reject_symlink_path(&old)?;
    reject_symlink_path(&new)?;
    if fs::read_dir(&old)?.next().is_some() {
        return Err(invalid("恢复目录仍有未处理的文件"));
    }
    for name in SIDECARS {
        if root.join(name).try_exists()? || new.join(name).try_exists()? {
            return Err(invalid("数据库仍在使用，请关闭其他读取任务后再恢复"));
        }
    }
    let mut present = Vec::new();
    for name in PARTS {
        reject_symlink_path(&root.join(name))?;
        reject_symlink_path(&new.join(name))?;
        if name == INBOX && !new.join(name).try_exists()? {
            continue;
        }
        if root.join(name).try_exists()? {
            present.push(name);
        } else if name == INBOX {
            return Err(invalid(STALE));
        }
    }
    if !present.contains(&WORKSPACE_DB_FILE) {
        return Err(invalid(STALE));
    }
    write_atomic_private(
        &work.join("installing"),
        &serde_json::to_vec(&present).map_err(io::Error::other)?,
    )?;
    sync_directory(&work)?;
    for name in present {
        fs::rename(root.join(name), old.join(name))?;
    }
    sync_directory(&old)?;
    sync_directory(root)?;
    for name in [
        WORKSPACE_DB_FILE,
        "audio",
        "daily-rollups.json",
        RETENTION,
        INBOX,
    ] {
        if new.join(name).try_exists()? {
            check(FsFaultPoint::AtomicRename)?;
            fs::rename(new.join(name), root.join(name))?;
        }
    }
    sync_directory(&new)?;
    sync_directory(root)?;
    Ok(())
}

impl ProductStore {
    /// The OS writer lock stays in self through both SQLite connection changes.
    /// A failed installation reopens the prior database or blocks further writes.
    pub fn install_library(&mut self, verified: VerifiedRestore) -> Result<(), StoreError> {
        let prepared = verified.0;
        if self.directory != prepared.root
            || self._lock.is_none()
            || self.uncertain
            || self.readonly
        {
            return Err(StoreError::Unavailable);
        }
        let root = self.directory.clone();
        let ready = (|| {
            if prepared.revision != self.meta.revision()
                || prepared.current_media != media_state(&root)?
                || verified.1 != verify_paths(&root, &prepared.expected)?
            {
                return Err(invalid(STALE));
            }
            self.backend.checkpoint()?;
            SqliteBackend::create_in_memory_readonly(&ProductWorkspace::new())
        })();
        let empty = match ready {
            Ok(backend) => backend,
            Err(e) => {
                let _ = prepared.cancel();
                return Err(e);
            }
        };
        self.uncertain = true;
        drop(std::mem::replace(&mut self.backend, empty));
        let result = (|| -> Result<Self, StoreError> {
            swap_parts(&root)?;
            let next = Self::load_exclusive(&root, None)?;
            check(FsFaultPoint::StoreDirSync)?;
            fs::rename(root.join(WORK), root.join(RETIRED))?;
            Ok(next)
        })();
        match result {
            Ok(mut next) => {
                next._lock = self._lock.take();
                *self = next;
                if let Err(e) = sync_directory(&root) {
                    self.uncertain = true;
                    return Err(StoreError::CommitUncertain(e));
                }
                let _ = clean_retired(&root);
                Ok(())
            }
            Err(error) => {
                recover(&root)?;
                let mut original = Self::load_exclusive(&root, None)?;
                original._lock = self._lock.take();
                *self = original;
                Err(error)
            }
        }
    }
}
