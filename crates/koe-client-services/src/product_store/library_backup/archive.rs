//! Sequential .koebackup v1: magic, payloads, JSON manifest, its SHA-256
//! (hex), then the little-endian manifest length. Hash audio while streaming.
//! Listing reads the manifest without loading the recordings.
use super::{invalid, sync_directory, BackupEntry, LibrarySource, SqliteBackend, StoreError};
use crate::recording_assets;
use koe_client_base::atomic_fs::{
    open_regular_file_nofollow, reject_symlink_path, write_atomic_private_stream,
};
use koe_engine::hash::{is_valid_sha256_hex, sha256_hex, Sha256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"KOELIB1\n";
const TRAILER: u64 = 64 + 8;
const MAX_MANIFEST: u64 = 16 * 1024 * 1024;
const MAX_TEXT: u64 = 256 * 1024 * 1024;
const MAX_REVIEW: u64 = 16 * 1024 * 1024;
const REVIEW: &str = "daily-rollups.json";
const INVALID: &str = "备份文件不完整、版本不受支持或校验未通过";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    created: u64,
    scheduled: bool,
    include_audio: bool,
    records: usize,
    workspace: Part,
    notes: Part,
    daily: Option<Part>,
    media: Vec<Asset>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    incomplete_transcription_ids: Vec<String>,
}

impl Manifest {
    fn parts(&self) -> impl Iterator<Item = &Part> {
        [&self.workspace, &self.notes]
            .into_iter()
            .chain(&self.daily)
            .chain(self.media.iter().map(|asset| &asset.part))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    size: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    name: String,
    part: Part,
}

fn mismatch() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, INVALID)
}

fn managed_temp(name: &str) -> bool {
    let Some(name) = name.strip_prefix('.').and_then(|s| s.strip_suffix(".tmp")) else {
        return false;
    };
    let mut fields = name.rsplitn(3, '.');
    matches!((fields.next(), fields.next(), fields.next()),
        (Some(seq), Some(pid), Some(id)) if super::managed(id)
            && pid.bytes().all(|c| c.is_ascii_digit()) && pid.parse::<u32>().is_ok()
            && seq.bytes().all(|c| c.is_ascii_digit()) && seq.parse::<u64>().is_ok())
}

// Only run under the workspace writer lock. A crash can leave a partial
// private archive behind before atomic rename. Cleanup must not block opening.
pub(super) fn clean_abandoned_writes(root: &Path) {
    let Ok(dir) = super::directory(root) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(managed_temp)
            || !entry.file_type().is_ok_and(|t| t.is_file())
        {
            continue;
        }
        let path = entry.path();
        let Ok(file) = open_regular_file_nofollow(&path, u64::MAX) else {
            continue;
        };
        let mut prefix = Vec::new();
        if file
            .take(MAGIC.len() as u64)
            .read_to_end(&mut prefix)
            .is_ok()
            && MAGIC.starts_with(&prefix)
        {
            let _ = fs::remove_file(path);
        }
    }
}

pub(super) fn copy_hashed(
    mut source: impl Read,
    mut destination: impl Write,
    size: u64,
) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buf = vec![0_u8; 128 * 1024];
    let mut remaining = size;
    while remaining > 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        source.read_exact(&mut buf[..n])?;
        hash.update(&buf[..n]);
        destination.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    Ok(hash.finalize_hex())
}

fn store_part(source: impl Read, out: &mut File, size: u64) -> io::Result<Part> {
    Ok(Part {
        size,
        sha256: copy_hashed(source, out, size)?,
    })
}

fn media_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    let (id, ext) = name.rsplit_once('.').ok_or_else(mismatch)?;
    match ext {
        "wav" => recording_assets::audio_path(root, id),
        "opus" => recording_assets::opus_path(root, id),
        _ => return Err(mismatch()),
    }
    .map_err(|_| mismatch())
}

fn source_size(path: &Path) -> io::Result<Option<u64>> {
    reject_symlink_path(path)?;
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Some(m.len())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(_) => Err(mismatch()),
        Err(e) => Err(e),
    }
}

fn store_file(path: &Path, size: u64, out: &mut File) -> io::Result<Part> {
    let mut file = open_regular_file_nofollow(path, size)?;
    let before = file.metadata()?.modified()?;
    let part = store_part(&mut file, out, size)?;
    if file.metadata()?.modified()? != before || file.read(&mut [0])? != 0 {
        return Err(mismatch());
    }
    Ok(part)
}

impl LibrarySource {
    pub(super) fn write_archive(
        &self,
        path: &Path,
        created: u64,
        scheduled: bool,
        include_audio: bool,
    ) -> Result<BackupEntry, StoreError> {
        let (workspace, notes) = SqliteBackend::library_snapshot(&self.root, self.revision)?;
        if workspace.len() as u64 > MAX_TEXT || notes.len() as u64 > MAX_TEXT {
            return Err(invalid("录音文本超出当前备份格式容量"));
        }
        let review = self.root.join(REVIEW);
        let daily_size = source_size(&review)?;
        if daily_size.is_some_and(|n| n > MAX_REVIEW) {
            return Err(invalid("当日回顾数据超出备份容量"));
        }
        let mut total = (workspace.len() + notes.len()) as u64 + daily_size.unwrap_or_default();
        let mut files = Vec::new();
        if include_audio {
            for name in &self.media {
                let asset = media_path(&self.root, name)?;
                if let Some(size) = source_size(&asset)? {
                    if size == 0 {
                        return Err(invalid("音频文件为空，未创建备份"));
                    }
                    total = total.checked_add(size).ok_or_else(|| invalid(INVALID))?;
                    files.push((name, asset, size));
                }
            }
        }
        if fs2::available_space(&self.root)? < total {
            return Err(invalid("本机空间不足，无法备份录音库"));
        }
        write_atomic_private_stream(path, |out| {
            out.write_all(MAGIC)?;
            let mut manifest = Manifest {
                version: 1,
                created,
                scheduled,
                include_audio,
                records: self.records,
                workspace: store_part(workspace.as_slice(), out, workspace.len() as u64)?,
                notes: store_part(notes.as_slice(), out, notes.len() as u64)?,
                daily: daily_size
                    .map(|n| store_file(&review, n, out))
                    .transpose()?,
                media: Vec::with_capacity(files.len()),
                incomplete_transcription_ids: self.incomplete_transcription_ids.clone(),
            };
            for (name, file, size) in files {
                manifest.media.push(Asset {
                    name: name.clone(),
                    part: store_file(&file, size, out)?,
                });
            }
            let raw = serde_json::to_vec(&manifest).map_err(io::Error::other)?;
            if raw.len() as u64 > MAX_MANIFEST {
                return Err(mismatch());
            }
            out.write_all(&raw)?;
            out.write_all(sha256_hex(&raw).as_bytes())?;
            out.write_all(&(raw.len() as u64).to_le_bytes())
        })?;
        sync_directory(path.parent().ok_or_else(mismatch)?)?;
        // A valid footer alone cannot prove a good replacement for the last
        // scheduled copy. Read every payload back on the worker before rotating.
        let verified = Archive::open(path).and_then(|mut archive| {
            for part in archive.manifest.parts() {
                if copy_hashed(&mut archive.file, io::sink(), part.size)? != part.sha256 {
                    return Err(invalid(INVALID));
                }
            }
            Ok(archive.entry)
        });
        if verified.is_err() {
            let _ = fs::remove_file(path);
        }
        verified
    }
}

pub(super) struct Archive {
    pub(super) entry: BackupEntry,
    pub(super) fingerprint: String,
    manifest: Manifest,
    file: File,
}

impl Archive {
    pub(super) fn open(path: &Path) -> Result<Self, StoreError> {
        reject_symlink_path(path)?;
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("koebackup"))
        {
            return Err(invalid("请选择 .koebackup 录音库备份文件"));
        }
        let mut file = open_regular_file_nofollow(path, u64::MAX)?;
        let byte_count = file.metadata()?.len();
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        if &magic != MAGIC || byte_count < TRAILER + 8 {
            return Err(invalid(INVALID));
        }
        file.seek(SeekFrom::End(-(TRAILER as i64)))?;
        let mut hash = [0; 64];
        let mut len = [0; 8];
        file.read_exact(&mut hash)?;
        file.read_exact(&mut len)?;
        let len = u64::from_le_bytes(len);
        if len > MAX_MANIFEST || len + TRAILER + 8 > byte_count {
            return Err(invalid(INVALID));
        }
        let end = byte_count - TRAILER - len;
        file.seek(SeekFrom::Start(end))?;
        let mut raw = vec![0; len as usize];
        file.read_exact(&mut raw)?;
        let fingerprint = sha256_hex(&raw);
        if fingerprint.as_bytes() != hash {
            return Err(invalid(INVALID));
        }
        let manifest: Manifest = serde_json::from_slice(&raw).map_err(|_| invalid(INVALID))?;
        let m = &manifest;
        if m.version != 1
            || (!m.include_audio && !m.media.is_empty())
            || m.incomplete_transcription_ids.len() > m.records
            || m.workspace.size > MAX_TEXT
            || m.notes.size > MAX_TEXT
            || m.daily.as_ref().is_some_and(|p| p.size > MAX_REVIEW)
        {
            return Err(invalid(INVALID));
        }
        let mut names = BTreeSet::new();
        for asset in &m.media {
            media_path(Path::new("."), &asset.name)?;
            if !names.insert(asset.name.to_ascii_lowercase()) || asset.part.size == 0 {
                return Err(invalid(INVALID));
            }
        }
        let mut size = 8_u64;
        for part in m.parts() {
            if !is_valid_sha256_hex(&part.sha256) {
                return Err(invalid(INVALID));
            }
            size = size
                .checked_add(part.size)
                .ok_or_else(|| invalid(INVALID))?;
        }
        if size != end {
            return Err(invalid(INVALID));
        }
        file.seek(SeekFrom::Start(8))?;
        let entry = BackupEntry {
            id: path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(mismatch)?
                .to_owned(),
            path: path.to_path_buf(),
            created_epoch_sec: m.created,
            scheduled: m.scheduled,
            record_count: m.records,
            include_audio: m.include_audio,
            audio_count: m.media.len(),
            byte_count,
        };
        Ok(Self {
            entry,
            manifest,
            file,
            fingerprint,
        })
    }

    pub(super) fn text(&mut self) -> Result<(String, Vec<u8>), StoreError> {
        let mut read = |part: &Part| -> io::Result<Vec<u8>> {
            let mut data = Vec::new();
            if copy_hashed(&mut self.file, &mut data, part.size)? != part.sha256 {
                return Err(mismatch());
            }
            Ok(data)
        };
        let raw =
            String::from_utf8(read(&self.manifest.workspace)?).map_err(|_| invalid(INVALID))?;
        Ok((raw, read(&self.manifest.notes)?))
    }

    pub(super) fn transcription_guards(
        &mut self,
        workspace: &koe_engine::product::ProductWorkspace,
    ) -> Result<BTreeSet<String>, StoreError> {
        let mut guards = BTreeSet::new();
        for id in self.manifest.incomplete_transcription_ids.drain(..) {
            if workspace.record(&id).is_none() || !guards.insert(id) {
                return Err(invalid("备份转写保护与录音库不对应"));
            }
        }
        Ok(guards)
    }

    pub(super) fn extract(
        &mut self,
        target: &Path,
        allowed: &BTreeSet<String>,
    ) -> Result<Vec<(PathBuf, String)>, StoreError> {
        let mut expected = Vec::new();
        let mut unpack = |path: PathBuf, part: &Part| -> io::Result<()> {
            write_atomic_private_stream(&path, |out| {
                if copy_hashed(&mut self.file, out, part.size)? != part.sha256 {
                    return Err(mismatch());
                }
                Ok(())
            })?;
            expected.push((path, part.sha256.clone()));
            Ok(())
        };
        if let Some(daily) = &self.manifest.daily {
            unpack(target.join(REVIEW), daily)?;
        }
        fs::create_dir(target.join("audio"))?;
        for asset in &self.manifest.media {
            if !allowed.contains(&asset.name) {
                return Err(invalid("备份音频与录音库不对应"));
            }
            unpack(media_path(target, &asset.name)?, &asset.part)?;
        }
        sync_directory(&target.join("audio"))?;
        Ok(expected)
    }
}
