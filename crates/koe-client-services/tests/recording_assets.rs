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

fn import_wave(encoding: u16, bits: u16, samples: &[u8], extensible: bool) -> Vec<u8> {
    let mut fmt = Vec::new();
    fmt.extend(if extensible { 0xfffeu16 } else { encoding }.to_le_bytes());
    fmt.extend(1u16.to_le_bytes());
    fmt.extend(48_000u32.to_le_bytes());
    fmt.extend((48_000 * u32::from(bits / 8)).to_le_bytes());
    fmt.extend((bits / 8).to_le_bytes());
    fmt.extend(bits.to_le_bytes());
    if extensible {
        fmt.extend(22u16.to_le_bytes());
        fmt.extend(bits.to_le_bytes());
        fmt.extend(4u32.to_le_bytes());
        fmt.extend(u32::from(encoding).to_le_bytes());
        fmt.extend([0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);
    }
    let mut wave = b"RIFF\0\0\0\0WAVE".to_vec();
    for (name, data) in [
        (b"JUNK", &[1, 2, 3][..]),
        (b"fmt ", &fmt),
        (b"bext", &[0; 8]),
        (b"data", samples),
    ] {
        wave.extend(name);
        wave.extend((data.len() as u32).to_le_bytes());
        wave.extend(data);
        if data.len() % 2 != 0 {
            wave.push(0);
        }
    }
    let len = (wave.len() - 8) as u32;
    wave[4..8].copy_from_slice(&len.to_le_bytes());
    wave
}

#[test]
fn imports_high_resolution_waves_idempotently_without_overwriting_conflicts() {
    use koe_client_services::recording_assets::import_recording;
    let pcm: Vec<u8> = [0x7fffffi32, -0x800000, 0x400000, -0x400000, 128, -128]
        .iter()
        .flat_map(|v| v.to_le_bytes()[..3].to_vec())
        .cycle()
        .take(48_000 * 3)
        .collect();
    let float: Vec<u8> = [
        2.0f32,
        -1.5,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.5,
    ]
    .iter()
    .flat_map(|v| v.to_le_bytes())
    .cycle()
    .take(48_000 * 4)
    .collect();
    for (encoding, bits, payload, expected) in [
        (1, 24, &pcm, [32767, -32768, 16384, -16384, 1, -1]),
        (3, 32, &float, [32112, -24084, 0, 16056, -16056, 8028]),
    ] {
        for extensible in [false, true] {
            let dir = Sandbox::new();
            let source = dir.0.join("source.wav");
            let bytes = import_wave(encoding, bits, payload, extensible);
            fs::write(&source, &bytes).unwrap();
            let imported = import_recording(&dir.0, &source, 0).unwrap();
            assert_eq!(imported.id, format!("import-{}", sha256_hex(&bytes)));
            assert_eq!(imported.duration_ms, 1000);
            assert!(imported.has_audio);
            let dest = audio_path(&dir.0, &imported.id).unwrap();
            let managed = fs::read(&dest).unwrap();
            let wav = parse_pcm_wave(&managed).unwrap();
            assert_eq!(wav.sample_rate, 48000);
            assert_eq!(managed.len(), 44 + 48_000 * 2);
            let actual: Vec<i16> = wav
                .samples
                .as_chunks::<2>()
                .0
                .iter()
                .take(6)
                .map(|v| i16::from_le_bytes(*v))
                .collect();
            assert_eq!(actual, expected);
            assert_eq!(
                import_recording(&dir.0, &source, 0).unwrap().id,
                imported.id
            );
            assert_eq!(fs::read(&dest).unwrap(), managed);
            for conflicting in [b"conflict".to_vec(), [managed.clone(), vec![1]].concat()] {
                fs::write(&dest, &conflicting).unwrap();
                assert!(import_recording(&dir.0, &source, 0).is_err());
                assert_eq!(fs::read(&dest).unwrap(), conflicting);
            }
            assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 1);
        }
    }
}

#[test]
fn high_resolution_import_retries_after_atomic_faults() {
    use koe_client_services::recording_assets::import_recording;
    let dir = Sandbox::new();
    let source = dir.0.join("source.wav");
    let bytes = import_wave(1, 24, &[0, 0, 1, 0, 0, 2], false);
    fs::write(&source, &bytes).unwrap();
    for point in [
        FsFaultPoint::AtomicWrite,
        FsFaultPoint::AtomicSync,
        FsFaultPoint::AtomicRename,
    ] {
        let guard = arm_fs_fault(point, 0, "injected failure");
        let err = import_recording(&dir.0, &source, 0).err().unwrap();
        drop(guard);
        assert!(err.contains("injected failure"), "{err}");
        assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 0);
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
    assert!(import_recording(&dir.0, &source, 0).unwrap().has_audio);
}

#[test]
fn import_rejects_same_size_wav_rewrite_with_restored_mtime() {
    use koe_client_base::fault_injection::run_at_fs_fault;
    use koe_client_services::recording_assets::import_recording;
    use std::{
        fs::FileTimes,
        io::{Seek, SeekFrom, Write},
    };

    let dir = Sandbox::new();
    let source = dir.0.join("changing.wav");
    let original = import_wave(1, 16, &vec![0; 256 * 1024], false);
    fs::write(&source, &original).unwrap();
    let mtime = fs::metadata(&source).unwrap().modified().unwrap();
    let changed_source = source.clone();
    let _rewrite = run_at_fs_fault(FsFaultPoint::AtomicWrite, move || {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .open(changed_source)
            .unwrap();
        file.seek(SeekFrom::End(-4)).unwrap();
        file.write_all(&[9, 0, 4, 0]).unwrap();
        file.set_times(FileTimes::new().set_modified(mtime))
            .unwrap();
    });

    let result = import_recording(&dir.0, &source, 0);
    assert_eq!(fs::metadata(&source).unwrap().modified().unwrap(), mtime);
    assert_ne!(fs::read(&source).unwrap(), original);
    assert!(result.err().is_some_and(|e| e.contains("源录音发生变化")));
    assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 0);
}

#[test]
fn unrelated_wav_can_publish_while_an_import_is_writing() {
    use koe_client_base::fault_injection::run_at_fs_fault;
    use koe_client_services::recording_assets::import_recording;
    use std::{sync::mpsc, thread, time::Duration};

    let dir = Sandbox::new();
    let background = dir.0.join("background.wav");
    let foreground = dir.0.join("foreground.wav");
    fs::write(&background, import_wave(1, 16, &[1, 0], false)).unwrap();
    fs::write(&foreground, import_wave(1, 16, &[2, 0], false)).unwrap();
    let (at_write, writing) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let (done, completed) = mpsc::channel();
    let limit = Duration::from_secs(3);
    thread::scope(|scope| {
        let write_root = &dir.0;
        let first = scope.spawn(move || {
            let _pause = run_at_fs_fault(FsFaultPoint::AtomicWrite, move || {
                at_write.send(()).unwrap();
                let _ = release.recv_timeout(limit * 4);
            });
            import_recording(write_root, &background, 0)
        });
        writing.recv_timeout(limit).unwrap();
        scope.spawn(move || {
            done.send(import_recording(write_root, &foreground, 0))
                .unwrap();
        });
        let foreground_result = completed.recv_timeout(limit);
        resume.send(()).unwrap();
        assert!(first.join().unwrap().is_ok());
        assert!(
            foreground_result.is_ok_and(|result| result.is_ok()),
            "foreground import waited for the staging writer"
        );
    });
    assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 2);
}

#[test]
fn transcription_stream_matches_legacy_pcm_across_buffer_boundaries() {
    use koe_client_services::recording_assets::transcription_pcm;
    let dir = Sandbox::new();
    for rate in [16_000u32, 44_100, 48_000] {
        for channels in [1u16, 2] {
            let samples: Vec<u8> = (0..70_003 * u32::from(channels))
                .flat_map(|i| (i.wrapping_mul(7919) as i16).to_le_bytes())
                .collect();
            let mut wave = OpusWave::wav_header_with_rate(samples.len() as u32, rate).to_vec();
            wave[22..24].copy_from_slice(&channels.to_le_bytes());
            wave[28..32].copy_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
            wave[32..34].copy_from_slice(&(channels * 2).to_le_bytes());
            wave.extend(samples);
            fs::write(audio_path(&dir.0, "sample").unwrap(), &wave).unwrap();
            assert_eq!(
                transcription_pcm(&dir.0, "sample").unwrap(),
                parse_pcm_wave(&wave).unwrap().mono_16khz()
            );
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn transcription_skips_large_ancillary_chunk_with_bounded_memory() {
    use koe_client_services::recording_assets::transcription_pcm;
    use std::{
        env,
        io::{Seek, SeekFrom, Write},
        path::Path,
        process::Command,
    };

    const ASSET_ID: &str = "koe-transcription-memory-probe";
    const JUNK_BYTES: u32 = 256 * 1024 * 1024;
    const BUDGET_BYTES: u64 = 128 * 1024 * 1024;
    let pcm = [1, 0, 255, 127];
    let probe_root = Path::new(".");
    if audio_path(probe_root, ASSET_ID).unwrap().is_file() {
        assert_eq!(transcription_pcm(probe_root, ASSET_ID).unwrap(), pcm);
        #[cfg(target_os = "linux")]
        {
            let status = fs::read_to_string("/proc/self/status").unwrap();
            let high_water_kib = status
                .lines()
                .find_map(|line| {
                    line.strip_prefix("VmHWM:")?
                        .split_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()
                })
                .unwrap();
            assert!(
                high_water_kib * 1024 < BUDGET_BYTES,
                "peak RSS was {high_water_kib} KiB"
            );
        }
        return;
    }

    let dir = Sandbox::new();
    let mut wave = OpusWave::wav_header_with_rate(pcm.len() as u32, 16_000);
    wave[4..8].copy_from_slice(&(36 + 8 + JUNK_BYTES + pcm.len() as u32).to_le_bytes());
    let mut file = fs::File::create(audio_path(&dir.0, ASSET_ID).unwrap()).unwrap();
    file.write_all(&wave[..36]).unwrap();
    file.write_all(b"JUNK").unwrap();
    file.write_all(&JUNK_BYTES.to_le_bytes()).unwrap();
    file.seek(SeekFrom::Current(i64::from(JUNK_BYTES))).unwrap();
    file.write_all(&wave[36..]).unwrap();
    file.write_all(&pcm).unwrap();
    drop(file);

    let executable = env::current_exe().unwrap();
    #[cfg(target_os = "macos")]
    let mut child = {
        let mut time = Command::new("/usr/bin/time");
        time.arg("-l").arg(executable);
        time
    };
    #[cfg(target_os = "linux")]
    let mut child = Command::new(executable);
    let run = child
        .args([
            "--exact",
            "transcription_skips_large_ancillary_chunk_with_bounded_memory",
        ])
        .current_dir(&dir.0)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success(),
        "{}\n{stderr}",
        String::from_utf8_lossy(&run.stdout)
    );
    #[cfg(target_os = "macos")]
    {
        let peak_bytes = stderr
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_suffix("maximum resident set size")?
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .unwrap();
        assert!(peak_bytes < BUDGET_BYTES, "peak RSS was {peak_bytes} bytes");
    }
}

#[test]
fn import_preserves_pcm16_bytes_and_rejects_invalid_extended_formats() {
    use koe_client_services::recording_assets::import_recording;
    let dir = Sandbox::new();
    let source = dir.0.join("source.wav");
    let bytes = import_wave(1, 16, &[1, 2, 3, 4], false);
    fs::write(&source, &bytes).unwrap();
    let imported = import_recording(&dir.0, &source, 0).unwrap();
    let target = audio_path(&dir.0, &imported.id).unwrap();
    assert_eq!(imported.id, format!("import-{}", sha256_hex(&bytes)));
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert_eq!(
        import_recording(&dir.0, &source, 0).unwrap().id,
        imported.id
    );

    let extended = import_wave(1, 24, &[0, 0, 1], true);
    fs::write(&source, &extended).unwrap();
    assert!(import_recording(&dir.0, &source, 0).is_ok());
    // fmt body begins at byte 32 after the padded JUNK chunk.
    for (at, value) in [(32 + 16, 21), (32 + 18, 16), (32 + 24, 7), (32 + 39, 0)] {
        let mut invalid = extended.clone();
        invalid[at] = value;
        fs::write(&source, &invalid).unwrap();
        assert!(import_recording(&dir.0, &source, 0).is_err(), "offset {at}");
    }
    for bytes in [
        import_wave(1, 8, &[1, 2], false),
        import_wave(6, 16, &[1, 2], false),
        import_wave(1, 24, &[0, 1], false),
    ] {
        fs::write(&source, bytes).unwrap();
        assert!(import_recording(&dir.0, &source, 0).is_err());
    }
    assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 2);
}

#[test]
fn imports_wav_above_text_limit_and_rejects_over_capacity_files() {
    use koe_client_services::recording_assets::import_recording;
    use std::io::{Seek, SeekFrom, Write};
    let dir = Sandbox::new();
    let source = dir.0.join("large.wav");
    let mut wave = import_wave(1, 24, &[0, 0, 1], false);
    let junk_len = 256 * 1024 * 1024u32;
    // Replace the small padded metadata chunk with a sparse, large one.
    let len = (wave.len() - 4) as u32 + junk_len;
    wave[4..8].copy_from_slice(&(len - 8).to_le_bytes());
    wave[16..20].copy_from_slice(&junk_len.to_le_bytes());
    let mut file = fs::File::create(&source).unwrap();
    file.write_all(&wave[..20]).unwrap();
    file.seek(SeekFrom::Current(i64::from(junk_len))).unwrap();
    file.write_all(&wave[24..]).unwrap();
    drop(file);
    assert_eq!(fs::metadata(&source).unwrap().len(), u64::from(len));
    let imported = import_recording(&dir.0, &source, 0).unwrap();
    assert_eq!(
        fs::metadata(audio_path(&dir.0, &imported.id).unwrap())
            .unwrap()
            .len(),
        46
    );

    let file = fs::File::options().write(true).open(&source).unwrap();
    file.set_len(2 * 1024 * 1024 * 1024 + 1).unwrap();
    assert!(import_recording(&dir.0, &source, 0).is_err());
    drop(file);
    let text = dir.0.join("large.txt");
    fs::File::create(&text)
        .unwrap()
        .set_len(256 * 1024 * 1024 + 1)
        .unwrap();
    assert!(import_recording(&dir.0, &text, 0).is_err());
    assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn wav_import_refuses_source_and_destination_symlinks() {
    use koe_client_services::recording_assets::import_recording;
    use std::os::unix::fs::symlink;
    let dir = Sandbox::new();
    let source = dir.0.join("real.wav");
    let link = dir.0.join("linked.wav");
    let bytes = valid_wave();
    fs::write(&source, &bytes).unwrap();
    symlink(&source, &link).unwrap();
    assert!(import_recording(&dir.0, &link, 0).is_err());
    let target = audio_path(&dir.0, &format!("import-{}", sha256_hex(&bytes))).unwrap();
    symlink(&source, &target).unwrap();
    assert!(import_recording(&dir.0, &source, 0).is_err());
    assert!(fs::symlink_metadata(target)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read(source).unwrap(), bytes);
}

struct MockOpusDecoder {
    sample_rate: u32,
    step: i16,
}

impl koe_engine::wav::OpusStreamDecoder for MockOpusDecoder {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn decode_trimmed_packet(&mut self, packet: &[u8], out_pcm16_le: &mut Vec<u8>) -> bool {
        if packet.is_empty() || packet[0] != 0x78 {
            return false;
        }
        self.step = self.step.saturating_add(1);
        let samples = (self.sample_rate as usize) / 50;
        out_pcm16_le.reserve(samples * 2);
        for i in 0..samples {
            let val = self.step.saturating_mul(100).saturating_add(i as i16);
            out_pcm16_le.extend_from_slice(&val.to_le_bytes());
        }
        true
    }

    fn reset(&mut self) {
        self.step = 0;
    }
}

fn mock_opus_factory(sample_rate: u32) -> Option<Box<dyn koe_engine::wav::OpusStreamDecoder>> {
    if !OpusWave::is_valid_sample_rate(sample_rate) {
        return None;
    }
    Some(Box::new(MockOpusDecoder {
        sample_rate,
        step: 0,
    }))
}

fn sample_raw_opus(frames: usize) -> Vec<u8> {
    let mut raw = vec![0u8; frames * koe_engine::ogg_opus::FRAME_SIZE];
    for idx in 0..frames {
        let start = idx * koe_engine::ogg_opus::FRAME_SIZE;
        raw[start] = 0x78;
        raw[start + 1] = (idx as u8).wrapping_add(1);
    }
    raw
}

fn write_paired_opus_wav(
    root: &std::path::Path,
    id: &str,
    frames: usize,
    wav_payload_len: usize,
    mtime_secs: u64,
    corrupt_opus: bool,
) -> u64 {
    use std::time::{Duration, UNIX_EPOCH};

    let raw = sample_raw_opus(frames);
    let mut ogg = koe_engine::ogg_opus::OggOpus::mux_raw_frames(&raw);
    if corrupt_opus {
        *ogg.last_mut().unwrap() ^= 0xFF;
    }
    koe_client_services::recording_assets::save_opus(root, id, &ogg).unwrap();
    let wav_path = audio_path(root, id).unwrap();
    let mut wav = OpusWave::wav_header(wav_payload_len as u32).to_vec();
    wav.resize(44 + wav_payload_len, 0x11);
    fs::write(&wav_path, &wav).unwrap();
    let ts = UNIX_EPOCH + Duration::from_secs(mtime_secs);
    fs::OpenOptions::new()
        .write(true)
        .open(&wav_path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(ts))
        .unwrap();
    wav.len() as u64
}

#[test]
fn reclaim_redundant_opus_wavs_respects_priority_protection_wav_only_and_corrupt_opus() {
    use koe_client_services::recording_assets::{
        opus_path, reclaim_redundant_opus_wavs, AudioReclaimSummary,
    };
    use std::collections::BTreeSet;

    let dir = Sandbox::new();
    let root = &dir.0;
    let factory = Some(mock_opus_factory as koe_engine::wav::OpusDecoderFactory);

    let wav_only_ids = ["import-dji1", "import-dji1-dji-tx2", "mic-1", "mic-1-system"];
    for id in wav_only_ids {
        fs::write(audio_path(root, id).unwrap(), valid_wave()).unwrap();
    }

    let trash_small = write_paired_opus_wav(root, "bean-trash-small", 2, 1000, 100, false);
    let trash_big = write_paired_opus_wav(root, "bean-trash-big", 2, 5000, 200, false);
    let live_corrupt = write_paired_opus_wav(root, "bean-corrupt", 2, 4000, 50, true);
    let live_oldest = write_paired_opus_wav(root, "bean-live-old", 2, 3000, 150, false);
    let live_newest = write_paired_opus_wav(root, "bean-live-new", 2, 2000, 300, false);
    let protected_sz = write_paired_opus_wav(root, "bean-protected", 2, 6000, 10, false);

    let mut bad_tail_raw = sample_raw_opus(2);
    bad_tail_raw[160] = 0x00;
    let bad_tail_ogg = koe_engine::ogg_opus::OggOpus::mux_raw_frames(&bad_tail_raw);
    fs::write(opus_path(root, "bean-bad-tail").unwrap(), &bad_tail_ogg).unwrap();
    fs::write(audio_path(root, "bean-bad-tail").unwrap(), vec![0u8; 3500]).unwrap();
    let bad_tail_sz = 3500u64;

    let protected = BTreeSet::from(["bean-protected".to_string()]);
    let trashed = BTreeSet::from([
        "bean-trash-small".to_string(),
        "bean-trash-big".to_string(),
    ]);

    let total =
        trash_small + trash_big + live_corrupt + bad_tail_sz + live_oldest + live_newest + protected_sz;
    assert_eq!(
        reclaim_redundant_opus_wavs(root, &protected, &trashed, total, factory).unwrap(),
        AudioReclaimSummary::default()
    );

    let budget = protected_sz + live_corrupt + bad_tail_sz + live_newest;
    let summary =
        reclaim_redundant_opus_wavs(root, &protected, &trashed, budget, factory).unwrap();
    assert_eq!(summary.removed_files, 3);
    assert_eq!(summary.reclaimed_bytes, trash_big + trash_small + live_oldest);

    for evicted in ["bean-trash-big", "bean-trash-small", "bean-live-old"] {
        assert!(!audio_path(root, evicted).unwrap().exists(), "{evicted}.wav should be evicted");
        assert!(opus_path(root, evicted).unwrap().is_file(), "{evicted}.opus must remain");
    }
    for kept in ["bean-protected", "bean-corrupt", "bean-bad-tail", "bean-live-new"] {
        assert!(audio_path(root, kept).unwrap().is_file(), "{kept}.wav must stay");
        assert!(opus_path(root, kept).unwrap().is_file(), "{kept}.opus must stay");
    }
    for wav_only in wav_only_ids {
        assert!(audio_path(root, wav_only).unwrap().is_file(), "{wav_only}.wav must never be evicted");
    }
}

#[test]
fn ensure_opus_wav_preview_and_transcription_pcm_with_decoder_work_from_opus_only() {
    use koe_client_services::recording_assets::{
        ensure_opus_wav_preview, save_opus, sync_saved_device_audio, transcription_pcm_with_decoder,
    };
    use koe_engine::wav::{ASR_SAMPLE_RATE, WAV_SAMPLE_RATE};

    let dir = Sandbox::new();
    let root = &dir.0;
    let factory = Some(mock_opus_factory as koe_engine::wav::OpusDecoderFactory);

    let raw = sample_raw_opus(5);
    let ogg = koe_engine::ogg_opus::OggOpus::mux_raw_frames(&raw);
    save_opus(root, "bean-cold", &ogg).unwrap();
    let wav_path = audio_path(root, "bean-cold").unwrap();
    assert!(!wav_path.exists());
    assert_eq!(sync_saved_device_audio(root, "bean-cold", &ogg, true).unwrap(), Some(true));

    let pcm = transcription_pcm_with_decoder(root, "bean-cold", factory).unwrap();
    let expected_pcm = OpusWave::decode_raw_frames_to_pcm16(&raw, ASR_SAMPLE_RATE, factory).unwrap();
    assert_eq!(pcm, expected_pcm);
    assert!(!wav_path.exists(), "transcription must not materialize .wav on disk");

    assert!(ensure_opus_wav_preview(root, "bean-cold", &[40], factory).unwrap());
    assert!(wav_path.is_file());
    let expected_wav =
        OpusWave::decode_raw_frames_to_wav(&raw, WAV_SAMPLE_RATE, &[40], factory).unwrap();
    assert_eq!(fs::read(&wav_path).unwrap(), expected_wav);

    assert!(!ensure_opus_wav_preview(root, "bean-cold", &[40], factory).unwrap());
    assert!(!ensure_opus_wav_preview(root, "bean-missing", &[], factory).unwrap());

    fs::remove_file(&wav_path).unwrap();
    let guard = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "injected rename failure");
    assert!(ensure_opus_wav_preview(root, "bean-cold", &[40], factory).is_err());
    drop(guard);
    assert!(!wav_path.exists());
    assert_eq!(fs::read_dir(root.join("audio")).unwrap().count(), 1);
}

fn synthetic_voice_wav(sample_rate: u32, channels: u16, seconds: usize) -> Vec<u8> {
    let total_frames = (sample_rate as usize) * seconds;
    let pcm_bytes = total_frames * usize::from(channels) * 2;
    let mut header = OpusWave::wav_header_with_rate(pcm_bytes as u32, sample_rate);
    header[22..24].copy_from_slice(&channels.to_le_bytes());
    header[28..32].copy_from_slice(&(sample_rate * u32::from(channels) * 2).to_le_bytes());
    header[32..34].copy_from_slice(&(channels * 2).to_le_bytes());
    let mut wav = Vec::with_capacity(44 + pcm_bytes);
    wav.extend_from_slice(&header);
    for frame in 0..total_frames {
        let t = (frame as f64) / f64::from(sample_rate);
        let cycle_pos = t % 2.0;
        let sample = if cycle_pos < 0.7 {
            let env = (std::f64::consts::PI * cycle_pos / 0.7).sin();
            let f0 = 185.0 + 30.0 * (2.0 * std::f64::consts::PI * 1.3 * t).sin();
            let sig = 0.55 * (2.0 * std::f64::consts::PI * f0 * t).sin()
                + 0.30 * (2.0 * std::f64::consts::PI * (2.0 * f0) * t).sin()
                + 0.15 * (2.0 * std::f64::consts::PI * (3.0 * f0) * t).sin();
            (sig * env * 14_000.0).round() as i16
        } else {
            0i16
        };
        for _ in 0..channels {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
    }
    wav
}

struct HalfDurationDecoder(u32);

impl koe_engine::wav::OpusStreamDecoder for HalfDurationDecoder {
    fn sample_rate(&self) -> u32 {
        self.0
    }

    fn decode_trimmed_packet(&mut self, packet: &[u8], out_pcm16_le: &mut Vec<u8>) -> bool {
        if packet.is_empty() {
            return false;
        }
        let half_samples = (self.0 as usize) / 100;
        out_pcm16_le.extend(std::iter::repeat_n(0u8, half_samples * 2));
        true
    }

    fn reset(&mut self) {}
}

fn half_duration_decoder_factory(
    sample_rate: u32,
) -> Option<Box<dyn koe_engine::wav::OpusStreamDecoder>> {
    OpusWave::is_valid_sample_rate(sample_rate)
        .then(|| Box::new(HalfDurationDecoder(sample_rate)) as Box<dyn koe_engine::wav::OpusStreamDecoder>)
}

#[test]
fn compact_wav_lane_to_opus_verifies_roundtrip_dual_track_active_capture_and_reconcile() {
    use koe_client_services::recording_assets::{
        compact_wav_lane_to_opus, ensure_opus_wav_preview, opus_path, reclaim_redundant_opus_wavs,
        reconcile_audio_directory, transcription_pcm_with_decoder, OpusCompactionOutcome,
    };
    use std::collections::BTreeSet;

    let dir = Sandbox::new();
    let root = &dir.0;
    let enc = Some(koe_opus::create_libopus_encoder as koe_engine::ogg_opus::OpusEncoderFactory);
    let dec = Some(koe_opus::create_libopus_decoder as koe_engine::wav::OpusDecoderFactory);

    let mono_wav = synthetic_voice_wav(48_000, 1, 4);
    let stereo_wav = synthetic_voice_wav(44_100, 2, 4);
    fs::write(audio_path(root, "mic-main").unwrap(), &mono_wav).unwrap();
    fs::write(audio_path(root, "mic-main-system").unwrap(), &stereo_wav).unwrap();

    let first = compact_wav_lane_to_opus(root, "mic-main", enc, dec).unwrap();
    match first {
        OpusCompactionOutcome::Compacted {
            wav_bytes,
            opus_bytes,
            wav_duration_ms,
            opus_duration_ms,
        } => {
            assert_eq!(wav_bytes, mono_wav.len() as u64);
            assert!(opus_bytes * 10 < wav_bytes, "expected >10x compaction, got {opus_bytes}/{wav_bytes}");
            assert_eq!(wav_duration_ms, 4_000);
            assert!(opus_duration_ms.abs_diff(wav_duration_ms) <= 50);
        }
        OpusCompactionOutcome::Skipped => panic!("sealed WAV must compact"),
    }
    assert!(audio_path(root, "mic-main").unwrap().is_file(), "hot WAV stays until reclaim");
    assert_eq!(
        compact_wav_lane_to_opus(root, "mic-main", enc, dec).unwrap(),
        OpusCompactionOutcome::Skipped
    );

    assert!(matches!(
        compact_wav_lane_to_opus(root, "mic-main-system", enc, dec).unwrap(),
        OpusCompactionOutcome::Compacted { .. }
    ));

    let retained = BTreeSet::from([
        "mic-main.wav".to_string(),
        "mic-main.opus".to_string(),
        "mic-main-system.wav".to_string(),
    ]);
    assert_eq!(reconcile_audio_directory(root, &retained).unwrap(), 0);
    assert!(opus_path(root, "mic-main-system").unwrap().is_file());

    let reclaimed =
        reclaim_redundant_opus_wavs(root, &BTreeSet::new(), &BTreeSet::new(), 0, dec).unwrap();
    assert_eq!(reclaimed.removed_files, 2);
    assert!(!audio_path(root, "mic-main").unwrap().exists());
    assert!(!audio_path(root, "mic-main-system").unwrap().exists());

    for id in ["mic-main", "mic-main-system"] {
        let pcm = transcription_pcm_with_decoder(root, id, dec).unwrap();
        assert!(!pcm.is_empty());
        assert!(ensure_opus_wav_preview(root, id, &[], dec).unwrap());
        assert!(audio_path(root, id).unwrap().is_file());
    }

    fs::write(audio_path(root, "mic-live").unwrap(), &mono_wav).unwrap();
    fs::write(
        audio_path(root, "mic-live").unwrap().with_extension("capture"),
        b"active",
    )
    .unwrap();
    assert_eq!(
        compact_wav_lane_to_opus(root, "mic-live", enc, dec).unwrap(),
        OpusCompactionOutcome::Skipped
    );
    assert!(!opus_path(root, "mic-live").unwrap().exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real = dir.0.join("external-source.wav");
        fs::write(&real, &mono_wav).unwrap();
        symlink(&real, audio_path(root, "mic-symlink").unwrap()).unwrap();
        assert!(compact_wav_lane_to_opus(root, "mic-symlink", enc, dec).is_err());
        assert!(!opus_path(root, "mic-symlink").unwrap().exists());
    }
}

#[test]
fn compact_wav_lane_to_opus_preserves_wav_on_atomic_faults_and_duration_parity_mismatch() {
    use koe_client_services::recording_assets::{compact_wav_lane_to_opus, opus_path};

    let dir = Sandbox::new();
    let root = &dir.0;
    let enc = Some(koe_opus::create_libopus_encoder as koe_engine::ogg_opus::OpusEncoderFactory);
    let dec = Some(koe_opus::create_libopus_decoder as koe_engine::wav::OpusDecoderFactory);

    let wav = synthetic_voice_wav(48_000, 1, 4);
    let wav_hash = sha256_hex(&wav);
    let wav_file = audio_path(root, "mic-fault").unwrap();
    let opus_file = opus_path(root, "mic-fault").unwrap();
    fs::write(&wav_file, &wav).unwrap();

    for point in [
        FsFaultPoint::AtomicWrite,
        FsFaultPoint::AtomicSync,
        FsFaultPoint::AtomicRename,
    ] {
        let guard = arm_fs_fault(point, 0, "injected compaction fault");
        assert!(compact_wav_lane_to_opus(root, "mic-fault", enc, dec).is_err());
        drop(guard);
        assert!(!opus_file.exists(), "failed compaction must leave no .opus");
        assert_eq!(fs::read_dir(root.join("audio")).unwrap().count(), 1);
        assert_eq!(sha256_hex(&fs::read(&wav_file).unwrap()), wav_hash);
    }

    let bad_dec = Some(half_duration_decoder_factory as koe_engine::wav::OpusDecoderFactory);
    let err = compact_wav_lane_to_opus(root, "mic-fault", enc, bad_dec)
        .expect_err("duration parity mismatch must be rejected");
    assert!(err.contains("时长") || err.contains("校验"), "{err}");
    assert!(!opus_file.exists());
    assert_eq!(fs::read_dir(root.join("audio")).unwrap().count(), 1);
    assert_eq!(sha256_hex(&fs::read(&wav_file).unwrap()), wav_hash);
}

#[test]
#[ignore = "release benchmark: run with --release --ignored --nocapture"]
fn opus_compaction_and_capture_io_benchmark() {
    use koe_client_services::{
        capture_asset::CaptureAsset,
        recording_assets::{compact_wav_lane_to_opus, opus_path, OpusCompactionOutcome},
    };

    let enc = Some(koe_opus::create_libopus_encoder as koe_engine::ogg_opus::OpusEncoderFactory);
    let dec = Some(koe_opus::create_libopus_decoder as koe_engine::wav::OpusDecoderFactory);

    let dir = Sandbox::new();
    let root = &dir.0;
    let wav_5m = synthetic_voice_wav(48_000, 1, 300);
    let wav_5m_bytes = wav_5m.len() as u64;
    let wav_path = audio_path(root, "bench-5m").unwrap();
    let opus_file = opus_path(root, "bench-5m").unwrap();
    fs::write(&wav_path, &wav_5m).unwrap();

    let mut compact_times_ms = Vec::with_capacity(5);
    let mut final_opus_bytes = 0u64;
    let mut final_opus_ms = 0u64;
    for _ in 0..5 {
        let _ = fs::remove_file(&opus_file);
        let t0 = Instant::now();
        let outcome = compact_wav_lane_to_opus(root, "bench-5m", enc, dec).unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        compact_times_ms.push(elapsed_ms);
        match outcome {
            OpusCompactionOutcome::Compacted {
                opus_bytes,
                opus_duration_ms,
                ..
            } => {
                final_opus_bytes = opus_bytes;
                final_opus_ms = opus_duration_ms;
            }
            OpusCompactionOutcome::Skipped => panic!("benchmark WAV must compact"),
        }
    }
    compact_times_ms.sort_by(f64::total_cmp);
    let compact_p50_ms = compact_times_ms[compact_times_ms.len() / 2];
    let ratio = (wav_5m_bytes as f64) / (final_opus_bytes as f64);
    let realtime_x = 300_000.0 / compact_p50_ms;
    let duration_delta_ms = 300_000u64.abs_diff(final_opus_ms);

    let decoded_16k = koe_client_services::recording_assets::transcription_pcm_with_decoder(
        root,
        "bench-5m",
        dec,
    )
    .unwrap();
    let decoded_ms = (decoded_16k.len() as u64 / 2) * 1_000 / 16_000;
    let decoded_delta_ms = 300_000u64.abs_diff(decoded_ms);

    let mut ffprobe_info = String::from("unavailable");
    if let Ok(out) = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(&opus_file)
        .output()
    {
        if out.status.success() {
            let secs: f64 = String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .unwrap_or(-1.0);
            let ff_delta_ms = ((secs * 1_000.0) - 300_000.0).abs();
            ffprobe_info = format!("{secs:.6}s (delta={ff_delta_ms:.2}ms)");
            assert!(
                ff_delta_ms <= 50.0,
                "ffprobe duration delta {ff_delta_ms:.2}ms exceeded 50ms"
            );
        }
    }

    println!(
        "opus_5m_48k_35pct_speech: wav_bytes={wav_5m_bytes} opus_bytes={final_opus_bytes} ratio={ratio:.2}x compact_verify_p50_ms={compact_p50_ms:.2} realtime={realtime_x:.1}x container_delta_ms={duration_delta_ms} decoded_delta_ms={decoded_delta_ms} ffprobe={ffprobe_info}"
    );
    assert!(
        final_opus_bytes < 1_500_000,
        "compacted 5m opus {final_opus_bytes} exceeded 1.5 MB ceiling"
    );
    assert!(ratio > 20.0, "compression ratio {ratio:.2}x below 20x floor");
    assert!(
        realtime_x > 50.0,
        "compaction+verify speed {realtime_x:.1}x below 50x realtime floor"
    );
    assert!(
        duration_delta_ms <= 50 && decoded_delta_ms <= 50,
        "duration delta exceeded 50ms: container={duration_delta_ms}ms decoded={decoded_delta_ms}ms"
    );

    let block = vec![1234i16; 1_024];
    let blocks_60s = (48_000 * 60usize).div_ceil(1_024);
    let mut capture_times_ms = Vec::with_capacity(5);
    let mut last_stats = koe_client_services::capture_asset::CaptureIoStats::default();
    for round in 0..5usize {
        let id = format!("bench-cap-{round}");
        let mut cap = CaptureAsset::create(root, &id, 48_000).unwrap();
        let t0 = Instant::now();
        for _ in 0..blocks_60s {
            cap.append(&block).unwrap();
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        last_stats = cap.io_stats();
        cap.discard().unwrap();
        capture_times_ms.push(elapsed_ms);
    }
    capture_times_ms.sort_by(f64::total_cmp);
    let cap_p50_ms = capture_times_ms[capture_times_ms.len() / 2];
    let syncs = (blocks_60s * 1_024) as u64 / (48_000 * 2);
    let trunk_baseline_syscalls = (blocks_60s as u64) * 5 + syncs;
    let actual_syscalls = last_stats.appends
        + last_stats.header_flushes
        + last_stats.seek_ops
        + last_stats.truncate_ops
        + syncs;
    let syscall_reduction = (trunk_baseline_syscalls as f64) / (actual_syscalls as f64);
    println!(
        "capture_60s_48k_1024blk: p50_ms={cap_p50_ms:.2} appends={} truncates={} seeks={} header_flushes={} syscalls={actual_syscalls} trunk_baseline={trunk_baseline_syscalls} reduction={syscall_reduction:.2}x",
        last_stats.appends,
        last_stats.truncate_ops,
        last_stats.seek_ops,
        last_stats.header_flushes
    );
    assert!(
        syscall_reduction >= 3.0,
        "CaptureAsset syscall reduction {syscall_reduction:.2}x below 3.0x floor"
    );
}
