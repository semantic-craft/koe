use koe_client_services::capture_asset::CaptureAsset;
use std::{fs, path::PathBuf, process::Command};
struct Sandbox(PathBuf);
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
#[test]
fn failed_first_write_can_be_cancelled_and_restarted() {
    #[allow(clippy::disallowed_methods)]
    if let Ok(root) = std::env::var("KOE_CAPTURE_LIMIT_CHILD") {
        let mut asset = CaptureAsset::create(std::path::Path::new(&root), "mic-limit", 16000)
            .expect("reserving a stream must not strand a partial header on write failure");
        assert!(asset.append(&[1; 32]).is_err());
        asset.discard().unwrap();
        return;
    }
    let root =
        Sandbox(std::env::temp_dir().join(format!("koe-capture-limit-{}", std::process::id())));
    fs::create_dir_all(&root.0).unwrap();
    let script = "import os,resource,signal,sys\nsignal.signal(signal.SIGXFSZ,signal.SIG_IGN)\nresource.setrlimit(resource.RLIMIT_FSIZE,(16,resource.getrlimit(resource.RLIMIT_FSIZE)[1]))\nos.execv(sys.argv[1],[sys.argv[1],'--exact','failed_first_write_can_be_cancelled_and_restarted','--nocapture'])";
    let result = Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(std::env::current_exe().unwrap())
        .env("KOE_CAPTURE_LIMIT_CHILD", &root.0)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let mut asset = CaptureAsset::create(&root.0, "mic-limit", 16000).unwrap();
    asset.append(&[7; 160]).unwrap();
    asset.publish().unwrap();
    let bytes = fs::read(root.0.join("audio/mic-limit.wav")).unwrap();
    assert_eq!(bytes.len(), 364);
}

#[test]
fn recovered_audio_keeps_the_checkpoint_until_metadata_owner_releases_it() {
    let root =
        Sandbox(std::env::temp_dir().join(format!("koe-capture-recovery-{}", std::process::id())));
    fs::create_dir_all(&root.0).unwrap();
    let mut capture = CaptureAsset::create(&root.0, "interrupted", 16000).unwrap();
    capture.append(&[7; 320]).unwrap();
    drop(capture);
    assert_eq!(
        CaptureAsset::recover(&root.0, "interrupted").unwrap(),
        Some(20)
    );
    assert!(root.0.join("audio/interrupted.capture").is_file());
    assert!(root.0.join("audio/interrupted.wav").is_file());
    assert_eq!(
        CaptureAsset::recover(&root.0, "interrupted").unwrap(),
        Some(20)
    );
    CaptureAsset::release_recovered(&root.0, "interrupted").unwrap();
    assert!(!root.0.join("audio/interrupted.capture").exists());
    assert!(root.0.join("audio/interrupted.wav").is_file());
}

#[test]
fn throttled_header_recovers_full_trailing_pcm_mid_second_with_zero_bytes_lost() {
    let root = Sandbox(std::env::temp_dir().join(format!(
        "koe-capture-throttle-recover-{}",
        std::process::id()
    )));
    let _ = fs::remove_dir_all(&root.0);
    fs::create_dir_all(&root.0).unwrap();

    let mut capture = CaptureAsset::create(&root.0, "mid-second", 48_000).unwrap();
    let mut expected_pcm = Vec::new();
    for blk in 0..20u16 {
        let block: Vec<i16> = (0..1_024)
            .map(|i| ((blk as i32 * 31 + i) % 30_000) as i16)
            .collect();
        for &s in &block {
            expected_pcm.extend_from_slice(&s.to_le_bytes());
        }
        capture.append(&block).unwrap();
    }
    let stats = capture.io_stats();
    assert_eq!(stats.appends, 20);
    assert_eq!(stats.truncate_ops, 0, "happy sequential append must not call set_len");
    assert_eq!(stats.header_flushes, 1, "sub-second appends must throttle header rewrites");
    assert!(stats.seek_ops <= 3, "expected <=3 seeks for 20 sub-second blocks, got {}", stats.seek_ops);
    drop(capture);

    let staging = root.0.join("audio/mid-second.capture");
    let raw_before = fs::read(&staging).unwrap();
    assert_eq!(raw_before.len(), 44 + expected_pcm.len());
    let declared_before =
        u32::from_le_bytes([raw_before[40], raw_before[41], raw_before[42], raw_before[43]]);
    assert_eq!(declared_before, 1_024 * 2);

    let recovered_ms = CaptureAsset::recover(&root.0, "mid-second")
        .unwrap()
        .expect("mid-second crash must recover full trailing PCM");
    assert_eq!(recovered_ms, (20_480u64 * 1_000) / 48_000);

    let recovered_wav = fs::read(root.0.join("audio/mid-second.wav")).unwrap();
    assert_eq!(recovered_wav.len(), 44 + expected_pcm.len());
    assert_eq!(&recovered_wav[44..], expected_pcm.as_slice());
    CaptureAsset::release_recovered(&root.0, "mid-second").unwrap();
}

#[test]
fn capture_create_enforces_disk_space_floor_before_creating_spool() {
    use koe_client_services::capture_asset::MIN_CAPTURE_FREE_DISK_BYTES;

    let root = Sandbox(std::env::temp_dir().join(format!(
        "koe-capture-disk-floor-{}",
        std::process::id()
    )));
    let _ = fs::remove_dir_all(&root.0);
    fs::create_dir_all(&root.0).unwrap();

    let err = CaptureAsset::create_with_disk_floor(&root.0, "low-disk", 48_000, u64::MAX)
        .err()
        .expect("free space below floor must refuse capture");
    assert!(err.contains("空间"), "{err}");
    assert!(!root.0.join("audio/low-disk.capture").exists());
    assert!(!root.0.join("audio/low-disk.wav").exists());

    assert_eq!(MIN_CAPTURE_FREE_DISK_BYTES, 512 * 1024 * 1024);
    let mut ok = CaptureAsset::create_with_disk_floor(&root.0, "ok-disk", 48_000, 1024).unwrap();
    ok.discard().unwrap();
}

#[test]
fn append_retry_after_fault_rewinds_incomplete_bytes_without_corrupting_prefix() {
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};

    let root = Sandbox(std::env::temp_dir().join(format!(
        "koe-capture-retry-rewind-{}",
        std::process::id()
    )));
    let _ = fs::remove_dir_all(&root.0);
    fs::create_dir_all(&root.0).unwrap();

    let mut asset = CaptureAsset::create(&root.0, "retry-rewind", 48_000).unwrap();
    let b1 = vec![101i16; 1_024];
    let b2 = vec![202i16; 1_024];
    let b3 = vec![303i16; 1_024];
    asset.append(&b1).unwrap();
    asset.append(&b2).unwrap();
    {
        let _guard = arm_fs_fault(FsFaultPoint::CaptureAssetAppend, 0, "injected write fail");
        assert!(asset.append(&b3).is_err());
    }
    asset.append(&b3).unwrap();
    assert_eq!(asset.io_stats().truncate_ops, 1, "retry must rewind dirty length once");
    asset.flush_durable().unwrap();
    asset.publish().unwrap();

    let wav = fs::read(root.0.join("audio/retry-rewind.wav")).unwrap();
    let mut expected = Vec::new();
    for s in b1.iter().chain(&b2).chain(&b3) {
        expected.extend_from_slice(&s.to_le_bytes());
    }
    assert_eq!(&wav[44..], expected.as_slice());
}
