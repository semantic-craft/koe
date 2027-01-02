use koe_client_base::{
    atomic_fs::{reject_symlink_path, write_atomic},
    fault_injection::{check, FsFaultPoint},
};
use koe_client_services::recording_assets;
use koe_engine::{
    hash::Sha256,
    session::{OfflinePullStaging, StagedOfflineMeta},
    transport::OPUS_FRAME_BYTES,
    wav::{OpusDecoderFactory, OpusWave, WavCapacityExceeded, ASR_SAMPLE_RATE, WAV_SAMPLE_RATE},
    AllDayVadSegmenter, SegmentDecision, VadSegmenterConfig,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

const STAGING_DIR_NAME: &str = ".bean-pull-staging";
const STAGING_META_VERSION: u32 = 1;
const STAGING_IO_BUF_BYTES: usize = 64 * 1024;
const OFFLINE_RUNT_SLICES: u32 = 750;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct PersistedPartMeta {
    version: u32,
    file_id: u32,
    expected_wire_bytes: u32,
    received_slices: u32,
    marks_ms: Vec<u64>,
}

struct ActivePartWriter {
    file_id: u32,
    writer: BufWriter<File>,
    persisted_slices: u32,
    last_meta: Option<(u32, Vec<u64>)>,
}

pub(super) struct DiskBeanPullStaging {
    root: PathBuf,
    pub(super) owner: String,
    active: Mutex<Option<ActivePartWriter>>,
    revision: AtomicU64,
    #[cfg(test)]
    pub(super) loads: AtomicU64,
}

impl DiskBeanPullStaging {
    pub(super) fn new(root: PathBuf, owner: &str) -> Self {
        Self {
            root,
            owner: owner.to_owned(),
            active: Mutex::new(None),
            revision: AtomicU64::new(1),
            #[cfg(test)]
            loads: AtomicU64::new(0),
        }
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    pub(super) fn open_part_reader(&self, file_id: u32) -> Result<BufReader<File>, String> {
        let part_path = self.part_path(file_id);
        reject_symlink_path(&part_path).map_err(|e| format!("无法读取暂存录音：{e}"))?;
        let file = File::open(&part_path).map_err(|e| format!("无法读取暂存录音：{e}"))?;
        Ok(BufReader::with_capacity(STAGING_IO_BUF_BYTES, file))
    }



    fn bump_revision(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    fn staging_dir(&self) -> PathBuf {
        self.root.join(STAGING_DIR_NAME)
    }

    fn for_each_part(root: &Path, mut visit: impl FnMut(&str, u32)) {
        let dir = root.join(STAGING_DIR_NAME);
        if reject_symlink_path(&dir).is_err() {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some((owner, id)) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".part")?.split_once('.'))
            else {
                continue;
            };
            if owner.is_empty() || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            if let Ok(id) = id.parse() {
                visit(owner, id);
            }
        }
    }

    pub(super) fn part_ids(&self) -> BTreeSet<u32> {
        let mut ids = BTreeSet::new();
        Self::for_each_part(&self.root, |owner, id| {
            if owner == self.owner {
                ids.insert(id);
            }
        });
        ids
    }

    pub(super) fn all_owner_part_ids(root: &Path) -> BTreeMap<String, BTreeSet<u32>> {
        let mut by_owner = BTreeMap::<String, BTreeSet<u32>>::new();
        Self::for_each_part(root, |owner, id| {
            if !owner.starts_with("unknown-") {
                by_owner.entry(owner.to_owned()).or_default().insert(id);
            }
        });
        by_owner
    }

    pub(super) fn part_path(&self, file_id: u32) -> PathBuf {
        self.staging_dir()
            .join(format!("{}.{file_id}.part", self.owner))
    }

    fn meta_path(&self, file_id: u32) -> PathBuf {
        self.staging_dir()
            .join(format!("{}.{file_id}.part.meta", self.owner))
    }

    fn ensure_staging_dir(&self) -> Result<PathBuf, String> {
        let dir = self.staging_dir();
        reject_symlink_path(&dir).map_err(|e| e.to_string())?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    fn read_persisted_meta(&self, file_id: u32) -> Result<Option<PersistedPartMeta>, String> {
        let meta_path = self.meta_path(file_id);
        reject_symlink_path(&meta_path).map_err(|e| e.to_string())?;
        let bytes = match fs::read(&meta_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let Ok(parsed) = serde_json::from_slice::<PersistedPartMeta>(&bytes) else {
            return Ok(None);
        };
        if parsed.version != STAGING_META_VERSION || parsed.file_id != file_id {
            return Ok(None);
        }
        Ok(Some(parsed))
    }

    fn write_persisted_meta(
        &self,
        file_id: u32,
        expected_wire_bytes: u32,
        received_slices: u32,
        marks_ms: &[u64],
    ) -> Result<(), String> {
        let _ = self.ensure_staging_dir()?;
        let meta_path = self.meta_path(file_id);
        let payload = PersistedPartMeta {
            version: STAGING_META_VERSION,
            file_id,
            expected_wire_bytes,
            received_slices,
            marks_ms: marks_ms.to_vec(),
        };
        let json = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        write_atomic(&meta_path, &json).map_err(|e| e.to_string())
    }

    fn open_part_file(&self, file_id: u32) -> Result<File, String> {
        let _ = self.ensure_staging_dir()?;
        let part_path = self.part_path(file_id);
        reject_symlink_path(&part_path).map_err(|e| e.to_string())?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&part_path).map_err(|e| e.to_string())
    }

    fn clamp_marks_to_slices(marks: &[u64], disk_slices: u32) -> Vec<u64> {
        let limit_ms = u64::from(disk_slices).saturating_mul(20);
        let mut out: Vec<u64> = marks
            .iter()
            .copied()
            .filter(|&m| m < limit_ms)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

impl OfflinePullStaging for DiskBeanPullStaging {
    fn load(&self, file_id: u32) -> Result<Option<StagedOfflineMeta>, String> {
        #[cfg(test)]
        self.loads.fetch_add(1, Ordering::Relaxed);
        if file_id == 0 {
            return Ok(None);
        }
        {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(writer) = active.as_mut().filter(|w| w.file_id == file_id) {
                writer.writer.flush().map_err(|e| e.to_string())?;
            }
        }
        let part_path = self.part_path(file_id);
        reject_symlink_path(&part_path).map_err(|e| e.to_string())?;
        let part_meta = match fs::symlink_metadata(&part_path) {
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    return Err("暂存分片路径不是常规文件".into());
                }
                Some(meta.len())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        let persisted_meta = self.read_persisted_meta(file_id)?;
        if part_meta.is_none() && persisted_meta.is_none() {
            return Ok(None);
        }
        let disk_slices = u32::try_from(part_meta.unwrap_or(0) / (OPUS_FRAME_BYTES as u64))
            .unwrap_or(u32::MAX);
        let expected_wire_bytes = persisted_meta
            .as_ref()
            .map_or(0, |m| m.expected_wire_bytes);
        let marks_ms = persisted_meta
            .as_ref()
            .map_or_else(Vec::new, |m| Self::clamp_marks_to_slices(&m.marks_ms, disk_slices));
        if disk_slices == 0 && expected_wire_bytes == 0 && marks_ms.is_empty() {
            return Ok(None);
        }
        Ok(Some(StagedOfflineMeta {
            file_id,
            expected_wire_bytes,
            received_slices: disk_slices,
            marks_ms,
        }))
    }

    fn reconcile_head(
        &self,
        file_id: u32,
        expected_wire_bytes: u32,
    ) -> Result<StagedOfflineMeta, String> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(mut prev) = active.take() {
            let _ = prev.writer.flush();
        }
        let existing_meta = self.read_persisted_meta(file_id)?;
        let size_mismatch = existing_meta.as_ref().is_some_and(|m| {
            m.expected_wire_bytes > 0
                && expected_wire_bytes > 0
                && m.expected_wire_bytes != expected_wire_bytes
        });
        let mut part_file = self.open_part_file(file_id)?;
        let (disk_slices, marks_ms, eff_expected) = if size_mismatch {
            part_file.set_len(0).map_err(|e| e.to_string())?;
            part_file
                .seek(SeekFrom::Start(0))
                .map_err(|e| e.to_string())?;
            (0u32, Vec::new(), expected_wire_bytes)
        } else {
            let raw_len = part_file.metadata().map_err(|e| e.to_string())?.len();
            let slices =
                u32::try_from(raw_len / (OPUS_FRAME_BYTES as u64)).unwrap_or(u32::MAX);
            let clean_len = u64::from(slices) * (OPUS_FRAME_BYTES as u64);
            if raw_len != clean_len {
                part_file.set_len(clean_len).map_err(|e| e.to_string())?;
            }
            part_file
                .seek(SeekFrom::Start(clean_len))
                .map_err(|e| e.to_string())?;
            let marks = existing_meta
                .as_ref()
                .map_or_else(Vec::new, |m| Self::clamp_marks_to_slices(&m.marks_ms, slices));
            let expected = if expected_wire_bytes > 0 {
                expected_wire_bytes
            } else {
                existing_meta.map_or(0, |m| m.expected_wire_bytes)
            };
            (slices, marks, expected)
        };
        self.write_persisted_meta(file_id, eff_expected, disk_slices, &marks_ms)?;
        *active = Some(ActivePartWriter {
            file_id,
            writer: BufWriter::with_capacity(STAGING_IO_BUF_BYTES, part_file),
            persisted_slices: disk_slices,
            last_meta: Some((eff_expected, marks_ms.clone())),
        });
        self.bump_revision();
        Ok(StagedOfflineMeta {
            file_id,
            expected_wire_bytes: eff_expected,
            received_slices: disk_slices,
            marks_ms,
        })
    }

    fn append_slices(
        &self,
        file_id: u32,
        expected_wire_bytes: u32,
        raw_opus_frames: &[u8],
        marks_ms: &[u64],
        marks_changed: bool,
    ) -> Result<u32, String> {
        if !raw_opus_frames.len().is_multiple_of(OPUS_FRAME_BYTES) {
            return Err("离线 Opus 分片长度未按 160 字节对齐".into());
        }
        check(FsFaultPoint::CaptureAssetAppend).map_err(|e| e.to_string())?;

        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let needs_open = active.as_ref().is_none_or(|w| w.file_id != file_id);
        if needs_open {
            if let Some(mut prev) = active.take() {
                let _ = prev.writer.flush();
            }
            let mut part_file = self.open_part_file(file_id)?;
            let raw_len = part_file.metadata().map_err(|e| e.to_string())?.len();
            let slices =
                u32::try_from(raw_len / (OPUS_FRAME_BYTES as u64)).unwrap_or(u32::MAX);
            let clean_len = u64::from(slices) * (OPUS_FRAME_BYTES as u64);
            if raw_len != clean_len {
                part_file.set_len(clean_len).map_err(|e| e.to_string())?;
            }
            part_file
                .seek(SeekFrom::Start(clean_len))
                .map_err(|e| e.to_string())?;
            let existing = self.read_persisted_meta(file_id)?;
            let last_meta = existing.map(|m| (m.expected_wire_bytes, m.marks_ms));
            *active = Some(ActivePartWriter {
                file_id,
                writer: BufWriter::with_capacity(STAGING_IO_BUF_BYTES, part_file),
                persisted_slices: slices,
                last_meta,
            });
        }
        let Some(writer) = active.as_mut() else {
            return Err("暂存写入器初始化失败".into());
        };
        let added_slices =
            u32::try_from(raw_opus_frames.len() / OPUS_FRAME_BYTES).unwrap_or(u32::MAX);
        let next_slices = writer.persisted_slices.saturating_add(added_slices);
        let meta_path = self.meta_path(file_id);
        let expected_changed = expected_wire_bytes > 0
            && writer
                .last_meta
                .as_ref()
                .is_none_or(|(exp, _)| *exp != expected_wire_bytes);
        if marks_changed || expected_changed || !meta_path.is_file() {
            self.write_persisted_meta(file_id, expected_wire_bytes, next_slices, marks_ms)?;
            writer.last_meta = Some((expected_wire_bytes, marks_ms.to_vec()));
        }
        writer
            .writer
            .write_all(raw_opus_frames)
            .map_err(|e| e.to_string())?;
        writer.writer.flush().map_err(|e| e.to_string())?;
        writer.persisted_slices = next_slices;
        self.bump_revision();
        Ok(next_slices)
    }

    fn flush_checkpoint(
        &self,
        file_id: u32,
        expected_wire_bytes: u32,
        marks_ms: &[u64],
    ) -> Result<(), String> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(writer) = active.as_mut().filter(|w| w.file_id == file_id) {
            writer.writer.flush().map_err(|e| e.to_string())?;
            writer
                .writer
                .get_ref()
                .sync_data()
                .map_err(|e| e.to_string())?;
            let meta_path = self.meta_path(file_id);
            let meta_matches = writer
                .last_meta
                .as_ref()
                .is_some_and(|(exp, m)| *exp == expected_wire_bytes && m.as_slice() == marks_ms);
            if !meta_matches || !meta_path.is_file() {
                self.write_persisted_meta(
                    file_id,
                    expected_wire_bytes,
                    writer.persisted_slices,
                    marks_ms,
                )?;
                writer.last_meta = Some((expected_wire_bytes, marks_ms.to_vec()));
            }
            self.bump_revision();
            return Ok(());
        }
        drop(active);
        let part_path = self.part_path(file_id);
        if part_path.is_file() {
            let file = File::open(&part_path).map_err(|e| e.to_string())?;
            let slices = u32::try_from(
                file.metadata().map_err(|e| e.to_string())?.len() / (OPUS_FRAME_BYTES as u64),
            )
            .unwrap_or(u32::MAX);
            file.sync_data().map_err(|e| e.to_string())?;
            if !self.meta_path(file_id).is_file() {
                self.write_persisted_meta(file_id, expected_wire_bytes, slices, marks_ms)?;
            }
            self.bump_revision();
        }
        Ok(())
    }

    fn discard(&self, file_id: u32) -> Result<(), String> {
        {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if active.as_ref().is_some_and(|w| w.file_id == file_id) {
                if let Some(mut prev) = active.take() {
                    let _ = prev.writer.flush();
                }
            }
        }
        for path in [self.part_path(file_id), self.meta_path(file_id)] {
            if let Ok(meta) = fs::symlink_metadata(&path) {
                if meta.file_type().is_symlink() {
                    return Err(format!("refusing to unlink symlink {}", path.display()));
                }
            }
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        self.bump_revision();
        Ok(())
    }
}

struct TempAssetGuard {
    path: PathBuf,
    armed: bool,
}

impl TempAssetGuard {
    fn create_in(audio_dir: &Path, target_name: &str) -> io::Result<(Self, File)> {
        static NEXT_TMP: AtomicU64 = AtomicU64::new(1);
        fs::create_dir_all(audio_dir)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
            let tmp = audio_dir.join(format!(".{target_name}.{pid}.{seq}.tmp"));
            match options.open(&tmp) {
                Ok(file) => {
                    return Ok((
                        Self {
                            path: tmp,
                            armed: true,
                        },
                        file,
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "无法分配音频临时文件",
        ))
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempAssetGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct Sha256Sink {
    sha: Sha256,
    written: u64,
}

impl Sha256Sink {
    fn new() -> Self {
        Self {
            sha: Sha256::new(),
            written: 0,
        }
    }

    fn finalize_hex(self) -> String {
        self.sha.finalize_hex()
    }
}

impl Write for Sha256Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sha.update(buf);
        self.written = self.written.saturating_add(buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct HashingWriter<W> {
    inner: W,
    sha: Sha256,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            sha: Sha256::new(),
        }
    }

    fn finish(mut self) -> io::Result<(W, String)> {
        self.inner.flush()?;
        Ok((self.inner, self.sha.finalize_hex()))
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.sha.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct CheckedStagedWavWriter {
    audio_dir: PathBuf,
    target_name: String,
    staged: Option<(TempAssetGuard, File)>,
}

impl CheckedStagedWavWriter {
    fn new(target: &Path) -> Result<Self, String> {
        reject_symlink_path(target).map_err(|e| format!("录音保存失败：{e}"))?;
        let audio_dir = target
            .parent()
            .ok_or_else(|| "无效音频目录".to_string())?
            .to_path_buf();
        let target_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "无效音频文件名".to_string())?
            .to_owned();
        Ok(Self {
            audio_dir,
            target_name,
            staged: None,
        })
    }

    fn finish(mut self, target: &Path) -> Result<bool, String> {
        let save_err = |e: io::Error| format!("录音保存失败：{e}");
        let Some((mut guard, file)) = self.staged.take() else {
            return Ok(false);
        };
        check(FsFaultPoint::AtomicSync).map_err(save_err)?;
        file.sync_all().map_err(save_err)?;
        drop(file);
        check(FsFaultPoint::AtomicRename).map_err(save_err)?;
        fs::rename(&guard.path, target).map_err(save_err)?;
        guard.disarm();
        File::open(&self.audio_dir)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("录音落盘未完成：{e}"))?;
        Ok(true)
    }
}

impl Write for CheckedStagedWavWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.staged.is_none() {
            self.staged = Some(TempAssetGuard::create_in(
                &self.audio_dir,
                &self.target_name,
            )?);
        }
        check(FsFaultPoint::AtomicWrite)?;
        let Some((_, file)) = self.staged.as_mut() else {
            return Err(io::Error::other("音频临时文件未就绪"));
        };
        file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some((_, file)) = self.staged.as_mut() {
            file.flush()?;
        }
        Ok(())
    }
}

impl Seek for CheckedStagedWavWriter {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let Some((_, file)) = self.staged.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "音频临时文件尚未写入",
            ));
        };
        file.seek(pos)
    }
}

pub(super) fn compute_staged_ogg_digest(
    part_path: &Path,
    start_slice: u32,
    end_slice: u32,
) -> Result<(u32, String), String> {
    reject_symlink_path(part_path).map_err(|e| format!("无法读取暂存录音：{e}"))?;
    let file = File::open(part_path).map_err(|e| format!("无法读取暂存录音：{e}"))?;
    let mut reader = BufReader::with_capacity(STAGING_IO_BUF_BYTES, file);
    let mut sink = Sha256Sink::new();
    let written = OpusWave::mux_raw_slice_range_to_ogg_writer(
        &mut reader,
        start_slice,
        end_slice,
        &mut sink,
    )
    .map_err(|e| format!("无法封装原始录音：{e}"))?;
    Ok((
        u32::try_from(written).unwrap_or(u32::MAX),
        sink.finalize_hex(),
    ))
}

pub(super) fn save_staged_raw_decoded_wav(
    root: &Path,
    id: &str,
    part_path: &Path,
    marks_ms: &[u64],
    factory: Option<OpusDecoderFactory>,
) -> Result<bool, String> {
    let target = recording_assets::audio_path(root, id)?;
    if target.is_file() {
        return Ok(true);
    }
    reject_symlink_path(part_path).map_err(|e| format!("录音保存失败：{e}"))?;
    let part_file = File::open(part_path).map_err(|e| format!("录音保存失败：{e}"))?;
    let mut reader = BufReader::with_capacity(STAGING_IO_BUF_BYTES, part_file);
    let mut writer = CheckedStagedWavWriter::new(&target)?;
    match OpusWave::decode_raw_reader_to_wav_writer(
        &mut reader,
        WAV_SAMPLE_RATE,
        marks_ms,
        factory,
        &mut writer,
    ) {
        Ok(false) => Ok(false),
        Ok(true) => writer.finish(&target),
        Err(e)
            if e.get_ref()
                .is_some_and(|inner| inner.is::<WavCapacityExceeded>()) =>
        {
            Ok(false)
        }
        Err(e) => Err(format!("录音保存失败：{e}")),
    }
}

pub(super) fn save_staged_opus_slice_range(
    root: &Path,
    id: &str,
    part_path: &Path,
    start_slice: u32,
    end_slice: u32,
) -> Result<(u32, String), String> {
    let target = recording_assets::opus_path(root, id)?;
    let save_err = |e: io::Error| format!("原始录音保存失败：{e}");
    reject_symlink_path(&target).map_err(save_err)?;
    reject_symlink_path(part_path).map_err(save_err)?;
    let audio_dir = target
        .parent()
        .ok_or_else(|| "无效音频目录".to_string())?;
    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bean.opus");
    let part_file = File::open(part_path).map_err(save_err)?;
    let mut reader = BufReader::with_capacity(STAGING_IO_BUF_BYTES, part_file);
    let (mut guard, tmp_file) = TempAssetGuard::create_in(audio_dir, target_name).map_err(save_err)?;
    check(FsFaultPoint::AtomicWrite).map_err(save_err)?;
    let mut hashing = HashingWriter::new(BufWriter::with_capacity(STAGING_IO_BUF_BYTES, tmp_file));
    let written = OpusWave::mux_raw_slice_range_to_ogg_writer(
        &mut reader,
        start_slice,
        end_slice,
        &mut hashing,
    )
    .map_err(save_err)?;
    let (buf_writer, digest) = hashing.finish().map_err(save_err)?;
    let file = buf_writer
        .into_inner()
        .map_err(|e| save_err(e.into_error()))?;
    check(FsFaultPoint::AtomicSync).map_err(save_err)?;
    file.sync_all().map_err(save_err)?;
    drop(file);
    check(FsFaultPoint::AtomicRename).map_err(save_err)?;
    fs::rename(&guard.path, &target).map_err(save_err)?;
    guard.disarm();
    File::open(audio_dir)
        .and_then(|f| f.sync_all())
        .map_err(save_err)?;
    Ok((u32::try_from(written).unwrap_or(u32::MAX), digest))
}

pub(super) fn save_raw_reader_opus_slice_range_auto_id<R: Read + Seek>(
    root: &Path,
    file_id: u32,
    batch_id: &str,
    (seg_idx, total_segments): (usize, usize),
    raw_reader: &mut R,
    start_slice: u32,
    end_slice: u32,
) -> Result<(String, u32, String, bool), String> {
    let save_err = |e: io::Error| format!("原始录音保存失败：{e}");
    let audio_dir = root.join("audio");
    reject_symlink_path(&audio_dir).map_err(save_err)?;
    let tmp_tag = format!("bean-{file_id}-seg{}.opus", seg_idx + 1);
    let (mut guard, tmp_file) = TempAssetGuard::create_in(&audio_dir, &tmp_tag).map_err(save_err)?;
    check(FsFaultPoint::AtomicWrite).map_err(save_err)?;
    let mut hashing = HashingWriter::new(BufWriter::with_capacity(STAGING_IO_BUF_BYTES, tmp_file));
    let written = OpusWave::mux_raw_slice_range_to_ogg_writer(
        raw_reader,
        start_slice,
        end_slice,
        &mut hashing,
    )
    .map_err(save_err)?;
    let (buf_writer, seg_digest) = hashing.finish().map_err(save_err)?;
    let file = buf_writer
        .into_inner()
        .map_err(|e| save_err(e.into_error()))?;
    // Different notes can share an identical cut (e.g. silence) but a
    // record belongs to just one note. Keep the audio receipt byte-derived.
    let address = if batch_id == format!("bean-offline-{file_id}") {
        seg_digest.clone()
    } else {
        koe_engine::hash::sha256_hex(format!("{batch_id}:{seg_digest}").as_bytes())
    };
    let seg_id = if total_segments == 1 {
        format!("bean-{file_id}-{}", &address[..16])
    } else {
        format!("bean-{file_id}-{}-{}", seg_idx + 1, &address[..12])
    };
    let target = recording_assets::opus_path(root, &seg_id)?;
    reject_symlink_path(&target).map_err(save_err)?;
    let created = !target.try_exists().map_err(save_err)?;
    check(FsFaultPoint::AtomicSync).map_err(save_err)?;
    file.sync_all().map_err(save_err)?;
    drop(file);
    check(FsFaultPoint::AtomicRename).map_err(save_err)?;
    fs::rename(&guard.path, &target).map_err(save_err)?;
    guard.disarm();
    File::open(&audio_dir)
        .and_then(|f| f.sync_all())
        .map_err(save_err)?;
    Ok((seg_id, u32::try_from(written).unwrap_or(u32::MAX), seg_digest, created))
}

pub(super) fn split_offline_all_day_stream<R: Read>(
    raw_reader: &mut R,
    total_slices: u32,
    factory: Option<OpusDecoderFactory>,
    vad_config: VadSegmenterConfig,
) -> Result<(Vec<(u32, u32)>, bool), String> {
    if total_slices == 0 {
        return Ok((Vec::new(), false));
    }
    let mut segmenter =
        AllDayVadSegmenter::new(ASR_SAMPLE_RATE, vad_config)
            .map_err(str::to_owned)?;
    let mut decoder = factory.and_then(|f| f(ASR_SAMPLE_RATE));
    let mut frame_buf = [0u8; OPUS_FRAME_BYTES];
    let mut pcm_bytes = Vec::with_capacity(640);
    let mut samples_i16 = Vec::with_capacity(320);
    let mut segments: Vec<(u32, u32)> = Vec::new();
    let mut seg_start = 0u32;
    let mut any_decoded = false;

    for slice_idx in 0..total_slices {
        raw_reader
            .read_exact(&mut frame_buf)
            .map_err(|e| format!("读取暂存录音分片失败：{e}"))?;
        samples_i16.clear();
        if let Some(dec) = decoder.as_mut() {
            pcm_bytes.clear();
            if OpusWave::decode_frame_into(dec.as_mut(), &frame_buf, &mut pcm_bytes)
                && pcm_bytes.len() >= 2
            {
                any_decoded = true;
                for pair in pcm_bytes.as_chunks::<2>().0 {
                    samples_i16.push(i16::from_le_bytes(*pair));
                }
            } else {
                samples_i16.resize(320, 0);
            }
        } else {
            if frame_buf.iter().any(|&b| b != 0) {
                any_decoded = true;
            }
            samples_i16.resize(320, 0);
        }

        let cur_end = slice_idx + 1;
        let seg_duration_ms = u64::from(cur_end - seg_start) * 20;
        let decision = segmenter.feed_pcm16(&samples_i16, seg_duration_ms);
        if decision != SegmentDecision::Continue && cur_end < total_slices {
            segments.push((seg_start, cur_end));
            seg_start = cur_end;
            segmenter.reset_segment();
        }
    }

    if seg_start < total_slices {
        if total_slices - seg_start < OFFLINE_RUNT_SLICES {
            if let Some(last) = segments.last_mut() {
                last.1 = total_slices;
            } else {
                segments.push((seg_start, total_slices));
            }
        } else {
            segments.push((seg_start, total_slices));
        }
    }
    if segments.is_empty() {
        segments.push((0, total_slices));
    }
    Ok((segments, any_decoded))
}
