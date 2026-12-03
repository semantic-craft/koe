#![allow(clippy::unwrap_used)]

use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::recording_assets::{audio_path, clone_audio};
use koe_engine::{
    hash::sha256_hex,
    wav::{parse_pcm_wave, OpusWave},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

#[test]
#[ignore = "release benchmark: run with --ignored --nocapture"]
fn wave_b1_audio_benchmark() {
    let sandbox = Sandbox::new();
    let root = &sandbox.0;
    let source = audio_path(root, "source").unwrap();
    let destination = audio_path(root, "destination").unwrap();
    let pcm_len = 192 * 1024 * 1024 - 44;
    let mut writer = fs::File::create(&source).unwrap();
    std::io::Write::write_all(&mut writer, &OpusWave::wav_header(pcm_len as u32)).unwrap();
    writer.set_len(192 * 1024 * 1024).unwrap();
    drop(writer);
    assert_eq!(fs::metadata(&source).unwrap().len(), 192 * 1024 * 1024);
    assert!(!destination.exists());
    let start = Instant::now();
    clone_audio(root, "source", "destination").unwrap();
    println!(
        "audio_copy elapsed_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(fs::metadata(&destination).unwrap().len(), 192 * 1024 * 1024);
}

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "koe-retranscribe-clone-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("audio")).unwrap();
        Self(root)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn valid_wave() -> Vec<u8> {
    let payload: Vec<u8> = (0..32_000).map(|i| (i % 251) as u8).collect();
    let mut wav = OpusWave::wav_header(payload.len() as u32).to_vec();
    wav.extend(payload);
    wav
}

#[test]
fn clone_audio_preserves_exact_bytes_and_never_overwrites_conflicting_audio() {
    let dir = Sandbox::new();
    let src = audio_path(&dir.0, "source").unwrap();
    let dst = audio_path(&dir.0, "destination").unwrap();
    let wav = valid_wave();
    fs::write(&src, &wav).unwrap();
    assert_eq!(clone_audio(&dir.0, "source", "destination").unwrap(), dst);
    let hash = sha256_hex(&wav);
    assert_eq!(sha256_hex(&fs::read(&src).unwrap()), hash);
    assert_eq!(sha256_hex(&fs::read(&dst).unwrap()), hash);
    assert_eq!(clone_audio(&dir.0, "source", "destination").unwrap(), dst);

    let mut conflicting = wav.clone();
    *conflicting.last_mut().unwrap() ^= 1;
    for bytes in [&conflicting[..], &conflicting[..conflicting.len() - 2]] {
        fs::write(&dst, bytes).unwrap();
        assert_eq!(
            clone_audio(&dir.0, "source", "destination").unwrap_err(),
            "录音内容已存在，不能覆盖原文所引用的音频"
        );
        assert_eq!(fs::read(&dst).unwrap(), bytes);
        assert_eq!(sha256_hex(&fs::read(&src).unwrap()), hash);
    }
}

#[test]
fn clone_audio_rejects_invalid_wav_with_the_existing_parser_error() {
    let dir = Sandbox::new();
    let src = audio_path(&dir.0, "source").unwrap();
    let dst = audio_path(&dir.0, "destination").unwrap();
    let valid = valid_wave();
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    let mut bad_format = valid.clone();
    bad_format[34] = 8;
    let mut bad_chunk = valid.clone();
    bad_chunk[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut no_data = valid.clone();
    no_data[36..40].copy_from_slice(b"JUNK");
    let mut odd_samples = OpusWave::wav_header(3).to_vec();
    odd_samples.extend([1, 2, 3]);
    for bytes in [
        &valid[..11],
        &valid[..valid.len() - 1],
        &bad_magic,
        &bad_format,
        &bad_chunk,
        &no_data,
        &odd_samples,
    ] {
        fs::write(&src, bytes).unwrap();
        let expected = parse_pcm_wave(bytes).err().unwrap();
        assert_eq!(
            clone_audio(&dir.0, "source", "destination").unwrap_err(),
            expected
        );
        assert!(!dst.exists());
        assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 1);
    }
}

#[test]
fn clone_audio_cleans_staging_on_copy_sync_or_rename_fault() {
    let dir = Sandbox::new();
    let src = audio_path(&dir.0, "source").unwrap();
    let dst = audio_path(&dir.0, "destination").unwrap();
    let wav = valid_wave();
    fs::write(&src, &wav).unwrap();
    for point in [
        FsFaultPoint::AtomicWrite,
        FsFaultPoint::AtomicSync,
        FsFaultPoint::AtomicRename,
    ] {
        let guard = arm_fs_fault(point, 0, "injected failure");
        assert!(clone_audio(&dir.0, "source", "destination").is_err());
        drop(guard);
        assert!(!dst.exists());
        assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 1);
        assert_eq!(fs::read(&src).unwrap(), wav);
    }
    clone_audio(&dir.0, "source", "destination").unwrap();
    assert_eq!(fs::read(&dst).unwrap(), wav);
}
