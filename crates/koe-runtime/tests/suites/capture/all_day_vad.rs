use crate::support::{
    build_file_head_rx, build_rx_frame, build_telemetry_rx_with, connect_bean_with_telemetry,
    dispatch_ok, BeanConnect, TestDir,
};
use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::recording_assets;
use koe_engine::crypto::AesCtrStreamDecrypt;
use koe_engine::session::REAL_OPUS_20MS_440HZ_PACKET;
use koe_engine::transport::OPUS_FRAME_BYTES;
use koe_engine::wav::parse_pcm_wave;
use koe_engine::VadSegmenterConfig;
use koe_runtime::{KoeRuntime, LocalAsrEffect, MicrophonePcmChunk, PcmIngestStatus, RecordQuery};
use serde_json::{json, Value};
use std::f64::consts::TAU;
use std::path::Path;

const NOW: u64 = 1_800_000_000;
const CLOCK: u64 = 1_000_000_000;
const SMALL_VAD: VadSegmenterConfig = VadSegmenterConfig {
    soft_min_ms: 1_000,
    hard_max_ms: 2_000,
    min_silence_ms: 500,
    frame_ms: 20,
    speech_onset_ms: 160,
    hangover_ms: 400,
};
const SMALL_HARD_CAP_VAD: VadSegmenterConfig = VadSegmenterConfig {
    soft_min_ms: 1_000,
    hard_max_ms: 3_000,
    min_silence_ms: 500,
    frame_ms: 20,
    speech_onset_ms: 160,
    hangover_ms: 400,
};
const SMALL_CAP_SLICES: u32 = (SMALL_VAD.hard_max_ms / 20) as u32;
const SMALL_SOFT_MS: u64 = SMALL_HARD_CAP_VAD.soft_min_ms;
const SMALL_HARD_MS: u64 = SMALL_HARD_CAP_VAD.hard_max_ms;

fn ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|error| panic!("{error:?}"))
}

fn command(runtime: &mut KoeRuntime, message: Value) -> Value {
    dispatch_ok(runtime, message, NOW)
}

fn open(root: &Path, vad: VadSegmenterConfig) -> KoeRuntime {
    let mut runtime = ok(KoeRuntime::open(root));
    runtime.set_all_day_vad_config(vad);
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
    fn start(root: &Path, rate: u32, vad: VadSegmenterConfig) -> Self {
        Self::start_with_clock(root, rate, true, vad)
    }

    fn start_with_clock(root: &Path, rate: u32, timed: bool, vad: VadSegmenterConfig) -> Self {
        let mut runtime = open(root, vad);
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
            .query_records(RecordQuery::All)
            .into_iter()
            .filter(|r| r.aggregate.duration_ms > 0)
            .map(|r| r.aggregate.duration_ms)
            .collect()
    }
}

fn corpus(rate: u32, millis: u32, noise: i32, voice: impl Fn(u32) -> bool) -> Vec<i16> {
    let mut random = 19u32;
    let total = (u64::from(rate) * u64::from(millis) / 1000) as u32;
    (0..total)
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
        let dir = TestDir::new("koe-vad");
        let mut mic = Mic::start(&dir.0, rate, SMALL_HARD_CAP_VAD);
        let samples = corpus(rate, 2_500, 72, |ms| !(1_200..2_100).contains(&ms));
        mic.feed(&samples, size);
        let sealed = mic.sealed();
        assert_eq!(sealed.len(), 1, "{rate} Hz, chunk {size}: {sealed:?}");
        assert!((1_700..=1_850).contains(&sealed[0]), "{sealed:?}");
        assert_eq!(*cut.get_or_insert(sealed[0]), sealed[0]);
        mic.stop();
        assert_eq!(
            assert_saved_pcm(&dir.0, &samples),
            [sealed[0], 2_500 - sealed[0]]
        );
    }
}

#[test]
fn early_pause_and_steady_high_noise_wait_for_a_post_speech_valley() {
    const RATE: u32 = 16_000;
    let dir = TestDir::new("koe-vad");
    let mut mic = Mic::start(&dir.0, RATE, SMALL_HARD_CAP_VAD);
    let samples = corpus(RATE, 2_400, 1700, |ms| (200..600).contains(&ms));
    assert!(samples[200 * (RATE as usize / 1000)..600 * (RATE as usize / 1000)]
        .iter()
        .any(|&sample| sample > 3000));
    let early_end = 900 * (RATE as usize / 1000);
    mic.feed(&samples[..early_end], 1_600);
    assert!(
        mic.sealed().is_empty(),
        "a silence valley before the soft window must not seal"
    );
    mic.stop();

    let dir = TestDir::new("koe-vad");
    let mut mic = Mic::start(&dir.0, RATE, SMALL_HARD_CAP_VAD);
    let samples = corpus(RATE, 2_400, 1700, |ms| (1_100..1_500).contains(&ms));
    let lead = 1_100 * (RATE as usize / 1000);
    mic.feed(&samples[..lead], 1_600);
    assert!(
        mic.sealed().is_empty(),
        "steady background cannot arm the segment"
    );
    mic.feed(&samples[lead..], 1_600);
    let sealed = mic.sealed();
    assert_eq!(sealed.len(), 1);
    assert!((2_000..=2_250).contains(&sealed[0]), "{sealed:?}");
    mic.stop();
    assert_saved_pcm(&dir.0, &samples);
}

#[test]
fn uninterrupted_voice_dc_and_low_noise_use_the_exact_hard_cap() {
    const RATE: u32 = 16_000;
    for samples in [
        corpus(RATE, 2_200, 50, |_| true),
        vec![1200; 2_200 * (RATE as usize / 1000)],
        corpus(RATE, 2_200, 70, |_| false),
    ] {
        let dir = TestDir::new("koe-vad");
        let mut mic = Mic::start(&dir.0, RATE, SMALL_VAD);
        let before = 1_800 * (RATE as usize / 1000);
        mic.feed(&samples[..before], 8192);
        assert!(mic.sealed().is_empty());
        mic.feed(&samples[before..], 8192);
        assert_eq!(mic.sealed(), [SMALL_VAD.hard_max_ms]);
        mic.stop();
        assert_eq!(
            assert_saved_pcm(&dir.0, &samples),
            [SMALL_VAD.hard_max_ms, 200]
        );
    }
}

#[test]
fn microphone_epoch_gap_does_not_count_as_silence_and_both_wavs_reopen() {
    const RATE: u32 = 16_000;
    let dir = TestDir::new("koe-vad");
    let mut mic = Mic::start(&dir.0, RATE, SMALL_HARD_CAP_VAD);
    let samples = corpus(RATE, 2_500, 56, |ms| !(1_100..2_300).contains(&ms));
    let pause_at = 1_300 * (RATE as usize / 1000);
    let gap_check = 1_650 * (RATE as usize / 1000);
    mic.feed(&samples[..pause_at], 4096);
    mic.pause_resume();
    mic.feed(&samples[pause_at..gap_check], 4096);
    assert!(
        mic.sealed().is_empty(),
        "pause cannot bridge two half valleys"
    );
    mic.clock += 10_000_000;
    mic.feed(&samples[gap_check..], 4096);
    let sealed = mic.sealed();
    assert_eq!(sealed, [1_810]);
    mic.pause_resume();
    let tail = corpus(RATE, 400, 56, |_| true);
    mic.feed(&tail, 4096);
    mic.stop();

    assert_eq!(
        assert_saved_pcm(&dir.0, &[samples, tail].concat()),
        [1_800, 1_100]
    );
    let reopened = ok(KoeRuntime::open(&dir.0));
    let timeline = |ordinal| {
        let record = reopened
            .query_records(RecordQuery::All)
            .into_iter()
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
            (0, 0, 0, 20_800),
            (1, 1_300_000_000, 20_800, 5_600),
            (1, 1_660_000_000, 26_400, 2_400)
        ]
    );
    assert_eq!(
        timeline(2),
        [(1, 0, 0, 11_200), (2, 700_000_000, 11_200, 6_400)]
    );
}

fn mic_crossing() -> (Vec<i16>, usize) {
    let audio = corpus(16_000, 2_000, 0, |ms| ms < 1_000);
    let cut_sample = 1_500 * 16;
    (audio, cut_sample)
}

fn setup_crossing(timed: bool) -> (TestDir, Mic, Vec<i16>, usize) {
    let dir = TestDir::new("koe-vad");
    let mut mic = Mic::start_with_clock(&dir.0, 16_000, timed, SMALL_HARD_CAP_VAD);
    let (audio, cut) = mic_crossing();
    let start = cut - 160;
    mic.feed(&audio[..start], 4096);
    (dir, mic, audio, start)
}

#[test]
fn failed_rollover_retries_the_boundary_without_duplicating_the_callback_prefix() {
    let (dir, mut mic, samples, start) = setup_crossing(true);
    let crossing = &samples[start..start + 320];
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
    assert_eq!(mic.sealed(), [1_500]);
    mic.feed(&samples[start + 320..], 4096);
    mic.stop();
    assert_eq!(assert_saved_pcm(&dir.0, &samples), [1_500, 500]);
}

#[test]
fn mic_rollover_retry_cases() {
    enum Case {
        TimedTailAppendRetry,
        UntimedTailAppendRetry,
        RejectChangedLen,
        RejectChangedClock,
    }
    for case in [
        Case::TimedTailAppendRetry,
        Case::UntimedTailAppendRetry,
        Case::RejectChangedLen,
        Case::RejectChangedClock,
    ] {
        let timed = !matches!(case, Case::UntimedTailAppendRetry);
        let (dir, mut mic, audio, start) = setup_crossing(timed);
        let callback = &audio[start..start + 320];
        match case {
            Case::TimedTailAppendRetry | Case::UntimedTailAppendRetry => {
                let fault = arm_fs_fault(FsFaultPoint::CaptureAssetAppend, 1, "new WAV append");
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
                assert_eq!(mic.sealed(), [1_500]);
                drop(fault);
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
                mic.feed(&audio[start + 320..], 4096);
                mic.stop();
                assert_eq!(assert_saved_pcm(&dir.0, &audio), [1_500, 500]);
            }
            Case::RejectChangedLen => {
                let fault = arm_fs_fault(FsFaultPoint::CaptureAssetPublish, 0, "seal failed");
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
                drop(fault);
                assert_eq!(mic.try_chunk(&callback[..160]), PcmIngestStatus::Rejected);
                assert!(mic.sealed().is_empty());
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
                mic.stop();
            }
            Case::RejectChangedClock => {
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
        }
    }
}

#[test]
fn cancellation_during_rollover_cases() {
    enum Case {
        BeforePublish,
        AfterPublishBeforeCommit,
        AfterCommitNextSpoolOccupied,
    }
    for case in [
        Case::BeforePublish,
        Case::AfterPublishBeforeCommit,
        Case::AfterCommitNextSpoolOccupied,
    ] {
        let (dir, mut mic, samples, start) = setup_crossing(true);
        let callback = &samples[start..start + 320];
        let old_id = mic.ticket["recordId"].as_str().unwrap_or_default().to_owned();
        let old_wav = ok(recording_assets::audio_path(&dir.0, &old_id));
        match case {
            Case::BeforePublish => {
                let fault = arm_fs_fault(FsFaultPoint::CaptureAssetPublish, 0, "seal failed");
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
                drop(fault);
                command(&mut mic.runtime, json!({"type":"cancel_microphone"}));
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
                assert!(!old_wav.exists(), "cancelled prefix was published");
                mic.stop();
                assert!(!old_wav.with_extension("capture").exists());
                assert!(ok(KoeRuntime::open(&dir.0))
                    .query_records(RecordQuery::All)
                    .is_empty());
            }
            Case::AfterPublishBeforeCommit => {
                let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "rollover metadata");
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
                drop(fault);
                assert!(old_wav.is_file());
                assert!(mic.sealed().is_empty());
                command(&mut mic.runtime, json!({"type":"cancel_microphone"}));
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
                mic.stop();
                assert!(!old_wav.exists());
                assert!(!old_wav.with_extension("capture").exists());
                assert!(ok(KoeRuntime::open(&dir.0))
                    .query_records(RecordQuery::All)
                    .is_empty());
            }
            Case::AfterCommitNextSpoolOccupied => {
                let first = mic
                    .runtime
                    .query_records(RecordQuery::All)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| panic!("missing active segment"));
                let first_id = first.aggregate.recording_id.clone();
                let group = first
                    .all_day
                    .as_ref()
                    .unwrap_or_else(|| panic!("missing all-day group"));
                let next = format!("{}-2", group.run_id);
                let occupied =
                    ok(recording_assets::audio_path(&dir.0, &next)).with_extension("capture");
                ok(std::fs::write(&occupied, []));
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
                assert_eq!(mic.sealed(), [1_500]);
                ok(std::fs::remove_file(occupied));

                command(&mut mic.runtime, json!({"type":"cancel_microphone"}));
                assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
                mic.stop();
                let first_wav = ok(recording_assets::audio_path(&dir.0, &first_id));
                assert!(first_wav.is_file());
                assert!(!first_wav.with_extension("capture").exists());
                assert_eq!(assert_saved_pcm(&dir.0, &samples[..1_500 * 16]), [1_500]);
            }
        }
    }
}

#[test]
fn failed_append_before_the_hard_cap_retries_the_same_boundary() {
    let dir = TestDir::new("koe-vad");
    let mut mic = Mic::start(&dir.0, 16_000, SMALL_VAD);
    let crossing = (SMALL_VAD.hard_max_ms as usize) * 16 - 160;
    let samples = vec![1200; crossing + 320];
    mic.feed(&samples[..crossing], 4096);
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
    assert_eq!(mic.sealed(), [SMALL_VAD.hard_max_ms]);
    mic.stop();
    assert_eq!(
        assert_saved_pcm(&dir.0, &samples),
        [SMALL_VAD.hard_max_ms, 10]
    );
}

#[test]
fn first_record_in_the_next_segment_is_registered_before_acking_pcm() {
    let (dir, mut mic, audio, start) = setup_crossing(true);
    let callback = &audio[start..start + 320];
    let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 1, "new segment registration");
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Rejected);
    let pending = mic.runtime.snapshot(NOW);
    assert!(pending["microphone"]["lanes"]["microphone"]["error"].is_string());
    assert_eq!(mic.sealed(), [1_500]);
    drop(fault);
    let no_rewrite = arm_fs_fault(
        FsFaultPoint::CaptureAssetAppend,
        0,
        "PCM was already written",
    );
    assert_eq!(mic.try_chunk(callback), PcmIngestStatus::Accepted);
    drop(no_rewrite);
    mic.feed(&audio[start + 320..], 4096);
    mic.stop();
    assert_eq!(assert_saved_pcm(&dir.0, &audio), [1_500, 500]);
}

const BEAN_FILE: u32 = 950;
const OPUS_SILENCE: &[u8] = &[0xf8, 0xff, 0xfe];

fn start_bean(root: &Path, vad: VadSegmenterConfig) -> (KoeRuntime, AesCtrStreamDecrypt) {
    const FILE_KEY: [u8; 32] = [0x22; 32];
    const FILE_NONCE: [u8; 16] = [0x23; 16];
    let mut runtime = open(root, vad);
    let telemetry = build_telemetry_rx_with(b"D3200VAD00000001", 8, 0, 0);
    let session_key = connect_bean_with_telemetry(
        &mut runtime,
        "vad-fixture",
        NOW,
        BeanConnect {
            telemetry_rx: Some(&telemetry),
            ..Default::default()
        },
    );
    command(
        &mut runtime,
        json!({"type":"start_all_day","source":"bean"}),
    );
    runtime.ingest_ble_chunk(&build_rx_frame(0x1a, 6, &BEAN_FILE.to_le_bytes()), NOW);
    runtime.ingest_ble_chunk(
        &build_file_head_rx(
            &session_key,
            BEAN_FILE,
            u32::MAX,
            &FILE_KEY,
            &FILE_NONCE,
            &[0x33; 16],
        ),
        NOW,
    );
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
    build_rx_frame(0x1a, 8, &payload)
}

fn bean_voice(runtime: &mut KoeRuntime, cipher: &AesCtrStreamDecrypt) {
    // 50 slices = 1,000 ms (matches SMALL_HARD_CAP_VAD.soft_min_ms).
    runtime.ingest_ble_chunk(
        &bean_audio(cipher, 0, 50, &REAL_OPUS_20MS_440HZ_PACKET, &[]),
        NOW,
    );
}

fn bean_done() -> Vec<u8> {
    build_rx_frame(0x1a, 0x0a, &BEAN_FILE.to_le_bytes())
}

#[test]
fn bean_checkpoints_real_encrypted_opus_and_receives_the_next_segment() {
    let dir = TestDir::new("koe-vad");
    let (mut runtime, cipher) = start_bean(&dir.0, SMALL_HARD_CAP_VAD);
    let packet_batch =
        |start, count, packet: &[u8]| bean_audio(&cipher, start, count, packet, &[90]);
    runtime.ingest_ble_chunk(&packet_batch(0, 50, &REAL_OPUS_20MS_440HZ_PACKET), NOW);
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    assert!(runtime
        .query_records(RecordQuery::All)
        .into_iter()
        .all(|r| r.aggregate.duration_ms == 0));
    runtime.ingest_ble_chunk(&packet_batch(50, 20, OPUS_SILENCE), NOW);
    let coalesced = [
        packet_batch(70, 25, OPUS_SILENCE),
        packet_batch(95, 25, &REAL_OPUS_20MS_440HZ_PACKET),
    ]
    .concat();
    runtime.ingest_ble_chunk(&coalesced, NOW);
    command(&mut runtime, json!({"type":"stop_all_day"}));
    runtime.ingest_ble_chunk(&bean_done(), NOW);
    drop(runtime);

    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut segments: Vec<_> = reopened.query_records(RecordQuery::All).into_iter().collect();
    segments.sort_by_key(|r| r.all_day.as_ref().map(|g| g.ordinal));
    assert_eq!(segments.len(), 2);
    let first = segments[0].aggregate.duration_ms;
    let second = segments[1].aggregate.duration_ms;
    assert!((1_500..=1_700).contains(&first), "{first}");
    assert_eq!(first + second, 2_400);
    assert!(segments[0].aggregate.bookmarks.is_empty());
    assert_eq!(segments[1].aggregate.bookmarks, [1_800 - first]);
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
    let dir = TestDir::new("koe-vad");
    let (mut runtime, cipher) = start_bean(&dir.0, SMALL_VAD);
    runtime.ingest_ble_chunk(
        &bean_audio(&cipher, 0, SMALL_CAP_SLICES + 5, &[], &[SMALL_CAP_SLICES - 1, SMALL_CAP_SLICES + 1]),
        NOW,
    );
    let first = runtime
        .query_records(RecordQuery::All)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing checkpoint"));
    assert_eq!(first.aggregate.duration_ms, SMALL_VAD.hard_max_ms);
    assert_eq!(
        first.aggregate.bookmarks,
        [SMALL_VAD.hard_max_ms - 20]
    );
    let id = &first.aggregate.recording_id;
    assert!(ok(recording_assets::opus_path(&dir.0, id)).is_file());
    assert!(!ok(recording_assets::audio_path(&dir.0, id)).exists());

    runtime.ingest_ble_chunk(&bean_done(), NOW);
    drop(runtime);
    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut records = reopened
        .query_records(RecordQuery::All)
        .into_iter()
        .collect::<Vec<_>>();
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
    let dir = TestDir::new("koe-vad");
    let (mut runtime, cipher) = start_bean(&dir.0, SMALL_HARD_CAP_VAD);
    bean_voice(&mut runtime, &cipher);
    let audio = bean_audio(&cipher, 50, 50, OPUS_SILENCE, &[70, 90]);
    if coalesced {
        let notification = [audio, bean_done()].concat();
        runtime.ingest_ble_chunk(&notification[..7], NOW);
        runtime.ingest_ble_chunk(&notification[7..], NOW);
    } else {
        runtime.ingest_ble_chunk(&audio, NOW);
        runtime.ingest_ble_chunk(&bean_done(), NOW);
    }
    drop(runtime);
    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut records = reopened
        .query_records(RecordQuery::All)
        .into_iter()
        .collect::<Vec<_>>();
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
    assert_eq!(split[0].duration_ms + split[1].duration_ms, 2_000);
    assert_eq!(split[0].marks_ms, [1_400]);
    assert_eq!(split[1].marks_ms, [1_800 - split[0].duration_ms]);
}

#[test]
fn bean_pause_acknowledgements_break_the_quiet_streak() {
    let dir = TestDir::new("koe-vad");
    let (mut runtime, cipher) = start_bean(&dir.0, SMALL_HARD_CAP_VAD);
    bean_voice(&mut runtime, &cipher);
    // Feed less than min_silence_ms (500ms) before pausing.
    runtime.ingest_ble_chunk(&bean_audio(&cipher, 50, 15, OPUS_SILENCE, &[]), NOW);
    command(
        &mut runtime,
        json!({"type":"capture_action","action":"pause"}),
    );
    runtime.ingest_ble_chunk(&build_rx_frame(0x18, 0x82, &[2]), NOW);
    assert_eq!(runtime.snapshot(NOW)["activeCapture"]["phase"], "paused");
    command(
        &mut runtime,
        json!({"type":"capture_action","action":"resume"}),
    );
    runtime.ingest_ble_chunk(&build_rx_frame(0x18, 0x82, &[1]), NOW);
    assert_eq!(runtime.snapshot(NOW)["activeCapture"]["phase"], "recording");
    runtime.ingest_ble_chunk(&bean_audio(&cipher, 65, 15, OPUS_SILENCE, &[]), NOW);
    assert!(runtime
        .query_records(RecordQuery::All)
        .into_iter()
        .all(|r| r.aggregate.duration_ms == 0));
    runtime.ingest_ble_chunk(&bean_audio(&cipher, 80, 20, OPUS_SILENCE, &[]), NOW);
    assert!(runtime
        .query_records(RecordQuery::All)
        .into_iter()
        .any(|r| r.aggregate.duration_ms > 0));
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
    let dir = TestDir::new("koe-vad");
    let (mut runtime, cipher) = start_bean(&dir.0, SMALL_VAD);
    command(
        &mut runtime,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    command(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    bean_zeroes(&mut runtime, &cipher, 0, SMALL_CAP_SLICES - 1);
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
    runtime.ingest_ble_chunk(
        &bean_audio_packets(&cipher, SMALL_CAP_SLICES - 1, packets, &[]),
        NOW,
    );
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
    let dir = TestDir::new("koe-vad");
    let (mut runtime, cipher) = start_bean(&dir.0, SMALL_VAD);
    let cap = SMALL_CAP_SLICES;
    bean_zeroes(&mut runtime, &cipher, 0, cap);
    bean_zeroes(&mut runtime, &cipher, cap, cap - 1);
    assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
    let final_notification = [
        bean_audio(&cipher, 2 * cap - 1, 2, &[], &[2 * cap - 1, 2 * cap]),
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
    assert_eq!(
        durations,
        [SMALL_VAD.hard_max_ms, SMALL_VAD.hard_max_ms, 400]
    );
    assert_eq!(records[1].aggregate.bookmarks, [SMALL_VAD.hard_max_ms - 20]);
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

    let cap = SMALL_CAP_SLICES;
    let dir = TestDir::new("koe-vad");
    let (mut runtime, cipher) = start_bean(&dir.0, SMALL_VAD);
    command(
        &mut runtime,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    command(
        &mut runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    bean_zeroes(&mut runtime, &cipher, 0, 2 * cap - 1);

    let faults: Vec<_> = (0..12)
        .map(|_| arm_fs_fault(FsFaultPoint::AtomicRename, 0, "disk still full"))
        .collect();
    let tone = REAL_OPUS_20MS_440HZ_PACKET.as_slice();
    let mut notification =
        bean_audio_packets(&cipher, 2 * cap - 1, [tone, OPUS_SILENCE], &[2 * cap - 1, 2 * cap]);
    notification.extend(bean_audio(&cipher, 2 * cap + 1, 20, tone, &[2 * cap + 2]));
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
        [SMALL_VAD.hard_max_ms, SMALL_VAD.hard_max_ms, 420]
    );

    let mut prefix = vec![0; cap as usize * OPUS_FRAME_BYTES];
    prefix[(cap as usize - 1) * OPUS_FRAME_BYTES..][..tone.len()].copy_from_slice(tone);
    let mut tail = vec![0; 21 * OPUS_FRAME_BYTES];
    tail[..OPUS_SILENCE.len()].copy_from_slice(OPUS_SILENCE);
    for packet in &mut tail.as_chunks_mut::<OPUS_FRAME_BYTES>().0[1..] {
        packet[..tone.len()].copy_from_slice(tone);
    }
    for (record, raw, marks) in [
        (&records[1], prefix, &[SMALL_VAD.hard_max_ms - 20][..]),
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
    const BACKPRESSURE_VAD: VadSegmenterConfig = VadSegmenterConfig {
        hard_max_ms: 42_000,
        ..SMALL_VAD
    };
    let cap = (BACKPRESSURE_VAD.hard_max_ms / 20) as u32;
    let dir = TestDir::new("koe-vad");
    let (mut runtime, cipher) = start_bean(&dir.0, BACKPRESSURE_VAD);
    bean_zeroes(&mut runtime, &cipher, 0, cap - 1);
    runtime.drain_outbound_ble_frames();
    let faults: Vec<_> = (0..32)
        .map(|_| arm_fs_fault(FsFaultPoint::AtomicRename, 0, "disk still full"))
        .collect();
    runtime.ingest_ble_chunk(&bean_audio(&cipher, cap - 1, 1, &[], &[]), NOW);
    let tail_start = cap;
    let frames: Vec<_> = (tail_start..tail_start + LIMIT + 3)
        .map(|seq| bean_audio(&cipher, seq, 1, &[], &[tail_start, tail_start + LIMIT - 1]))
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
        .query_records(RecordQuery::All)
        .into_iter()
        .find(|r| r.all_day.as_ref().is_some_and(|day| day.ordinal == 2))
        .unwrap_or_else(|| panic!("missing deferred tail"));
    assert_eq!(tail.aggregate.duration_ms, u64::from(LIMIT) * 20);
    assert_eq!(tail.aggregate.bookmarks, [0, u64::from(LIMIT - 1) * 20]);
}

#[test]
fn all_day_vad_rollover_chunk_sets_needs_full_snapshot_while_steady_chunks_skip() {
    let dir = TestDir::new("koe-vad");
    let mut mic = Mic::start(&dir.0, 16_000, SMALL_HARD_CAP_VAD);
    let samples = corpus(16_000, 2_500, 0, |ms| !(1_100..2_000).contains(&ms));
    let mut clean_chunks = 0u64;
    let mut rollover_dirty_chunks = 0u64;
    for (idx, chunk) in samples.chunks(1_600).enumerate() {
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
    assert!(
        clean_chunks >= 20,
        "expected steady-state chunks to skip full snapshot, got {clean_chunks}"
    );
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

    let dir = TestDir::new("koe-vad");
    let mut runtime = KoeRuntime::open(&dir.0)?;
    runtime.set_all_day_vad_config(SMALL_HARD_CAP_VAD);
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

    let voice: Vec<i16> = (0..8_000)
        .map(|i| (4800.0 * (TAU * 400.0 * f64::from(i) / 16_000.0).sin()) as i16)
        .collect();
    let quiet = vec![0; 8_000];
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
        Step::Speech(2), // 1,000 ms
        Step::Pause,
        Step::Resume,
        Step::Speech(1), // +500 ms => 1,500 ms (> soft_min 1,000 ms)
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
                // 500 ms quiet hits min_silence_ms boundary on the second half (250 + 250 ms).
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..4_000]),
                    PcmIngestStatus::Accepted
                );
                sequence += 1;
                clock += 250_000_000;
                let _fault = arm_fs_fault(
                    FsFaultPoint::CaptureAssetPublish,
                    0,
                    "refinement initial failure",
                );
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..4_000]),
                    PcmIngestStatus::Rejected
                );
            }
            Step::Speech(halves) => {
                for _ in 0..halves {
                    assert_eq!(
                        ingest(&mut runtime, sequence, epoch, clock, &voice),
                        PcmIngestStatus::Accepted
                    );
                    sequence += 1;
                    clock += 500_000_000;
                }
            }
            Step::Quiet(halves) => {
                for _ in 0..halves {
                    assert_eq!(
                        ingest(&mut runtime, sequence, epoch, clock, &quiet),
                        PcmIngestStatus::Accepted
                    );
                    sequence += 1;
                    clock += 500_000_000;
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
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..4_000]),
                    PcmIngestStatus::Rejected
                );
            }
            Step::SaveSucceedsAndQuiet => {
                assert_eq!(
                    ingest(&mut runtime, sequence, epoch, clock, &quiet[..4_000]),
                    PcmIngestStatus::Accepted
                );
                sequence += 1;
                clock += 250_000_000;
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
    const { assert!(SMALL_SOFT_MS <= SMALL_HARD_MS); }
    assert_eq!(durations, [500, 2_000]);
    Ok(())
}
