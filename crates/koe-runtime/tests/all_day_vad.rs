use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::recording_assets;
use koe_engine::crypto::{AesCtrStreamDecrypt, DeviceCrypto};
use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
use koe_engine::session::REAL_OPUS_20MS_440HZ_PACKET;
use koe_engine::transport::OPUS_FRAME_BYTES;
use koe_engine::wav::parse_pcm_wave;
use koe_runtime::{KoeRuntime, MicrophonePcmChunk, PcmIngestStatus};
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
    epoch: u64,
    epoch_samples: u64,
}

impl Mic {
    fn start(root: &Path, rate: u32) -> Self {
        let mut runtime = open(root);
        let ticket = command(
            &mut runtime,
            json!({"type":"start_all_day","source":"microphone"}),
        )["microphone"]
            .clone();
        command(
            &mut runtime,
            json!({
                "type":"microphone_prepared","recordId":ticket["recordId"],
                "sessionId":ticket["sessionId"],"epoch":0,"clockNs":CLOCK
            }),
        );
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
            timing: Some((
                self.epoch,
                self.clock + self.epoch_samples * 1_000_000_000 / u64::from(self.rate),
            )),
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
            .workspace()
            .records()
            .values()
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
    let mut records: Vec<_> = reopened.workspace().records().values().collect();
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
    let samples = corpus(RATE, 136, 1700, |sec| {
        (30..40).contains(&sec) || (126..132).contains(&sec)
    });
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
            .workspace()
            .records()
            .values()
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

#[test]
fn bean_checkpoints_real_encrypted_opus_and_receives_the_next_segment() {
    const FILE: u32 = 950;
    const FILE_KEY: [u8; 32] = [0x22; 32];
    const FILE_NONCE: [u8; 16] = [0x23; 16];
    const OPUS_SILENCE: &[u8] = &[0xf8, 0xff, 0xfe];
    let dir = Sandbox::new();
    let mut runtime = open(&dir.0);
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
    runtime.ingest_ble_chunk(&rx(0x1a, 6, &FILE.to_le_bytes()), NOW);

    let session_key = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
    let nonce = [0x33; 16];
    let wrapped = DeviceCrypto::aes_ctr_decrypt(
        &[b"soundcored3200".as_slice(), &FILE_KEY].concat(),
        &session_key,
        &nonce,
    )
    .unwrap_or_else(|| panic!("fixture file key"));
    let mut head = FILE.to_le_bytes().to_vec();
    head.extend_from_slice(&u32::MAX.to_le_bytes());
    head.extend_from_slice(&FILE_NONCE);
    head.extend_from_slice(&wrapped);
    head.extend_from_slice(&nonce);
    head.push(0);
    runtime.ingest_ble_chunk(&rx(0x1a, 7, &head), NOW);

    let cipher = AesCtrStreamDecrypt::new(&FILE_KEY, &FILE_NONCE)
        .unwrap_or_else(|| panic!("fixture file cipher"));
    let packet_batch = |start: u32, count: u32, packet: &[u8]| {
        let mut payload = Vec::new();
        for seq in start..start + count {
            payload.extend_from_slice(&seq.to_le_bytes());
            payload.push(u8::from(seq == 6615));
            let mut opus = [0; OPUS_FRAME_BYTES];
            opus[..packet.len()].copy_from_slice(packet);
            cipher.decrypt_contiguous_in_place(&mut opus, seq);
            payload.extend_from_slice(&opus);
            payload.push(0);
        }
        rx(0x1a, 8, &payload)
    };
    for start in (0..6500).step_by(50) {
        runtime.ingest_ble_chunk(&packet_batch(start, 50, &REAL_OPUS_20MS_440HZ_PACKET), NOW);
    }
    assert_eq!(runtime.workspace().records().len(), 1);
    assert!(runtime
        .workspace()
        .records()
        .values()
        .all(|r| r.aggregate.duration_ms == 0));
    runtime.ingest_ble_chunk(&packet_batch(6500, 80, OPUS_SILENCE), NOW);
    let coalesced = [
        packet_batch(6580, 45, OPUS_SILENCE),
        packet_batch(6625, 50, &REAL_OPUS_20MS_440HZ_PACKET),
    ]
    .concat();
    runtime.ingest_ble_chunk(&coalesced, NOW);
    command(&mut runtime, json!({"type":"stop_all_day"}));
    runtime.ingest_ble_chunk(&rx(0x1a, 0x0a, &FILE.to_le_bytes()), NOW);
    drop(runtime);

    let reopened = ok(KoeRuntime::open(&dir.0));
    let mut segments: Vec<_> = reopened.workspace().records().values().collect();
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
