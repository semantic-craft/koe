//! Portable library backups. Archive bytes can only populate a new workspace
//! through the existing codec and schema. The running writer owns installation.
mod archive;
mod restore;

use super::error::invalid;
use super::migrate::sync_directory;
use super::sqlite::SqliteBackend;
use super::{codec, ProductStore, ProviderConfiguration, RecordHeader, StoreError, WORKSPACE_DB_FILE};
use archive::Archive;
use koe_client_base::atomic_fs::{open_regular_file_nofollow, reject_symlink_path};
use koe_engine::hash::sha256_hex;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(super) use restore::recover;
const DIRECTORY: &str = "library-backups";

/// One managed archive. Header counts are validated again against the actual data before restore.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupEntry {
    /// File name within the managed directory.
    pub id: String,
    /// Read-only source for native export and restore.
    pub path: PathBuf,
    /// Completion request time.
    pub created_epoch_sec: u64,
    /// Scheduled copies alone are subject to rotation.
    pub scheduled: bool,
    /// Includes physical records in the trash.
    pub record_count: usize,
    /// Whether locally present audio was requested.
    pub include_audio: bool,
    /// Count of archived audio files.
    pub audio_count: usize,
    /// Exact disk size including the manifest.
    pub byte_count: u64,
}

/// Immutable job inputs detached from the live SQLite writer.
pub struct LibrarySource {
    root: PathBuf,
    revision: u64,
    records: usize,
    media: BTreeSet<String>,
    incomplete_transcription_ids: Vec<String>,
}

/// Local-only options for rebuilding an imported library. Never sent to the archive writer.
pub struct RestoreTarget {
    root: PathBuf,
    revision: u64,
    records: usize,
    provider: ProviderConfiguration,
    auto_connect: bool,
}

/// Private candidate, already decoded and indexed. A token is single-use within
/// the current runtime and bound to the destination revision and archive.
pub struct PreparedRestore {
    root: PathBuf,
    revision: u64,
    expected: Vec<(PathBuf, String)>,
    current_media: restore::MediaState,
    /// Source audio that must remain protected even after a later summary.
    pub incomplete_transcription_ids: BTreeSet<String>,
    /// Validated backup counts and timestamp.
    pub entry: BackupEntry,
    /// Opaque value for the native confirmation.
    pub token: String,
    /// Number of physical records the operation will replace.
    pub current_record_count: usize,
}

/// Result of rechecking a prepared workspace off the host thread.
pub struct VerifiedRestore(PreparedRestore, restore::MediaState);

fn directory(root: &Path) -> Result<PathBuf, StoreError> {
    let dir = root.join(DIRECTORY);
    reject_symlink_path(&dir)?;
    Ok(dir)
}

fn managed(id: &str) -> bool {
    id.strip_prefix("koe-")
        .and_then(|s| s.strip_suffix(".koebackup"))
        .and_then(|s| s.split_once('-'))
        .is_some_and(|(now, index)| {
            !now.is_empty()
                && now.bytes().all(|b| b.is_ascii_digit())
                && index.len() == 4
                && index.bytes().all(|b| b.is_ascii_digit())
        })
}

/// Enumerates only the app's managed backups. Invalid files never take part in
/// retention and can still be diagnosed explicitly through the native picker.
pub fn list(root: &Path) -> Result<Vec<BackupEntry>, StoreError> {
    let dir = directory(root)?;
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for file in fs::read_dir(dir)? {
        let file = file?;
        if !file.file_type()?.is_file() || !file.file_name().to_str().is_some_and(managed) {
            continue;
        }
        if let Ok(archive) = Archive::open(&file.path()) {
            entries.push(archive.entry);
        }
    }
    entries.sort_by(|a, b| (b.created_epoch_sec, &b.id).cmp(&(a.created_epoch_sec, &a.id)));
    Ok(entries)
}

/// Deletes one confirmed managed entry, never an imported source file.
pub fn delete(root: &Path, id: &str) -> Result<(), StoreError> {
    if !managed(id) {
        return Err(invalid("请选择本机备份列表中的文件"));
    }
    let dir = directory(root)?;
    let path = dir.join(id);
    reject_symlink_path(&path)?;
    fs::remove_file(path)?;
    sync_directory(&dir)?;
    Ok(())
}

impl ProductStore {
    fn backup_inputs(
        &self,
    ) -> Result<(&Path, impl ExactSizeIterator<Item = &RecordHeader>), StoreError> {
        if self.readonly || self.uncertain || self._lock.is_none() {
            return Err(StoreError::Unavailable);
        }
        Ok((&self.directory, self.headers.values()))
    }

    // Reopen through the same read APIs used by the host. A decodable database
    // alone does not prove that editions, source history or progress can load.
    fn validate_staged_library(target: &Path) -> Result<BTreeSet<String>, StoreError> {
        let candidate = Self::open(target)?;
        let mut allowed = BTreeSet::new();
        let mut checked = BTreeSet::new();
        for header in candidate.headers.values() {
            allowed.extend(header.owned_audio_filenames());
            let id = header.id();
            if let Some(note) = candidate.voice_note_for_record(id) {
                if checked.insert(note.note_id.as_str()) {
                    candidate.voice_note_history(id)?;
                    if let Some(visible) = note
                        .members
                        .iter()
                        .find_map(|m| candidate.voice_note_entry_id(&m.record_id))
                    {
                        candidate.voice_note_edition(visible)?;
                        candidate.voice_note_progress(visible)?;
                    }
                }
            }
        }
        candidate.backend.load_workspace()?;
        candidate.backend.checkpoint()?;
        Ok(allowed)
    }
}

impl LibrarySource {
    /// Capture only guards still owned by this library. Purged IDs must not leave the device.
    pub fn capture(
        store: &ProductStore,
        incomplete_transcription_ids: &BTreeSet<String>,
    ) -> Result<Self, StoreError> {
        let (root, headers) = store.backup_inputs()?;
        let state = store.state();
        Ok(LibrarySource {
            root: root.to_owned(),
            revision: state.revision,
            records: headers.len(),
            incomplete_transcription_ids: incomplete_transcription_ids
                .iter()
                .filter(|id| store.record_header(id).is_some())
                .cloned()
                .collect(),
            media: headers
                .flat_map(RecordHeader::owned_audio_filenames)
                .collect(),
        })
    }
}

impl TryFrom<&ProductStore> for RestoreTarget {
    type Error = StoreError;

    /// Captures the target's settings and revision for a non-destructive preview.
    fn try_from(store: &ProductStore) -> Result<Self, Self::Error> {
        let (root, headers) = store.backup_inputs()?;
        let state = store.state();
        Ok(RestoreTarget {
            root: root.to_owned(),
            revision: state.revision,
            records: headers.len(),
            provider: state.provider.clone(),
            auto_connect: state.ble_auto_connect,
        })
    }
}

impl LibrarySource {
    /// Creates a private, atomic, versioned archive. No raw database pages or unrelated files.
    pub fn create(
        self,
        now: u64,
        scheduled: bool,
        include_audio: bool,
    ) -> Result<BackupEntry, StoreError> {
        let dir = directory(&self.root)?;
        fs::create_dir_all(&dir)?;
        for i in 0..10_000 {
            let path = dir.join(format!("koe-{now}-{i:04}.koebackup"));
            if !path.try_exists()? {
                return self.write_archive(&path, now, scheduled, include_audio);
            }
        }
        Err(invalid("无法分配新备份文件名"))
    }
}

impl RestoreTarget {
    /// Reconstructs a complete candidate from the selected file without touching live data.
    pub fn prepare(self, path: &Path, nonce: &str) -> Result<PreparedRestore, StoreError> {
        let mut archive = Archive::open(path)?;
        if fs2::available_space(&self.root)? < archive.entry.byte_count {
            return Err(invalid("本机空间不足，无法预检备份"));
        }
        let (raw, notes) = archive.text()?;
        let workspace = codec::decode_workspace(
            &raw,
            Some((&self.provider, self.auto_connect, self.revision)),
        )?;
        if workspace.records().len() != archive.entry.record_count || workspace.has_pending_work() {
            return Err(invalid("备份记录数不符或有未结束的操作"));
        }
        let incomplete_transcription_ids = archive.transcription_guards(&workspace)?;
        let target = restore::stage(&self.root)?;
        let result = (|| {
            let database = target.join(WORKSPACE_DB_FILE);
            let mut db = SqliteBackend::create_fresh(&database, &workspace)?;
            db.restore_library_notes(&notes)?;
            db.checkpoint_and_verify_integrity()?;
            drop(db);
            drop(workspace);
            let allowed = ProductStore::validate_staged_library(&target)?;
            let mut expected = archive.extract(&target, &allowed)?;
            let digest = file_digest(&database)?;
            expected.push((database, digest));
            sync_directory(&target)?;
            let token =
                sha256_hex(format!("{}:{}:{nonce}", archive.fingerprint, self.revision).as_bytes());
            Ok(PreparedRestore {
                current_media: restore::media_state(&self.root)?,
                root: self.root.clone(),
                revision: self.revision,
                expected,
                incomplete_transcription_ids,
                entry: archive.entry,
                token,
                current_record_count: self.records,
            })
        })();
        if result.is_err() {
            let _ = restore::discard(&self.root);
        }
        result
    }
}

fn file_digest(path: &Path) -> io::Result<String> {
    reject_symlink_path(path)?;
    let file = open_regular_file_nofollow(path, u64::MAX)?;
    let len = file.metadata()?.len();
    archive::copy_hashed(file, io::sink(), len)
}

impl PreparedRestore {
    /// Removes a candidate before any attempt to install it.
    pub fn cancel(self) -> Result<(), StoreError> {
        restore::discard(&self.root)
    }

    /// Stage the local retention policy and optional inbox ledger reset with the
    /// candidate. Both settings files are built locally, never unpacked from an archive.
    pub fn with_local_settings(
        mut self,
        retention: &[u8],
        inbox: Option<&[u8]>,
    ) -> Result<Self, StoreError> {
        let result = (|| -> Result<(), StoreError> {
            let target = restore::candidate(&self.root)?;
            for (name, bytes) in [
                (restore::RETENTION, Some(retention)),
                (restore::INBOX, inbox),
            ] {
                if let Some(bytes) = bytes {
                    let path = target.join(name);
                    koe_client_base::atomic_fs::write_atomic_private(&path, bytes)?;
                    self.expected.push((path, sha256_hex(bytes)));
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = self.cancel();
            return Err(e);
        }
        Ok(self)
    }

    /// Re-reads independently staged data, including the rebuilt database and every audio asset.
    pub fn verify(self) -> Result<VerifiedRestore, StoreError> {
        let result = restore::verify_paths(&self.root, &self.expected).and_then(|state| {
            self.expected
                .iter()
                .try_for_each(|(path, digest)| -> Result<(), StoreError> {
                    if &file_digest(path)? != digest {
                        return Err(invalid("预检后的备份文件已变化，请重新校验"));
                    }
                    Ok(())
                })?;
            Ok(state)
        });
        match result {
            Ok(state) => Ok(VerifiedRestore(self, state)),
            Err(e) => {
                let _ = self.cancel();
                Err(e)
            }
        }
    }
}

impl VerifiedRestore {
    /// Cancels a verified restore if the host is no longer idle.
    pub fn cancel(self) -> Result<(), StoreError> {
        self.0.cancel()
    }
}
