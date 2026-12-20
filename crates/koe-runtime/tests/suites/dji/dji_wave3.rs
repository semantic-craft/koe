#![allow(clippy::unwrap_used)]

use koe_engine::dji::duml::{
    encode_set_mic_led_off, encode_set_noise_cancellation, encode_set_rx_channel_mode,
    encode_set_rx_safety_track, encode_set_tx_auto_record_mode, encode_set_tx_float32,
    encode_set_tx_internal_recording, encode_set_tx_low_battery_auto_record, DjiAutoRecordMode,
    DjiChannelMode, DjiNoiseCancellation,
};
use koe_runtime::KoeRuntime;
use serde_json::{json, Value};
use std::fs;

use super::common::{
    connect_dji_ready, frame_with_type, hex, open_rt, packet_at, send, send_at, status_packet,
    Temp, TxSpec, NOW,
};

fn temp() -> Temp {
    Temp::new("koe-dji-w3")
}

fn connect_ready_tx1(rt: &mut KoeRuntime) -> Value {
    connect_dji_ready(rt);
    let snap = packet_at(
        rt,
        &status_packet(DjiChannelMode::Mono, false, &[TxSpec { slot: 0, ..Default::default() }]),
        NOW,
    );
    let clock_seq = snap["dji"]["pendingOutbound"][0]["seq"].as_u64().unwrap();
    send(rt, json!({"type": "dji_outbound_ack", "upToSeq": clock_seq}));
    rt.poll_timers(250, NOW);
    rt.snapshot(NOW)
}

fn tx_rec_packet(active: bool) -> Vec<u8> {
    status_packet(
        DjiChannelMode::Mono,
        false,
        &[TxSpec { slot: 0, internal_recording: active, ..Default::default() }],
    )
}

#[test]
fn wave3_controls_multi_field_patch_throttle_readback_and_action_validation() {
    // Pure DUML byte encoding/readback parsing covered by koe-engine::dji_duml.
    let tmp = temp();
    let mut rt = open_rt(&tmp.0);
    let initial = connect_ready_tx1(&mut rt);
    assert_eq!(initial["dji"]["rxChannelMode"], "mono");
    assert_eq!(initial["dji"]["rxSafetyTrack"], false);
    assert_eq!(initial["dji"]["micLedOff"], false);
    assert_eq!(initial["dji"]["noiseCancellation"], "off");
    assert_eq!(initial["dji"]["transmitters"][0]["float32Recording"], false);
    assert_eq!(initial["dji"]["transmitters"][0]["autoRecordMode"], "off");
    assert_eq!(initial["dji"]["transmitters"][0]["lowBatteryAutoRecord"], false);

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
    // No optimistic mutation before hardware read-back.
    assert_eq!(combined["dji"]["micLedOff"], false);
    assert_eq!(combined["dji"]["rxChannelMode"], "mono");
    assert_eq!(combined["dji"]["transmitters"][0]["float32Recording"], false);

    // 8 queued frames (NC strong emits 2 frames), exact DUML hex, monotonic seq & 250ms throttle.
    let nc_frames = encode_set_noise_cancellation(4, DjiNoiseCancellation::Strong);
    let expected_hexes = [
        hex(&encode_set_tx_float32(2, 0, true).unwrap()),
        hex(&encode_set_mic_led_off(3, true)),
        hex(&nc_frames[0]),
        hex(&nc_frames[1]),
        hex(&encode_set_tx_auto_record_mode(6, 0, DjiAutoRecordMode::WithRx).unwrap()),
        hex(&encode_set_tx_low_battery_auto_record(7, 0, true).unwrap()),
        hex(&encode_set_rx_channel_mode(8, DjiChannelMode::Stereo)),
        hex(&encode_set_rx_safety_track(9, true)),
    ];
    let mut prev_seq = 0u64;
    for (idx, expected_hex) in expected_hexes.iter().enumerate() {
        let snap = rt.snapshot(NOW);
        assert_eq!(snap["dji"]["pendingOutbound"].as_array().unwrap().len(), 1, "frame {idx}");
        assert_eq!(snap["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(), expected_hex, "frame {idx}");
        let seq = snap["dji"]["pendingOutbound"][0]["seq"].as_u64().unwrap();
        assert!(seq > prev_seq, "outbound seq must be monotonic: {seq} <= {prev_seq}");
        prev_seq = seq;
        send(&mut rt, json!({"type": "dji_outbound_ack", "upToSeq": seq}));
        if idx < 7 {
            rt.poll_timers(249, NOW);
            assert!(rt.snapshot(NOW)["dji"]["pendingOutbound"].as_array().unwrap().is_empty());
            rt.poll_timers(1, NOW);
        } else {
            rt.poll_timers(250, NOW);
        }
    }
    assert!(rt.snapshot(NOW)["dji"]["pendingOutbound"].as_array().unwrap().is_empty());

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
    assert_eq!(readback["dji"]["transmitters"][0]["noiseCancellation"], "strong");
    assert_eq!(readback["dji"]["transmitters"][0]["autoRecordMode"], "with_rx");
    assert_eq!(readback["dji"]["transmitters"][0]["lowBatteryAutoRecord"], true);

    for bad_action in [
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0}),
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "active": true}),
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": true, "volumeId": "v1"}),
        json!({"type": "dji_action", "action": "import_volume"}),
        json!({"type": "dji_action", "action": "import_volume", "volumeId": "v1", "slot": 0}),
        json!({"type": "dji_action", "action": "remember_volume"}),
        json!({"type": "dji_action", "action": "remember_volume", "volumeId": "v1", "confirmToken": "t1"}),
        json!({"type": "dji_action", "action": "clean_verified_volume", "volumeId": "v1"}),
        json!({"type": "dji_action", "action": "clean_verified_volume", "confirmToken": "t1"}),
        json!({"type": "dji_action", "action": "clean_verified_volume", "volumeId": "v1", "confirmToken": "t1", "slot": 0}),
    ] {
        let resp = send(&mut rt, bad_action);
        assert!(resp["error"].is_string(), "invalid action must fail: {resp}");
        assert!(resp["dji"]["pendingOutbound"].as_array().unwrap().is_empty());
    }
}

#[test]
fn wave3_remote_recording_anti_loop_guard_with_wave2_quicknote() {
    let tmp = temp();
    let mut rt = open_rt(&tmp.0);
    connect_ready_tx1(&mut rt);

    // 1. Remote start TX1 internal recording (duml_seq = 2).
    let s = send(
        &mut rt,
        json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": true}),
    );
    assert!(s["error"].is_null());
    assert_eq!(
        s["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap(),
        hex(&encode_set_tx_internal_recording(2, 0, true).unwrap())
    );
    send(&mut rt, json!({"type": "dji_outbound_ack", "upToSeq": s["dji"]["pendingOutbound"][0]["seq"]}));
    rt.poll_timers(250, NOW);

    // 2. Resulting read-back must NOT start QuickNote.
    let s = packet_at(&mut rt, &tx_rec_packet(true), NOW + 1);
    assert_eq!(s["dji"]["transmitters"][0]["internalRecording"], true);
    assert!(s["activeCapture"].is_null(), "remote TX internal recording must NOT trigger QuickNote");

    // 3. Remote stop + read-back stays idle.
    let s = send_at(&mut rt, json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": false}), NOW + 2);
    assert!(s["error"].is_null());
    let s = packet_at(&mut rt, &tx_rec_packet(false), NOW + 2);
    assert_eq!(s["dji"]["transmitters"][0]["internalRecording"], false);
    assert!(s["activeCapture"].is_null());

    // 4. Subsequent PHYSICAL TX1 button press starts QuickNote.
    let s = packet_at(&mut rt, &tx_rec_packet(true), NOW + 3);
    assert_eq!(s["activeCapture"]["mode"], "quick_note");

    // 5. Remote stop suppresses unintended QuickNote auto-stop on read-back.
    rt.poll_timers(250, NOW + 3);
    let s = send_at(&mut rt, json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": false}), NOW + 4);
    assert!(s["error"].is_null());
    assert_eq!(packet_at(&mut rt, &tx_rec_packet(false), NOW + 4)["microphone"]["phase"], "starting");

    send_at(&mut rt, json!({"type": "capture_action", "action": "cancel"}), NOW + 5);
    if let Some(m) = rt.snapshot(NOW + 5)["microphone"].as_object() {
        send_at(
            &mut rt,
            json!({"type": "microphone_stopped", "recordId": m["recordId"], "sessionId": m["sessionId"], "lane": "microphone", "sequence": 0, "epoch": 0}),
            NOW + 5,
        );
    }

    // 6. Failed DUML ACK clears anti-loop guard so physical press works immediately.
    rt.poll_timers(250, NOW + 6);
    assert!(send_at(&mut rt, json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": true}), NOW + 6)["error"].is_null());
    let failed_ack = frame_with_type(0x80, 5, 0x5b, 0x01, &[0x01]);
    assert!(packet_at(&mut rt, &failed_ack, NOW + 6)["dji"]["statusHint"].as_str().unwrap().contains("0x01"));
    assert_eq!(
        packet_at(&mut rt, &tx_rec_packet(true), NOW + 7)["activeCapture"]["mode"],
        "quick_note",
        "after failed remote ACK, physical TX press must trigger QuickNote"
    );
}

#[test]
fn wave3_guards_disconnected_offline_in_case_and_recording_active_channel_switch() {
    let tmp = temp();
    let mut rt = open_rt(&tmp.0);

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
        assert!(send(&mut rt, cmd)["error"].is_string(), "disconnected RX must reject control");
    }

    connect_dji_ready(&mut rt);
    packet_at(
        &mut rt,
        &status_packet(DjiChannelMode::Mono, false, &[TxSpec { slot: 0, charging: true, ..Default::default() }]),
        NOW,
    );
    rt.poll_timers(250, NOW);

    assert!(send(&mut rt, json!({"type": "configure_dji", "txSlot": 1, "txFloat32": true}))["error"].as_str().unwrap().contains("TX2"));
    assert!(send(&mut rt, json!({"type": "dji_action", "action": "set_tx_internal_recording", "slot": 0, "active": true}))["error"].as_str().unwrap().contains("充电仓"));

    packet_at(
        &mut rt,
        &status_packet(DjiChannelMode::Mono, false, &[TxSpec { slot: 0, charging: false, ..Default::default() }]),
        NOW + 1,
    );
    assert_eq!(
        send_at(&mut rt, json!({"type": "start_capture_mode", "mode": "quick_note", "stayOnPage": true}), NOW + 1)["activeCapture"]["mode"],
        "quick_note"
    );
    assert!(send_at(&mut rt, json!({"type": "configure_dji", "rxChannelMode": "stereo"}), NOW + 2)["error"].as_str().unwrap().contains("录音进行中"));
    assert!(send_at(&mut rt, json!({"type": "configure_dji", "rxSafetyTrack": true}), NOW + 2)["error"].as_str().unwrap().contains("录音进行中"));

    let s = send_at(&mut rt, json!({"type": "capture_action", "action": "cancel"}), NOW + 3);
    if let Some(m) = s["microphone"].as_object() {
        send_at(
            &mut rt,
            json!({"type": "microphone_stopped", "recordId": m["recordId"], "sessionId": m["sessionId"], "lane": "microphone", "sequence": 0, "epoch": 0}),
            NOW + 3,
        );
    }
    assert!(send_at(&mut rt, json!({"type": "configure_dji", "rxChannelMode": "stereo"}), NOW + 4)["error"].is_null());
}

#[test]
fn configure_dji_validates_atomically_and_rolls_back_all_side_effects_on_error() {
    let tmp = temp();
    let mut rt = open_rt(&tmp.0);
    connect_ready_tx1(&mut rt);

    for (cmd, expected_fragment) in [
        (json!({"type": "configure_dji"}), "至少需要指定一项"),
        (json!({"type": "configure_dji", "txSlot": 0}), "发射器设置"),
        (json!({"type": "configure_dji", "txSlot": 99}), "无效的 DJI 发射器槽位"),
        (json!({"type": "configure_dji", "autoImport": false, "txSlot": 0}), "发射器设置"),
        (json!({"type": "configure_dji", "autoImport": false, "txSlot": 99}), "无效的 DJI 发射器槽位"),
        (json!({"type": "configure_dji", "micLedOff": true, "txSlot": 99}), "无效的 DJI 发射器槽位"),
        (json!({"type": "configure_dji", "autoImport": false, "txFloat32": true}), "槽位"),
        (json!({"type": "configure_dji", "txAutoRecordMode": "startup"}), "槽位"),
        (json!({"type": "configure_dji", "txLowBatteryAutoRecord": true}), "槽位"),
    ] {
        let resp = send(&mut rt, cmd);
        assert!(resp["error"].as_str().is_some_and(|e| e.contains(expected_fragment)), "{resp}");
        assert_eq!(resp["dji"]["autoImportEnabled"], true);
        assert!(!tmp.0.join("dji-preferences.json").exists());
        assert!(resp["dji"]["pendingOutbound"].as_array().unwrap().is_empty());
    }

    for invalid in [
        json!({
            "type": "configure_dji",
            "autoImport": false,
            "autoStereoOnDualTx": false,
            "primaryTxSlot": 2,
            "micLedOff": true,
            "rxChannelMode": "surround_99",
            "rxSafetyTrack": true
        }),
        json!({"type": "configure_dji", "autoImport": false, "primaryTxSlot": 3, "micLedOff": true}),
    ] {
        let resp = send(&mut rt, invalid);
        assert!(resp["error"].is_string());
        assert_eq!(resp["dji"]["autoImportEnabled"], true);
        assert_eq!(resp["dji"]["autoStereoOnDualTx"], true);
        assert_eq!(resp["dji"]["primaryTxSlot"], 1);
        assert!(!tmp.0.join("dji-preferences.json").exists());
        assert!(resp["dji"]["pendingOutbound"].as_array().unwrap().is_empty());
        assert!(resp["dji"]["statusHint"].is_null());
    }

    for i in 0..63 {
        let ok = send(&mut rt, json!({"type": "configure_dji", "micLedOff": (i % 2) == 0}));
        assert!(ok["error"].is_null(), "seed #{i} failed: {}", ok["error"]);
    }
    assert!(fs::read(tmp.0.join("dji-preferences.json")).is_err());

    let overflow = send(
        &mut rt,
        json!({"type": "configure_dji", "autoImport": false, "micLedOff": true, "noiseCancellation": "strong"}),
    );
    assert!(overflow["error"].as_str().is_some_and(|e| e.contains("队列已满")), "{overflow}");
    assert_eq!(overflow["dji"]["autoImportEnabled"], true);
    assert!(!tmp.0.join("dji-preferences.json").exists());

    let fits = send(&mut rt, json!({"type": "configure_dji", "autoImport": false, "noiseCancellation": "strong"}));
    assert!(fits["error"].is_null(), "{fits}");
    assert_eq!(fits["dji"]["autoImportEnabled"], false);
    assert!(tmp.0.join("dji-preferences.json").is_file());
}
