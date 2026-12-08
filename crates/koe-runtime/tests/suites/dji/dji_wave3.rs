#![allow(clippy::unwrap_used)]

use koe_engine::dji::duml::{
    crc16_duml, crc8_duml, encode_set_mic_led_off, encode_set_noise_cancellation,
    encode_set_rx_channel_mode, encode_set_rx_safety_track, encode_set_tx_auto_record_mode,
    encode_set_tx_float32, encode_set_tx_internal_recording, encode_set_tx_low_battery_auto_record,
    DjiAutoRecordMode, DjiChannelMode, DjiNoiseCancellation,
};
use koe_runtime::{KoeRuntime, RuntimeEnv};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const NOW: u64 = 1_767_225_600;
const TZ_OFFSET: i32 = 8 * 3600;
const RX: [u8; 54] = [
    0x55, 0x36, 4, 0x3d, 0x5a, 2, 0xb4, 0xec, 0, 0x5b, 3, 3, 0x26, 0, 3, 0, 0, 0, 0, 0x20, 0x80,
    0x31, 0x0c, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0x12, 0,
    0, 0, 0xd2, 0x90,
];

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "koe-dji-w3-{}-{}",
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

fn open_rt(root: &Path) -> KoeRuntime {
    KoeRuntime::open_with_env(
        root,
        Box::<koe_runtime::credentials::IsolatedCredentials>::default(),
        RuntimeEnv::deterministic(NOW, 1, Some(TZ_OFFSET)),
    )
    .unwrap()
}

fn send_at(rt: &mut KoeRuntime, msg: Value, now: u64) -> Value {
    serde_json::from_str(&rt.dispatch_json(&msg.to_string(), now)).unwrap()
}

fn send(rt: &mut KoeRuntime, msg: Value) -> Value {
    send_at(rt, msg, NOW)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn frame_with_type(packet_type: u8, seq: u16, set: u8, id: u8, payload: &[u8]) -> Vec<u8> {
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

fn frame(set: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    frame_with_type(0, 1, set, id, payload)
}

#[derive(Default)]
struct TxSpec {
    slot: usize,
    charging: bool,
    internal_recording: bool,
    float32: bool,
    mic_led_off: bool,
    nc: Option<DjiNoiseCancellation>,
    auto_record_mode: Option<DjiAutoRecordMode>,
    low_battery_auto_record: bool,
}

fn status_packet(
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
            | (if nc == DjiNoiseCancellation::Strong {
                0x20
            } else {
                0
            });
        slot[7] = 4
            | (if spec.charging { 2 } else { 0 })
            | (if nc != DjiNoiseCancellation::Off {
                1
            } else {
                0
            });
        slot[9] = (if spec.internal_recording { 0x10 } else { 0 })
            | (if spec.float32 { 0x08 } else { 0 });
        slot[11] = if spec.low_battery_auto_record {
            0x10
        } else {
            0
        };
        slot[31] = match spec.auto_record_mode.unwrap_or(DjiAutoRecordMode::Off) {
            DjiAutoRecordMode::Off => 0x00,
            DjiAutoRecordMode::Startup => 0x10,
            DjiAutoRecordMode::WithRx => 0x20,
        };
        p.extend(slot);
    }
    frame(0x5b, 3, &p)
}

fn packet_at(rt: &mut KoeRuntime, bytes: &[u8], now: u64) -> Value {
    send_at(rt, json!({"type": "dji_usb_packet", "hex": hex(bytes)}), now)
}

fn connect_ready_tx1(rt: &mut KoeRuntime) -> Value {
    send(
        rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true}
            ]
        }),
    );
    send(rt, json!({"type": "dji_usb_connected", "productId": 0x4015}));
    let snap = packet_at(
        rt,
        &status_packet(
            DjiChannelMode::Mono,
            false,
            &[TxSpec {
                slot: 0,
                ..Default::default()
            }],
        ),
        NOW,
    );
    // Acknowledge initial clock-sync outbound write (duml_seq = 1) and advance cooldown.
    let clock_seq = snap["dji"]["pendingOutbound"][0]["seq"].as_u64().unwrap();
    send(rt, json!({"type": "dji_outbound_ack", "upToSeq": clock_seq}));
    rt.poll_timers(250, NOW);
    rt.snapshot(NOW)
}

#[test]
fn wave3_curated_controls_queue_throttle_monotonic_seq_and_readback_truth() {
    let tmp = Temp::new();
    let mut rt = open_rt(&tmp.0);
    let initial = connect_ready_tx1(&mut rt);
    assert_eq!(initial["dji"]["rxChannelMode"], "mono");
    assert_eq!(initial["dji"]["rxSafetyTrack"], false);
    assert_eq!(initial["dji"]["micLedOff"], false);
    assert_eq!(initial["dji"]["noiseCancellation"], "off");
    assert_eq!(initial["dji"]["transmitters"][0]["float32Recording"], false);
    assert_eq!(initial["dji"]["transmitters"][0]["autoRecordMode"], "off");
    assert_eq!(
        initial["dji"]["transmitters"][0]["lowBatteryAutoRecord"],
        false
    );

    // (1) 32-bit Float on TX1 -> duml_seq = 2; no optimistic mutation before read-back.
    let s = send(
        &mut rt,
        json!({"type": "configure_dji", "txSlot": 0, "txFloat32": true}),
    );
    assert!(s["error"].is_null());
    assert_eq!(s["dji"]["transmitters"][0]["float32Recording"], false);
    let out = &s["dji"]["pendingOutbound"][0];
    assert_eq!(
        out["hex"].as_str().unwrap(),
        hex(&encode_set_tx_float32(2, 0, true).unwrap())
    );
    send(&mut rt, json!({"type": "dji_outbound_ack", "upToSeq": out["seq"]}));
    rt.poll_timers(250, NOW);

    // (2) Mic LED off (inverted 0x02) -> duml_seq = 3.
    let s = send(&mut rt, json!({"type": "configure_dji", "micLedOff": true}));
    assert!(s["error"].is_null());
    assert_eq!(s["dji"]["micLedOff"], false);
    let out = &s["dji"]["pendingOutbound"][0];
    assert_eq!(
        out["hex"].as_str().unwrap(),
        hex(&encode_set_mic_led_off(3, true))
    );
    send(&mut rt, json!({"type": "dji_outbound_ack", "upToSeq": out["seq"]}));
    rt.poll_timers(250, NOW);

    // (3) AI Noise Cancellation Strong -> dual command (duml_seq = 4, 5), throttled by 250ms.
    let s = send(
        &mut rt,
        json!({"type": "configure_dji", "noiseCancellation": "strong"}),
    );
    assert!(s["error"].is_null());
    let expected_nc = encode_set_noise_cancellation(4, DjiNoiseCancellation::Strong);
    assert_eq!(s["dji"]["pendingOutbound"].as_array().unwrap().len(), 1);
    assert_eq!(
        s["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(),
        hex(&expected_nc[0])
    );
    let seq1 = s["dji"]["pendingOutbound"][0]["seq"].as_u64().unwrap();
    send(&mut rt, json!({"type": "dji_outbound_ack", "upToSeq": seq1}));
    rt.poll_timers(249, NOW);
    assert!(rt.snapshot(NOW)["dji"]["pendingOutbound"]
        .as_array()
        .unwrap()
        .is_empty());
    rt.poll_timers(1, NOW);
    let s2 = rt.snapshot(NOW);
    assert_eq!(s2["dji"]["pendingOutbound"].as_array().unwrap().len(), 1);
    assert_eq!(
        s2["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(),
        hex(&expected_nc[1])
    );
    send(
        &mut rt,
        json!({"type": "dji_outbound_ack", "upToSeq": s2["dji"]["pendingOutbound"][0]["seq"]}),
    );
    rt.poll_timers(250, NOW);

    // (4) Auto internal recording policy (0x3e) + orthogonal low-battery (0x2b) -> duml_seq = 6, 7.
    let s = send(
        &mut rt,
        json!({"type": "configure_dji", "txSlot": 0, "txAutoRecordMode": "with_rx"}),
    );
    assert_eq!(
        s["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(),
        hex(&encode_set_tx_auto_record_mode(6, 0, DjiAutoRecordMode::WithRx).unwrap())
    );
    send(
        &mut rt,
        json!({"type": "dji_outbound_ack", "upToSeq": s["dji"]["pendingOutbound"][0]["seq"]}),
    );
    rt.poll_timers(250, NOW);

    let s = send(
        &mut rt,
        json!({"type": "configure_dji", "txSlot": 0, "txLowBatteryAutoRecord": true}),
    );
    assert_eq!(
        s["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(),
        hex(&encode_set_tx_low_battery_auto_record(7, 0, true).unwrap())
    );
    send(
        &mut rt,
        json!({"type": "dji_outbound_ack", "upToSeq": s["dji"]["pendingOutbound"][0]["seq"]}),
    );
    rt.poll_timers(250, NOW);

    // (5) RX channel mode stereo (0x08=0x02) + safety track (0x21=0x01) -> duml_seq = 8, 9.
    let s = send(
        &mut rt,
        json!({"type": "configure_dji", "rxChannelMode": "stereo"}),
    );
    assert_eq!(
        s["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(),
        hex(&encode_set_rx_channel_mode(8, DjiChannelMode::Stereo))
    );
    send(
        &mut rt,
        json!({"type": "dji_outbound_ack", "upToSeq": s["dji"]["pendingOutbound"][0]["seq"]}),
    );
    rt.poll_timers(250, NOW);

    let s = send(
        &mut rt,
        json!({"type": "configure_dji", "rxSafetyTrack": true}),
    );
    assert_eq!(
        s["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(),
        hex(&encode_set_rx_safety_track(9, true))
    );
    send(
        &mut rt,
        json!({"type": "dji_outbound_ack", "upToSeq": s["dji"]["pendingOutbound"][0]["seq"]}),
    );
    rt.poll_timers(250, NOW);

    // Real hardware read-back updates snapshot truth cleanly.
    let readback = packet_at(
        &mut rt,
        &status_packet(
            DjiChannelMode::Stereo,
            true,
            &[TxSpec {
                slot: 0,
                float32: true,
                mic_led_off: true,
                nc: Some(DjiNoiseCancellation::Strong),
                auto_record_mode: Some(DjiAutoRecordMode::WithRx),
                low_battery_auto_record: true,
                ..Default::default()
            }],
        ),
        NOW + 1,
    );
    assert_eq!(readback["dji"]["rxChannelMode"], "stereo");
    assert_eq!(readback["dji"]["rxSafetyTrack"], true);
    assert_eq!(readback["dji"]["micLedOff"], true);
    assert_eq!(readback["dji"]["noiseCancellation"], "strong");
    assert_eq!(readback["dji"]["transmitters"][0]["float32Recording"], true);
    assert_eq!(readback["dji"]["transmitters"][0]["micLedOff"], true);
    assert_eq!(
        readback["dji"]["transmitters"][0]["noiseCancellation"],
        "strong"
    );
    assert_eq!(
        readback["dji"]["transmitters"][0]["autoRecordMode"],
        "with_rx"
    );
    assert_eq!(
        readback["dji"]["transmitters"][0]["lowBatteryAutoRecord"],
        true
    );
}

#[test]
fn wave3_remote_recording_anti_loop_guard_with_wave2_quicknote() {
    let tmp = Temp::new();
    let mut rt = open_rt(&tmp.0);
    connect_ready_tx1(&mut rt);

    // 1. Remote start TX1 internal recording (cmd 0x02, value 0x01, duml_seq = 2).
    let s = send(
        &mut rt,
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": true}),
    );
    assert!(s["error"].is_null());
    assert_eq!(
        s["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(),
        hex(&encode_set_tx_internal_recording(2, 0, true).unwrap())
    );
    send(
        &mut rt,
        json!({"type": "dji_outbound_ack", "upToSeq": s["dji"]["pendingOutbound"][0]["seq"]}),
    );
    rt.poll_timers(250, NOW);

    // 2. Resulting TX1 internal_recording false -> true read-back MUST NOT start QuickNote!
    let s = packet_at(
        &mut rt,
        &status_packet(
            DjiChannelMode::Mono,
            false,
            &[TxSpec {
                slot: 0,
                internal_recording: true,
                ..Default::default()
            }],
        ),
        NOW + 1,
    );
    assert_eq!(s["dji"]["transmitters"][0]["internalRecording"], true);
    assert!(
        s["activeCapture"].is_null(),
        "remote TX internal recording must NOT recursively trigger Wave 2 QuickNote"
    );

    // 3. Remote stop TX1 internal recording (cmd 0x02, value 0x00) + read-back -> stays idle.
    let s = send_at(
        &mut rt,
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": false}),
        NOW + 2,
    );
    assert!(s["error"].is_null());
    let s = packet_at(
        &mut rt,
        &status_packet(
            DjiChannelMode::Mono,
            false,
            &[TxSpec {
                slot: 0,
                internal_recording: false,
                ..Default::default()
            }],
        ),
        NOW + 2,
    );
    assert_eq!(s["dji"]["transmitters"][0]["internalRecording"], false);
    assert!(s["activeCapture"].is_null());

    // 4. Subsequent PHYSICAL TX1 button press (no preceding remote command) MUST start QuickNote!
    let s = packet_at(
        &mut rt,
        &status_packet(
            DjiChannelMode::Mono,
            false,
            &[TxSpec {
                slot: 0,
                internal_recording: true,
                ..Default::default()
            }],
        ),
        NOW + 3,
    );
    assert_eq!(s["activeCapture"]["mode"], "quick_note");

    // 5. While QuickNote is active from physical button, a remote stop command suppresses
    //    unintended QuickNote auto-stop when the read-back arrives.
    rt.poll_timers(250, NOW + 3);
    let s = send_at(
        &mut rt,
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": false}),
        NOW + 4,
    );
    assert!(s["error"].is_null());
    let s = packet_at(
        &mut rt,
        &status_packet(
            DjiChannelMode::Mono,
            false,
            &[TxSpec {
                slot: 0,
                internal_recording: false,
                ..Default::default()
            }],
        ),
        NOW + 4,
    );
    assert_eq!(
        s["microphone"]["phase"], "starting",
        "remote stop should not unexpectedly kill an active capture session"
    );

    // End the QuickNote cleanly.
    send_at(
        &mut rt,
        json!({"type": "capture_action", "action": "cancel"}),
        NOW + 5,
    );
    if let Some(m) = rt.snapshot(NOW + 5)["microphone"].as_object() {
        send_at(
            &mut rt,
            json!({
                "type": "microphone_stopped",
                "recordId": m["recordId"],
                "sessionId": m["sessionId"],
                "lane": "microphone",
                "sequence": 0,
                "epoch": 0
            }),
            NOW + 5,
        );
    }

    // 6. If a remote start receives a failed DUML ACK (status != 0), the anti-loop guard clears
    //    so a subsequent physical button press still works immediately.
    rt.poll_timers(250, NOW + 6);
    let s = send_at(
        &mut rt,
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": true}),
        NOW + 6,
    );
    assert!(s["error"].is_null());
    let failed_ack = frame_with_type(0x80, 5, 0x5b, 0x01, &[0x01]);
    let s = packet_at(&mut rt, &failed_ack, NOW + 6);
    assert!(s["dji"]["statusHint"]
        .as_str()
        .unwrap()
        .contains("0x01"));
    let s = packet_at(
        &mut rt,
        &status_packet(
            DjiChannelMode::Mono,
            false,
            &[TxSpec {
                slot: 0,
                internal_recording: true,
                ..Default::default()
            }],
        ),
        NOW + 7,
    );
    assert_eq!(
        s["activeCapture"]["mode"], "quick_note",
        "after failed remote ACK, physical TX press must trigger QuickNote"
    );
}

#[test]
fn wave3_guards_disconnected_offline_in_case_and_recording_active_channel_switch() {
    let tmp = Temp::new();
    let mut rt = open_rt(&tmp.0);

    // Disconnected RX rejects all controls.
    for cmd in [
        json!({"type": "configure_dji", "txSlot": 0, "txFloat32": true}),
        json!({"type": "configure_dji", "micLedOff": true}),
        json!({"type": "configure_dji", "noiseCancellation": "basic"}),
        json!({"type": "configure_dji", "txSlot": 0, "txAutoRecordMode": "startup"}),
        json!({"type": "configure_dji", "txSlot": 0, "txLowBatteryAutoRecord": true}),
        json!({"type": "configure_dji", "rxChannelMode": "stereo"}),
        json!({"type": "configure_dji", "rxSafetyTrack": true}),
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": true}),
    ] {
        let s = send(&mut rt, cmd);
        assert!(s["error"].is_string(), "disconnected RX must reject control");
    }

    // Connected RX with TX1 in-case (charging) and TX2 offline.
    send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [{"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true}]
        }),
    );
    send(&mut rt, json!({"type": "dji_usb_connected", "productId": 0x4015}));
    packet_at(
        &mut rt,
        &status_packet(
            DjiChannelMode::Mono,
            false,
            &[TxSpec {
                slot: 0,
                charging: true,
                ..Default::default()
            }],
        ),
        NOW,
    );
    rt.poll_timers(250, NOW);

    // Offline TX2 rejected.
    let s = send(
        &mut rt,
        json!({"type": "configure_dji", "txSlot": 1, "txFloat32": true}),
    );
    assert!(s["error"].as_str().unwrap().contains("TX2"));

    // Charging (in-case) TX1 rejected for starting remote internal recording.
    let s = send(
        &mut rt,
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": true}),
    );
    assert!(s["error"].as_str().unwrap().contains("充电仓"));

    // Take TX1 out of case, start desktop recording -> channel mode switch MUST be blocked.
    packet_at(
        &mut rt,
        &status_packet(
            DjiChannelMode::Mono,
            false,
            &[TxSpec {
                slot: 0,
                charging: false,
                ..Default::default()
            }],
        ),
        NOW + 1,
    );
    let s = send_at(
        &mut rt,
        json!({"type": "start_capture_mode", "mode": "quick_note", "stayOnPage": true}),
        NOW + 1,
    );
    assert_eq!(s["activeCapture"]["mode"], "quick_note");

    let blocked = send_at(
        &mut rt,
        json!({"type": "configure_dji", "rxChannelMode": "stereo"}),
        NOW + 2,
    );
    assert!(blocked["error"].as_str().unwrap().contains("录音进行中"));

    let blocked_safety = send_at(
        &mut rt,
        json!({"type": "configure_dji", "rxSafetyTrack": true}),
        NOW + 2,
    );
    assert!(blocked_safety["error"]
        .as_str()
        .unwrap()
        .contains("录音进行中"));

    // Cancel desktop capture -> channel mode switch succeeds again.
    let s = send_at(
        &mut rt,
        json!({"type": "capture_action", "action": "cancel"}),
        NOW + 3,
    );
    if let Some(m) = s["microphone"].as_object() {
        send_at(
            &mut rt,
            json!({
                "type": "microphone_stopped",
                "recordId": m["recordId"],
                "sessionId": m["sessionId"],
                "lane": "microphone",
                "sequence": 0,
                "epoch": 0
            }),
            NOW + 3,
        );
    }
    let allowed = send_at(
        &mut rt,
        json!({"type": "configure_dji", "rxChannelMode": "stereo"}),
        NOW + 4,
    );
    assert!(allowed["error"].is_null());
}

#[test]
fn configure_dji_validates_atomically_and_rolls_back_all_side_effects_on_error() {
    let tmp = Temp::new();
    let mut rt = open_rt(&tmp.0);
    connect_ready_tx1(&mut rt);

    // Empty ConfigureDji or bare txSlot without any per-TX field must reject cleanly.
    for empty_cmd in [
        json!({"type": "configure_dji"}),
        json!({"type": "configure_dji", "txSlot": 0}),
    ] {
        let resp = send(&mut rt, empty_cmd);
        assert!(
            resp["error"]
                .as_str()
                .is_some_and(|e| e.contains("至少需要指定一项")),
            "{resp}"
        );
        assert!(!tmp.0.join("dji-preferences.json").exists());
        assert!(resp["dji"]["pendingOutbound"].as_array().unwrap().is_empty());
    }

    // Per-TX setting without txSlot must reject cleanly with no side effects.
    for missing_slot in [
        json!({"type": "configure_dji", "autoImport": false, "txFloat32": true}),
        json!({"type": "configure_dji", "txAutoRecordMode": "startup"}),
        json!({"type": "configure_dji", "txLowBatteryAutoRecord": true}),
    ] {
        let resp = send(&mut rt, missing_slot);
        assert!(
            resp["error"]
                .as_str()
                .is_some_and(|e| e.contains("槽位")),
            "{resp}"
        );
        assert_eq!(resp["dji"]["autoImportEnabled"], true);
        assert!(!tmp.0.join("dji-preferences.json").exists());
        assert!(resp["dji"]["pendingOutbound"].as_array().unwrap().is_empty());
    }

    // Multi-field patch with ONE invalid field must NOT write preferences or queue ANY DUML frame.
    let invalid_channel = send(
        &mut rt,
        json!({
            "type": "configure_dji",
            "autoImport": false,
            "autoStereoOnDualTx": false,
            "primaryTxSlot": 2,
            "micLedOff": true,
            "rxChannelMode": "surround_99",
            "rxSafetyTrack": true
        }),
    );
    assert!(invalid_channel["error"].is_string());
    assert_eq!(invalid_channel["dji"]["autoImportEnabled"], true);
    assert_eq!(invalid_channel["dji"]["autoStereoOnDualTx"], true);
    assert_eq!(invalid_channel["dji"]["primaryTxSlot"], 1);
    assert!(!tmp.0.join("dji-preferences.json").exists());
    assert!(invalid_channel["dji"]["pendingOutbound"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(invalid_channel["dji"]["statusHint"].is_null());

    // Multi-field patch with invalid primaryTxSlot must NOT queue valid DUML frames.
    let invalid_primary = send(
        &mut rt,
        json!({
            "type": "configure_dji",
            "autoImport": false,
            "primaryTxSlot": 3,
            "micLedOff": true
        }),
    );
    assert!(invalid_primary["error"].is_string());
    assert_eq!(invalid_primary["dji"]["autoImportEnabled"], true);
    assert_eq!(invalid_primary["dji"]["primaryTxSlot"], 1);
    assert!(!tmp.0.join("dji-preferences.json").exists());
    assert!(invalid_primary["dji"]["pendingOutbound"]
        .as_array()
        .unwrap()
        .is_empty());

    // Fill DUML outbound queue to 62/64 (first frame moves to pendingOutbound with 250ms cooldown,
    // next 62 stay queued inside DjiSession.outbound).
    for i in 0..63 {
        let ok = send(
            &mut rt,
            json!({"type": "configure_dji", "micLedOff": (i % 2) == 0}),
        );
        assert!(ok["error"].is_null(), "seed #{i} failed: {}", ok["error"]);
    }
    let prefs_before = fs::read(tmp.0.join("dji-preferences.json")).ok();
    assert!(prefs_before.is_none());

    // Patch requiring 3 DUML frames (1 micLedOff + 2 noiseCancellation=strong) must fail atomically
    // without touching dji-preferences.json or queuing partial frames (62 + 3 = 65 > 64).
    let overflow = send(
        &mut rt,
        json!({
            "type": "configure_dji",
            "autoImport": false,
            "micLedOff": true,
            "noiseCancellation": "strong"
        }),
    );
    assert!(
        overflow["error"]
            .as_str()
            .is_some_and(|e| e.contains("队列已满")),
        "{overflow}"
    );
    assert_eq!(overflow["dji"]["autoImportEnabled"], true);
    assert!(!tmp.0.join("dji-preferences.json").exists());

    // A patch requiring exactly 2 remaining slots (62 + 2 = 64) succeeds atomically!
    let fits = send(
        &mut rt,
        json!({
            "type": "configure_dji",
            "autoImport": false,
            "noiseCancellation": "strong"
        }),
    );
    assert!(fits["error"].is_null(), "{fits}");
    assert_eq!(fits["dji"]["autoImportEnabled"], false);
    assert!(tmp.0.join("dji-preferences.json").is_file());
}

#[test]
fn configure_dji_multi_field_patch_and_dji_action_validation() {
    let tmp = Temp::new();
    let mut rt = open_rt(&tmp.0);
    connect_ready_tx1(&mut rt);

    // Combined preference + hardware multi-field patch applies once and queues deterministic DUML order.
    let combined = send(
        &mut rt,
        json!({
            "type": "configure_dji",
            "autoStereoOnDualTx": false,
            "autoImport": false,
            "txQuickNoteSync": false,
            "primaryTxSlot": 2,
            "txSlot": 0,
            "txFloat32": true,
            "micLedOff": true,
            "noiseCancellation": "strong",
            "txAutoRecordMode": "with_rx",
            "txLowBatteryAutoRecord": true,
            "rxChannelMode": "stereo",
            "rxSafetyTrack": true
        }),
    );
    assert!(combined["error"].is_null(), "{combined}");
    assert_eq!(combined["dji"]["autoStereoOnDualTx"], false);
    assert_eq!(combined["dji"]["autoImportEnabled"], false);
    assert_eq!(combined["dji"]["txQuickNoteSyncEnabled"], false);
    assert_eq!(combined["dji"]["primaryTxSlot"], 2);

    // Expect 8 DUML frames in deterministic order with monotonic duml_seq 2..=9:
    // tx_float32(2), mic_led_off(3), nc(4,5), auto_record(6), low_battery(7), rx_channel(8), rx_safety(9).
    let expected_hexes = [
        hex(&encode_set_tx_float32(2, 0, true).unwrap()),
        hex(&encode_set_mic_led_off(3, true)),
        hex(&encode_set_noise_cancellation(4, DjiNoiseCancellation::Strong)[0]),
        hex(&encode_set_noise_cancellation(4, DjiNoiseCancellation::Strong)[1]),
        hex(&encode_set_tx_auto_record_mode(6, 0, DjiAutoRecordMode::WithRx).unwrap()),
        hex(&encode_set_tx_low_battery_auto_record(7, 0, true).unwrap()),
        hex(&encode_set_rx_channel_mode(8, DjiChannelMode::Stereo)),
        hex(&encode_set_rx_safety_track(9, true)),
    ];
    let mut drained = Vec::new();
    for expected in expected_hexes {
        let snap = rt.snapshot(NOW);
        let out = &snap["dji"]["pendingOutbound"][0];
        assert_eq!(out["hex"].as_str().unwrap(), expected);
        drained.push(out["seq"].as_u64().unwrap());
        send(&mut rt, json!({"type": "dji_outbound_ack", "upToSeq": out["seq"]}));
        rt.poll_timers(250, NOW);
    }
    assert_eq!(drained.len(), 8);
    assert!(rt.snapshot(NOW)["dji"]["pendingOutbound"]
        .as_array()
        .unwrap()
        .is_empty());

    // DjiAction missing required fields must fail cleanly without mutating state.
    for bad_action in [
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0}),
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "active": true}),
        json!({"type": "dji_action", "action": "import_volume"}),
        json!({"type": "dji_action", "action": "remember_volume"}),
        json!({"type": "dji_action", "action": "clean_verified_volume", "volumeId": "v1"}),
        json!({"type": "dji_action", "action": "clean_verified_volume", "confirmToken": "t1"}),
    ] {
        let resp = send(&mut rt, bad_action);
        assert!(resp["error"].is_string(), "missing field must fail: {resp}");
        assert!(resp["dji"]["pendingOutbound"].as_array().unwrap().is_empty());
    }
}
