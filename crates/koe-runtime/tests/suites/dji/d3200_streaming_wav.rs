#![allow(clippy::unwrap_used)]

use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::{capture_asset::CaptureAsset, recording_assets};
use koe_engine::{
    frame::{ProtocolFrame, RX_MAGIC},
    ogg_opus::OggOpus,
    session::REAL_OPUS_20MS_440HZ_PACKET,
    transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES},
    wav::{OpusWave, WAV_SAMPLE_RATE},
};
use koe_runtime::{KoeRuntime, RecordQuery};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const FILE_ID: u32 = 950;
const NOW: u64 = 1_800_000_000;
const MARKS: [u32; 3] = [49, 50, 51];
const FACTORY: Option<koe_engine::wav::OpusDecoderFactory> = Some(koe_opus::create_libopus_decoder);

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "koe-d3200-wav-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rx(command: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = RX_MAGIC.to_vec();
    frame.extend_from_slice(&[1, 0x1a, command]);
    frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(ProtocolFrame::checksum(&frame));
    frame
}

fn feed_offline(runtime: &mut KoeRuntime, count: u32, frame: &[u8; OPUS_FRAME_BYTES]) {
    let mut head = FILE_ID.to_le_bytes().to_vec();
    head.extend_from_slice(&(count * SLICE_RECORD_BYTES as u32).to_le_bytes());
    runtime.ingest_ble_chunk(&rx(7, &head), NOW);
    for start in (0..count).step_by(100) {
        let mut batch = Vec::new();
        for seq in start..(start + 100).min(count) {
            batch.extend_from_slice(&seq.to_le_bytes());
            batch.push(u8::from(MARKS.contains(&seq)));
            batch.extend_from_slice(frame);
            batch.push(0);
        }
        runtime.ingest_ble_chunk(&rx(8, &batch), NOW);
    }
}

fn finish(runtime: &mut KoeRuntime) {
    runtime.ingest_ble_chunk(&rx(0x0a, &FILE_ID.to_le_bytes()), NOW);
}

fn asset_id(runtime: &KoeRuntime, count: u32) -> &str {
    let records = runtime.query_headers(RecordQuery::All);
    assert_eq!(records.len(), 1, "{}", runtime.snapshot(NOW));
    let record = records[0];
    assert_eq!(record.file_id(), FILE_ID);
    assert_eq!(record.duration_ms(), (u64::from(count) * 20).max(400));
    record.id()
}

fn padded_frame(packet: &[u8]) -> [u8; OPUS_FRAME_BYTES] {
    let mut frame = [0; OPUS_FRAME_BYTES];
    frame[..packet.len()].copy_from_slice(packet);
    frame
}

fn expected_wav(count: u32, frame: &[u8; OPUS_FRAME_BYTES]) -> Option<Vec<u8>> {
    let marks: Vec<_> = MARKS
        .iter()
        .filter(|&&seq| seq < count)
        .map(|&seq| u64::from(seq) * 20)
        .collect();
    OpusWave::decode_raw_frames_to_wav(
        &frame.repeat(count as usize),
        WAV_SAMPLE_RATE,
        &marks,
        FACTORY,
    )
}

fn assert_saved(root: &Path, runtime: &KoeRuntime, count: u32, frame: &[u8; OPUS_FRAME_BYTES]) {
    let id = asset_id(runtime, count);
    let opus = fs::read(recording_assets::opus_path(root, id).unwrap()).unwrap();
    assert!(opus == OggOpus::mux_raw_frames(&frame.repeat(count as usize)));
    let path = recording_assets::audio_path(root, id).unwrap();
    if let Some(expected) = expected_wav(count, frame) {
        let bytes = fs::read(path).unwrap();
        assert!(
            bytes == expected,
            "saved WAV differs from the in-memory decode"
        );
    } else {
        assert!(!path.exists());
    }
}

#[test]
fn offline_custody_preserves_wav_and_opus_bytes() {
    let frame = padded_frame(&REAL_OPUS_20MS_440HZ_PACKET);
    // These packets are skipped by libopus and leave Ogg custody intact.
    let undecodable = padded_frame(&[0xff]);
    assert!(expected_wav(1, &undecodable).is_none());
    for (count, frame) in [
        (3, frame),
        (6_003, frame),
        (55, [0; OPUS_FRAME_BYTES]),
        (55, undecodable),
    ] {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        feed_offline(&mut runtime, count, &frame);
        finish(&mut runtime);
        drop(runtime);
        let reopened = KoeRuntime::open(&dir.0).unwrap();
        assert_saved(&dir.0, &reopened, count, &frame);
    }
}

#[test]
fn offline_gap_retries_from_contiguous_prefix_without_counting_replayed_tail() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let frame = padded_frame(&REAL_OPUS_20MS_440HZ_PACKET);
    let mut head = FILE_ID.to_le_bytes().to_vec();
    head.extend_from_slice(&(4 * SLICE_RECORD_BYTES as u32).to_le_bytes());
    runtime.ingest_ble_chunk(&rx(7, &head), NOW);
    let batch = |seqs: &[u32]| {
        let mut payload = Vec::new();
        for &seq in seqs {
            payload.extend_from_slice(&seq.to_le_bytes());
            payload.push(0);
            payload.extend_from_slice(&frame);
            payload.push(0);
        }
        rx(8, &payload)
    };
    runtime.ingest_ble_chunk(&batch(&[0, 2, 3]), NOW);
    finish(&mut runtime);
    assert!(runtime.query_records(RecordQuery::All).is_empty());

    runtime.poll_timers(5_000, NOW + 5);
    assert!(runtime.drain_outbound_ble_frames().contains(
        &koe_engine::commands::DeviceCommands::start_transport_audio_file(
            FILE_ID, SLICE_RECORD_BYTES as u32, 0
        )
    ));
    runtime.ingest_ble_chunk(&batch(&[3]), NOW + 5);
    finish(&mut runtime);
    assert!(runtime.query_records(RecordQuery::All).is_empty());
    runtime.ingest_ble_chunk(&batch(&[0, 1, 2, 3]), NOW + 5);
    finish(&mut runtime);
    assert_saved(&dir.0, &runtime, 4, &frame);
}

#[test]
fn missing_first_offline_slice_exhausts_watchdog_even_with_repeated_heads() {
    use koe_engine::commands::DeviceCommands;

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let mut head = FILE_ID.to_le_bytes().to_vec();
    head.extend_from_slice(&(2 * SLICE_RECORD_BYTES as u32).to_le_bytes());
    let head = rx(7, &head);
    let mut payload = 1u32.to_le_bytes().to_vec();
    payload.push(0);
    payload.extend_from_slice(&padded_frame(&REAL_OPUS_20MS_440HZ_PACKET));
    payload.push(0);
    let tail_only = rx(8, &payload);
    let retry = DeviceCommands::start_transport_audio_file(FILE_ID, 0, 0);
    for attempt in 0..3 {
        runtime.ingest_ble_chunk(&head, NOW + attempt * 5);
        runtime.poll_timers(4_999, NOW + attempt * 5 + 4);
        runtime.ingest_ble_chunk(&tail_only, NOW + attempt * 5 + 4);
        runtime.poll_timers(1, NOW + (attempt + 1) * 5);
        let outbound = runtime.drain_outbound_ble_frames();
        assert_eq!(outbound.contains(&retry), attempt < 2);
    }
    assert_eq!(runtime.snapshot(NOW + 15)["device"]["transferPhase"], "failed");
    assert!(runtime.query_records(RecordQuery::All).is_empty());
}

#[test]
fn failed_wav_save_retries_without_another_device_transfer() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let frame = padded_frame(&REAL_OPUS_20MS_440HZ_PACKET);
    feed_offline(&mut runtime, 201, &frame);
    let fault = arm_fs_fault(FsFaultPoint::AtomicWrite, 2, "fixture interrupted WAV save");
    finish(&mut runtime);
    assert!(runtime
        .snapshot(NOW)
        .to_string()
        .contains("fixture interrupted WAV save"));
    assert!(runtime.query_records(RecordQuery::All).is_empty());
    assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 0);
    drop(fault);

    runtime.poll_timers(0, NOW);
    assert_saved(&dir.0, &runtime, 201, &frame);
}

#[test]
#[ignore = "measure the isolated process with /usr/bin/time -l"]
fn d3200_finalize_peak_rss() {
    const COUNT: u32 = 90_000;
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    feed_offline(
        &mut runtime,
        COUNT,
        &padded_frame(&REAL_OPUS_20MS_440HZ_PACKET),
    );
    finish(&mut runtime);
    // A long offline transfer has one logical timeline. WAV previews for
    // its physical pieces are now decoded on demand, not during the pull.
    let snapshot = runtime.snapshot(NOW);
    assert_eq!(snapshot["recordWindow"]["totalLiveCount"], 1);
    assert_eq!(snapshot["records"][0]["durationMs"], u64::from(COUNT) * 20);
    let parts = runtime.query_headers(RecordQuery::All);
    assert_eq!(parts.len(), 6);
    let mut wav_bytes = 0;
    let mut opus_bytes = 0;
    let mut duration_ms = 0;
    for part in parts {
        assert_eq!(part.file_id(), FILE_ID);
        let id = part.id();
        let wav = recording_assets::audio_path(&dir.0, id).unwrap();
        let opus = recording_assets::opus_path(&dir.0, id).unwrap();
        assert!(!wav.exists());
        let record = runtime.record(id).unwrap();
        assert!(recording_assets::ensure_opus_wav_preview(
            &dir.0,
            id,
            &record.aggregate.bookmarks,
            FACTORY,
        )
        .unwrap());
        let size = fs::metadata(wav).unwrap().len();
        assert_eq!(
            size,
            44 + part.duration_ms() * u64::from(WAV_SAMPLE_RATE) * 2 / 1_000
        );
        wav_bytes += size;
        opus_bytes += fs::metadata(opus).unwrap().len();
        duration_ms += part.duration_ms();
    }
    assert_eq!(duration_ms, u64::from(COUNT) * 20);
    assert_eq!(wav_bytes, 6 * 44 + u64::from(COUNT) * 1920);
    println!(
        "slices={COUNT} raw_bytes={} wav_bytes={wav_bytes} opus_bytes={opus_bytes}",
        COUNT as usize * OPUS_FRAME_BYTES
    );
}

#[test]
#[ignore = "measure the isolated process with /usr/bin/time -l"]
fn capture_recovery_peak_rss() {
    let dir = Sandbox::new();
    let path = recording_assets::audio_path(&dir.0, "mic-hour").unwrap();
    fs::create_dir(path.parent().unwrap()).unwrap();
    let mut staging = fs::File::create(path.with_extension("capture")).unwrap();
    let pcm_bytes = WAV_SAMPLE_RATE * 2 * 3600;
    staging.write_all(&OpusWave::wav_header(pcm_bytes)).unwrap();
    staging.set_len(44 + u64::from(pcm_bytes) + 5).unwrap();
    drop(staging);

    assert_eq!(
        CaptureAsset::recover(&dir.0, "mic-hour").unwrap(),
        Some(3_600_000)
    );
    // The five trailing bytes contain two complete PCM16 samples and
    // one torn sample. Recovery keeps both samples and repairs the header.
    let mut recovered = fs::File::open(path).unwrap();
    assert_eq!(
        recovered.metadata().unwrap().len(),
        44 + u64::from(pcm_bytes) + 4
    );
    let mut header = [0; 44];
    recovered.read_exact(&mut header).unwrap();
    assert_eq!(header, OpusWave::wav_header(pcm_bytes + 4));
}

#[test]
fn writer_preserves_chime_phase_across_batches_with_skipped_packets_and_a_tail() {
    let frame = padded_frame(&REAL_OPUS_20MS_440HZ_PACKET);
    let mut raw = frame.repeat(103);
    raw[48 * OPUS_FRAME_BYTES..49 * OPUS_FRAME_BYTES].fill(0);
    raw.extend_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    // One skipped packet brings the first write boundary forward to 980 ms.
    let marks = [1_020, 980, 1_000, 980];
    let mut output = std::io::Cursor::new(Vec::new());
    assert!(OpusWave::decode_raw_frames_to_wav_writer(
        &raw,
        WAV_SAMPLE_RATE,
        &marks,
        FACTORY,
        &mut output
    )
    .unwrap());
    let wav = output.into_inner();
    let samples = koe_engine::wav::parse_pcm_wave(&wav).unwrap().samples;
    let pcm = OpusWave::decode_raw_frames_to_pcm16(&raw, WAV_SAMPLE_RATE, FACTORY).unwrap();
    assert_eq!(samples.len(), 103 * 1920);
    let (mixed, _) = samples.as_chunks::<2>();
    let (original, _) = pcm.as_chunks::<2>();
    for (index, (&mixed, &original)) in mixed.iter().zip(original).enumerate() {
        let original = i16::from_le_bytes(original);
        let expected = if (44_641..51_360).contains(&index) {
            let phase = 2.0 * std::f64::consts::PI * 880.0 * index as f64 / 48_000.0;
            original.saturating_add((phase.sin() * 3000.0) as i16)
        } else {
            original
        };
        assert_eq!(i16::from_le_bytes(mixed), expected, "sample {index}");
    }
    assert!(
        wav == OpusWave::decode_raw_frames_to_wav(&raw, WAV_SAMPLE_RATE, &marks, FACTORY).unwrap()
    );

    let mut no_wav = std::io::Cursor::new(Vec::new());
    for factory in [None, FACTORY] {
        assert!(!OpusWave::decode_raw_frames_to_wav_writer(
            &[0; OPUS_FRAME_BYTES],
            WAV_SAMPLE_RATE,
            &marks,
            factory,
            &mut no_wav,
        )
        .unwrap());
    }
    assert!(no_wav.into_inner().is_empty());
}

#[test]
fn retry_with_existing_wav_needs_no_second_disk_copy() {
    let dir = Sandbox::new();
    let root = &dir.0;
    let raw = padded_frame(&REAL_OPUS_20MS_440HZ_PACKET).repeat(103);
    let save = |marks: &[u64]| {
        recording_assets::save_opus_decoded_wav(root, "retry", &raw, marks, FACTORY)
    };
    assert!(save(&[]).unwrap());
    let path = recording_assets::audio_path(root, "retry").unwrap();
    let original = fs::read(&path).unwrap();

    let no_staging = arm_fs_fault(FsFaultPoint::AtomicWrite, 0, "no space for another WAV");
    assert!(save(&[]).unwrap());
    drop(no_staging);
    assert!(save(&[980]).is_err());
    assert!(fs::read(&path).unwrap() == original);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn undecodable_opus_does_not_open_a_preexisting_wav_symlink() {
    for frame in [[0; OPUS_FRAME_BYTES], padded_frame(&[0xff])] {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let opus = OggOpus::mux_raw_frames(&frame);
        let digest = koe_engine::hash::sha256_hex(&opus);
        let id = format!("bean-{FILE_ID}-{}", &digest[..16]);
        let wav = recording_assets::audio_path(&dir.0, &id).unwrap();
        fs::create_dir(wav.parent().unwrap()).unwrap();
        let sentinel = dir.0.join("sentinel");
        fs::write(&sentinel, b"untouched").unwrap();
        std::os::unix::fs::symlink(&sentinel, &wav).unwrap();

        feed_offline(&mut runtime, 1, &frame);
        finish(&mut runtime);
        assert!(runtime.snapshot(NOW)["error"].is_null());
        assert_eq!(asset_id(&runtime, 1), id);
        assert_eq!(
            fs::read(recording_assets::opus_path(&dir.0, &id).unwrap()).unwrap(),
            opus
        );
        assert_eq!(fs::read_link(wav).unwrap(), sentinel);
        assert_eq!(fs::read(sentinel).unwrap(), b"untouched");
    }
}

#[test]
fn capture_recovery_replaces_a_truncated_or_corrupt_published_wav() {
    let dir = Sandbox::new();
    for (id, truncate) in [("truncated", true), ("corrupt", false)] {
        let mut asset = CaptureAsset::create(&dir.0, id, 16_000).unwrap();
        asset.append(&[31; 320]).unwrap();
        drop(asset);

        let wav = recording_assets::audio_path(&dir.0, id).unwrap();
        let staged = wav.with_extension("capture");
        let expected = fs::read(&staged).unwrap();
        let invalid: &[u8] = if truncate {
            &expected[..44]
        } else {
            b"broken RIFF"
        };
        fs::write(&wav, invalid).unwrap();

        assert_eq!(CaptureAsset::recover(&dir.0, id).unwrap(), Some(20));
        assert!(
            fs::read(&wav).unwrap() == expected,
            "recovered WAV for {id}"
        );
        assert!(
            staged.exists(),
            "recovery keeps the source through metadata commit"
        );
        CaptureAsset::release_recovered(&dir.0, id).unwrap();
        assert!(fs::read(&wav).unwrap() == expected);
    }
}

#[test]
fn capture_recovery_replaces_a_shorter_valid_wav() {
    let dir = Sandbox::new();
    let id = "mic-older-wav";
    let mut asset = CaptureAsset::create(&dir.0, id, 8_000).unwrap();
    asset.append(&[31; 8000]).unwrap();
    let wav = recording_assets::audio_path(&dir.0, id).unwrap();
    let staging = wav.with_extension("capture");
    fs::copy(&staging, &wav).unwrap();
    asset.append(&[32; 8000]).unwrap();
    drop(asset);

    assert_eq!(CaptureAsset::recover(&dir.0, id).unwrap(), Some(2000));
    assert_eq!(fs::metadata(&wav).unwrap().len(), 32_044);
    assert!(fs::read(wav).unwrap() == fs::read(staging).unwrap());
}

#[test]
fn startup_removes_crash_temps_and_preserves_capture_spools() {
    let dir = Sandbox::new();
    let mut asset = CaptureAsset::create(&dir.0, "mic-active", 16_000).unwrap();
    asset.append(&[7; 320]).unwrap();
    let audio = dir.0.join("audio");
    let wav_tmp = audio.join(".bean-5.wav.999.1.tmp");
    let opus_tmp = audio.join(".bean-5.opus.999.2.tmp");
    let capture_tmp = audio.join("mic-old.publish-tmp");
    let export_tmp = audio.join("export.tmp");
    fs::write(&export_tmp, b"user export").unwrap();
    fs::write(&wav_tmp, b"partial wav").unwrap();
    fs::write(&opus_tmp, b"partial opus").unwrap();
    fs::write(&capture_tmp, b"partial capture").unwrap();

    let _runtime = KoeRuntime::open(&dir.0).unwrap();
    assert!(!wav_tmp.exists(), "startup retains a stale WAV temp");
    assert!(!opus_tmp.exists(), "startup retains a stale Opus temp");
    assert!(
        !capture_tmp.exists(),
        "startup retains a stale capture publish temp"
    );
    assert_eq!(fs::read(export_tmp).unwrap(), b"user export");
    assert!(audio.join("mic-active.capture").exists());
    asset.publish().unwrap();
}

#[test]
fn offline_retry_keeps_the_live_record_after_wav_lands_first() {
    use koe_client_services::product_store::ProductStore;
    use koe_engine::product::RecordOrigin;

    for restart in [false, true] {
        let dir = Sandbox::new();
        let id = "live-salvage";
        let mut store = ProductStore::open(&dir.0).unwrap();
        store
            .transact(|w| {
                w.insert_record(
                    id.into(),
                    "Bean".into(),
                    RecordOrigin::Bean,
                    FILE_ID,
                    NOW,
                    0,
                )?;
                w.append_transcript(id, "live caption", 0, 60, "fixture")?;
                Ok(())
            })
            .unwrap();
        drop(store);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let frame = padded_frame(&REAL_OPUS_20MS_440HZ_PACKET);
        feed_offline(&mut runtime, 3, &frame);

        let fault = arm_fs_fault(
            FsFaultPoint::AtomicRename,
            1,
            "fixture interrupted Opus publish",
        );
        finish(&mut runtime);
        assert!(runtime
            .snapshot(NOW)
            .to_string()
            .contains("fixture interrupted Opus publish"));
        assert!(recording_assets::audio_path(&dir.0, id).unwrap().exists());
        assert!(!recording_assets::opus_path(&dir.0, id).unwrap().exists());
        drop(fault);

        if restart {
            drop(runtime);
            runtime = KoeRuntime::open(&dir.0).unwrap();
            feed_offline(&mut runtime, 3, &frame);
            finish(&mut runtime);
        } else {
            runtime.poll_timers(0, NOW);
        }
        assert_eq!(asset_id(&runtime, 3), id);
        assert!(!runtime
            .record(id)
            .unwrap()
            .aggregate
            .spine
            .is_empty());
        assert_saved(&dir.0, &runtime, 3, &frame);
    }
}
