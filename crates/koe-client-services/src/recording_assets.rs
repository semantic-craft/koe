//! Validated import and immutable audio assets. Product decisions stay in the engine.

use koe_client_base::{
    atomic_fs::reject_symlink_path,
    fault_injection::{check, FsFaultPoint},
    write_atomic,
};
use koe_engine::{
    domain::MeetingMinutes,
    domain::UtteranceSpine,
    hash::{sha256_hex, Sha256},
    koepack::decode_koepack,
    minutes::parse_meeting_minutes_json,
    ogg_opus::{
        encode_pcm16_reader_to_ogg_opus, inspect_ogg_opus, read_audio_packets, OpusEncoderFactory,
    },
    wav::{
        parse_pcm_wave, pcm16_wave_to_mono_16khz, pcm_wave_duration, ImportedWave,
        OpusDecoderFactory, OpusWave, WavCapacityExceeded, ASR_SAMPLE_RATE, WAV_SAMPLE_RATE,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Hot cache budget for decoded WAV previews backed by a verified `.opus` original (256 MiB).
pub const OPUS_WAV_HOT_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

/// Outcome of compacting one sealed WAV lane into a verified Ogg/Opus archival sibling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpusCompactionOutcome {
    /// Newly encoded, verified, and atomically published `<asset_id>.opus`.
    Compacted {
        /// Source `.wav` size in bytes.
        wav_bytes: u64,
        /// Verified archival `.opus` size in bytes.
        opus_bytes: u64,
        /// Source WAV duration in milliseconds.
        wav_duration_ms: u64,
        /// Verified Opus duration in milliseconds.
        opus_duration_ms: u64,
    },
    /// Skipped because `.wav` is absent, `.capture` staging is active, codecs are unavailable,
    /// or a verified `.opus` sibling already exists.
    Skipped,
}

/// Summary of redundant `.wav` shadow files reclaimed from the audio vault.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AudioReclaimSummary {
    /// Number of redundant `.wav` shadow files unlinked.
    pub removed_files: usize,
    /// Total disk bytes reclaimed by removing redundant `.wav` shadows.
    pub reclaimed_bytes: u64,
}

/// Summary of expired local audio files evicted under `local_audio_retention_days`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AudioRetentionEvictSummary {
    /// Number of expired recordings whose local audio files were unlinked.
    pub evicted_records: usize,
    /// Total number of `.opus` / `.wav` files unlinked.
    pub removed_files: usize,
    /// Total disk bytes reclaimed across unlinked audio files.
    pub reclaimed_bytes: u64,
}

/// Content prepared for one atomic product transaction.
pub struct ImportedRecording {
    /// Content-derived stable identity makes repeated imports idempotent.
    pub id: String,
    /// Original title or filename without an extension.
    pub title: String,
    /// Existing file timestamp, when available.
    pub created_at: u64,
    /// Duration from actual PCM, zero for untimed text.
    pub duration_ms: u64,
    /// Validated source WAV sample rate in Hz, when an audio asset was imported.
    pub sample_rate: Option<u32>,
    /// Canonical lowercase SHA-256 of the persisted local WAV file in Koe's `audio/` dir.
    pub persisted_sha256: Option<String>,
    /// Text sources, without invented time offsets.
    pub paragraphs: Vec<String>,
    /// Validated portable minutes, if present.
    pub minutes: Option<MeetingMinutes>,
    /// Whether an audio asset was successfully saved.
    pub has_audio: bool,
}

const MAX_IMPORT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_IMPORT_WAV_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Imports WAV, UTF-8 text, Markdown, or an audio-less Koe pack.
pub fn import_recording(root: &Path, path: &Path, now: u64) -> Result<ImportedRecording, String> {
    import_recording_checked(root, path, now, &|_| Ok(()))
}

/// Each user-selected WAV belongs to this import, even if its bytes were imported before.
/// Text and packs retain their content identity.
pub fn import_selected_recording(
    root: &Path,
    path: &Path,
    now: u64,
    revision: u64,
) -> Result<ImportedRecording, String> {
    let prefix = format!("manual-{now}-{revision}");
    import_recording_inner(root, path, now, &|_| Ok(()), &prefix)
}

/// Imports through the same custody path, checking a removable WAV source before each read.
pub fn import_recording_checked(
    root: &Path,
    path: &Path,
    now: u64,
    check_source: &dyn Fn(&File) -> io::Result<()>,
) -> Result<ImportedRecording, String> {
    import_recording_inner(root, path, now, check_source, "import")
}

fn import_recording_inner(
    root: &Path,
    path: &Path,
    now: u64,
    check_source: &dyn Fn(&File) -> io::Result<()>,
    wav_id_prefix: &str,
) -> Result<ImportedRecording, String> {
    let extension = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_lowercase();
    if extension == "wav" {
        reject_symlink_path(path).map_err(|e| format!("无法读取所选文件：{e}"))?;
    }
    let metadata = fs::metadata(path).map_err(|e| format!("无法读取所选文件：{e}"))?;
    let limit = if extension == "wav" {
        MAX_IMPORT_WAV_BYTES
    } else {
        MAX_IMPORT_BYTES
    };
    if !metadata.is_file() || metadata.len() > limit {
        return Err(if extension == "wav" {
            "请选择不超过 2 GiB 的 WAV 文件".into()
        } else {
            "请选择不超过 256 MB 的文件".into()
        });
    }
    let mut imported = ImportedRecording {
        id: String::new(),
        title: path
            .file_stem()
            .and_then(|v| v.to_str())
            .unwrap_or("导入记录")
            .to_string(),
        created_at: metadata
            .modified()
            .ok()
            .and_then(|v| v.duration_since(UNIX_EPOCH).ok())
            .map_or(now, |v| v.as_secs()),
        duration_ms: 0,
        sample_rate: None,
        persisted_sha256: None,
        paragraphs: Vec::new(),
        minutes: None,
        has_audio: false,
    };
    if extension == "wav" {
        let (id, duration_ms, sample_rate, persisted_sha256) =
            import_wav(root, path, check_source, wav_id_prefix).map_err(|e| e.to_string())?;
        imported.id = id;
        imported.duration_ms = duration_ms;
        imported.sample_rate = Some(sample_rate);
        imported.persisted_sha256 = Some(persisted_sha256);
        imported.has_audio = true;
        return Ok(imported);
    }
    let bytes = fs::read(path).map_err(|e| format!("无法读取所选文件：{e}"))?;
    imported.id = format!("import-{}", sha256_hex(&bytes));
    match extension.as_str() {
        "txt" | "md" => {
            let text = std::str::from_utf8(&bytes).map_err(|_| "文件不是 UTF-8 文本")?;
            imported.paragraphs = text
                .lines()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect();
            if imported.paragraphs.is_empty() {
                return Err("文件没有可导入的文字".into());
            }
        }
        "koepack" => {
            let pack = decode_koepack(&bytes).map_err(|e| e.to_string())?;
            imported.title = pack.material.title;
            imported.duration_ms = pack
                .material
                .duration_ms
                .unwrap_or_else(|| pack.segments.iter().map(|s| s.end_ms).max().unwrap_or(0));
            if let Some(minutes) = pack.minutes {
                imported.paragraphs = if !pack.segments.is_empty()
                    && pack.segments.len() == minutes.current.sources.len()
                {
                    pack.segments.into_iter().map(|s| s.text).collect()
                } else {
                    minutes.current.sources
                };
                let mut spine = UtteranceSpine::new(&imported.id);
                for text in &imported.paragraphs {
                    spine.append_segment(text, 0, 0, "zh", "import");
                }
                imported.minutes = Some(
                    parse_meeting_minutes_json(&minutes.current.text, &spine)
                        .map_err(|e| format!("资料包纪要无效：{e:?}"))?,
                );
            } else if !pack.segments.is_empty() {
                imported.paragraphs = pack.segments.into_iter().map(|s| s.text).collect();
            }
            if imported.paragraphs.is_empty() {
                return Err("资料包没有可用的文字内容".into());
            }
        }
        _ => return Err("支持 WAV、TXT、Markdown 和 Koe 资料包".into()),
    }
    Ok(imported)
}

fn import_wav(
    root: &Path,
    path: &Path,
    check_source: &dyn Fn(&File) -> io::Result<()>,
    id_prefix: &str,
) -> io::Result<(String, u64, u32, String)> {
    let mut source = File::open(path)?;
    let metadata = source.metadata()?;
    let len = metadata.len();
    if !metadata.is_file() || len > MAX_IMPORT_WAV_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请选择不超过 2 GiB 的 WAV 文件",
        ));
    }
    let mut reader = CheckedWav {
        file: &mut source,
        check: check_source,
    };
    let digest = wav_digest(&mut reader, len, |_| Ok(()))?;
    let id = format!("{id_prefix}-{digest}");
    let target = audio_path(root, &id).map_err(io::Error::other)?;
    fs::create_dir_all(target.parent().ok_or(io::ErrorKind::InvalidInput)?)?;

    let (snapshot, mut snapshot_file) = StagedWav::create(&target)?;
    reader.rewind()?;
    let staged_digest = wav_digest(&mut reader, len, |chunk| {
        check(FsFaultPoint::AtomicWrite)?;
        snapshot_file.write_all(chunk)
    })?;
    if staged_digest != digest {
        return Err(wav_source_changed());
    }
    let wave = ImportedWave::inspect(&mut snapshot_file, len)?;
    let (staged, file, persisted_sha256) = if wave.is_pcm16() {
        (snapshot, snapshot_file, staged_digest)
    } else {
        let (staging, mut file) = StagedWav::create(&target)?;
        let mut snapshot_reader = CheckedWav {
            file: &mut snapshot_file,
            check: &|_| check_source(&source),
        };
        wave.write_pcm16(&mut snapshot_reader, &mut file)?;
        file.flush()?;
        let persisted_len = file.metadata()?.len();
        file.rewind()?;
        let persisted_sha256 = wav_digest(&mut file, persisted_len, |_| Ok(()))?;
        (staging, file, persisted_sha256)
    };
    check(FsFaultPoint::AtomicSync)?;
    file.sync_all()?;
    drop(file);
    check_source(&source)?;
    if !same_wav_source(&metadata, &source.metadata()?)? {
        return Err(wav_source_changed());
    }
    publish_imported_wav(&target, &staged)?;
    Ok((id, wave.duration_ms(), wave.sample_rate(), persisted_sha256))
}

/// Streams a source WAV file through SHA-256 while verifying mount/source continuity,
/// rejecting symlinks, non-regular files, oversized files, or mid-read mutations.
pub fn hash_checked_wav(
    path: &Path,
    check_source: &dyn Fn(&File) -> io::Result<()>,
) -> io::Result<String> {
    reject_symlink_path(path)?;
    let mut source = File::open(path)?;
    check_source(&source)?;
    let metadata = source.metadata()?;
    let len = metadata.len();
    if !metadata.is_file() || len == 0 || len > MAX_IMPORT_WAV_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "源 WAV 文件无效或超出限制",
        ));
    }
    let mut reader = CheckedWav {
        file: &mut source,
        check: check_source,
    };
    let digest = wav_digest(&mut reader, len, |_| Ok(()))?;
    check_source(&source)?;
    if !same_wav_source(&metadata, &source.metadata()?)? {
        return Err(wav_source_changed());
    }
    Ok(digest)
}

/// Verifies that Koe's local persisted WAV asset for `id` exists as a regular non-symlink
/// file, passes full PCM16 RIFF/WAVE header & duration validation, and matches `expected_sha256`.
pub fn verify_persisted_wav(root: &Path, id: &str, expected_sha256: &str) -> Result<u64, String> {
    let path = audio_path(root, id)?;
    reject_symlink_path(&path).map_err(|e| format!("本机音频路径无效：{e}"))?;
    let mut file = File::open(&path).map_err(|e| format!("无法打开本机音频：{e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("无法读取本机音频信息：{e}"))?;
    if !meta.is_file() {
        return Err("本机音频不是常规文件".into());
    }
    let len = meta.len();
    let duration_ms =
        pcm_wave_duration(&mut file, len).map_err(|e| format!("本机音频校验失败：{e}"))?;
    file.rewind()
        .map_err(|e| format!("无法校验本机音频完整性：{e}"))?;
    let actual_sha256 =
        wav_digest(&mut file, len, |_| Ok(())).map_err(|e| format!("本机音频指纹计算失败：{e}"))?;
    if !actual_sha256.eq_ignore_ascii_case(expected_sha256) {
        return Err("本机音频内容指纹不匹配".into());
    }
    Ok(duration_ms)
}

fn wav_source_changed() -> io::Error {
    io::Error::other("导入期间源录音发生变化")
}

fn same_wav_source(before: &fs::Metadata, after: &fs::Metadata) -> io::Result<bool> {
    if before.len() != after.len() || before.modified()? != after.modified()? {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (before.ctime(), before.ctime_nsec()) != (after.ctime(), after.ctime_nsec()) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn wav_digest(
    source: &mut impl Read,
    mut remaining: u64,
    mut consume: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<String> {
    let mut sha = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    while remaining > 0 {
        let n = remaining.min(buffer.len() as u64) as usize;
        source.read_exact(&mut buffer[..n])?;
        consume(&buffer[..n])?;
        sha.update(&buffer[..n]);
        remaining -= n as u64;
    }
    Ok(sha.finalize_hex())
}

fn publish_imported_wav(target: &Path, staging: &StagedWav) -> io::Result<()> {
    // The workspace and publication locks protect check-and-rename on filesystems without hard links.
    static PUBLISH: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let existing = {
        let _guard = PUBLISH
            .lock()
            .map_err(|_| io::Error::other("录音导入锁失效"))?;
        reject_symlink_path(target)?;
        match File::open(target) {
            Ok(existing) => Some(existing),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                check(FsFaultPoint::AtomicRename)?;
                fs::rename(&staging.0, target)?;
                None
            }
            Err(error) => return Err(error),
        }
    };
    if let Some(mut existing) = existing {
        let mut candidate = File::open(&staging.0)?;
        if existing.metadata()?.len() != candidate.metadata()?.len() {
            return Err(wav_content_conflict());
        }
        let mut bytes = [0; 64 * 1024];
        loop {
            let count = candidate.read(&mut bytes)?;
            if count == 0 {
                break;
            }
            if !matches_audio_bytes(&mut existing, &bytes[..count])? {
                return Err(wav_content_conflict());
            }
        }
        existing.sync_all()?;
    }
    File::open(target.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()
}

struct CheckedWav<'a> {
    file: &'a mut File,
    check: &'a dyn Fn(&File) -> io::Result<()>,
}

impl Read for CheckedWav<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (self.check)(self.file)?;
        self.file.read(buffer)
    }
}

impl Seek for CheckedWav<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        (self.check)(self.file)?;
        self.file.seek(position)
    }
}

fn valid_asset_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Resolves only generated asset names, never arbitrary relative paths.
pub fn audio_path(root: &Path, id: &str) -> Result<PathBuf, String> {
    if !valid_asset_id(id) {
        return Err("无效的录音标识".into());
    }
    Ok(root.join("audio").join(format!("{id}.wav")))
}

/// Resolves only generated Ogg Opus asset names, never arbitrary relative paths.
pub fn opus_path(root: &Path, id: &str) -> Result<PathBuf, String> {
    if !valid_asset_id(id) {
        return Err("无效的录音标识".into());
    }
    Ok(root.join("audio").join(format!("{id}.opus")))
}

/// Atomically persists raw Ogg Opus custody bytes for `record_id` and fsyncs its audio directory.
pub fn save_opus(root: &Path, record_id: &str, opus: &[u8]) -> io::Result<PathBuf> {
    let path = opus_path(root, record_id)
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
    write_atomic(&path, opus)?;
    if let Some(parent) = path.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(path)
}

/// Persists complete validated audio before a record is allowed to reference it.
pub fn save_audio(root: &Path, id: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    parse_pcm_wave(bytes)?;
    let path = audio_path(root, id)?;
    if path.exists() {
        let existing = fs::read(&path).map_err(|e| format!("无法核对原录音：{e}"))?;
        if existing == bytes {
            return Ok(path);
        }
        return Err("录音内容已存在，不能覆盖原文所引用的音频".into());
    }
    write_atomic(&path, bytes).map_err(|e| format!("录音保存失败：{e}"))?;
    if let Some(parent) = path.parent() {
        fs::File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("录音落盘未完成：{e}"))?;
    }
    Ok(path)
}

/// Validates and atomically clones a WAV without buffering its PCM samples.
pub fn clone_audio(root: &Path, src_id: &str, dst_id: &str) -> Result<PathBuf, String> {
    let src_path = audio_path(root, src_id)?;
    let dst_path = audio_path(root, dst_id)?;
    let read_error = |e| format!("无法读取原始音频：{e}");
    let mut source = File::open(&src_path).map_err(read_error)?;
    let len = source.metadata().map_err(read_error)?.len();
    pcm_wave_duration(&mut source, len).map_err(|e| e.to_string())?;
    let save_error = |e| format!("录音保存失败：{e}");
    reject_symlink_path(&dst_path).map_err(save_error)?;
    if dst_path.exists() {
        let mut matches = || -> io::Result<bool> {
            let mut destination = File::open(&dst_path)?;
            if destination.metadata()?.len() != len {
                return Ok(false);
            }
            source.rewind()?;
            let (mut a, mut b) = ([0; 8192], [0; 8192]);
            let mut remaining = len;
            while remaining > 0 {
                let n = remaining.min(a.len() as u64) as usize;
                source.read_exact(&mut a[..n])?;
                destination.read_exact(&mut b[..n])?;
                if a[..n] != b[..n] {
                    return Ok(false);
                }
                remaining -= n as u64;
            }
            Ok(true)
        };
        return if matches().map_err(|e| format!("无法核对原录音：{e}"))? {
            Ok(dst_path)
        } else {
            Err(wav_content_conflict().to_string())
        };
    }
    let publish = || -> io::Result<()> {
        let (staging, file) = StagedWav::create(&dst_path)?;
        drop(file);
        check(FsFaultPoint::AtomicWrite)?;
        fs::copy(&src_path, &staging.0)?;
        check(FsFaultPoint::AtomicSync)?;
        File::open(&staging.0)?.sync_all()?;
        check(FsFaultPoint::AtomicRename)?;
        fs::rename(&staging.0, &dst_path)
    };
    publish().map_err(save_error)?;
    File::open(dst_path.parent().ok_or("无效音频目录")?)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("录音落盘未完成：{e}"))?;
    Ok(dst_path)
}

fn finalize_deferred_wav(
    path: &Path,
    audio_dir: &Path,
    writer: DeferredWav<'_>,
    save_error: impl Fn(io::Error) -> String,
) -> Result<bool, String> {
    let created = if let Some(WavWriter::Staged { file, staging }) = writer.output {
        check(FsFaultPoint::AtomicSync).map_err(&save_error)?;
        file.sync_all().map_err(&save_error)?;
        drop(file);
        check(FsFaultPoint::AtomicRename).map_err(&save_error)?;
        fs::rename(&staging.0, path).map_err(&save_error)?;
        true
    } else {
        false
    };
    File::open(audio_dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("录音落盘未完成：{e}"))?;
    Ok(created)
}

fn map_deferred_wav_error(
    error: io::Error,
    writer: &DeferredWav<'_>,
    save_error: impl Fn(io::Error) -> String,
) -> String {
    match writer.output {
        Some(WavWriter::Existing { .. }) if error.kind() == io::ErrorKind::AlreadyExists => {
            error.to_string()
        }
        Some(WavWriter::Existing { .. }) => format!("无法核对原录音：{error}"),
        _ => save_error(error),
    }
}

/// Decodes and atomically publishes a D3200 preview. Undecodable or oversized Opus produces no WAV.
pub fn save_opus_decoded_wav(
    root: &Path,
    id: &str,
    raw_opus_frames: &[u8],
    marks_ms: &[u64],
    factory: Option<OpusDecoderFactory>,
) -> Result<bool, String> {
    let path = audio_path(root, id)?;
    let audio_dir = path.parent().ok_or("无效音频目录")?;
    let save_error = |e| format!("录音保存失败：{e}");
    let mut writer = DeferredWav {
        path: &path,
        output: None,
    };
    match OpusWave::decode_raw_frames_to_wav_writer(
        raw_opus_frames,
        WAV_SAMPLE_RATE,
        marks_ms,
        factory,
        &mut writer,
    ) {
        Ok(false) => return Ok(false),
        Ok(true) => {}
        Err(e)
            if e.get_ref()
                .is_some_and(|inner| inner.is::<WavCapacityExceeded>()) =>
        {
            return Ok(false);
        }
        Err(e) => return Err(map_deferred_wav_error(e, &writer, save_error)),
    }
    finalize_deferred_wav(&path, audio_dir, writer, save_error)?;
    Ok(true)
}

/// Atomically materializes `<id>.wav` from `<id>.opus` when the WAV preview is absent.
/// Returns `Ok(true)` when newly created, or `Ok(false)` when already present, no `.opus`
/// exists, or the `.opus` payload does not decode into a RIFF-sized WAV.
pub fn ensure_opus_wav_preview(
    root: &Path,
    id: &str,
    marks_ms: &[u64],
    factory: Option<OpusDecoderFactory>,
) -> Result<bool, String> {
    let wav_path = audio_path(root, id)?;
    let opus = opus_path(root, id)?;
    let save_error = |e| format!("录音预览生成失败：{e}");
    reject_symlink_path(&wav_path).map_err(save_error)?;
    reject_symlink_path(&opus).map_err(save_error)?;
    match fs::symlink_metadata(&wav_path) {
        Ok(meta) if meta.file_type().is_file() => return Ok(false),
        Ok(_) => return Err("录音预览路径无效".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(save_error(e)),
    }
    let opus_file = match File::open(&opus) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(save_error(e)),
    };
    if !opus_file.metadata().map_err(save_error)?.is_file() {
        return Ok(false);
    }
    let audio_dir = wav_path.parent().ok_or("无效音频目录")?;
    let mut reader = BufReader::with_capacity(64 * 1024, opus_file);
    let mut writer = DeferredWav {
        path: &wav_path,
        output: None,
    };
    match OpusWave::decode_ogg_opus_to_wav_writer(
        &mut reader,
        WAV_SAMPLE_RATE,
        marks_ms,
        factory,
        &mut writer,
    ) {
        Ok(false) => return Ok(false),
        Ok(true) => {}
        Err(e)
            if e.get_ref()
                .is_some_and(|inner| inner.is::<WavCapacityExceeded>()) =>
        {
            return Ok(false);
        }
        Err(e) => return Err(map_deferred_wav_error(e, &writer, save_error)),
    }
    finalize_deferred_wav(&wav_path, audio_dir, writer, save_error)
}

/// Revalidates the published assets and repeats their durability barriers before reusing them.
pub fn sync_saved_device_audio(
    root: &Path,
    id: &str,
    expected_opus: &[u8],
    check_preview: bool,
) -> Result<Option<bool>, String> {
    let opus = opus_path(root, id)?;
    let sync = || -> io::Result<Option<bool>> {
        reject_symlink_path(&opus)?;
        let mut file = match File::open(&opus) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() != expected_opus.len() as u64
            || !matches_audio_bytes(&mut file, expected_opus)?
        {
            return Ok(None);
        }
        file.sync_all()?;
        let mut has_audio = false;
        if check_preview {
            let path = opus.with_extension("wav");
            reject_symlink_path(&path)?;
            match File::open(path) {
                Ok(mut wav) => {
                    let len = wav.metadata()?.len();
                    pcm_wave_duration(&mut wav, len)?;
                    wav.sync_all()?;
                    has_audio = true;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    has_audio = true;
                }
                Err(e) => return Err(e),
            }
        }
        File::open(root.join("audio"))?.sync_all()?;
        Ok(Some(has_audio))
    };
    sync().map_err(|e| format!("无法确认原录音已落盘：{e}"))
}

struct DeferredWav<'a> {
    path: &'a Path,
    output: Option<WavWriter>,
}

impl Write for DeferredWav<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let output = match self.output.as_mut() {
            Some(output) => output,
            None => self.output.insert(WavWriter::open(self.path)?),
        };
        output.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.as_mut().map_or(Ok(()), Write::flush)
    }
}

impl Seek for DeferredWav<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.output
            .as_mut()
            .ok_or(io::ErrorKind::NotConnected)?
            .seek(position)
    }
}

struct StagedWav(PathBuf);

impl StagedWav {
    fn create(path: &Path) -> io::Result<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let name = path
            .file_name()
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_string_lossy();
        for _ in 0..64 {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let tmp = path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
            match options.open(&tmp) {
                Ok(file) => return Ok((Self(tmp), file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "无法分配音频临时文件",
        ))
    }
}

impl Drop for StagedWav {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

enum WavWriter {
    Staged { file: File, staging: StagedWav },
    Existing { file: File, skip_placeholder: bool },
}

impl WavWriter {
    fn open(path: &Path) -> io::Result<Self> {
        reject_symlink_path(path)?;
        // Decode retries compare with the immutable WAV without staging another copy.
        match File::open(path) {
            Ok(file) => Ok(Self::Existing {
                file,
                skip_placeholder: true,
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
                let (staging, file) = StagedWav::create(path)?;
                Ok(Self::Staged { file, staging })
            }
            Err(e) => Err(e),
        }
    }
}

fn matches_audio_bytes(file: &mut File, bytes: &[u8]) -> io::Result<bool> {
    let mut actual = [0; 8192];
    for expected in bytes.chunks(actual.len()) {
        let actual = &mut actual[..expected.len()];
        match file.read_exact(actual) {
            Ok(()) if actual == expected => {}
            Ok(()) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn wav_content_conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "录音内容已存在，不能覆盖原文所引用的音频",
    )
}

impl Write for WavWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Staged { file, .. } => {
                check(FsFaultPoint::AtomicWrite)?;
                file.write(bytes)
            }
            Self::Existing {
                file,
                skip_placeholder,
            } => {
                if std::mem::take(skip_placeholder) {
                    file.seek(SeekFrom::Current(bytes.len() as i64))?;
                } else if !matches_audio_bytes(file, bytes)? {
                    return Err(wav_content_conflict());
                }
                Ok(bytes.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Staged { file, .. } => file.flush(),
            Self::Existing { .. } => Ok(()),
        }
    }
}

impl Seek for WavWriter {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Staged { file, .. } => file.seek(position),
            Self::Existing { file, .. } => {
                // The decoder rewinds for the final header after writing the PCM payload.
                if matches!(position, SeekFrom::Start(0))
                    && file.stream_position()? != file.metadata()?.len()
                {
                    return Err(wav_content_conflict());
                }
                file.seek(position)
            }
        }
    }
}

/// Reads an owned audio asset and converts it to the provider's 16 kHz mono PCM16 format.
/// When `<id>.wav` is absent and `<id>.opus` is present, streams directly from `.opus` without
/// writing a `.wav` shadow to disk.
pub fn transcription_pcm_with_decoder(
    root: &Path,
    id: &str,
    factory: Option<OpusDecoderFactory>,
) -> Result<Vec<u8>, String> {
    let wav_path = audio_path(root, id)?;
    let read_error = |e| format!("无法读取录音：{e}");
    match File::open(&wav_path) {
        Ok(mut file) => {
            let len = file.metadata().map_err(read_error)?.len();
            pcm16_wave_to_mono_16khz(&mut file, len).map_err(|e| e.to_string())
        }
        Err(wav_err) if wav_err.kind() == io::ErrorKind::NotFound => {
            let opus = opus_path(root, id)?;
            reject_symlink_path(&opus).map_err(read_error)?;
            let opus_file = match File::open(&opus) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(read_error(wav_err)),
                Err(e) => return Err(read_error(e)),
            };
            if !opus_file.metadata().map_err(read_error)?.is_file() {
                return Err("原始录音不是常规文件".into());
            }
            let mut reader = BufReader::with_capacity(64 * 1024, opus_file);
            OpusWave::decode_ogg_opus_to_pcm16(&mut reader, ASR_SAMPLE_RATE, factory)
                .map_err(|e| format!("无法解码原始录音：{e}"))
        }
        Err(wav_err) => Err(read_error(wav_err)),
    }
}

/// Reads an owned audio asset and converts it to the provider's PCM format.
pub fn transcription_pcm(root: &Path, id: &str) -> Result<Vec<u8>, String> {
    transcription_pcm_with_decoder(root, id, None)
}

#[derive(Default)]
struct PairedAudioEntry {
    wav: Option<(PathBuf, u64, SystemTime)>,
    opus: Option<PathBuf>,
}

struct OpusWavCandidate {
    id: String,
    wav_path: PathBuf,
    opus_path: PathBuf,
    wav_len: u64,
    mtime: SystemTime,
}

/// Reclaims redundant decoded `.wav` shadows that sit beside verified `.opus` originals until
/// total paired `.wav` bytes are at or below `hot_budget_bytes`. Never touches WAV-only files.
pub fn reclaim_redundant_opus_wavs(
    root: &Path,
    protected_ids: &BTreeSet<String>,
    trashed_ids: &BTreeSet<String>,
    hot_budget_bytes: u64,
    factory: Option<OpusDecoderFactory>,
) -> Result<AudioReclaimSummary, String> {
    let audio_dir = root.join("audio");
    let dir_meta = match fs::symlink_metadata(&audio_dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(AudioReclaimSummary::default()),
        Err(e) => return Err(format!("无法读取音频目录：{e}")),
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return Err("音频目录路径无效或为符号链接".into());
    }

    let entries = fs::read_dir(&audio_dir).map_err(|e| format!("无法读取音频目录：{e}"))?;
    let mut paired: BTreeMap<String, PairedAudioEntry> = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("无法遍历音频目录：{e}"))?;
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("无法读取音频文件属性：{e}")),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(stem) = name.strip_suffix(".wav") {
            if valid_asset_id(stem) {
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                paired.entry(stem.to_owned()).or_default().wav = Some((path, meta.len(), mtime));
            }
        } else if let Some(stem) = name.strip_suffix(".opus") {
            if valid_asset_id(stem) {
                paired.entry(stem.to_owned()).or_default().opus = Some(path);
            }
        }
    }

    let mut total_opus_wav_bytes = 0u64;
    let mut candidates = Vec::new();
    for (id, entry) in paired {
        if let (Some((wav_path, wav_len, mtime)), Some(opus_path)) = (entry.wav, entry.opus) {
            total_opus_wav_bytes = total_opus_wav_bytes.saturating_add(wav_len);
            if !protected_ids.contains(&id) {
                candidates.push(OpusWavCandidate {
                    id,
                    wav_path,
                    opus_path,
                    wav_len,
                    mtime,
                });
            }
        }
    }
    if total_opus_wav_bytes <= hot_budget_bytes || factory.is_none() {
        return Ok(AudioReclaimSummary::default());
    }

    candidates.sort_by(|a, b| {
        let a_trashed = trashed_ids.contains(&a.id);
        let b_trashed = trashed_ids.contains(&b.id);
        b_trashed.cmp(&a_trashed).then_with(|| {
            if a_trashed {
                b.wav_len
                    .cmp(&a.wav_len)
                    .then_with(|| a.mtime.cmp(&b.mtime))
                    .then_with(|| a.id.cmp(&b.id))
            } else {
                a.mtime
                    .cmp(&b.mtime)
                    .then_with(|| b.wav_len.cmp(&a.wav_len))
                    .then_with(|| a.id.cmp(&b.id))
            }
        })
    });

    let mut summary = AudioReclaimSummary::default();
    for candidate in candidates {
        if total_opus_wav_bytes <= hot_budget_bytes {
            break;
        }
        if reject_symlink_path(&candidate.opus_path).is_err()
            || reject_symlink_path(&candidate.wav_path).is_err()
        {
            continue;
        }
        let Ok(opus_file) = File::open(&candidate.opus_path) else {
            continue;
        };
        if !opus_file.metadata().is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        let mut reader = BufReader::with_capacity(64 * 1024, opus_file);
        let verified = OpusWave::verify_ogg_opus_decodable(&mut reader, 8_000, factory);
        if !matches!(verified, Ok(true)) {
            continue;
        }
        match fs::remove_file(&candidate.wav_path) {
            Ok(()) => {
                total_opus_wav_bytes = total_opus_wav_bytes.saturating_sub(candidate.wav_len);
                summary.removed_files += 1;
                summary.reclaimed_bytes = summary.reclaimed_bytes.saturating_add(candidate.wav_len);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                total_opus_wav_bytes = total_opus_wav_bytes.saturating_sub(candidate.wav_len);
            }
            Err(e) => return Err(format!("无法清理冗余 WAV 缓存：{e}")),
        }
    }

    if summary.removed_files > 0 {
        fs::File::open(&audio_dir)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("音频目录落盘失败：{e}"))?;
    }
    Ok(summary)
}

fn is_staging_temp(name: &str) -> bool {
    if let Some(id) = name.strip_suffix(".publish-tmp") {
        return valid_asset_id(id);
    }
    let mut parts = name.split('.');
    let decimal = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(""), Some(id), Some("wav" | "opus" | "capture"), Some(pid), Some(seq), Some("tmp"), None)
            if valid_asset_id(id) && decimal(pid) && decimal(seq)
    )
}

/// Removes unreferenced audio and abandoned atomic-write temps under the workspace lock.
pub fn reconcile_audio_directory(
    root: &Path,
    retained_filenames: &BTreeSet<String>,
) -> Result<usize, String> {
    let audio_dir = root.join("audio");
    let dir_meta = match fs::symlink_metadata(&audio_dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("无法读取音频目录：{e}")),
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return Err("音频目录路径无效或为符号链接".into());
    }
    let entries = fs::read_dir(&audio_dir).map_err(|e| format!("无法读取音频目录：{e}"))?;
    let mut removed = 0usize;
    for entry in entries {
        let entry = entry.map_err(|e| format!("无法遍历音频目录：{e}"))?;
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("无法读取音频文件属性：{e}")),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !(name.ends_with(".wav") || name.ends_with(".opus") || is_staging_temp(&name)) {
            continue;
        }
        let is_retained = retained_filenames.contains(&name)
            || retained_filenames
                .iter()
                .any(|retained| retained.eq_ignore_ascii_case(&name))
            || name.strip_suffix(".opus").is_some_and(|stem| {
                let wav_sibling = format!("{stem}.wav");
                retained_filenames.contains(&wav_sibling)
                    || retained_filenames
                        .iter()
                        .any(|retained| retained.eq_ignore_ascii_case(&wav_sibling))
            });
        if is_retained {
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("无法删除已清除录音文件：{e}")),
        }
    }
    if removed > 0 {
        fs::File::open(&audio_dir)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("音频目录落盘失败：{e}"))?;
    }
    Ok(removed)
}

/// Evicts local `.opus`, `.wav`, and extra lane `.wav`/`.opus` files for `record_id` while
/// leaving the workspace database, transcripts, and structured minutes completely intact.
pub fn evict_local_record_audio(
    root: &Path,
    record_id: &str,
    extra_lane_asset_ids: &[String],
) -> Result<(usize, u64), String> {
    let mut candidate_paths = BTreeSet::new();
    candidate_paths.insert(opus_path(root, record_id)?);
    candidate_paths.insert(audio_path(root, record_id)?);
    for lane_id in extra_lane_asset_ids {
        candidate_paths.insert(opus_path(root, lane_id)?);
        candidate_paths.insert(audio_path(root, lane_id)?);
    }

    let audio_dir = root.join("audio");
    reject_symlink_path(&audio_dir).map_err(|e| format!("音频目录路径无效：{e}"))?;
    let dir_meta = match fs::symlink_metadata(&audio_dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(format!("无法读取音频目录：{e}")),
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return Err("音频目录路径无效或为符号链接".into());
    }

    let mut removed_files = 0usize;
    let mut reclaimed_bytes = 0u64;
    for path in candidate_paths {
        reject_symlink_path(&path).map_err(|e| format!("音频文件路径无效：{e}"))?;
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("无法读取音频文件属性：{e}")),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err("音频路径不是常规文件".into());
        }
        let len = meta.len();
        match fs::remove_file(&path) {
            Ok(()) => {
                removed_files += 1;
                reclaimed_bytes = reclaimed_bytes.saturating_add(len);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("无法清理过期本机音频：{e}")),
        }
    }

    if removed_files > 0 {
        fs::File::open(&audio_dir)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("音频目录落盘失败：{e}"))?;
    }
    Ok((removed_files, reclaimed_bytes))
}

struct FaultCheckedFileWriter<'a>(&'a mut File);

impl Write for FaultCheckedFileWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        check(FsFaultPoint::AtomicWrite)?;
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn parse_pcm16_wav_stream_layout(
    file: &mut File,
    file_len: u64,
) -> io::Result<(std::ops::Range<u64>, u32, u16, u64)> {
    let mut header = [0u8; 12];
    if file_len < header.len() as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "请选择 PCM16 WAV 音频",
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "请选择 PCM16 WAV 音频",
        ));
    }
    let riff_size = u64::from(u32::from_le_bytes([
        header[4], header[5], header[6], header[7],
    ])) + 8;
    if riff_size > file_len {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "WAV 文件不完整"));
    }
    let mut offset = 12u64;
    let mut format = None;
    let mut data = None;
    while offset + 8 <= riff_size {
        let mut chunk = [0u8; 8];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let start = offset + 8;
        let end = start + length;
        if end > riff_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WAV 数据块不完整",
            ));
        }
        match &chunk[..4] {
            b"fmt " if length >= 16 => {
                let mut fmt = [0u8; 16];
                file.seek(SeekFrom::Start(start))?;
                file.read_exact(&mut fmt)?;
                let encoding = u16::from_le_bytes([fmt[0], fmt[1]]);
                let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
                let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
                let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
                if encoding != 1
                    || bits != 16
                    || !(1..=2).contains(&channels)
                    || !(8_000..=96_000).contains(&rate)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "支持 8–96 kHz、单声道或双声道的 PCM16 WAV",
                    ));
                }
                format = Some((channels, rate));
            }
            b"data" => data = Some(start..end),
            _ => {}
        }
        offset = end + length % 2;
    }
    let (channels, sample_rate) = format
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "WAV 缺少音频格式"))?;
    let data =
        data.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "WAV 缺少音频数据"))?;
    let frame_bytes = u64::from(channels) * 2;
    if data.is_empty() || (data.end - data.start) % frame_bytes != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WAV 没有完整的音频采样",
        ));
    }
    let duration_ms = (data.end - data.start) * 1_000 / (frame_bytes * u64::from(sample_rate));
    Ok((data, sample_rate, channels, duration_ms))
}

fn duration_within_parity(wav_duration_ms: u64, opus_duration_ms: u64) -> bool {
    let tolerance_ms = 500u64.max(wav_duration_ms / 200);
    wav_duration_ms.abs_diff(opus_duration_ms) <= tolerance_ms
}

fn verify_opus_file_parity(
    path: &Path,
    wav_duration_ms: u64,
    decoder_factory: Option<OpusDecoderFactory>,
) -> Result<u64, String> {
    let err_map = |e: io::Error| format!("Opus 归档校验失败：{e}");
    let mut file = File::open(path).map_err(err_map)?;
    if !file.metadata().map_err(err_map)?.is_file() {
        return Err("Opus 归档不是常规文件".into());
    }
    let decodable = OpusWave::verify_ogg_opus_decodable(
        &mut BufReader::with_capacity(64 * 1024, &mut file),
        8_000,
        decoder_factory,
    )
    .map_err(err_map)?;
    if !decodable {
        return Err("Opus 归档无法通过解码完整性校验".into());
    }
    file.rewind().map_err(err_map)?;
    let info = inspect_ogg_opus(&mut BufReader::with_capacity(64 * 1024, &mut file))
        .map_err(err_map)?;
    let container_ms = info.duration_ms();
    if !duration_within_parity(wav_duration_ms, container_ms) {
        return Err(format!(
            "Opus 容器时长校验不一致：源 {wav_duration_ms} ms，容器 {container_ms} ms"
        ));
    }
    let Some(mut decoder) = decoder_factory.and_then(|f| f(8_000)) else {
        return Err("缺少 Opus 解码器".into());
    };
    file.rewind().map_err(err_map)?;
    let mut pcm_buf = Vec::with_capacity(640);
    let mut decoded_samples = 0u64;
    let mut decode_ok = true;
    read_audio_packets(&mut BufReader::with_capacity(64 * 1024, &mut file), |pkt| {
        pcm_buf.clear();
        if !decoder.decode_trimmed_packet(pkt, &mut pcm_buf) || pcm_buf.is_empty() {
            decode_ok = false;
            return Ok(false);
        }
        decoded_samples = decoded_samples.saturating_add((pcm_buf.len() / 2) as u64);
        Ok(true)
    })
    .map_err(err_map)?;
    if !decode_ok || decoded_samples == 0 {
        return Err("Opus 归档全量解码校验失败".into());
    }
    let pre_skip_8k = u64::from(info.pre_skip) / 6;
    let decoded_ms = decoded_samples
        .saturating_sub(pre_skip_8k)
        .saturating_mul(1_000)
        / 8_000;
    if !duration_within_parity(wav_duration_ms, decoded_ms) {
        return Err(format!(
            "Opus 解码时长校验不一致：源 {wav_duration_ms} ms，解码 {decoded_ms} ms"
        ));
    }
    Ok(container_ms)
}

/// Streams a sealed PCM16 `<asset_id>.wav` into an atomic, verified RFC 7845 `<asset_id>.opus`
/// sibling, checking decodability and duration parity before publishing and leaving `.wav` intact
/// for hot-budget eviction.
pub fn compact_wav_lane_to_opus(
    root: &Path,
    asset_id: &str,
    encoder_factory: Option<OpusEncoderFactory>,
    decoder_factory: Option<OpusDecoderFactory>,
) -> Result<OpusCompactionOutcome, String> {
    let wav_path = audio_path(root, asset_id)?;
    let opus = opus_path(root, asset_id)?;
    let capture_path = wav_path.with_extension("capture");
    let map_err = |e: io::Error| format!("Opus 归档压缩失败：{e}");
    reject_symlink_path(&wav_path).map_err(map_err)?;
    reject_symlink_path(&opus).map_err(map_err)?;
    reject_symlink_path(&capture_path).map_err(map_err)?;

    match fs::symlink_metadata(&capture_path) {
        Ok(_) => return Ok(OpusCompactionOutcome::Skipped),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(map_err(e)),
    }
    let (Some(enc_factory), Some(_)) = (encoder_factory, decoder_factory) else {
        return Ok(OpusCompactionOutcome::Skipped);
    };
    let mut wav_file = match File::open(&wav_path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(OpusCompactionOutcome::Skipped),
        Err(e) => return Err(map_err(e)),
    };
    let wav_meta = wav_file.metadata().map_err(map_err)?;
    if !wav_meta.is_file() {
        return Err("源 WAV 路径不是常规文件".into());
    }
    let wav_bytes = wav_meta.len();
    let (data_range, sample_rate, channels, wav_duration_ms) =
        parse_pcm16_wav_stream_layout(&mut wav_file, wav_bytes).map_err(map_err)?;

    match fs::symlink_metadata(&opus) {
        Ok(meta) if meta.file_type().is_file() => {
            if verify_opus_file_parity(&opus, wav_duration_ms, decoder_factory).is_ok() {
                return Ok(OpusCompactionOutcome::Skipped);
            }
        }
        Ok(_) => return Err("目标 Opus 路径不是常规文件".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(map_err(e)),
    }

    let audio_dir = opus.parent().ok_or("无效音频目录")?;
    let (staging, mut tmp_file) = StagedWav::create(&opus).map_err(map_err)?;
    let data_len = data_range.end - data_range.start;
    let total_frames = data_len / (u64::from(channels) * 2);
    wav_file
        .seek(SeekFrom::Start(data_range.start))
        .map_err(map_err)?;
    let stats = {
        let mut reader = BufReader::with_capacity(64 * 1024, wav_file.take(data_len));
        let mut writer = io::BufWriter::with_capacity(64 * 1024, FaultCheckedFileWriter(&mut tmp_file));
        let stats = encode_pcm16_reader_to_ogg_opus(
            &mut reader,
            sample_rate,
            channels,
            total_frames,
            enc_factory,
            &mut writer,
        )
        .map_err(map_err)?;
        writer.flush().map_err(map_err)?;
        stats
    };
    check(FsFaultPoint::AtomicSync).map_err(map_err)?;
    tmp_file.sync_all().map_err(map_err)?;
    drop(tmp_file);

    let opus_duration_ms = verify_opus_file_parity(&staging.0, wav_duration_ms, decoder_factory)?;
    check(FsFaultPoint::AtomicRename).map_err(map_err)?;
    fs::rename(&staging.0, &opus).map_err(map_err)?;
    File::open(audio_dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("音频目录落盘失败：{e}"))?;

    Ok(OpusCompactionOutcome::Compacted {
        wav_bytes,
        opus_bytes: stats.bytes_written,
        wav_duration_ms,
        opus_duration_ms,
    })
}

/// Check the minimum staging space before accepting a manual Bean transfer.
pub fn check_bean_space(
    root: &Path,
    file: &koe_engine::models::OfflineFileEntry,
) -> Result<(), String> {
    if fs2::available_space(root).map_err(|e| e.to_string())? < file.estimated_transfer_bytes() {
        return Err("本机空间不足，无法取回录音".into());
    }
    Ok(())
}
