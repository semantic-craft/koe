#![allow(clippy::unwrap_used)]

use koe_engine::dji::{duml::*, import::*};
use std::collections::BTreeSet;

const RX: [u8; 54] = [
    0x55, 0x36, 4, 0x3d, 0x5a, 2, 0xb4, 0xec, 0, 0x5b, 3, 3, 0x26, 0, 3, 0, 0, 0, 0, 0x20, 0x80,
    0x31, 0x0c, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0x12, 0,
    0, 0, 0xd2, 0x90,
];
const KEEP: [u8; 14] = [
    0x55, 0x0e, 4, 0x66, 0x5a, 2, 0xd0, 0xec, 0, 0x5b, 4, 0x0c, 0x39, 0x60,
];

fn frame(set: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    let len = (payload.len() + 13) as u16;
    let mut bytes = vec![
        0x55,
        len as u8,
        ((len >> 8) as u8) | 4,
        0,
        0x5a,
        2,
        1,
        0,
        0,
        set,
        id,
    ];
    bytes[3] = crc8_duml(&bytes[..3]);
    bytes.extend(payload);
    bytes.extend(crc16_duml(&bytes).to_le_bytes());
    bytes
}

fn decode(bytes: &[u8]) -> DumlFrame {
    let mut framer = DumlFramer::default();
    let mut frames = framer.push(bytes);
    assert_eq!(frames.len(), 1);
    frames.remove(0)
}

fn status(slots: &[(u8, bool, bool)]) -> DumlFrame {
    let mut payload = RX[11..52].to_vec();
    for &(mask, charging, rec) in slots {
        let mut slot = [0; 32];
        slot[0] = 2;
        slot[1] = mask;
        slot[7] = 4 | if charging { 2 } else { 0 };
        slot[9] = 0x28 | if rec { 0x10 } else { 0 };
        slot[13] = (-6i8) as u8;
        slot[14..16].copy_from_slice(&1234u16.to_le_bytes());
        slot[16..18].copy_from_slice(&456u16.to_le_bytes());
        payload.extend(slot);
    }
    decode(&frame(0x5b, 3, &payload))
}

#[test]
fn helios_golden_frames() {
    assert_eq!(crc8_duml(&RX[..3]), 0x3d);
    assert_eq!(crc16_duml(&RX[..52]), 0x90d2);
    assert_eq!(crc8_duml(&KEEP[..3]), 0x66);
    assert_eq!(crc16_duml(&KEEP[..12]), 0x6039);
    let mut session = DjiSession::default();
    session.set_connected(true);
    assert!(session.ingest(&decode(&RX)).projection_changed());
    let rx = session.rx().unwrap();
    assert_eq!(rx.battery_level(), 1);
    assert!(rx.charging() && rx.auto_off() && rx.camera_power());
    assert_eq!(rx.gain_db(), 12);
    assert!(rx.clipping_control() && rx.plug_free_external_speaker());
    assert!(!rx.stereo() && !rx.quadraphonic() && !rx.safety_track());
    assert_eq!(session.tx_count(), 0);
    assert!(!session.is_audio_ready());
    assert!(!session.ingest(&decode(&KEEP)).projection_changed());
}

#[test]
fn framing_split_coalesced_corrupt_and_bounded() {
    let mut framer = DumlFramer::default();
    for b in &RX[..53] {
        assert!(framer.push(&[*b]).is_empty());
    }
    assert_eq!(framer.push(&RX[53..])[0].raw(), RX);
    let mut bad_header = RX;
    bad_header[3] ^= 1;
    let mut bad_body = RX;
    bad_body[22] ^= 1;
    let mut data = vec![0xaa; 12_000];
    data.extend(bad_header);
    data.extend(bad_body);
    data.extend(KEEP);
    data.extend(RX);
    data.extend(KEEP);
    let frames = framer.push(&data);
    assert_eq!(
        frames.iter().map(DumlFrame::raw).collect::<Vec<_>>(),
        [&KEEP[..], &RX[..], &KEEP[..]]
    );
    assert_eq!(frames[0].src(), 0x5a);
    assert_eq!(frames[0].dst(), 2);
    assert_eq!(frames[0].seq(), 0xecd0);
    assert_eq!(frames[0].packet_type(), 0);
    assert_eq!(frames[0].cmd_set(), 0x5b);
    assert_eq!(frames[0].cmd_id(), 4);
    assert_eq!(frames[0].payload(), [0x0c]);
}

fn identity(with_tx: bool) -> Vec<u8> {
    let mut payload = vec![0; 45];
    payload[3] = 1;
    payload[9..13].copy_from_slice(&[12, 2, 3, 0]);
    payload[13..27].copy_from_slice(b"SN_TEST_123456");
    payload[33..39].copy_from_slice(b"ABCDEF");
    payload[44] = 15;
    payload.extend(b"DJI Mic Mini 2S");
    if with_tx {
        for mask in [1, 2, 4, 8] {
            let mut slot = [0; 42];
            slot[0] = 1;
            slot[1] = mask;
            slot[6..10].copy_from_slice(&[1, 2, 3, 4]);
            slot[10..24].copy_from_slice(b"TX_TEST_123456");
            slot[30..36].copy_from_slice(b"FEDCBA");
            slot[41] = 2;
            payload.extend(slot);
            payload.extend(b"TX");
        }
    }
    frame(0x5b, 3, &payload)
}

#[test]
fn privacy_identity_and_broadcast_fail_closed() {
    for with_tx in [false, true] {
        let raw = identity(with_tx);
        if !with_tx {
            assert_eq!(raw.len(), 73);
        }
        let redacted = redact_frame(&raw).unwrap();
        let safe = redacted.bytes().unwrap();
        let frame = decode(safe);
        assert_eq!(&frame.payload()[13..27], b"XXXXXXXXXXXXXX");
        assert_eq!(&frame.payload()[33..39], b"XXXXXX");
        if with_tx {
            for slot in frame.payload()[60..].as_chunks::<44>().0 {
                assert_eq!(&slot[10..24], b"XXXXXXXXXXXXXX");
                assert_eq!(&slot[30..36], b"XXXXXX");
            }
        }
        let mut session = DjiSession::default();
        session.set_connected(true);
        assert!(session.ingest(&decode(&raw)).projection_changed());
        let rx = session.rx_identity().unwrap();
        assert_eq!(rx.firmware_version(), "00.03.02.12");
        assert_eq!(rx.device_name(), "DJI Mic Mini 2S");
        if with_tx {
            for i in 0..4 {
                let tx = session.tx_identity(i).unwrap();
                assert_eq!(tx.firmware_version(), "04.03.02.01");
                assert_eq!(tx.device_name(), "TX");
            }
        }
        for secret in ["SN_TEST_123456", "ABCDEF", "TX_TEST_123456", "FEDCBA"] {
            assert!(!safe
                .windows(secret.len())
                .any(|part| part == secret.as_bytes()));
            assert!(!format!("{redacted:?} {session:?} {:?}", decode(&raw)).contains(secret));
        }
    }
    let broadcast = frame(0, 0x32, b"SN_TEST_123456AB");
    assert_eq!(broadcast.len(), 29);
    let summary = redact_frame(&broadcast).unwrap();
    assert!(summary.bytes().is_none());
    assert_eq!(
        (summary.cmd_set(), summary.cmd_id(), summary.len()),
        (0, 0x32, 29)
    );
    assert!(!format!("{summary:?}").contains("SN_TEST"));
    let malformed = frame(0x5b, 3, &[0, 0, 0, 1, b'S', b'N']);
    assert!(redact_frame(&malformed).unwrap().bytes().is_none());
    let mut bad = broadcast;
    bad[3] ^= 1;
    assert!(redact_frame(&bad).is_none());
}

#[test]
fn recording_guard_debounces_and_rec_edges() {
    let mut session = DjiSession::default();
    session.set_connected(true);
    assert!(!session.is_audio_ready());
    let first = session.ingest(&status(&[(1, false, false), (8, true, true)]));
    assert!(first.events().is_empty());
    assert_eq!(session.tx_count(), 2);
    assert!(session.is_audio_ready());
    let tx = session.tx(0).unwrap();
    assert_eq!(tx.battery_level(), 1);
    assert!(!tx.charging() && !tx.internal_recording() && tx.float32_recording() && tx.low_cut());
    assert_eq!(tx.transmitter_gain_db(), -6);
    assert_eq!(tx.recording_time_total_tenths(), 1234);
    assert_eq!(tx.recording_time_remaining_tenths(), 456);
    assert_eq!(
        session.ingest(&status(&[(1, false, true)])).events(),
        [DjiEvent::TxInternalRecordingChanged {
            slot: 0,
            active: true
        }]
    );
    assert!(session.tx(3).is_none());
    assert_eq!(
        session.ingest(&status(&[(1, true, false)])).events(),
        [DjiEvent::TxInternalRecordingChanged {
            slot: 0,
            active: false
        }]
    );
    assert!(!session.is_audio_ready());
    session.set_recording_active(true);
    assert!(session.poll_elapsed_ms(2_999).is_empty());
    session.ingest(&status(&[(2, false, false)]));
    assert!(session.poll_elapsed_ms(1).is_empty());
    session.ingest(&status(&[(2, true, false)]));
    assert!(session.poll_elapsed_ms(2_999).is_empty());
    assert_eq!(
        session.poll_elapsed_ms(1),
        [DjiEvent::AllTransmittersUnavailable]
    );
    assert!(session.poll_elapsed_ms(8_000).is_empty());
    session.ingest(&status(&[(4, false, false)]));
    assert!(session.is_audio_ready());
    let level = decode(&frame(0x5b, 3, &[0, 0, 0, 5, 4, 0, 0, 0, 0, 77]));
    assert!(!session.ingest(&level).projection_changed());
    assert_eq!(session.tx_level(2), Some(77));
    assert!(!session
        .ingest(&status(&[(4, false, false)]))
        .projection_changed());
    session.ingest(&status(&[]));
    assert!(!session.is_audio_ready());
    assert_eq!(
        session.poll_elapsed_ms(3000),
        [DjiEvent::AllTransmittersUnavailable]
    );
}

#[test]
fn command_encodings_throttle_and_disconnect() {
    assert!(DjiClockTime::new(2026, 2, 29, 0, 0, 0).is_none());
    let clock = DjiClockTime::new(2026, 12, 4, 7, 5, 0).unwrap();
    let time = encode_set_time(0xabcd, clock);
    assert_eq!(&time[..3], [0x55, 0x1d, 4]);
    assert_eq!(
        &time[4..27],
        &[2, 0x5a, 0xcd, 0xab, 0x40, 0x5b, 1, 2, 0, 0, 0, 0, 0x33, 0, 8, 9, 26, 12, 4, 7, 5, 0, 0]
    );
    assert_eq!(decode(&time).raw(), time);
    let param = encode_set_param(7, DjiNodeAddr::Tx4, 0x39, 0xf4);
    assert_eq!(
        &param[4..20],
        &[2, 0x5a, 7, 0, 0x40, 0x5b, 1, 2, 8, 0, 0, 0, 0x39, 0, 1, 0xf4]
    );
    assert_eq!(decode(&param).raw(), param);
    let mut session = DjiSession::default();
    session.set_connected(true);
    assert!(session.queue_command(&time));
    assert!(session.queue_command(&param));
    assert!(session.queue_command(&time));
    assert_eq!(session.drain_ready_outbound(0).as_deref(), Some(&time[..]));
    assert!(session.drain_ready_outbound(249).is_none());
    assert_eq!(session.drain_ready_outbound(1).as_deref(), Some(&param[..]));
    assert!(session.drain_ready_outbound(249).is_none());
    assert_eq!(session.drain_ready_outbound(1).as_deref(), Some(&time[..]));
    assert!(session.queue_command(&param));
    session.ingest(&status(&[(1, false, true)]));
    session.set_connected(false);
    assert!(!session.is_audio_ready());
    assert_eq!(session.tx_count(), 0);
    assert!(session.drain_ready_outbound(1000).is_none());
    session.set_connected(true);
    assert!(session.drain_ready_outbound(1000).is_none());
}

#[test]
fn volume_matching_and_calendar_fallback() {
    let remembered = vec!["remembered".to_owned()];
    let volume = |id, label, removable, paths: &[&str]| {
        VolumeCandidate::new(
            id,
            label,
            removable,
            paths.iter().map(|s| (*s).to_owned()).collect(),
        )
    };
    assert_eq!(
        classify_volume(&volume("remembered", "DJI", false, &[]), &remembered),
        VolumeMatch::Ignored
    );
    assert_eq!(
        classify_volume(&volume("remembered", "USB", true, &[]), &remembered),
        VolumeMatch::RememberedUuid
    );
    assert_eq!(
        classify_volume(&volume("other", "dJi MIC", true, &[]), &remembered),
        VolumeMatch::HeuristicMatched
    );
    assert_eq!(
        classify_volume(
            &volume("other", "USB", true, &["DCIM/DJI_01_20261204_070500.WAV"]),
            &remembered
        ),
        VolumeMatch::HeuristicMatched
    );
    assert_eq!(
        classify_volume(
            &volume(
                "other",
                "USB",
                true,
                &["music.wav", "DJI_20260230_070500.wav"]
            ),
            &remembered
        ),
        VolumeMatch::Ignored
    );
    let expected = parse_dji_filename_timestamp("DJI_01_20261204_070500").unwrap();
    assert_eq!(expected.components(), (2026, 12, 4, 7, 5, 0));
    for stem in [
        "DJI_20261204070500_0001",
        "20261204_070500",
        "2026-12-04_07-05-00",
    ] {
        assert_eq!(parse_dji_filename_timestamp(stem), Some(expected));
    }
    for stem in [
        "20191204_070500",
        "20260229_070500",
        "20261204_240000",
        "20261204_076000",
        "20261204_070560",
        "2026-2-04_07-05-00",
        "not20261204_070500",
    ] {
        assert_eq!(parse_dji_filename_timestamp(stem), None, "{stem}");
    }
    assert!(parse_dji_filename_timestamp("20240229_070500").is_some());
}

#[test]
fn import_plan_is_sorted_and_hash_idempotent() {
    let late = parse_dji_filename_timestamp("20261204_080000");
    let early = parse_dji_filename_timestamp("20261204_070500");
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let c = "c".repeat(64);
    let d = "d".repeat(64);
    let files = [
        DjiVolumeFile::new("z.wav", &a, late),
        DjiVolumeFile::new("e.wav", &a, early),
        DjiVolumeFile::new("b.wav", &b, None),
        DjiVolumeFile::new("a.wav", &c, None),
        DjiVolumeFile::new("known.wav", &d, early),
    ];
    let known = BTreeSet::from([d]);
    let plan = plan_volume_import(&files, &known);
    assert_eq!(plan.already_imported_count(), 2);
    assert_eq!(
        plan.to_import()
            .iter()
            .map(DjiVolumeFile::relative_path)
            .collect::<Vec<_>>(),
        ["e.wav", "a.wav", "b.wav"]
    );
    let all = files.iter().map(|f| f.sha256().to_owned()).collect();
    assert!(plan_volume_import(&files, &all).to_import().is_empty());
}

#[test]
fn truncated_status_preserves_the_last_complete_transmitter_snapshot() {
    let mut session = DjiSession::default();
    session.set_connected(true);
    let complete = status(&[(1, false, false)]);
    session.ingest(&complete);
    session.set_recording_active(true);
    assert!(session.is_audio_ready());

    let shortened = &complete.payload()[..complete.payload().len() - 1];
    let malformed = decode(&frame(0x5b, 3, shortened));
    let update = session.ingest(&malformed);

    assert!(!update.projection_changed());
    assert!(session.is_audio_ready());
    assert_eq!(session.tx_count(), 1);
    assert!(!session
        .poll_elapsed_ms(3_000)
        .contains(&DjiEvent::AllTransmittersUnavailable));
}

#[test]
fn invalid_status_slots_preserve_the_last_ready_snapshot() {
    let mut session = DjiSession::default();
    session.set_connected(true);
    let complete = status(&[(1, false, false)]);
    session.ingest(&complete);
    session.set_recording_active(true);
    assert!(session.is_audio_ready());

    let mut bad_tag = complete.payload().to_vec();
    bad_tag[41] = 0x7f;
    for invalid in [
        status(&[(0x03, false, false)]),
        decode(&frame(0x5b, 3, &bad_tag)),
        status(&[(1, false, false), (1, true, true)]),
    ] {
        let update = session.ingest(&invalid);
        assert!(
            session.is_audio_ready(),
            "an invalid slot cleared or changed the last TX"
        );
        assert!(!update.projection_changed());
        assert!(update.events().is_empty());
        assert!(!session
            .poll_elapsed_ms(3_000)
            .contains(&DjiEvent::AllTransmittersUnavailable));
    }
}

#[test]
fn generic_timestamp_is_not_evidence_of_a_dji_case() {
    let generic = vec!["20261203_120000.wav".to_owned()];
    let other = VolumeCandidate::new("other", "OTHER_RECORDER", true, generic.clone());
    assert_eq!(classify_volume(&other, &[]), VolumeMatch::Ignored);
    assert!(parse_dji_filename_timestamp("20261203_120000").is_some());

    let labelled = VolumeCandidate::new("labelled", "DJI MIC MINI 2S", true, generic);
    assert_eq!(
        classify_volume(&labelled, &[]),
        VolumeMatch::HeuristicMatched
    );
    let named = VolumeCandidate::new(
        "named",
        "USB",
        true,
        vec!["a/dji_01_20261203_120000.WAV".into()],
    );
    assert_eq!(classify_volume(&named, &[]), VolumeMatch::HeuristicMatched);
}

#[test]
fn real_dji_mic_mini_2s_tx2_online_frame_and_no_name_case_volumes() {
    // Redacted real-hardware 86-byte RX+TX2 status frame captured on Helios (0x2CA3:0x4015, IF4 Alt1).
    let tx2_online: [u8; 86] = [
        0x55, 0x56, 0x04, 0x67, 0x5a, 0x02, 0xd0, 0xb3, 0x00, 0x5b, 0x03, 0x03, 0x46, 0x00, 0x03,
        0x00, 0x00, 0x00, 0x00, 0x20, 0x80, 0x31, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x02,
        0x00, 0x00, 0x00, 0x12, 0x00, 0x00, 0x00, 0x02, 0x02, 0x00, 0x00, 0x00, 0x1a, 0x90, 0x24,
        0x00, 0x01, 0x00, 0x78, 0x00, 0x00, 0x27, 0x01, 0x25, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6d, 0xe1,
    ];
    let frame = decode(&tx2_online);
    let mut session = DjiSession::default();
    session.set_connected(true);
    let update = session.ingest(&frame);
    assert!(update.projection_changed());
    assert!(session.is_audio_ready());
    assert_eq!(session.tx_count(), 1);
    assert!(session.tx(0).is_none());
    let tx2 = session.tx(1).unwrap();
    assert_eq!(tx2.battery_level(), 1);
    assert!(!tx2.charging());
    assert!(!tx2.internal_recording());
    assert_eq!(tx2.recording_time_total_tenths(), 295);
    assert_eq!(tx2.recording_time_remaining_tenths(), 293);
    assert!(!tx2.mic_led_off());
    assert_eq!(tx2.noise_cancellation(), DjiNoiseCancellation::Off);
    assert_eq!(tx2.auto_record_mode(), DjiAutoRecordMode::Off);
    assert!(tx2.low_battery_auto_record());

    // Real DJI Mic Mini 2S charging-case FAT32 volumes mount as "NO NAME" with TX_MIC.../TXnn_MICnnn_..._orig.wav.
    let tx1_vol = VolumeCandidate::new(
        "3C35181C-7160-3858-9662-BFE39C09932A",
        "NO NAME",
        true,
        vec!["TX_MIC001_20261204_013447/TX01_MIC001_20261204_013447_orig.wav".into()],
    );
    let tx2_vol = VolumeCandidate::new(
        "E05A1B7C-C0E6-35B1-AAB8-5CBAA3ACA191",
        "NO NAME",
        true,
        vec!["TX_MIC001_20261206_220408/TX02_MIC002_20261206_222206_edit.WAV".into()],
    );
    assert_eq!(
        classify_volume(&tx1_vol, &[]),
        VolumeMatch::HeuristicMatched
    );
    assert_eq!(
        classify_volume(&tx2_vol, &[]),
        VolumeMatch::HeuristicMatched
    );

    assert_eq!(
        parse_dji_filename_timestamp("TX01_MIC001_20261204_013447_orig")
            .unwrap()
            .components(),
        (2026, 12, 4, 1, 34, 47)
    );
    assert_eq!(
        parse_dji_filename_timestamp("TX02_MIC002_20261206_222206_edit")
            .unwrap()
            .components(),
        (2026, 12, 6, 22, 22, 6)
    );
    assert_eq!(
        parse_dji_filename_timestamp("TX01_MIC001_20261204_013447")
            .unwrap()
            .components(),
        (2026, 12, 4, 1, 34, 47)
    );
    for invalid in [
        "TX01_MIC001_20260230_013447_orig",
        "TX1_MIC001_20261204_013447_orig",
        "TX01_MIC01_20261204_013447_orig",
        "TX01_MIC001_20261204_013447_other",
        "中1_MIC001_20261204_013447_orig",
        "TX01_中001_20261204_013447_orig",
    ] {
        assert_eq!(parse_dji_filename_timestamp(invalid), None, "{invalid}");
    }
    let unrelated = VolumeCandidate::new(
        "unrelated",
        "NO NAME",
        true,
        vec![
            "20261204_013447.wav".into(),
            "TX01_MIC001_20260230_013447_orig.wav".into(),
            "TX01_MIC001_20261204_013447_other.wav".into(),
        ],
    );
    assert_eq!(classify_volume(&unrelated, &[]), VolumeMatch::Ignored);
}

#[test]
fn wave2_smart_routing_overlap_dedup_and_backup_lane_validation() {
    use koe_engine::product::{
        AllDaySegment, CaptureLaneRecord, ProductError, ProductWorkspace, RecordMode, RecordOrigin,
    };

    // 1. Smart duration routing threshold (< 3 min -> QuickNote, >= 3 min -> AllDay).
    assert_eq!(route_dji_import_mode(0), RecordMode::QuickNote);
    assert_eq!(
        route_dji_import_mode(DJI_IMPORT_ALL_DAY_THRESHOLD_MS - 1),
        RecordMode::QuickNote
    );
    assert_eq!(
        route_dji_import_mode(DJI_IMPORT_ALL_DAY_THRESHOLD_MS),
        RecordMode::AllDay
    );
    assert_eq!(parse_dji_tx_slot("TX02_MIC001_20261206_222206_orig"), Some(2));
    assert_eq!(parse_dji_tx_slot("DJI_01_20261206_222206"), None);

    // 2. Overlap dedup: prefers DJI live recording, handles clock skew without false tail,
    //    and accurately measures walk-away tail extension.
    let candidates = vec![
        LiveRecordingWindow {
            record_id: "mic-builtin".into(),
            start_epoch_sec: 1_000,
            duration_ms: 10_000,
            is_dji_live: false,
        },
        LiveRecordingWindow {
            record_id: "mic-dji".into(),
            start_epoch_sec: 1_000,
            duration_ms: 10_000,
            is_dji_live: true,
        },
    ];
    let matched = match_overlapping_live_recording(1_002, 10_000, &candidates).unwrap();
    assert_eq!(matched.record_id, "mic-dji");
    assert_eq!(matched.overlap_ms, 8_000);
    assert_eq!(matched.tail_extension_ms, 2_000);

    let walkaway = match_overlapping_live_recording(1_000, 35_000, &candidates).unwrap();
    assert_eq!(walkaway.record_id, "mic-dji");
    assert_eq!(walkaway.overlap_ms, 10_000);
    assert_eq!(walkaway.tail_extension_ms, 25_000);

    // Non-overlapping window returns None.
    assert_eq!(
        match_overlapping_live_recording(2_000, 10_000, &candidates),
        None
    );

    // 3. CaptureLaneRecord whitelist allows valid import-<64-hex> dji_backup and rejects invalid IDs.
    let mut w = ProductWorkspace::new();
    w.insert_record(
        "mic-1".into(),
        "DJI TX1 闪记".into(),
        RecordOrigin::Microphone,
        0,
        1_000,
        10_000,
    )
    .unwrap();
    let valid_sha = "a".repeat(64);
    w.set_capture_lanes(
        "mic-1",
        vec![
            CaptureLaneRecord {
                lane: "microphone".into(),
                asset_id: Some("mic-1".into()),
                sample_rate: Some(16_000),
                duration_ms: 10_000,
                interruption: None,
                timeline: Vec::new(),
            },
            CaptureLaneRecord {
                lane: "dji_backup_tx2".into(),
                asset_id: Some(format!("import-{valid_sha}")),
                sample_rate: Some(48_000),
                duration_ms: 25_000,
                interruption: Some("已补全离桌断连尾段（+15 秒）".into()),
                timeline: Vec::new(),
            },
        ],
    )
    .unwrap();
    assert!(w
        .referenced_audio_filenames()
        .contains(&format!("import-{valid_sha}.wav")));

    w.finish_capture("mic-1", 25_000, &[]).unwrap();
    let desktop = LiveRecordingWindow::from_capture(w.record("mic-1").unwrap(), true);
    assert_eq!(desktop.duration_ms, 10_000);
    assert!(match_overlapping_live_recording(1_012, 3_000, &[desktop]).is_none());

    assert_eq!(
        w.set_capture_lanes(
            "mic-1",
            vec![CaptureLaneRecord {
                lane: "dji_backup_tx2".into(),
                asset_id: Some("../escape".into()),
                sample_rate: Some(48_000),
                duration_ms: 10_000,
                interruption: None,
                timeline: Vec::new(),
            }],
        ),
        Err(ProductError::InvalidPersistedState)
    );

    // 4. promote_record_to_meeting detaches AllDay group cleanly so restore invariants hold.
    w.insert_record(
        "imp-long".into(),
        "TX01_MIC001_20260101_080000_orig".into(),
        RecordOrigin::ImportedAudio,
        0,
        1_000,
        300_000,
    )
    .unwrap();
    w.group_all_day(
        "imp-long",
        AllDaySegment {
            run_id: "dji-day-20260101".into(),
            ordinal: 1,
        },
    )
    .unwrap();
    w.promote_record_to_meeting("imp-long").unwrap();
    let restored = ProductWorkspace::restore(w.export_state()).unwrap();
    assert_eq!(
        restored.record("imp-long").unwrap().mode,
        RecordMode::Meeting
    );
    assert!(restored.record("imp-long").unwrap().all_day.is_none());
}

#[test]
fn wave3_duml_readback_builders_ack_and_format_prohibition() {
    // 1. Read-back parsing for LED off, AI NC (Off/Basic/Strong), Auto Record (Off/Startup/WithRx),
    //    orthogonal low-battery auto-rec, and RX channel mode + safety track + NC mirror.
    let make_custom_status = |rx_p9: u8, rx_p10: u8, rx_p37: u8, s6: u8, s7: u8, s11: u8, s31: u8| {
        let mut payload = RX[11..52].to_vec();
        payload[9] = rx_p9;
        payload[10] = rx_p10;
        payload[37] = rx_p37;
        let mut slot = [0u8; 32];
        slot[0] = 2;
        slot[1] = 1; // TX1
        slot[6] = s6;
        slot[7] = s7;
        slot[9] = 0x08; // float32 on
        slot[11] = s11;
        slot[31] = s31;
        payload.extend(slot);
        decode(&frame(0x5b, 3, &payload))
    };

    let mut session = DjiSession::default();
    session.set_connected(true);

    // Off / Basic / Strong NC + LED off + Startup/WithRx + low-battery orthogonal.
    session.ingest(&make_custom_status(
        0x20, // RX NC on, basic
        0x34, // RX stereo (0x04)
        0x40, // RX safety track
        0x02, // TX mic LED off
        0x05, // TX battery 1, NC on (0x01)
        0x10, // low-battery auto-rec on
        0x10, // Startup auto-rec
    ));
    let rx = session.rx().unwrap();
    assert_eq!(rx.channel_mode(), DjiChannelMode::Stereo);
    assert!(rx.safety_track());
    assert_eq!(rx.noise_cancellation(), DjiNoiseCancellation::Basic);
    let tx = session.tx(0).unwrap();
    assert!(tx.mic_led_off());
    assert_eq!(tx.noise_cancellation(), DjiNoiseCancellation::Basic);
    assert_eq!(tx.auto_record_mode(), DjiAutoRecordMode::Startup);
    assert!(tx.low_battery_auto_record());

    session.ingest(&make_custom_status(
        0x28, // RX NC on + strong (0x20 | 0x08)
        0x38, // RX quadraphonic (0x08)
        0x00,
        0x20, // TX LED on, NC strong (0x20)
        0x05, // TX NC on (0x01)
        0x00, // low-battery auto-rec off
        0x20, // WithRx auto-rec
    ));
    let rx = session.rx().unwrap();
    assert_eq!(rx.channel_mode(), DjiChannelMode::Quadraphonic);
    assert_eq!(rx.noise_cancellation(), DjiNoiseCancellation::Strong);
    let tx = session.tx(0).unwrap();
    assert!(!tx.mic_led_off());
    assert_eq!(tx.noise_cancellation(), DjiNoiseCancellation::Strong);
    assert_eq!(tx.auto_record_mode(), DjiAutoRecordMode::WithRx);
    assert!(!tx.low_battery_auto_record());

    // When NC switch bit (slot[7] & 0x01) is 0, NC is Off even if strong bit (slot[6] & 0x20) is set.
    session.ingest(&make_custom_status(0x08, 0x30, 0x00, 0x20, 0x04, 0x00, 0x00));
    assert_eq!(session.rx().unwrap().channel_mode(), DjiChannelMode::Mono);
    assert_eq!(session.rx().unwrap().noise_cancellation(), DjiNoiseCancellation::Off);
    assert_eq!(session.tx(0).unwrap().noise_cancellation(), DjiNoiseCancellation::Off);
    assert_eq!(session.tx(0).unwrap().auto_record_mode(), DjiAutoRecordMode::Off);

    // 2. Exact wire bytes for all 6 curated controls.
    // (1) 32-bit Float internal recording: Per-TX, cmd 0x0c, 0x00/0x01
    let f32_on = encode_set_tx_float32(10, 1, true).unwrap();
    assert_eq!(f32_on, encode_set_param(10, DjiNodeAddr::Tx2, 0x0c, 0x01));
    let f32_off = encode_set_tx_float32(11, 3, false).unwrap();
    assert_eq!(f32_off, encode_set_param(11, DjiNodeAddr::Tx4, 0x0c, 0x00));
    assert!(encode_set_tx_float32(12, 4, true).is_none());

    // (2) Mic LED off: AllTx (0xffff), cmd 0x0a, INVERTED (0x02 off / 0x00 on)
    let led_off = encode_set_mic_led_off(12, true);
    assert_eq!(led_off, encode_set_param(12, DjiNodeAddr::AllTx, 0x0a, 0x02));
    let led_on = encode_set_mic_led_off(13, false);
    assert_eq!(led_on, encode_set_param(13, DjiNodeAddr::AllTx, 0x0a, 0x00));

    // (3) AI Noise Cancellation: AllTx, dual cmd 0x38 + 0x37 (NEVER BLE 0x0e / 0x1d)
    let nc_off = encode_set_noise_cancellation(20, DjiNoiseCancellation::Off);
    assert_eq!(nc_off, vec![encode_set_param(20, DjiNodeAddr::AllTx, 0x38, 0x00)]);
    let nc_basic = encode_set_noise_cancellation(21, DjiNoiseCancellation::Basic);
    assert_eq!(
        nc_basic,
        vec![
            encode_set_param(21, DjiNodeAddr::AllTx, 0x38, 0x01),
            encode_set_param(22, DjiNodeAddr::AllTx, 0x37, 0x00),
        ]
    );
    let nc_strong = encode_set_noise_cancellation(23, DjiNoiseCancellation::Strong);
    assert_eq!(
        nc_strong,
        vec![
            encode_set_param(23, DjiNodeAddr::AllTx, 0x38, 0x01),
            encode_set_param(24, DjiNodeAddr::AllTx, 0x37, 0x01),
        ]
    );
    for pkt in nc_off.iter().chain(&nc_basic).chain(&nc_strong) {
        assert_ne!(pkt[16], 0x0e, "must never use BLE NC opcode 0x0e");
        assert_ne!(pkt[16], 0x1d, "must never use BLE NC opcode 0x1d");
    }

    // (4) Auto internal recording policy: Per-TX, 0x3e (0/1/2) + orthogonal 0x2b (0/1)
    assert_eq!(
        encode_set_tx_auto_record_mode(30, 0, DjiAutoRecordMode::Off).unwrap(),
        encode_set_param(30, DjiNodeAddr::Tx1, 0x3e, 0x00)
    );
    assert_eq!(
        encode_set_tx_auto_record_mode(31, 0, DjiAutoRecordMode::Startup).unwrap(),
        encode_set_param(31, DjiNodeAddr::Tx1, 0x3e, 0x01)
    );
    assert_eq!(
        encode_set_tx_auto_record_mode(32, 2, DjiAutoRecordMode::WithRx).unwrap(),
        encode_set_param(32, DjiNodeAddr::Tx3, 0x3e, 0x02)
    );
    assert_eq!(
        encode_set_tx_low_battery_auto_record(33, 1, true).unwrap(),
        encode_set_param(33, DjiNodeAddr::Tx2, 0x2b, 0x01)
    );
    assert_eq!(
        encode_set_tx_low_battery_auto_record(34, 1, false).unwrap(),
        encode_set_param(34, DjiNodeAddr::Tx2, 0x2b, 0x00)
    );

    // (5) RX channel mode (0x08: 0/2/4) + safety track (0x21: 0/1)
    assert_eq!(
        encode_set_rx_channel_mode(40, DjiChannelMode::Mono),
        encode_set_param(40, DjiNodeAddr::Rx, 0x08, 0x00)
    );
    assert_eq!(
        encode_set_rx_channel_mode(41, DjiChannelMode::Stereo),
        encode_set_param(41, DjiNodeAddr::Rx, 0x08, 0x02)
    );
    assert_eq!(
        encode_set_rx_channel_mode(42, DjiChannelMode::Quadraphonic),
        encode_set_param(42, DjiNodeAddr::Rx, 0x08, 0x04)
    );
    assert_eq!(
        encode_set_rx_safety_track(43, true),
        encode_set_param(43, DjiNodeAddr::Rx, 0x21, 0x01)
    );
    assert_eq!(
        encode_set_rx_safety_track(44, false),
        encode_set_param(44, DjiNodeAddr::Rx, 0x21, 0x00)
    );

    // (6) Remote start/stop TX internal recording: Per-TX, cmd 0x02, 0x00/0x01
    assert_eq!(
        encode_set_tx_internal_recording(50, 0, true).unwrap(),
        encode_set_param(50, DjiNodeAddr::Tx1, 0x02, 0x01)
    );
    assert_eq!(
        encode_set_tx_internal_recording(51, 0, false).unwrap(),
        encode_set_param(51, DjiNodeAddr::Tx1, 0x02, 0x00)
    );

    // 3. HARD SAFETY PROHIBITION: cmd 0x07 (format/wipe TX storage) MUST be rejected by queue_command!
    let forbidden_format_tx1 = encode_set_param(99, DjiNodeAddr::Tx1, 0x07, 0x01);
    let forbidden_format_all = encode_set_param(100, DjiNodeAddr::AllTx, 0x07, 0x00);
    assert!(
        !session.queue_command(&forbidden_format_tx1),
        "cmd 0x07 (format TX storage) must NEVER be queued"
    );
    assert!(
        !session.queue_command(&forbidden_format_all),
        "cmd 0x07 (format AllTx storage) must NEVER be queued"
    );
    assert!(session.drain_ready_outbound(0).is_none());

    // 4. Dual-command NC throttling (250ms cooldown between 0x38 and 0x37).
    for cmd in &nc_strong {
        assert!(session.queue_command(cmd));
    }
    assert_eq!(session.drain_ready_outbound(0).as_deref(), Some(&nc_strong[0][..]));
    assert!(session.drain_ready_outbound(249).is_none());
    assert_eq!(session.drain_ready_outbound(1).as_deref(), Some(&nc_strong[1][..]));

    // 5. 14-byte DUML ACK frame parsing (cmd_set=0x5b, cmd_id=0x01, packet_type=0x80).
    let mut ack_bytes = vec![0x55, 0x0e, 0x04, 0x00, 0x5a, 0x02, 0x17, 0x00, 0x80, 0x5b, 0x01, 0x00];
    ack_bytes[3] = crc8_duml(&ack_bytes[..3]);
    ack_bytes.extend(crc16_duml(&ack_bytes).to_le_bytes());
    let ack_frame = decode(&ack_bytes);
    let ack_update = session.ingest(&ack_frame);
    assert_eq!(
        ack_update.events(),
        [DjiEvent::CommandAck { seq: 0x0017, status: 0 }]
    );
}
