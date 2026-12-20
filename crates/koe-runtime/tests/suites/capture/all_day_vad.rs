use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::recording_assets;
use koe_engine::crypto::{AesCtrStreamDecrypt, DeviceCrypto};
use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
use koe_engine::session::REAL_OPUS_20MS_440HZ_PACKET;
use koe_engine::transport::OPUS_FRAME_BYTES;
use koe_engine::wav::parse_pcm_wave;
use koe_runtime::{KoeRuntime, LocalAsrEffect, MicrophonePcmChunk, PcmIngestStatus, RecordQuery};
use serde_json::{json, Value};
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1_800_000_000;
const CLOCK: u64 = 1_000_000_000;

fn ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|error| panic!("{error:?}"))
}

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "koe-vad-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        ok(std::fs::create_dir(&root));
        Self(root)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(runtime: &mut KoeRuntime, message: Value) -> Value {
    let reply: Value = ok(serde_json::from_str(
        &runtime.dispatch_json(&message.to_string(), NOW),
    ));
    assert!(reply["error"].is_null(), "{reply}");
    reply
}

fn open(root: &Path) -> KoeRuntime {
    let mut runtime = ok(KoeRuntime::open(root));
    command(
        &mut runtime,
        json!({"type":"set_ble_auto_connect","enabled":false}),
    );
    runtime
}

struct Mic {
    runtime: KoeRuntime,
    ticket: Value,
    rate: u32,
    sequence: u64,
    clock: u64,
    timed: bool,
    epoch: u64,
    epoch_samples: u64,
}

impl Mic {
    fn start(root: &Path, rate: u32) -> Self {
        Self::start_with_clock(root, rate, true)
    }

    fn start_with_clock(root: &Path, rate: u32, timed: bool) -> Self {
        let mut runtime = open(root);
        let ticket = command(
            &mut runtime,
            json!({"type":"start_all_day","source":"microphone"}),
        )["microphone"]
            .clone();
        if timed {
            command(
                &mut runtime,
                json!({
                    "type":"microphone_prepared","recordId":ticket["recordId"],
                    "sessionId":ticket["sessionId"],"epoch":0,"clockNs":CLOCK
                }),
            );
        }
        command(
            &mut runtime,
            json!({
                "type":"microphone_started","recordId":ticket["recordId"],
                "sessionId":ticket["sessionId"],"lane":"microphone","sampleRate":rate
            }),
        );
        Self {
            runtime,
            ticket,
            rate,
            sequence: 0,
            epoch: 0,
            clock: CLOCK,
            timed,
            epoch_samples: 0,
        }
    }

    fn try_chunk(&mut self, samples: &[i16]) -> PcmIngestStatus {
        let receipt = self.runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: self.ticket["recordId"].as_str().unwrap_or_default(),
            session_id: self.ticket["sessionId"].as_str().unwrap_or_default(),
            lane: "microphone",
            sequence: self.sequence,
            samples,
            timing: self.timed.then_some((
                self.epoch,
                self.clock + self.epoch_samples * 1_000_000_000 / u64::from(self.rate),
            )),
            last_projected_now_sec: 0,
            now: NOW,
        });
        if receipt.status == PcmIngestStatus::Accepted {
            self.sequence += 1;
            self.epoch_samples += samples.len() as u64;
        }
        assert_eq!(receipt.next_sequence, self.sequence);
        receipt.status
    }

    fn feed(&mut self, samples: &[i16], chunk_size: usize) {
        for chunk in samples.chunks(chunk_size) {
            assert_eq!(self.try_chunk(chunk), PcmIngestStatus::Accepted);
        }
    }

    fn pause_resume(&mut self) {
        command(&mut self.runtime, json!({"type":"pause_microphone"}));
        command(
            &mut self.runtime,
            json!({
                "type":"microphone_paused","recordId":self.ticket["recordId"],
                "sessionId":self.ticket["sessionId"],"lane":"microphone","sequence":self.sequence,
                "epoch":self.epoch
            }),
        );
        self.clock += self.epoch_samples * 1_000_000_000 / u64::from(self.rate) + 60_000_000_000;
        command(
            &mut self.runtime,
            json!({"type":"resume_microphone","clockNs":self.clock}),
        );
        self.epoch += 1;
        self.epoch_samples = 0;
    }

    fn stop(mut self) {
        command(&mut self.runtime, json!({"type":"stop_all_day"}));
        command(
            &mut self.runtime,
            json!({
                "type":"microphone_stopped","recordId":self.ticket["recordId"],
                "sessionId":self.ticket["sessionId"],"lane":"microphone","sequence":self.sequence,
                "epoch":self.epoch
            }),
        );
        assert_eq!(
            self.runtime.snapshot(NOW)["workspaces"]["allDay"]["isActive"],
            false
        );
    }

    fn sealed(&self) -> Vec<u64> {
        self.runtime
            .query_records(RecordQuery::All).into_iter()
            .filter(|r| r.aggregate.duration_ms > 0)
            .map(|r| r.aggregate.duration_ms)
            .collect()
    }
}

fn corpus(rate: u32, seconds: u32, noise: i32, voice: impl Fn(u32) -> bool) -> Vec<i16> {
    let mut random = 19u32;
    (0..rate * seconds)
        .map(|sample| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let background = (f64::from(random >> 16) / 32768.0 - 1.0) * f64::from(noise);
            let t = f64::from(sample % rate) / f64::from(rate);
            let envelope = 0.68 + 0.32 * (TAU * 4.0 * t).sin();
            let harmonic = 4200.0 * (TAU * 300.0 * t).sin()
                + 2000.0 * (TAU * 600.0 * t).sin()
                + 900.0 * (TAU * 1200.0 * t).sin();
            (background
                + if voice((u64::from(sample) * 1000 / u64::from(rate)) as u32) {
                    envelope * harmonic
                } else {
                    0.0
                }) as i16
        })
        .collect()
}

fn assert_saved_pcm(root: &Path, expected: &[i16]) -> Vec<u64> {
    let reopened = ok(KoeRuntime::open(root));
    let mut records: Vec<_> = reopened.query_records(RecordQuery::All).into_iter().collect();
    records.sort_by_key(|r| r.all_day.as_ref().map(|g| g.ordinal));
    let run = records[0].all_day.as_ref().map(|g| g.run_id.clone());
    let mut offset = 0;
    let mut durations = Vec::new();
    for (index, record) in records.into_iter().enumerate() {
        let group = record
            .all_day
            .as_ref()
            .unwrap_or_else(|| panic!("missing all-day group"));
        assert_eq!(group.ordinal as usize, index + 1);
        assert_eq!(Some(&group.run_id), run.as_ref());
        let lane = &record.capture_lanes[0];
        let path = ok(recording_assets::audio_path(
            root,
            lane.asset_id.as_deref().unwrap_or_default(),
        ));
        let bytes = ok(std::fs::read(path));
        let wave = ok(parse_pcm_wave(&bytes));
        let end = offset + wave.samples.len() / 2;
        assert!(
            wave.samples
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b))
                .eq(expected[offset..end].iter().copied()),
            "PCM changed in segment {}",
            index + 1
        );
        assert_eq!(wave.duration_ms(), lane.duration_ms);
        durations.push(lane.duration_ms);
        offset = end;
    }
    assert_eq!(offset, expected.len());
    durations
}

#[test]
fn microphone_cuts_in_the_same_valley_at_both_rates_and_all_chunk_sizes() {
    let mut cut = None;
    for (rate, size) in [
        (16_000, 320),
        (16_000, 4096),
        (16_000, 8192),
        (48_000, 8192),
    ] {
        let dir = Sandbox::new();
        let mut mic = Mic::start(&dir.0, rate);
        let samples = corpus(rate, 135, 72, |ms| !(130_000..132_500).contains(&ms));
        mic.feed(&samples, size);
        let sealed = mic.sealed();
        assert_eq!(sealed.len(), 1, "{rate} Hz, chunk {size}: {sealed:?}");
        assert!((132_000..=132_500).contains(&sealed[0]), "{sealed:?}");
        assert_eq!(*cut.get_or_insert(sealed[0]), sealed[0]);
        println!(
            "microphone {rate} Hz, {size} samples/callback: {} ms",
            sealed[0]
        );
        mic.stop();
        assert_eq!(
            assert_saved_pcm(&dir.0, &samples),
            [sealed[0], 135_000 - sealed[0]]
        );
    }
}

#[test]
fn early_pause_and_steady_high_noise_wait_for_a_post_speech_valley() {
    const RATE: u32 = 16_000;
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, RATE);
    let samples = corpus(RATE, 136, 1700, |ms| (30_000..40_000).contains(&ms));
    assert!(samples[30 * RATE as usize..40 * RATE as usize]
        .iter()
        .any(|&sample| sample > 3000));
    let early_end = 45 * RATE as usize;
    mic.feed(&samples[..early_end], 8000);
    assert!(
        mic.sealed().is_empty(),
        "a five-second valley before the soft window"
    );
    // Use a fresh run for the noise-only lead-in so it has no previously seen speech.
    mic.stop();
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, RATE);
    let samples = corpus(RATE, 136, 1700, |ms| (126_000..132_000).contains(&ms));
    let lead = 126 * RATE as usize;
    mic.feed(&samples[..lead], 8000);
    assert!(
        mic.sealed().is_empty(),
        "steady background cannot arm the segment"
    );
    mic.feed(&samples[lead..], 8000);
    let sealed = mic.sealed();
    assert_eq!(sealed.len(), 1);
    assert!((134_000..=134_500).contains(&sealed[0]), "{sealed:?}");
    mic.stop();
    assert_saved_pcm(&dir.0, &samples);
}

#[test]
fn uninterrupted_voice_dc_and_low_noise_use_the_exact_hard_cap() {
    const RATE: u32 = 16_000;
    for samples in [
        corpus(RATE, 301, 50, |_| true),
        vec![1200; 301 * RATE as usize],
        corpus(RATE, 301, 70, |_| false),
    ] {
        let dir = Sandbox::new();
        let mut mic = Mic::start(&dir.0, RATE);
        mic.feed(&samples[..299 * RATE as usize], 8192);
        assert!(mic.sealed().is_empty());
        mic.feed(&samples[299 * RATE as usize..], 8192);
        assert_eq!(mic.sealed(), [300_000]);
        mic.stop();
        assert_eq!(assert_saved_pcm(&dir.0, &samples), [300_000, 1000]);
    }
}

#[test]
fn microphone_epoch_gap_does_not_count_as_silence_and_both_wavs_reopen() {
    const RATE: u32 = 16_000;
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, RATE);
    let samples = corpus(RATE, 135, 56, |ms| !(130_000..133_000).contains(&ms));
    mic.feed(&samples[..131 * RATE as usize], 4096);
    mic.pause_resume();
    mic.feed(&samples[131 * RATE as usize..132 * RATE as usize], 8192);
    assert!(
        mic.sealed().is_empty(),
        "pause cannot bridge two half valleys"
    );
    mic.clock += 10_000_000;
    mic.feed(&samples[132 * RATE as usize..], 8192);
    let sealed = mic.sealed();
    assert_eq!(sealed, [133_010]);
    mic.pause_resume();
    let tail = corpus(RATE, 1, 56, |_| true);
    mic.feed(&tail, 4096);
    mic.stop();

    assert_eq!(
        assert_saved_pcm(&dir.0, &[samples, tail].concat()),
        [133_000, 3_000]
    );
    let reopened = ok(KoeRuntime::open(&dir.0));
    let timeline = |ordinal| {
        let record = reopened
            .query_records(RecordQuery::All).into_iter()
            .find(|r| r.all_day.as_ref().is_some_and(|g| g.ordinal == ordinal))
            .unwrap_or_else(|| panic!("missing segment {ordinal}"));
        record.capture_lanes[0]
            .timeline
            .iter()
            .map(|span| {
                (
                    span.epoch,
                    span.start_ns,
                    span.sample_offset,
                    span.sample_count,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        timeline(1),
        [
            (0, 0, 0, 2_096_000),
            (1, 131_000_000_000, 2_096_000, 16_000),
            (1, 132_010_000_000, 2_112_000, 16_000)
        ]
    );
    assert_eq!(
        timeline(2),
        [(1, 0, 0, 32_000), (2, 2_000_000_000, 32_000, 16_000)]
    );
}

#[test]
fn failed_rollover_retries_the_boundary_without_duplicating_the_callback_prefix() {
    const RATE: u32 = 16_000;
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, RATE);
    let samples = corpus(RATE, 134, 42, |ms| !(130_000..133_000).contains(&ms));
    let checkpoint = 132 * RATE as usize;
    mic.feed(&samples[..checkpoint - 160], 8000);
    let crossing = &samples[checkpoint - 160..checkpoint + 160];
    let fault = arm_fs_fault(
        FsFaultPoint::CaptureAssetPublish,
        0,
        "rollover retry fixture",
    );
    assert_eq!(mic.try_chunk(crossing), PcmIngestStatus::Rejected);
    let pending = mic.runtime.snapshot(NOW);
    assert_eq!(pending["microphone"]["nextSequence"], mic.sequence);
    assert_eq!(pending["microphone"]["phase"], "stopping");
    assert!(pending["microphone"]["lanes"]["microphone"]["error"].is_string());
    assert!(mic.sealed().is_empty());
    drop(fault);
    assert_eq!(mic.try_chunk(crossing), PcmIngestStatus::Accepted);
    assert_eq!(mic.sealed(), [132_000]);
    mic.feed(&samples[checkpoint + 160..], 8000);
    mic.stop();
    assert_eq!(assert_saved_pcm(&dir.0, &samples), [132_000, 2_000]);
}

fn mic_crossing() -> Vec<i16> {
    corpus(16_000, 133, 0, |ms| ms < 130_000)
}

fn assert_tail_retry(timed: bool) {
    let dir = Sandbox::new();
    let mut mic = Mic::start_with_clock(&dir.0, 16_000, timed);
    let audio = mic_crossing();
    let start = 132 * 16_000 - 160;
    mic.feed(&audio[..start], 8192);
    let callback = &audio[start..start + 320];
    let fault = arm_fs_fault(FsFaultPoint::CaptureAssetAppend, 1, "new WAV append");
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    assert_eq!(mic.sealed(), [132_000]);
    drop(fault);
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
    mic.feed(&audio[start + 320..], 8192);
    mic.stop();
    assert_eq!(assert_saved_pcm(&dir.0, &audio), [132_000, 1_000]);
}

#[test]
fn timed_callback_retries_after_new_wav_append_fails() {
    assert_tail_retry(true);
}

#[test]
fn untimed_callback_retries_without_duplicating_the_sealed_prefix() {
    assert_tail_retry(false);
}

#[test]
fn rollover_retry_rejects_a_changed_callback_length() {
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, 16_000);
    let audio = mic_crossing();
    let start = 132 * 16_000 - 160;
    mic.feed(&audio[..start], 8192);
    let callback = &audio[start..start + 320];
    let fault = arm_fs_fault(FsFaultPoint::CaptureAssetPublish, 0, "seal failed");
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    drop(fault);
    assert_eq!(mic.try_chunk(&callback[..160]), PcmIngestStatus::Rejected);
    assert!(mic.sealed().is_empty());
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
    mic.stop();
}

#[test]
fn rollover_retry_rejects_a_changed_callback_clock() {
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, 16_000);
    let audio = mic_crossing();
    let start = 132 * 16_000 - 160;
    mic.feed(&audio[..start], 8192);
    let callback = &audio[start..start + 320];
    let fault = arm_fs_fault(FsFaultPoint::CaptureAssetPublish, 0, "seal failed");
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    drop(fault);
    mic.clock += 1;
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    assert!(mic.sealed().is_empty());
    mic.clock -= 1;
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
    mic.stop();
}

#[test]
fn cancellation_drains_a_pending_rollover_without_publishing() {
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, 16_000);
    let audio = mic_crossing();
    let start = 132 * 16_000 - 160;
    mic.feed(&audio[..start], 8192);
    let callback = &audio[start..start + 320];
    let old_id = mic.ticket["recordId"].as_str().unwrap_or_default();
    let old_wav = ok(recording_assets::audio_path(&dir.0, old_id));
    let fault = arm_fs_fault(FsFaultPoint::CaptureAssetPublish, 0, "seal failed");
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    drop(fault);
    command(&mut mic.runtime, json!({"type":"cancel_microphone"}));
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
    assert!(!old_wav.exists(), "cancelled prefix was published");
    mic.stop();
    assert!(!old_wav.with_extension("capture").exists());
    assert!(ok(KoeRuntime::open(&dir.0))
        .query_records(RecordQuery::All).is_empty());
}

#[test]
fn cancellation_removes_a_published_wav_after_the_rollover_commit_fails() {
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, 16_000);
    let samples = mic_crossing();
    let crossing = 132 * 16_000 - 160;
    mic.feed(&samples[..crossing], 8192);
    let callback = &samples[crossing..crossing + 320];
    let id = mic.ticket["recordId"].as_str().unwrap_or_default();
    let wav = ok(recording_assets::audio_path(&dir.0, id));
    let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "rollover metadata");
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    drop(fault);
    assert!(wav.is_file());
    assert!(mic.sealed().is_empty());
    command(&mut mic.runtime, json!({"type":"cancel_microphone"}));
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
    mic.stop();
    assert!(!wav.exists());
    assert!(!wav.with_extension("capture").exists());
    assert!(ok(KoeRuntime::open(&dir.0))
        .query_records(RecordQuery::All).is_empty());
}

#[test]
fn cancellation_preserves_a_committed_rollover_when_the_next_spool_cannot_open() {
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, 16_000);
    let samples = mic_crossing();
    let crossing = 132 * 16_000 - 160;
    mic.feed(&samples[..crossing], 8192);
    let callback = &samples[crossing..crossing + 320];
    let first = mic
        .runtime
        .query_records(RecordQuery::All).into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing active segment"));
    let first_id = first.aggregate.recording_id.clone();
    let group = first
        .all_day
        .as_ref()
        .unwrap_or_else(|| panic!("missing all-day group"));
    let next = format!("{}-2", group.run_id);
    let occupied = ok(recording_assets::audio_path(&dir.0, &next)).with_extension("capture");
    ok(std::fs::write(&occupied, []));
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    assert_eq!(mic.sealed(), [132_000]);
    ok(std::fs::remove_file(occupied));

    command(&mut mic.runtime, json!({"type":"cancel_microphone"}));
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
    mic.stop();
    let first_wav = ok(recording_assets::audio_path(&dir.0, &first_id));
    assert!(first_wav.is_file());
    assert!(!first_wav.with_extension("capture").exists());
    assert_eq!(
        assert_saved_pcm(&dir.0, &samples[..132 * 16_000]),
        [132_000]
    );
}

#[test]
fn failed_append_before_the_hard_cap_retries_the_same_boundary() {
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, 16_000);
    let crossing = 300 * 16_000 - 160;
    let samples = vec![1200; crossing + 320];
    mic.feed(&samples[..crossing], 8192);
    let fault = arm_fs_fault(
        FsFaultPoint::CaptureAssetAppend,
        0,
        "hard cap prefix append",
    );
    assert_eq!(
        mic.try_chunk(&samples[crossing..]),
        PcmIngestStatus::Rejected
    );
    drop(fault);
    assert_eq!(
        mic.try_chunk(&samples[crossing..]),
        PcmIngestStatus::Accepted
    );
    assert_eq!(mic.sealed(), [300_000]);
    mic.stop();
    assert_eq!(assert_saved_pcm(&dir.0, &samples), [300_000, 10]);
}

#[test]
fn first_record_in_the_next_segment_is_registered_before_acking_pcm() {
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, 16_000);
    let audio = mic_crossing();
    let start = 132 * 16_000 - 160;
    mic.feed(&audio[..start], 8192);
    let callback = &audio[start..start + 320];
    let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 1, "new segment registration");
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    let pending = mic.runtime.snapshot(NOW);
    assert!(pending["microphone"]["lanes"]["microphone"]["error"].is_string());
    assert_eq!(mic.sealed(), [132_000]);
    drop(fault);
    let no_rewrite = arm_fs_fault(
        FsFaultPoint::CaptureAssetAppend,
        0,
        "PCM was already written",
    );
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
    drop(no_rewrite);
    mic.feed(&audio[start + 320..], 8192);
    mic.stop();
    assert_eq!(assert_saved_pcm(&dir.0, &audio), [132_000, 1_000]);
}

fn rx(group: u8, command: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = RX_MAGIC.to_vec();
    frame.extend_from_slice(&[1, group, command]);
    frame.extend_from_slice(&ok(u16::try_from(payload.len() + 10)).to_le_bytes());
    frame.extend_from_slice(payload);
    frame.push(ProtocolFrame::checksum(&frame));
    frame
}

fn bean_telemetry() -> Vec<u8> {
    let mut payload = vec![1, 8, 0];
    payload.extend_from_slice(b"04.92D3200VAD00000001");
    payload.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
    payload.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
    payload.extend_from_slice(b"\x002.1.0\x09");
    payload.extend_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd, 0x63, 0x9d, 0, 0, 0, 0, 0, 0]);
    payload.extend_from_slice(b"1.0.0");
    rx(1, 1, &payload)
}

const BEAN_FILE: u32 = 950;
const OPUS_SILENCE: &[u8] = &[0xf8, 0xff, 0xfe];

fn start_bean(root: &Path) -> (KoeRuntime, AesCtrStreamDecrypt) {
    const FILE_KEY: [u8; 32] = [0x22; 32];
    const FILE_NONCE: [u8; 16] = [0x23; 16];
    let mut runtime = open(root);
    for event in ["connecting", "ready"] {
        command(
            &mut runtime,
            json!({
                "type":"device_event", "event":event, "connectionId":"vad-fixture",
                "deviceName":"Soundcore Work"
            }),
        );
    }
    let outbound = runtime.drain_outbound_ble_frames();
    let peer = outbound
        .iter()
        .find(|frame| frame.get(5..7) == Some(&[0x2e, 1]))
        .unwrap_or_else(|| panic!("missing ECDH request"));
    let private = [0x24; 32];
    let public = DeviceCrypto::p256_public_key(&private).unwrap_or_else(|| panic!("fixture key"));
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&private, &peer[9..74])
        .unwrap_or_else(|| panic!("fixture ECDH"));
    runtime.ingest_ble_chunk(&rx(0x2e, 1, &[public.as_slice(), &shared].concat()), NOW);
    runtime.ingest_ble_chunk(&bean_telemetry(), NOW);
    runtime.ingest_ble_chunk(&rx(0x1b, 0x0e, &[0, 0]), NOW);
    command(
        &mut runtime,
        json!({"type":"start_all_day","source":"bean"}),
    );
    runtime.ingest_ble_chunk(&rx(0x1a, 6, &BEAN_FILE.to_le_bytes()), NOW);

    let session_key = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
    let nonce = [0x33; 16];
    let wrapped = DeviceCrypto::aes_ctr_decrypt(
        &[b"soundcored3200".as_slice(), &FILE_KEY].concat(),
        &session_key,
        &nonce,
    )
    .unwrap_or_else(|| panic!("fixture file key"));
    let mut head = BEAN_FILE.to_le_bytes().to_vec();
    head.extend_from_slice(&u32::MAX.to_le_bytes());
    head.extend_from_slice(&FILE_NONCE);
    head.extend_from_slice(&wrapped);
    head.extend_from_slice(&nonce);
    head.push(0);
    runtime.ingest_ble_chunk(&rx(0x1a, 7, &head), NOW);

    let cipher = AesCtrStreamDecrypt::new(&FILE_KEY, &FILE_NONCE)
        .unwrap_or_else(|| panic!("fixture file cipher"));
    (runtime, cipher)
}

fn bean_audio(
    cipher: &AesCtrStreamDecrypt,
    start: u32,
    count: u32,
    packet: &[u8],
    marks: &[u32],
) -> Vec<u8> {
    bean_audio_packets(
        cipher,
        start,
        std::iter::repeat_n(packet, count as usize),
        marks,
    )
}

fn bean_audio_packets<'a>(
    cipher: &AesCtrStreamDecrypt,
    start: u32,
    packets: impl IntoIterator<Item = &'a [u8]>,
    marks: &[u32],
) -> Vec<u8> {
    let mut payload = Vec::new();
    for (offset, packet) in packets.into_iter().enumerate() {
        let seq = start + offset as u32;
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(u8::from(marks.contains(&seq)));
        let mut opus = [0; OPUS_FRAME_BYTES];
        opus[..packet.len()].copy_from_slice(packet);
        cipher.decrypt_contiguous_in_place(&mut opus, seq);
        payload.extend_from_slice(&opus);
        payload.push(0);
    }
    rx(0x1a, 8, &payload)
}

fn bean_voice(runtime: &mut KoeRuntime, cipher: &AesCtrStreamDecrypt) {
    for start in (0..6500).step_by(100) {
        runtime.ingest_ble_chunk(
            &bean_audio(cipher, start, 100, &REAL_OPUS_20MS_440HZ_PACKET, &[]),
            NOW,
        );
    }
}

fn bean_done() -> Vec<u8> {
    rx(0x1a, 0x0a, &BEAN_FILE.to_le_bytes())
}

#[test]
fn bean_checkpoints_real_encrypted_opus_and_receives_the_next_segment() {
    let dir = Sandbox::new();
    let (mut runtime, cipher) = start_bean(&dir.0);
    let packet_batch =
        |start, count, packet: &[u8]| bean_audio(&cipher, start, count, packet, &[6615]);
    for start in (0..6500).step_by(50) {
        runtime.ingest_ble_chunk(&packet_batch(start, 50, &REAL_OPUS_20MS_440HZ_PACKET), NOW);
    }
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    assert!(runtime
        .query_records(RecordQuery::All).into_iter()
        .all(|r| r.aggregate.duration_ms == 0));
    runtime.ingest_ble_chunk(&packet_batch(6500, 80, OPUS_SILENCE), NOW);
    let coalesced = [
        packet_batch(6580, 45, OPUS_SILENCE),
        packet_batch(6625, 50, &REAL_OPUS_20MS_440HZ_PACKET),
    ]
    .concat();
    runtime.ingest_ble_chunk(&coalesced, NOW);
    command(&mut runtime, json!({"type":"stop_all_day"}));
    runtime.ingest_ble_chunk(&rx(0x1a, 0x0a, &BEAN_FILE.to_le_bytes()), NOW);
    drop(runtime);

    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut segments: Vec<_> = reopened.query_records(RecordQuery::All).into_iter().collect();
    segments.sort_by_key(|r| r.all_day.as_ref().map(|g| g.ordinal));
    assert_eq!(segments.len(), 2);
    let first = segments[0].aggregate.duration_ms;
    let second = segments[1].aggregate.duration_ms;
    assert!((132_000..=132_200).contains(&first), "{first}");
    assert_eq!(first + second, 133_500);
    assert!(segments[0].aggregate.bookmarks.is_empty());
    assert_eq!(segments[1].aggregate.bookmarks, [132_300 - first]);
    println!("D3200 coalesced BLE: {first} ms + {second} ms");
    for record in segments {
        let id = &record.aggregate.recording_id;
        let wav = ok(std::fs::read(ok(recording_assets::audio_path(&dir.0, id))));
        assert_eq!(
            ok(parse_pcm_wave(&wav)).duration_ms(),
            record.aggregate.duration_ms
        );
        assert!(ok(recording_assets::opus_path(&dir.0, id)).is_file());
    }
}

#[test]
fn undecodable_bean_audio_checkpoint_uses_exact_wire_cap_and_moves_marks() {
    let dir = Sandbox::new();
    let (mut runtime, cipher) = start_bean(&dir.0);
    for start in (0..14_900).step_by(100) {
        runtime.ingest_ble_chunk(&bean_audio(&cipher, start, 100, &[], &[]), NOW);
    }
    runtime.ingest_ble_chunk(
        &bean_audio(&cipher, 14_900, 105, &[], &[14_999, 15_001]),
        NOW,
    );
    let first = runtime
        .query_records(RecordQuery::All).into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing checkpoint"));
    assert_eq!(first.aggregate.duration_ms, 300_000);
    assert_eq!(first.aggregate.bookmarks, [299_980]);
    let id = &first.aggregate.recording_id;
    assert!(ok(recording_assets::opus_path(&dir.0, id)).is_file());
    assert!(!ok(recording_assets::audio_path(&dir.0, id)).exists());

    runtime.ingest_ble_chunk(&bean_done(), NOW);
    drop(runtime);
    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut records = reopened.query_records(RecordQuery::All).into_iter().collect::<Vec<_>>();
    records.sort_by_key(|r| r.all_day.as_ref().map(|group| group.ordinal));
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].aggregate.duration_ms, 400);
    assert_eq!(records[1].aggregate.bookmarks, [20]);
}

#[derive(PartialEq, Eq)]
struct BeanSegment {
    duration_ms: u64,
    marks_ms: Vec<u64>,
    wav: Vec<u8>,
    opus: Vec<u8>,
}

fn finished_bean_segments(coalesced: bool) -> Vec<BeanSegment> {
    let dir = Sandbox::new();
    let (mut runtime, cipher) = start_bean(&dir.0);
    bean_voice(&mut runtime, &cipher);
    let audio = bean_audio(&cipher, 6500, 125, OPUS_SILENCE, &[6598, 6615]);
    if coalesced {
        let notification = [audio, bean_done()].concat();
        // Leave a partial packet in the stream before the coalesced notification.
        runtime.ingest_ble_chunk(&notification[..7], NOW);
        runtime.ingest_ble_chunk(&notification[7..], NOW);
    } else {
        runtime.ingest_ble_chunk(&audio, NOW);
        runtime.ingest_ble_chunk(&bean_done(), NOW);
    }
    drop(runtime);
    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut records = reopened.query_records(RecordQuery::All).into_iter().collect::<Vec<_>>();
    records.sort_by_key(|r| r.all_day.as_ref().map(|group| group.ordinal));
    records
        .into_iter()
        .map(|r| {
            let id = &r.aggregate.recording_id;
            BeanSegment {
                duration_ms: r.aggregate.duration_ms,
                marks_ms: r.aggregate.bookmarks.clone(),
                wav: ok(std::fs::read(ok(recording_assets::audio_path(&dir.0, id)))),
                opus: ok(std::fs::read(ok(recording_assets::opus_path(&dir.0, id)))),
            }
        })
        .collect()
}

#[test]
fn coalesced_audio_and_file_done_preserve_the_same_segments() {
    let split = finished_bean_segments(false);
    let coalesced = finished_bean_segments(true);
    assert!(
        split == coalesced,
        "split produced {} segments, coalesced {}",
        split.len(),
        coalesced.len()
    );
    assert_eq!(split.len(), 2);
    assert_eq!(split[0].duration_ms, 132_020);
    assert_eq!(split[0].marks_ms, [131_960]);
    assert_eq!(split[1].duration_ms, 480);
    assert_eq!(split[1].marks_ms, [280]);
}

#[test]
fn bean_pause_acknowledgements_break_the_quiet_streak() {
    let dir = Sandbox::new();
    let (mut runtime, cipher) = start_bean(&dir.0);
    bean_voice(&mut runtime, &cipher);
    // The first decoded slice still has the end of the preceding voiced packet.
    runtime.ingest_ble_chunk(&bean_audio(&cipher, 6500, 51, OPUS_SILENCE, &[]), NOW);
    command(
        &mut runtime,
        json!({"type":"capture_action","action":"pause"}),
    );
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[2]), NOW);
    assert_eq!(runtime.snapshot(NOW)["activeCapture"]["phase"], "paused");
    command(
        &mut runtime,
        json!({"type":"capture_action","action":"resume"}),
    );
    runtime.ingest_ble_chunk(&rx(0x18, 0x82, &[1]), NOW);
    assert_eq!(runtime.snapshot(NOW)["activeCapture"]["phase"], "recording");
    runtime.ingest_ble_chunk(&bean_audio(&cipher, 6551, 50, OPUS_SILENCE, &[]), NOW);
    assert!(runtime
        .query_records(RecordQuery::All).into_iter()
        .all(|r| r.aggregate.duration_ms == 0));
    runtime.ingest_ble_chunk(&bean_audio(&cipher, 6601, 50, OPUS_SILENCE, &[]), NOW);
    assert!(runtime
        .query_records(RecordQuery::All).into_iter()
        .any(|r| r.aggregate.duration_ms == 133_020));
}

fn bean_zeroes(runtime: &mut KoeRuntime, cipher: &AesCtrStreamDecrypt, start: u32, count: u32) {
    for offset in (0..count).step_by(100) {
        runtime.ingest_ble_chunk(
            &bean_audio(cipher, start + offset, (count - offset).min(100), &[], &[]),
            NOW,
        );
    }
}

fn apple_pcm(runtime: &mut KoeRuntime) -> (u64, Vec<u8>) {
    let mut effects = Vec::new();
    for effect in runtime.drain_local_asr_effects() {
        if let LocalAsrEffect::Audio {
            operation_id,
            pcm16_le,
        } = effect
        {
            effects.push((operation_id, pcm16_le));
        }
    }
    assert_eq!(
        effects.len(),
        1,
        "expected PCM for exactly one recognition operation"
    );
    effects
        .pop()
        .unwrap_or_else(|| panic!("missing live recognition PCM"))
}

#[test]
fn mixed_bean_slices_deliver_pcm_to_their_own_recognition_operations() {
    assert_bean_pcm_split(OPUS_SILENCE);
    assert_bean_pcm_split(&[]);
}

fn assert_bean_pcm_split(tail_packet: &[u8]) {
    let dir = Sandbox::new();
    let (mut runtime, cipher) = start_bean(&dir.0);
    command(
        &mut runtime,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    command(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    bean_zeroes(&mut runtime, &cipher, 0, 14_999);
    let packets = [REAL_OPUS_20MS_440HZ_PACKET.as_slice(), tail_packet];
    let expected_pcm = |rate| {
        let mut decoder = koe_opus::create_libopus_decoder(rate)
            .unwrap_or_else(|| panic!("missing fixture decoder"));
        packets.map(|packet| {
            let mut pcm = Vec::new();
            if !packet.is_empty() {
                assert!(decoder.decode_trimmed_packet(packet, &mut pcm));
            }
            pcm
        })
    };
    let [prefix, tail] = expected_pcm(16_000);
    runtime.ingest_ble_chunk(&bean_audio_packets(&cipher, 14_999, packets, &[]), NOW);
    let (first_op, first_pcm) = apple_pcm(&mut runtime);
    assert_eq!(first_pcm.len(), 640);
    assert_eq!(first_pcm, prefix);
    command(
        &mut runtime,
        json!({"type":"local_asr_finished","operationId":first_op}),
    );
    runtime.poll_timers(0, NOW);
    if tail.is_empty() {
        assert!(!runtime
            .drain_local_asr_effects()
            .iter()
            .any(|effect| { matches!(effect, LocalAsrEffect::Audio { .. }) }));
    } else {
        let (second_op, second_pcm) = apple_pcm(&mut runtime);
        assert_ne!(first_op, second_op);
        assert_eq!(second_pcm, tail);
    }
    runtime.ingest_ble_chunk(&bean_done(), NOW);
    drop(runtime);

    let reopened = ok(KoeRuntime::open(&dir.0));
    for record in reopened.query_records(RecordQuery::All).into_iter() {
        let segment = record
            .all_day
            .as_ref()
            .unwrap_or_else(|| panic!("missing all-day group"));
        let wav = ok(recording_assets::audio_path(
            &dir.0,
            &record.aggregate.recording_id,
        ));
        if segment.ordinal == 2 && tail_packet.is_empty() {
            assert!(!wav.exists());
            continue;
        }
        let wav = ok(std::fs::read(wav));
        let mut decoder = koe_opus::create_libopus_decoder(48_000)
            .unwrap_or_else(|| panic!("missing fixture decoder"));
        let mut expected = Vec::new();
        assert!(decoder.decode_trimmed_packet(packets[segment.ordinal as usize - 1], &mut expected));
        assert_eq!(ok(parse_pcm_wave(&wav)).samples, expected);
    }
    assert_eq!(reopened.query_records(RecordQuery::All).len(), 2);
}

#[test]
fn coalesced_bean_done_waits_for_a_failed_hard_cap_registration() {
    assert_bean_done_retries_registration(false);
    assert_bean_done_retries_registration(true);
}

fn assert_bean_done_retries_registration(disconnect: bool) {
    let dir = Sandbox::new();
    let (mut runtime, cipher) = start_bean(&dir.0);
    // After the first rollover, zero-only audio needs no record until its own cap.
    bean_zeroes(&mut runtime, &cipher, 0, 15_000);
    bean_zeroes(&mut runtime, &cipher, 15_000, 14_999);
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    let final_notification = [
        bean_audio(&cipher, 29_999, 2, &[], &[29_999, 30_000]),
        bean_done(),
    ]
    .concat();
    let fault = arm_fs_fault(
        FsFaultPoint::AtomicRename,
        0,
        "hard cap record registration",
    );
    runtime.ingest_ble_chunk(&final_notification, NOW);
    drop(fault);
    if disconnect {
        command(
            &mut runtime,
            json!({
                "type":"device_event", "event":"disconnected", "connectionId":"vad-fixture"
            }),
        );
    } else {
        runtime.poll_timers(0, NOW);
    }
    drop(runtime);

    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut records: Vec<_> = reopened.query_records(RecordQuery::All).into_iter().collect();
    records.sort_by_key(|record| record.all_day.as_ref().map(|segment| segment.ordinal));
    let durations: Vec<_> = records
        .iter()
        .map(|record| record.aggregate.duration_ms)
        .collect();
    assert_eq!(durations, [300_000, 300_000, 400]);
    assert_eq!(records[1].aggregate.bookmarks, [299_980]);
    assert_eq!(records[2].aggregate.bookmarks, [0]);
}

#[test]
fn bean_disconnect_preserves_deferred_audio_and_marks_while_storage_is_down() {
    for file_done in [false, true] {
        assert_bean_disconnect_preserves_deferred_audio_and_marks(file_done);
    }
}

fn assert_bean_disconnect_preserves_deferred_audio_and_marks(file_done: bool) {
    use koe_engine::ogg_opus::OggOpus;
    use koe_engine::wav::OpusWave;

    let dir = Sandbox::new();
    let (mut runtime, cipher) = start_bean(&dir.0);
    command(
        &mut runtime,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    command(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    bean_zeroes(&mut runtime, &cipher, 0, 29_999);

    let faults: Vec<_> = (0..12)
        .map(|_| arm_fs_fault(FsFaultPoint::AtomicRename, 0, "disk still full"))
        .collect();
    let tone = REAL_OPUS_20MS_440HZ_PACKET.as_slice();
    let mut notification =
        bean_audio_packets(&cipher, 29_999, [tone, OPUS_SILENCE], &[29_999, 30_000]);
    notification.extend(bean_audio(&cipher, 30_001, 20, tone, &[30_002]));
    if file_done {
        notification.extend(bean_done());
    }
    runtime.ingest_ble_chunk(&notification, NOW);
    let reply: Value = ok(serde_json::from_str(&runtime.dispatch_json(
        &json!({"type":"device_event","event":"disconnected","connectionId":"vad-fixture"})
            .to_string(),
        NOW,
    )));
    assert!(reply["error"].to_string().contains("disk still full"), "{reply}");
    drop(faults);
    runtime.poll_timers(0, NOW);

    let mut decoder = koe_opus::create_libopus_decoder(16_000)
        .unwrap_or_else(|| panic!("missing fixture decoder"));
    let mut expected_prefix = Vec::new();
    assert!(decoder.decode_trimmed_packet(tone, &mut expected_prefix));
    let mut expected_tail = Vec::new();
    assert!(decoder.decode_trimmed_packet(OPUS_SILENCE, &mut expected_tail));
    for _ in 0..20 {
        assert!(decoder.decode_trimmed_packet(tone, &mut expected_tail));
    }
    let (first_op, first_pcm) = apple_pcm(&mut runtime);
    assert_eq!(first_pcm, expected_prefix);
    command(
        &mut runtime,
        json!({"type":"local_asr_finished","operationId":first_op}),
    );
    runtime.poll_timers(0, NOW);
    let (second_op, second_pcm) = apple_pcm(&mut runtime);
    assert_ne!(first_op, second_op);
    assert_eq!(second_pcm, expected_tail);
    drop(runtime);

    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut records: Vec<_> = reopened.query_records(RecordQuery::All).into_iter().collect();
    records.sort_by_key(|record| record.all_day.as_ref().map(|segment| segment.ordinal));
    assert_eq!(
        records
            .iter()
            .map(|record| record.aggregate.duration_ms)
            .collect::<Vec<_>>(),
        [300_000, 300_000, 420]
    );

    let mut prefix = vec![0; 15_000 * OPUS_FRAME_BYTES];
    prefix[14_999 * OPUS_FRAME_BYTES..][..tone.len()].copy_from_slice(tone);
    let mut tail = vec![0; 21 * OPUS_FRAME_BYTES];
    tail[..OPUS_SILENCE.len()].copy_from_slice(OPUS_SILENCE);
    for packet in &mut tail.as_chunks_mut::<OPUS_FRAME_BYTES>().0[1..] {
        packet[..tone.len()].copy_from_slice(tone);
    }
    for (record, raw, marks) in [
        (&records[1], prefix, &[299_980][..]),
        (&records[2], tail, &[0, 40][..]),
    ] {
        assert_eq!(record.aggregate.bookmarks, marks);
        let id = &record.aggregate.recording_id;
        let opus = ok(std::fs::read(ok(recording_assets::opus_path(&dir.0, id))));
        assert_eq!(opus, OggOpus::mux_raw_frames(&raw));
        let wav = ok(std::fs::read(ok(recording_assets::audio_path(&dir.0, id))));
        let expected_wav = OpusWave::decode_raw_frames_to_wav(
            &raw,
            48_000,
            marks,
            Some(koe_opus::create_libopus_decoder),
        );
        assert_eq!(Some(wav), expected_wav);
    }
}

#[test]
fn bean_storage_backpressure_stops_recording_without_evicting_accepted_frames() {
    use koe_engine::commands::DeviceCommands;

    const LIMIT: u32 = 2_048;
    let dir = Sandbox::new();
    let (mut runtime, cipher) = start_bean(&dir.0);
    bean_zeroes(&mut runtime, &cipher, 0, 29_999);
    runtime.drain_outbound_ble_frames();
    let faults: Vec<_> = (0..32)
        .map(|_| arm_fs_fault(FsFaultPoint::AtomicRename, 0, "disk still full"))
        .collect();
    // The first frame hits the cap and cannot register a record. Each subsequent wire
    // frame is one slice, so the length of the saved tail measures the admitted queue.
    runtime.ingest_ble_chunk(&bean_audio(&cipher, 29_999, 1, &[], &[]), NOW);
    let frames: Vec<_> = (30_000..30_000 + LIMIT + 3)
        .map(|seq| bean_audio(&cipher, seq, 1, &[], &[30_000, 30_000 + LIMIT - 1]))
        .collect();
    for batch in frames[..LIMIT as usize].chunks(256) {
        runtime.ingest_ble_chunk(&batch.concat(), NOW);
    }
    let stop = DeviceCommands::pause_record();
    assert!(!runtime.drain_outbound_ble_frames().contains(&stop));
    for frame in &frames[LIMIT as usize..] {
        runtime.ingest_ble_chunk(frame, NOW);
        let commands = runtime.drain_outbound_ble_frames();
        if frame == &frames[LIMIT as usize] {
            assert!(commands.contains(&stop), "missing backpressure stop");
            let snapshot = runtime.snapshot_json(NOW);
            assert!(snapshot.contains("持续保存失败"), "{snapshot}");
        } else {
            assert!(!commands.contains(&stop), "repeated backpressure stop");
        }
    }
    drop(faults);
    command(
        &mut runtime,
        json!({"type":"device_event","event":"disconnected","connectionId":"vad-fixture"}),
    );
    let tail = runtime
        .query_records(RecordQuery::All).into_iter()
        .find(|r| r.all_day.as_ref().is_some_and(|day| day.ordinal == 3))
        .unwrap_or_else(|| panic!("missing deferred tail"));
    assert_eq!(tail.aggregate.duration_ms, u64::from(LIMIT) * 20);
    assert_eq!(tail.aggregate.bookmarks, [0, u64::from(LIMIT - 1) * 20]);
}

#[test]
fn all_day_vad_rollover_chunk_sets_needs_full_snapshot_while_steady_chunks_skip() {
    let dir = Sandbox::new();
    let mut mic = Mic::start(&dir.0, 16_000);
    let samples = corpus(16_000, 145, 0, |ms| !(125_000..135_000).contains(&ms));
    let mut clean_chunks = 0u64;
    let mut rollover_dirty_chunks = 0u64;
    for (idx, chunk) in samples.chunks(4_000).enumerate() {
        let sealed_before = mic.sealed().len();
        let receipt = mic.runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: mic.ticket["recordId"].as_str().unwrap_or_default(),
            session_id: mic.ticket["sessionId"].as_str().unwrap_or_default(),
            lane: "microphone",
            sequence: mic.sequence,
            samples: chunk,
            timing: Some((
                mic.epoch,
                mic.clock + mic.epoch_samples * 1_000_000_000 / u64::from(mic.rate),
            )),
            last_projected_now_sec: NOW,
            now: NOW,
        });
        assert_eq!(receipt.status, PcmIngestStatus::Accepted);
        mic.sequence += 1;
        mic.epoch_samples += chunk.len() as u64;
        let sealed_after = mic.sealed().len();
        if idx == 0 {
            assert!(receipt.needs_full_snapshot, "chunk 0 must require full snapshot");
        } else if sealed_after > sealed_before {
            assert!(
                receipt.needs_full_snapshot,
                "VAD rollover chunk {idx} must require full snapshot"
            );
            rollover_dirty_chunks += 1;
        } else if !receipt.needs_full_snapshot {
            clean_chunks += 1;
        }
    }
    assert_eq!(rollover_dirty_chunks, 1, "expected one VAD rollover boundary");
    assert!(clean_chunks > 500, "expected steady-state chunks to skip full snapshot, got {clean_chunks}");
    mic.stop();
}

#[test]
fn all_day_vad_pause_retry_and_stop_on_koe_runtime() -> Result<(), String> {
    enum Step {
        Speech(usize),
        Pause,
        Resume,
        ValleyCutAndPublishFail,
        Quiet(usize),
        SaveFails,
        SaveSucceedsAndQuiet,
        Stop,
        FinalStopCallback,
    }

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0)?;
    let send = |runtime: &mut KoeRuntime, value: Value| -> Result<Value, String> {
        let reply: Value = serde_json::from_str(&runtime.dispatch_json(&value.to_string(), 100))
            .map_err(|error| error.to_string())?;
        assert!(reply["error"].is_null(), "{reply}");
        Ok(reply)
    };
    let ticket = send(
        &mut runtime,
        json!({"type":"start_all_day","source":"microphone"}),
    )?["microphone"]
        .clone();
    let record = ticket["recordId"].as_str().ok_or("missing record ID")?;
    let session = ticket["sessionId"].as_str().ok_or("missing session ID")?;
    send(
        &mut runtime,
        json!({
            "type":"microphone_prepared","recordId":record,"sessionId":session,"epoch":0,"clockNs":0
        }),
    )?;
    send(
        &mut runtime,
        json!({
            "type":"microphone_started","recordId":record,"sessionId":session,
            "lane":"microphone","sampleRate":16000
        }),
    )?;

    let voice: Vec<i16> = (0..16_000)
        .map(|i| (4800.0 * (TAU * 400.0 * f64::from(i) / 16_000.0).sin()) as i16)
        .collect();
    let quiet = vec![0; 16_000];
    let mut sequence = 0;
    let mut epoch = 0;
    let mut clock = 0;
    let ingest = |runtime: &mut KoeRuntime, sequence, epoch, clock, samples: &[i16]| {
        runtime
            .ingest_microphone_pcm(MicrophonePcmChunk {
                record_id: record,
                session_id: session,
                lane: "microphone",
                sequence,
                samples,
                timing: Some((epoch, clock)),
                last_projected_now_sec: 0,
                now: 100,
            })
            .status
    };
    let mut saved = 0;
    let mut expect_active = true;
    for (step_idx, step) in [
        Step::Speech(129),
        Step::Pause,
        Step::Resume,
        Step::Speech(1),
        Step::Quiet(1),
        Step::ValleyCutAndPublishFail,
        Step::SaveFails,
        Step::SaveSucceedsAndQuiet,
        Step::Quiet(1),
        Step::Stop,
        Step::FinalStopCallback,
    ]
    .into_iter()
    .enumerate()
    {
        match step {
            Step::ValleyCutAndPublishFail => {
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..8000]),
                    PcmIngestStatus::Accepted
                );
                sequence += 1;
                clock += 500_000_000;
                let _fault = arm_fs_fault(
                    FsFaultPoint::CaptureAssetPublish,
                    0,
                    "refinement initial failure",
                );
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..8000]),
                    PcmIngestStatus::Rejected
                );
            }
            Step::Speech(seconds) => {
                for _ in 0..seconds {
                    for half in voice.chunks(8000) {
                        assert_eq!(
                            ingest(&mut runtime, sequence, epoch, clock, half),
                            PcmIngestStatus::Accepted
                        );
                        sequence += 1;
                        clock += 500_000_000;
                    }
                }
            }
            Step::Quiet(seconds) => {
                for _ in 0..seconds {
                    for half in quiet.chunks(8000) {
                        assert_eq!(
                            ingest(&mut runtime, sequence, epoch, clock, half),
                            PcmIngestStatus::Accepted
                        );
                        sequence += 1;
                        clock += 500_000_000;
                    }
                }
            }
            Step::Pause => {
                send(&mut runtime, json!({"type":"pause_microphone"}))?;
                send(
                    &mut runtime,
                    json!({
                        "type":"microphone_paused","recordId":record,"sessionId":session,
                        "lane":"microphone","sequence":sequence,"epoch":epoch
                    }),
                )?;
            }
            Step::Resume => {
                epoch += 1;
                clock += 10_000_000_000;
                send(
                    &mut runtime,
                    json!({"type":"resume_microphone","clockNs":clock}),
                )?;
            }
            Step::SaveFails => {
                let _fault = arm_fs_fault(
                    FsFaultPoint::CaptureAssetPublish,
                    0,
                    "refinement retry failure",
                );
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..8000]),
                    PcmIngestStatus::Rejected
                );
            }
            Step::SaveSucceedsAndQuiet => {
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..8000]),
                    PcmIngestStatus::Accepted
                );
                sequence += 1;
                clock += 500_000_000;
                saved += 1;
            }
            Step::Stop => {
                send(&mut runtime, json!({"type":"stop_all_day"}))?;
            }
            Step::FinalStopCallback => {
                send(
                    &mut runtime,
                    json!({
                        "type":"microphone_stopped","recordId":record,"sessionId":session,
                        "lane":"microphone","sequence":sequence,"epoch":epoch
                    }),
                )?;
                saved += 1;
                expect_active = false;
            }
        }
        assert_eq!(
            runtime
                .query_records(RecordQuery::All)
                .into_iter()
                .filter(|r| r.aggregate.duration_ms > 0)
                .count(),
            saved,
            "step {step_idx}"
        );
        assert_eq!(
            runtime.snapshot(100)["workspaces"]["allDay"]["isActive"],
            expect_active,
            "step {step_idx}"
        );
    }
    drop(runtime);
    let reopened = KoeRuntime::open(&dir.0)?;
    let mut durations: Vec<_> = reopened
        .query_records(RecordQuery::All)
        .into_iter()
        .map(|r| r.aggregate.duration_ms)
        .collect();
    durations.sort_unstable();
    assert_eq!(durations, [1000, 132_000]);
    Ok(())
}
