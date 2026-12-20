use koe_engine::dji::duml::{
    crc16_duml, crc8_duml, DjiAutoRecordMode, DjiChannelMode, DjiNoiseCancellation,
};
use koe_runtime::{KoeRuntime, LocalAsrEffect, MicrophonePcmChunk, RuntimeEnv};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

pub const NOW: u64 = 1_767_225_600; // 2026-01-01 00:00:00 UTC = 2026-01-01 08:00:00 +08:00
pub const TZ_OFFSET: i32 = 8 * 3600;
pub const RX: [u8; 54] = [
    0x55, 0x36, 4, 0x3d, 0x5a, 2, 0xb4, 0xec, 0, 0x5b, 3, 3, 0x26, 0, 3, 0, 0, 0, 0, 0x20, 0x80,
    0x31, 0x0c, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0x12, 0,
    0, 0, 0xd2, 0x90,
];

pub struct Temp(pub PathBuf);

impl Temp {
    pub fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn open_rt(root: &Path) -> KoeRuntime {
    KoeRuntime::open_with_env(
        root,
        Box::<koe_runtime::credentials::IsolatedCredentials>::default(),
        RuntimeEnv::deterministic(NOW, 1, Some(TZ_OFFSET)),
    )
    .unwrap()
}

pub fn send_at(rt: &mut KoeRuntime, msg: Value, now: u64) -> Value {
    serde_json::from_str(&rt.dispatch_json(&msg.to_string(), now)).unwrap()
}

pub fn send(rt: &mut KoeRuntime, msg: Value) -> Value {
    send_at(rt, msg, NOW)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn frame_with_type(packet_type: u8, seq: u16, set: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    let n = (payload.len() + 13) as u16;
    let [seq_lo, seq_hi] = seq.to_le_bytes();
    let mut b = vec![
        0x55,
        n as u8,
        (n >> 8) as u8 | 4,
        0,
        0x5a,
        2,
        seq_lo,
        seq_hi,
        packet_type,
        set,
        id,
    ];
    b[3] = crc8_duml(&b[..3]);
    b.extend(payload);
    b.extend(crc16_duml(&b).to_le_bytes());
    b
}

pub fn frame(set: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    frame_with_type(0, 1, set, id, payload)
}

#[derive(Default)]
pub struct TxSpec {
    pub slot: usize,
    pub charging: bool,
    pub internal_recording: bool,
    pub float32: bool,
    pub mic_led_off: bool,
    pub nc: Option<DjiNoiseCancellation>,
    pub auto_record_mode: Option<DjiAutoRecordMode>,
    pub low_battery_auto_record: bool,
}

pub fn status_packet(
    rx_mode: DjiChannelMode,
    rx_safety_track: bool,
    txs: &[TxSpec],
) -> Vec<u8> {
    let mut p = RX[11..52].to_vec();
    p[10] = (p[10] & !0x0c)
        | match rx_mode {
            DjiChannelMode::Mono => 0x00,
            DjiChannelMode::Stereo => 0x04,
            DjiChannelMode::Quadraphonic => 0x08,
        };
    p[37] = (p[37] & !0x40) | if rx_safety_track { 0x40 } else { 0x00 };
    for spec in txs {
        let mut slot = [0u8; 32];
        slot[0] = 2;
        slot[1] = 1u8 << spec.slot;
        let nc = spec.nc.unwrap_or(DjiNoiseCancellation::Off);
        slot[6] = (if spec.mic_led_off { 0x02 } else { 0 })
            | (if nc == DjiNoiseCancellation::Strong { 0x20 } else { 0 });
        slot[7] = 4
            | (if spec.charging { 2 } else { 0 })
            | (if nc != DjiNoiseCancellation::Off { 1 } else { 0 });
        slot[9] = (if spec.internal_recording { 0x10 } else { 0 })
            | (if spec.float32 { 0x08 } else { 0 });
        slot[11] = if spec.low_battery_auto_record { 0x10 } else { 0 };
        slot[31] = match spec.auto_record_mode.unwrap_or(DjiAutoRecordMode::Off) {
            DjiAutoRecordMode::Off => 0x00,
            DjiAutoRecordMode::Startup => 0x10,
            DjiAutoRecordMode::WithRx => 0x20,
        };
        p.extend(slot);
    }
    frame(0x5b, 3, &p)
}

pub fn packet_at(rt: &mut KoeRuntime, bytes: &[u8], now: u64) -> Value {
    send_at(rt, json!({"type": "dji_usb_packet", "hex": hex(bytes)}), now)
}

pub fn packet(rt: &mut KoeRuntime, bytes: &[u8]) -> Value {
    packet_at(rt, bytes, NOW)
}

pub fn tx_charging_packet(charging: bool) -> Vec<u8> {
    status_packet(
        DjiChannelMode::Mono,
        false,
        &[TxSpec {
            charging,
            ..Default::default()
        }],
    )
}

pub fn connect_dji_ready(rt: &mut KoeRuntime) {
    send(
        rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true},
                {"id": "builtin", "name": "Built-in", "transport": "built_in", "isDefault": false}
            ]
        }),
    );
    send(rt, json!({"type": "dji_usb_connected", "productId": 0x4015}));
}

pub fn volume_json(volume_id: &str, mount_path: &Path, relative_wav_paths: &[&str]) -> Value {
    json!({
        "volumeId": volume_id,
        "label": "NO NAME",
        "mountPath": mount_path,
        "isRemovable": true,
        "relativeWavPaths": relative_wav_paths
    })
}

pub fn wait_for_import(rt: &mut KoeRuntime) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        rt.poll_timers(50, NOW);
        let snap = rt.snapshot(NOW);
        if !snap["dji"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["importing"] == true)
        {
            return snap;
        }
        assert!(Instant::now() < deadline, "timed out waiting for DJI import: {snap}");
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn make_pcm16_wav(sample_rate: u32, duration_sec: u32, sample_value: i16) -> Vec<u8> {
    let sample_count = (sample_rate as usize) * (duration_sec as usize);
    let data_bytes = (sample_count * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_bytes as usize);
    b.extend(b"RIFF");
    b.extend((36 + data_bytes).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(sample_rate.to_le_bytes());
    b.extend((sample_rate * 2).to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(data_bytes.to_le_bytes());
    let sample_le = sample_value.to_le_bytes();
    for _ in 0..sample_count {
        b.extend(sample_le);
    }
    b
}

pub fn encode_mono_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    encode_mono_depth(samples, sample_rate, 16)
}

pub fn encode_mono_depth(samples: &[f32], sample_rate: u32, bits: u16) -> Vec<u8> {
    let format = if bits == 32 { 3u16 } else { 1u16 };
    let width = bits / 8;
    let pcm_bytes = samples.len() as u32 * u32::from(width);
    let mut b = Vec::with_capacity(44 + pcm_bytes as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + pcm_bytes).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&format.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&sample_rate.to_le_bytes());
    b.extend_from_slice(&(sample_rate * u32::from(width)).to_le_bytes());
    b.extend_from_slice(&width.to_le_bytes());
    b.extend_from_slice(&bits.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&pcm_bytes.to_le_bytes());
    for &s in samples {
        match bits {
            32 => b.extend_from_slice(&s.to_le_bytes()),
            24 => b.extend_from_slice(&((s * 8_388_607.0).round() as i32).to_le_bytes()[..3]),
            _ => b.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()),
        }
    }
    b
}

pub fn synth_voice(sample_rate: u32, duration_sec: f32, seed_init: u64) -> Vec<f32> {
    let n = (sample_rate as f32 * duration_sec) as usize;
    let mut out = vec![0.0f32; n];
    let mut rng = seed_init;
    for (i, s) in out.iter_mut().enumerate() {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let noise = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)) - 1.0;
        let t = i as f32 / sample_rate as f32;
        let env = if (0.5..1.4).contains(&t) || (2.0..3.1).contains(&t) { 0.8 } else { 0.05 };
        *s = (env * (0.5 * (2.0 * std::f32::consts::PI * 240.0 * t).sin() + 0.5 * noise))
            .clamp(-0.95, 0.95);
    }
    out
}

pub fn synth_noise(sample_rate: u32, duration_sec: f32, seed_init: u64, add: u64) -> Vec<f32> {
    let n = (sample_rate as f32 * duration_sec) as usize;
    let mut out = Vec::with_capacity(n);
    let mut s = seed_init;
    for _ in 0..n {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(add);
        out.push((((s >> 33) as f32 / (u32::MAX as f32 / 2.0)) - 1.0) * 0.4);
    }
    out
}

pub fn start_live_dji_quicknote(
    rt: &mut KoeRuntime,
    start_sec: u64,
    duration_sec: u64,
    sample: i16,
) -> (String, String, u64) {
    let s = send_at(
        rt,
        json!({"type": "start_capture_mode", "mode": "quick_note", "stayOnPage": true}),
        start_sec,
    );
    let record_id = s["microphone"]["recordId"].as_str().unwrap().to_owned();
    let session_id = s["microphone"]["sessionId"].as_str().unwrap().to_owned();
    send_at(
        rt,
        json!({"type": "microphone_prepared", "recordId": record_id, "sessionId": session_id, "epoch": 0, "clockNs": 1_000_000_000u64}),
        start_sec,
    );
    send_at(
        rt,
        json!({"type": "microphone_started", "recordId": record_id, "sessionId": session_id, "lane": "microphone", "sampleRate": 16_000}),
        start_sec,
    );
    let chunk = vec![sample; 4_000];
    let total_chunks = duration_sec * 4;
    for seq in 0..total_chunks {
        let receipt = rt.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane: "microphone",
            sequence: seq,
            samples: &chunk,
            timing: Some((0, 1_000_000_000 + seq * 250_000_000)),
            last_projected_now_sec: 0,
            now: start_sec + seq / 4,
        });
        assert_eq!(receipt.next_sequence, seq + 1);
    }
    (record_id, session_id, total_chunks)
}

pub fn finish_live_dji_quicknote(
    rt: &mut KoeRuntime,
    record_id: &str,
    session_id: &str,
    total_chunks: u64,
    end_sec: u64,
) {
    send_at(rt, json!({"type": "capture_action", "action": "end"}), end_sec);
    send_at(
        rt,
        json!({"type": "microphone_stopped", "recordId": record_id, "sessionId": session_id, "lane": "microphone", "sequence": total_chunks, "epoch": 0}),
        end_sec,
    );
}

pub fn next_apple_start_op(rt: &mut KoeRuntime) -> u64 {
    rt.drain_local_asr_effects()
        .into_iter()
        .find_map(|effect| match effect {
            LocalAsrEffect::Start { operation_id, .. } => Some(operation_id),
            _ => None,
        })
        .expect("expected LocalAsrEffect::Start")
}

pub fn spawn_mock_deepseek_asr(responses: Vec<&'static str>) -> (String, thread::JoinHandle<usize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut served = 0usize;
        for text in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut req_buf = Vec::new();
            let mut header_end = None;
            let mut content_length = 0usize;
            let mut chunk = [0u8; 4096];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_buf.extend_from_slice(&chunk[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let end = pos + 4;
                                header_end = Some(end);
                                let headers = String::from_utf8_lossy(&req_buf[..end]);
                                for line in headers.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("content-length") {
                                            content_length = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if header_end.is_some_and(|end| req_buf.len() >= end + content_length) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let body = json!({ "text": text }).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            served += 1;
        }
        served
    });
    (format!("http://{addr}/v1/audio/transcriptions"), handle)
}
