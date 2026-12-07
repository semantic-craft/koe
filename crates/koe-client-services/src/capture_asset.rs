//! Bounded streaming PCM assets, published before product metadata references them.
use crate::recording_assets::audio_path;
use std::{
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

/// The result of admitting one block to a finite WAV container.
#[derive(Debug, PartialEq, Eq)]
pub enum AppendOutcome {
    /// The entire block was written.
    Written,
    /// The accepted prefix is intact; stop instead of retrying this block.
    CapacityReached,
}

/// One native mono PCM16 stream. Its unpublished file is never a successful record.
pub struct CaptureAsset {
    file: File,
    staging: PathBuf,
    target: PathBuf,
    sample_rate: u32,
    samples: u64,
    samples_since_sync: u64,
    published: bool,
}
impl CaptureAsset {
    /// Creates a uniquely named stream without replacing any existing asset.
    pub fn create(root: &Path, id: &str, sample_rate: u32) -> Result<Self, String> {
        if !(8_000..=96_000).contains(&sample_rate) {
            return Err("麦克风采样率不受支持".into());
        }
        let target = audio_path(root, id)?;
        fs::create_dir_all(target.parent().ok_or("无效音频目录")?).map_err(io_error)?;
        let staging = target.with_extension("capture");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&staging)
            .map_err(io_error)?;
        Ok(Self {
            file,
            staging,
            target,
            sample_rate,
            samples: 0,
            samples_since_sync: 0,
            published: false,
        })
    }
    /// Appends one bounded block. Retrying rewinds any incomplete previous write.
    pub fn append(&mut self, samples: &[i16]) -> Result<AppendOutcome, String> {
        if self.published || samples.is_empty() || samples.len() > 8192 {
            return Err("麦克风音频块无效或过大".into());
        }
        let next = self.samples + samples.len() as u64;
        if next * 2 > u32::MAX as u64 - 36 {
            return Ok(AppendOutcome::CapacityReached);
        }
        let offset = 44 + self.samples * 2;
        self.file.set_len(offset).map_err(io_error)?;
        self.file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.file.write_all(&bytes).map_err(io_error)?;
        koe_client_base::fault_injection::check(
            koe_client_base::fault_injection::FsFaultPoint::CaptureAssetAppend,
        )
        .map_err(io_error)?;
        let header =
            koe_engine::wav::OpusWave::wav_header_with_rate((next * 2) as u32, self.sample_rate);
        self.file.seek(SeekFrom::Start(0)).map_err(io_error)?;
        self.file.write_all(&header).map_err(io_error)?;
        let pending_sync = self.samples_since_sync.saturating_add(samples.len() as u64);
        let sync_threshold = u64::from(self.sample_rate).saturating_mul(2);
        if pending_sync >= sync_threshold {
            if let Err(err) = self.file.sync_data() {
                let prev_header = koe_engine::wav::OpusWave::wav_header_with_rate(
                    (self.samples * 2) as u32,
                    self.sample_rate,
                );
                let _ = self.file.set_len(offset);
                let _ = self.file.seek(SeekFrom::Start(0));
                let _ = self.file.write_all(&prev_header);
                return Err(io_error(err));
            }
            self.samples_since_sync = 0;
        } else {
            self.samples_since_sync = pending_sync;
        }
        self.samples = next;
        Ok(AppendOutcome::Written)
    }
    /// Flushes any buffered writes since the last periodic barrier to durable storage.
    pub fn flush_durable(&mut self) -> Result<(), String> {
        if !self.published && self.samples_since_sync > 0 {
            self.file.sync_data().map_err(io_error)?;
            self.samples_since_sync = 0;
        }
        Ok(())
    }
    /// Recovers a validated, durably checkpointed stream after its producer has exited.
    pub fn recover(root: &Path, id: &str) -> Result<Option<u64>, String> {
        let target = audio_path(root, id)?;
        let staging = target.with_extension("capture");
        let mut file = match OpenOptions::new().read(true).write(true).open(&staging) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(e)),
        };
        let mut file_len = file.metadata().map_err(io_error)?.len();
        let duration = match koe_engine::wav::pcm_wave_duration(&mut file, file_len) {
            Ok(duration) => duration,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                if let Some((repaired_len, repaired_ms)) =
                    salvage_truncated_capture_prefix(&mut file, file_len).map_err(io_error)?
                {
                    file_len = repaired_len;
                    repaired_ms
                } else {
                    return Err(format!("未完成录音格式无效：{:?}", e.to_string()));
                }
            }
            Err(e) => return Err(io_error(e)),
        };
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_file() => {
                let mut existing = File::open(&target).map_err(io_error)?;
                let len = existing.metadata().map_err(io_error)?.len();
                match koe_engine::wav::pcm_wave_duration(&mut existing, len) {
                    Ok(existing_ms) if existing_ms == duration && len == file_len => {}
                    Err(e) if e.kind() != std::io::ErrorKind::InvalidData => return Err(io_error(e)),
                    _ => {
                        drop(existing);
                        copy_staging_atomically(&staging, &target).map_err(io_error)?;
                    }
                }
            }
            Ok(_) => return Err("目标录音不是普通文件".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                publish_staging_file(&staging, &target).map_err(io_error)?;
            }
            Err(e) => return Err(io_error(e)),
        }
        File::open(&target)
            .and_then(|f| f.sync_all())
            .map_err(io_error)?;
        File::open(target.parent().ok_or("无效音频目录")?)
            .and_then(|f| f.sync_all())
            .map_err(io_error)?;
        Ok(Some(duration))
    }
    /// Releases a recovered staging name only after its recording metadata commits.
    pub fn release_recovered(root: &Path, id: &str) -> Result<(), String> {
        let staging = audio_path(root, id)?.with_extension("capture");
        match fs::remove_file(staging) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_error(e)),
        }
    }
    /// Duration derived from accepted frames, never from host timers.
    pub fn duration_ms(&self) -> u64 {
        self.samples * 1000 / u64::from(self.sample_rate)
    }
    /// Whether the stream contains audio.
    pub fn is_empty(&self) -> bool {
        self.samples == 0
    }
    /// Seals and durably publishes the file. Every retry repeats durability barriers.
    pub fn publish(&mut self) -> Result<(), String> {
        koe_client_base::fault_injection::check(
            koe_client_base::fault_injection::FsFaultPoint::CaptureAssetPublish,
        )
        .map_err(io_error)?;
        let size = (self.samples * 2) as u32;
        if !self.published {
            let header = koe_engine::wav::OpusWave::wav_header_with_rate(size, self.sample_rate);
            self.file.seek(SeekFrom::Start(0)).map_err(io_error)?;
            self.file.write_all(&header).map_err(io_error)?;
            self.file.set_len(44 + u64::from(size)).map_err(io_error)?;
            self.file.sync_all().map_err(io_error)?;
            self.samples_since_sync = 0;
            publish_staging_file(&self.staging, &self.target).map_err(io_error)?;
            self.published = true;
        }
        File::open(&self.target)
            .and_then(|f| f.sync_all())
            .map_err(io_error)?;
        File::open(self.target.parent().ok_or("无效音频目录")?)
            .and_then(|f| f.sync_all())
            .map_err(io_error)?;
        Ok(())
    }
    /// Removes only this session's unpublished spool after producer termination.
    pub fn discard(&mut self) -> Result<(), String> {
        if self.published {
            return Err("音频已提交，不能丢弃待保存的记录".into());
        }
        match fs::remove_file(&self.staging) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_error(e)),
        }
    }
    /// Removes this session's unpublished or provisionally published audio.
    /// The caller must establish that no committed recording owns the asset.
    pub fn discard_uncommitted(&mut self) -> Result<(), String> {
        if self.published {
            match fs::remove_file(&self.target) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_error(e)),
            }
            self.published = false;
        }
        self.discard()
    }

    /// Removes the redundant staging name only after metadata has committed.
    pub fn release_staging(&self) {
        let _ = fs::remove_file(&self.staging);
    }
}
fn publish_staging_file(staging: &Path, target: &Path) -> std::io::Result<()> {
    publish_staging_with(staging, target, |src, dst| fs::hard_link(src, dst))
}

fn publish_staging_with<F>(staging: &Path, target: &Path, link_fn: F) -> std::io::Result<()>
where
    F: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    match link_fn(staging, target) {
        Ok(()) => Ok(()),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported
            ) =>
        {
            if fs::symlink_metadata(target).is_ok() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "target audio already exists",
                ));
            }
            copy_staging_atomically(staging, target)
        }
        Err(err) => Err(err),
    }
}

fn copy_staging_atomically(staging: &Path, target: &Path) -> std::io::Result<()> {
    let tmp_path = target.with_extension("publish-tmp");
    let _ = fs::remove_file(&tmp_path);
    let result = (|| -> std::io::Result<()> {
        let mut src = File::open(staging)?;
        let mut tmp = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        std::io::copy(&mut src, &mut tmp)?;
        tmp.sync_all()?;
        drop(tmp);
        fs::rename(&tmp_path, target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn salvage_truncated_capture_prefix(
    file: &mut File,
    file_len: u64,
) -> std::io::Result<Option<(u64, u64)>> {
    use std::io::Read;
    if file_len < 46 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut hdr = [0u8; 44];
    file.read_exact(&mut hdr)?;
    let fmt_len = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
    let audio_fmt = u16::from_le_bytes([hdr[20], hdr[21]]);
    let channels = u16::from_le_bytes([hdr[22], hdr[23]]);
    let sample_rate = u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]);
    let bits_per_sample = u16::from_le_bytes([hdr[34], hdr[35]]);
    let declared_data = u32::from_le_bytes([hdr[40], hdr[41], hdr[42], hdr[43]]);
    if &hdr[0..4] != b"RIFF"
        || &hdr[8..12] != b"WAVE"
        || &hdr[12..16] != b"fmt "
        || fmt_len != 16
        || audio_fmt != 1
        || channels != 1
        || !(8_000..=96_000).contains(&sample_rate)
        || bits_per_sample != 16
        || &hdr[36..40] != b"data"
    {
        return Ok(None);
    }
    let actual_pcm = (file_len - 44) & !1;
    if actual_pcm == 0 || u64::from(declared_data) <= actual_pcm || actual_pcm > u64::from(u32::MAX - 36) {
        return Ok(None);
    }
    let repaired_len = 44 + actual_pcm;
    let repaired_header =
        koe_engine::wav::OpusWave::wav_header_with_rate(actual_pcm as u32, sample_rate);
    file.set_len(repaired_len)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&repaired_header)?;
    file.sync_all()?;
    file.seek(SeekFrom::Start(0))?;
    let duration_ms = koe_engine::wav::pcm_wave_duration(file, repaired_len)?;
    Ok(Some((repaired_len, duration_ms)))
}

fn io_error(e: std::io::Error) -> String {
    format!("麦克风录音保存失败：{e}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wav_capacity_stops_without_overwriting_the_accepted_prefix() {
        let root = std::env::temp_dir().join(format!("koe-wav-limit-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let mut asset = CaptureAsset::create(&root, "mic-capacity", 16000).unwrap();
        asset.append(&[7, 8]).unwrap();
        let original = fs::read(&asset.staging).unwrap();
        asset.samples = (u32::MAX as u64 - 36) / 2 - 1;
        let result = asset.append(&[9, 10]);
        let after = fs::read(&asset.staging).unwrap();
        asset.discard().unwrap();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(after, original);
        assert_eq!(result.unwrap(), AppendOutcome::CapacityReached);
    }

    #[test]
    fn publish_staging_falls_back_to_atomic_copy_on_permission_denied() {
        let root = std::env::temp_dir().join(format!(
            "koe-publish-fallback-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let staging = root.join("sample.capture");
        let target = root.join("sample.wav");
        let payload = b"RIFF-test-audio-payload";
        fs::write(&staging, payload).unwrap();

        publish_staging_with(&staging, &target, |_, _| {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        })
        .unwrap();

        assert_eq!(fs::read(&target).unwrap(), payload);
        assert!(staging.exists());
        assert!(!target.with_extension("publish-tmp").exists());

        fs::write(&staging, b"different-bytes").unwrap();
        let dup = publish_staging_with(&staging, &target, |_, _| {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        assert_eq!(dup.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), payload);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn publish_staging_cleans_up_temp_file_on_missing_source() {
        let root = std::env::temp_dir().join(format!(
            "koe-publish-missing-src-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let staging = root.join("missing.capture");
        let target = root.join("missing.wav");
        let stale_tmp = target.with_extension("publish-tmp");
        fs::write(&stale_tmp, b"stale").unwrap();

        let err = publish_staging_with(&staging, &target, |_, _| {
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert!(!target.exists());
        assert!(!stale_tmp.exists());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn periodic_sync_resets_every_two_seconds_and_flush_durable_recovers_unsynced_chunks() {
        let root = std::env::temp_dir().join(format!(
            "koe-periodic-sync-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let id = "mic-periodic-sync";
        let mut asset = CaptureAsset::create(&root, id, 16_000).unwrap();
        let chunk = vec![123i16; 4_000];
        for i in 1..=7u64 {
            assert_eq!(asset.append(&chunk).unwrap(), AppendOutcome::Written);
            assert_eq!(asset.samples_since_sync, i * 4_000);
        }
        assert_eq!(asset.append(&chunk).unwrap(), AppendOutcome::Written);
        assert_eq!(asset.samples_since_sync, 0);

        assert_eq!(asset.append(&chunk).unwrap(), AppendOutcome::Written);
        assert_eq!(asset.samples_since_sync, 4_000);
        asset.flush_durable().unwrap();
        assert_eq!(asset.samples_since_sync, 0);
        asset.flush_durable().unwrap();
        assert_eq!(asset.samples_since_sync, 0);

        assert_eq!(asset.append(&chunk).unwrap(), AppendOutcome::Written);
        assert_eq!(asset.samples_since_sync, 4_000);
        drop(asset);

        let recovered_ms = CaptureAsset::recover(&root, id)
            .unwrap()
            .expect("unsynced written chunks must still recover after process exit");
        assert_eq!(recovered_ms, 2_500);
        CaptureAsset::release_recovered(&root, id).unwrap();

        let id_trunc = "mic-power-loss-header-ahead";
        let mut trunc_asset = CaptureAsset::create(&root, id_trunc, 16_000).unwrap();
        trunc_asset.append(&chunk).unwrap();
        let staging_path = trunc_asset.staging.clone();
        drop(trunc_asset);
        let ahead_header = koe_engine::wav::OpusWave::wav_header_with_rate(32_000, 16_000);
        let mut f = OpenOptions::new().write(true).open(&staging_path).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(&ahead_header).unwrap();
        drop(f);
        assert_eq!(CaptureAsset::recover(&root, id_trunc).unwrap(), Some(250));
        CaptureAsset::release_recovered(&root, id_trunc).unwrap();

        fs::remove_dir_all(&root).unwrap();
    }
}
