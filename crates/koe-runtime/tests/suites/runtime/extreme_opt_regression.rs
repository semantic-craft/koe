#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::io::Cursor;
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use crate::support::{build_rx_frame, dispatch_ok, TestDir};
use koe_client_services::product_store::ProductStore;
use koe_engine::crypto::{AesCtrStreamDecrypt, DeviceCrypto};
use koe_engine::frame::ProtocolFrame;
use koe_engine::minutes::parse_meeting_minutes_json;
use koe_engine::ogg_opus::{inspect_ogg_opus, read_audio_packets, OggOpus, FRAME_SIZE};
use koe_engine::product::{
    AnalysisStage, ItemKind, ProductError, ProductWorkspace, RecordMode, RecordOrigin,
    ReviewDecision,
};
use koe_engine::session::REAL_OPUS_20MS_440HZ_PACKET;
use koe_engine::{validate_minutes_grounding, CustodyReceipt, MinutesValidationError, SegmentId};
use koe_opus::{create_libopus_encoder, LibOpusDecoder, OpusError};
use koe_runtime::{credentials::IsolatedCredentials, KoeRuntime, RuntimeEnv};
use serde_json::{json, Value};

const NOW: u64 = 1_800_057_600;

#[test]
fn readonly_fast_empty_dir_and_500_record_projection_determinism() {
    let empty_dir = TestDir::new("koe-rt-ro-empty");
    let rt_empty = KoeRuntime::open_readonly_fast(&empty_dir.0).unwrap();
    assert!(rt_empty.is_readonly_fast());
    assert!(rt_empty.next_timer_delay_ms(NOW).is_none());
    assert_eq!(fs::read_dir(&empty_dir.0).unwrap().count(), 0);

    let empty_snap: Value = serde_json::from_str(&rt_empty.snapshot_json(NOW)).unwrap();
    assert_eq!(empty_snap["version"], 2);
    assert_eq!(empty_snap["records"].as_array().unwrap().len(), 0);
    assert_eq!(
        empty_snap["reviewCounts"],
        json!({
            "proposedTaskCount": 0,
            "proposedMemoryCount": 0,
            "proposedActionCount": 0,
            "activeMemoryCount": 0,
        })
    );
    assert_eq!(fs::read_dir(&empty_dir.0).unwrap().count(), 0);
    drop(rt_empty);

    // Seed a 500-record workspace directly in ProductStore with mixed modes, minutes, tasks, and memories.
    let seeded_dir = TestDir::new("koe-rt-500rec");
    {
        let mut store = ProductStore::open(&seeded_dir.0).unwrap();
        store
            .transact(|w| {
                for i in 0..500usize {
                    let id = format!("r-{i:04}");
                    let mode = match i % 3 {
                        0 => RecordMode::Meeting,
                        1 => RecordMode::QuickNote,
                        _ => RecordMode::AllDay,
                    };
                    let created_at = NOW - (i as u64) * 300;
                    w.insert_record(
                        id.clone(),
                        format!("记录 {i:04}"),
                        RecordOrigin::Note,
                        0,
                        created_at,
                        10_000,
                    )?;
                    w.set_record_mode(&id, mode)?;
                    w.append_transcript(
                        &id,
                        &format!("第 {i} 条会议发言内容与项目里程碑讨论"),
                        0,
                        5_000,
                        "张伟",
                    )?;
                    if i < 20 {
                        let segment_id = w.append_transcript(
                            &id, &format!("我负责跟进任务 {i}。"), 5_000, 9_000, "test",
                        )?;
                        w.set_segment_speaker(&koe_engine::product::SourceRef {
                            record_id: id.clone(), segment_id,
                        }, Some("发言人 1"))?;
                        let key = w.begin_analysis(&id, AnalysisStage::Summarizing)?;
                        let spine = w.record(&id).unwrap().aggregate.spine.clone();
                        let minutes_json = format!(
                            r#"{{"schemaVersion":2,"title":"记录 {i:04}","overview":"概览 {i:04}","topics":[{{"text":"主题","summary":"项目讨论","sources":["S1"]}}],"decisions":[{{"text":"推进实施","sources":["S1"]}}],"actions":[{{"text":"跟进任务 {i}","sources":["S2"]}}],"questions":[],"terms":[],"reviewItems":[]}}"#
                        );
                        let minutes = parse_meeting_minutes_json(&minutes_json, &spine).unwrap();
                        w.complete_summary(&key, minutes)?;
                    }
                }
                // Accept half of the proposed tasks and half of the memories to verify exact 4-field ReviewCountsDto.
                let task_ids: Vec<String> = w
                    .items()
                    .values()
                    .filter(|item| item.kind == ItemKind::Task)
                    .map(|item| item.id.clone())
                    .collect();
                for (idx, tid) in task_ids.iter().enumerate() {
                    if idx % 2 == 0 {
                        w.review_item(tid, ReviewDecision::Accept)?;
                    }
                }
                let mem_ids: Vec<String> = w
                    .items()
                    .values()
                    .filter(|item| item.kind == ItemKind::Memory)
                    .map(|item| item.id.clone())
                    .collect();
                for (idx, mid) in mem_ids.iter().enumerate() {
                    if idx < 4 {
                        w.review_item(mid, ReviewDecision::Accept)?;
                    } else if idx == 4 {
                        w.review_item(mid, ReviewDecision::Dismiss)?;
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    let rt = KoeRuntime::open_readonly_fast(&seeded_dir.0).unwrap();
    assert!(rt.is_readonly_fast());
    assert!(rt.next_timer_delay_ms(NOW).is_none());

    let raw_a = rt.snapshot_json(NOW);
    let raw_b = rt.snapshot_json(NOW);
    assert_eq!(raw_a, raw_b, "ProjectionKey cache must yield identical JSON");

    let snap: Value = serde_json::from_str(&raw_a).unwrap();
    assert_eq!(snap["recordWindow"]["totalLiveCount"], 500);
    let review_obj = snap["reviewCounts"].as_object().unwrap();
    let review_keys: BTreeSet<&str> = review_obj.keys().map(String::as_str).collect();
    assert_eq!(
        review_keys,
        BTreeSet::from([
            "proposedTaskCount",
            "proposedMemoryCount",
            "proposedActionCount",
            "activeMemoryCount",
        ])
    );
    // 20 tasks total (10 accepted, 10 proposed); 20 memories total (4 accepted, 1 dismissed, 15 proposed -> 19 active).
    assert_eq!(review_obj["proposedTaskCount"], 10);
    assert_eq!(review_obj["proposedMemoryCount"], 15);
    assert_eq!(review_obj["proposedActionCount"], 25);
    assert_eq!(review_obj["activeMemoryCount"], 19);
}

#[test]
fn koe_engine_and_opus_abnormal_inputs_and_50k_packet_stress_roundtrip() {
    // 1. Corrupted Ogg CRC & truncated Ogg pages.
    let mut raw_two = vec![0u8; FRAME_SIZE * 2];
    raw_two[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    raw_two[FRAME_SIZE..FRAME_SIZE + REAL_OPUS_20MS_440HZ_PACKET.len()]
        .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    let valid_ogg = OggOpus::mux_raw_frames(&raw_two);
    assert!(inspect_ogg_opus(&mut Cursor::new(&valid_ogg)).is_ok());

    let mut bad_crc = valid_ogg.clone();
    let last_idx = bad_crc.len() - 1;
    bad_crc[last_idx] ^= 0xFF;
    let crc_err = inspect_ogg_opus(&mut Cursor::new(&bad_crc)).unwrap_err();
    assert_eq!(crc_err.kind(), std::io::ErrorKind::InvalidData);
    assert!(read_audio_packets(&mut Cursor::new(&bad_crc), |_| Ok(true)).is_err());

    for cut in [0usize, 4, 27, valid_ogg.len() / 2, valid_ogg.len() - 1] {
        let trunc_err = inspect_ogg_opus(&mut Cursor::new(&valid_ogg[..cut])).unwrap_err();
        assert_eq!(trunc_err.kind(), std::io::ErrorKind::InvalidData);
    }

    // 2. Invalid Opus sample rates, frame lengths, and empty/corrupt packet decoding.
    assert!(matches!(
        LibOpusDecoder::try_new(44_100),
        Err(OpusError::InvalidSampleRate(44_100))
    ));
    let mut dec = LibOpusDecoder::try_new(48_000).unwrap();
    let mut pcm_out = Vec::new();
    assert_eq!(
        dec.try_decode_trimmed_packet(&[], &mut pcm_out),
        Err(OpusError::EmptyPacket)
    );
    let invalid_toc = [0xFFu8; 2];
    assert!(matches!(
        dec.try_decode_trimmed_packet(&invalid_toc, &mut pcm_out),
        Err(OpusError::DecodeFailed(_))
    ));
    assert!(create_libopus_encoder(44_100).is_none());
    let mut enc = create_libopus_encoder(48_000).unwrap();
    let mut pkt_out = Vec::new();
    assert!(enc.encode_frame(&[0i16; 123], &mut pkt_out).is_err());

    // 3. Truncated / invalid AES-CTR payloads.
    let session_key = [0x42u8; 32];
    let session_nonce = [0x11u8; 16];
    assert!(DeviceCrypto::unwrap_file_key(&session_key, &[0u8; 45], &session_nonce).is_none());
    assert!(DeviceCrypto::unwrap_file_key(&[0x42u8; 16], &[0u8; 46], &session_nonce).is_none());
    assert!(DeviceCrypto::unwrap_file_key(&session_key, &[0u8; 46], &[0u8; 8]).is_none());
    assert!(AesCtrStreamDecrypt::new(&[0u8; 15], &[0u8; 16]).is_none());

    let stream = AesCtrStreamDecrypt::new(&[0x5Au8; 32], &[0xA5u8; 16]).unwrap();
    let mut scratch = Vec::new();
    for len in [0usize, 1, 15, 17, 159, 160] {
        let plain: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(7)).collect();
        stream.decrypt_chunk_into(&plain, 3, &mut scratch);
        let cipher = scratch.clone();
        stream.decrypt_chunk_into(&cipher, 3, &mut scratch);
        assert_eq!(scratch, plain);
    }

    // 4. 50,000-packet stress test reusing OggOpus, AesCtrStreamDecrypt, and ProtocolFrame buffers.
    const TOTAL_PACKETS: usize = 50_000;
    const BATCH_PACKETS: usize = 500;
    let mut raw_batch = vec![0u8; FRAME_SIZE * BATCH_PACKETS];
    for i in 0..BATCH_PACKETS {
        let off = i * FRAME_SIZE;
        raw_batch[off..off + REAL_OPUS_20MS_440HZ_PACKET.len()]
            .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    }

    let mut cipher_buf = Vec::with_capacity(FRAME_SIZE);
    let mut decrypted_buf = Vec::with_capacity(FRAME_SIZE);
    let mut ogg_buf = Vec::with_capacity(FRAME_SIZE * BATCH_PACKETS + 2048);
    let mut rx_stream = Vec::with_capacity(4096);
    let mut verified_packets = 0usize;
    let mut verified_rx_frames = 0usize;

    for batch_idx in 0..(TOTAL_PACKETS / BATCH_PACKETS) {
        let base_seq = (batch_idx * BATCH_PACKETS) as u32;
        OggOpus::mux_raw_frames_into(&raw_batch, &mut ogg_buf);
        let info = inspect_ogg_opus(&mut Cursor::new(&ogg_buf)).unwrap();
        assert_eq!(info.audio_packets, BATCH_PACKETS);

        // Encrypt & decrypt each 160-byte slice and stream through ProtocolFrame::process_buffer_with.
        rx_stream.clear();
        for pkt_idx in 0..BATCH_PACKETS {
            let seq = base_seq + pkt_idx as u32;
            let src = &raw_batch[pkt_idx * FRAME_SIZE..(pkt_idx + 1) * FRAME_SIZE];
            stream.decrypt_chunk_into(src, seq, &mut cipher_buf);
            stream.decrypt_chunk_into(&cipher_buf, seq, &mut decrypted_buf);
            assert_eq!(decrypted_buf.as_slice(), src);
            verified_packets += 1;

            if pkt_idx % 25 == 0 {
                let frame = build_rx_frame(0x1A, 0x08, &decrypted_buf[..16]);
                rx_stream.extend_from_slice(&frame);
            }
        }
        ProtocolFrame::process_buffer_with(&mut rx_stream, |pkt| {
            assert_eq!(pkt.len(), 10 + 16);
            assert_eq!(pkt[9..25], raw_batch[..16]);
            verified_rx_frames += 1;
        });
        assert!(rx_stream.is_empty());
    }
    assert_eq!(verified_packets, TOTAL_PACKETS);
    assert_eq!(verified_rx_frames, TOTAL_PACKETS / 25);
}

#[test]
fn lazy_provider_pool_idle_until_submit_and_drops_cleanly_while_inflight() {
    let ro_dir = TestDir::new("koe-lazy-ro");
    let ro = KoeRuntime::open_readonly_fast(&ro_dir.0).unwrap();
    assert!(ro.next_timer_delay_ms(NOW).is_none());
    drop(ro);

    let rw_dir = TestDir::new("koe-lazy-rw");
    let mut rt = KoeRuntime::open_with_env(
        &rw_dir.0,
        Box::new(IsolatedCredentials::deterministic(7)),
        RuntimeEnv::deterministic(NOW, 7, Some(0)),
    )
    .unwrap();
    assert!(rt.next_timer_delay_ms(NOW).is_none());
    rt.poll_timers(100, NOW);
    assert!(rt.next_timer_delay_ms(NOW + 1).is_none());

    // Submit real provider work targeting a loopback socket that accepts and holds open.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (accepted_tx, accepted_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let _ = accepted_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(stream);
        }
    });

    dispatch_ok(
        &mut rt,
        json!({
            "type": "sync_app_metadata",
            "version": "2.9.0",
            "build": "19",
            "updateEndpoint": format!("http://{addr}/repos/semantic-craft/koe/releases/latest"),
        }),
        NOW + 2,
    );
    let checking = dispatch_ok(&mut rt, json!({"type": "check_app_update"}), NOW + 3);
    assert_eq!(checking["appUpdate"]["phase"], "checking");

    // ProviderPool must start lazily on submission and reach our socket.
    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("ProviderPool did not connect after work submission");

    // Drop runtime while request is actively stalled in flight — must not panic or hang.
    drop(rt);
    let _ = release_tx.send(());
    server.join().unwrap();
}

#[test]
fn sacred_invariants_custody_receipt_request_key_and_minutes_grounding() {
    // 1. CustodyReceipt fsync-before-delete validation.
    let valid_sha = "a".repeat(64);
    assert!(CustodyReceipt {
        file_id: 0,
        byte_count: 1024,
        sha256_hex: valid_sha.clone(),
        fsynced_at_epoch_sec: NOW,
    }
    .verify()
    .is_none());
    assert!(CustodyReceipt {
        file_id: 99,
        byte_count: 0,
        sha256_hex: valid_sha.clone(),
        fsynced_at_epoch_sec: NOW,
    }
    .verify()
    .is_none());
    assert!(CustodyReceipt {
        file_id: 99,
        byte_count: 1024,
        sha256_hex: "not-hex".into(),
        fsynced_at_epoch_sec: NOW,
    }
    .verify()
    .is_none());
    let verified = CustodyReceipt {
        file_id: 99,
        byte_count: 1024,
        sha256_hex: valid_sha.clone(),
        fsynced_at_epoch_sec: NOW,
    }
    .verify()
    .expect("valid CustodyReceipt must verify");
    assert_eq!(verified.file_id(), 99);
    assert_eq!(verified.byte_count(), 1024);
    assert_eq!(verified.sha256_hex(), valid_sha);

    // 2. RequestKey idempotency against double-charge / stale completion.
    let mut ws = ProductWorkspace::new();
    ws.insert_record("rec".into(), "测试".into(), RecordOrigin::Note, 0, NOW, 1_000)
        .unwrap();
    ws.append_transcript("rec", "项目按计划推进，性能提升 50%", 0, 1_000, "A")
        .unwrap();
    let key = ws.begin_analysis("rec", AnalysisStage::Summarizing).unwrap();
    assert!(matches!(
        ws.begin_analysis("rec", AnalysisStage::Summarizing),
        Err(ProductError::Busy)
    ));
    let mut stale_attempt_key = key.clone();
    stale_attempt_key.attempt += 1;
    let spine = ws.record("rec").unwrap().aggregate.spine.clone();
    let valid_minutes = parse_meeting_minutes_json(
        r#"{"schemaVersion":2,"title":"测试","overview":"项目推进","topics":[{"text":"进度","summary":"性能提升 50%","sources":["S1"]}],"decisions":[{"text":"继续推进","sources":["S1"]}],"actions":[],"questions":[],"terms":[{"name":"Koe","note":"语音工作区","heard":["项目"],"sources":["S1"]}],"reviewItems":[]}"#,
        &spine,
    )
    .unwrap();
    assert!(matches!(
        ws.complete_summary(&stale_attempt_key, valid_minutes.clone()),
        Err(ProductError::StaleRequest)
    ));
    ws.complete_summary(&key, valid_minutes.clone()).unwrap();
    let rev_before_replay = ws.revision();
    ws.complete_summary(&key, valid_minutes.clone()).unwrap();
    assert_eq!(
        ws.revision(),
        rev_before_replay,
        "idempotent replay of identical RequestKey + minutes must not mutate state"
    );
    let mut conflicting_minutes = valid_minutes.clone();
    conflicting_minutes.overview = "篡改概览".into();
    assert!(matches!(
        ws.complete_summary(&key, conflicting_minutes),
        Err(ProductError::StaleRequest)
    ));

    // 3. validate_minutes_grounding catches hallucinated citations, heard variants, and uncited percentages.
    validate_minutes_grounding(&valid_minutes, &spine).unwrap();

    let mut bad_citation = valid_minutes.clone();
    bad_citation.decisions[0].citations = vec![SegmentId::new(99).unwrap()];
    assert!(matches!(
        validate_minutes_grounding(&bad_citation, &spine),
        Err(MinutesValidationError::InvalidCitation { .. })
    ));

    let mut bad_heard = valid_minutes.clone();
    bad_heard.terms[0].heard = vec!["完全不存在的词".into()];
    assert!(matches!(
        validate_minutes_grounding(&bad_heard, &spine),
        Err(MinutesValidationError::UngroundedHeardVariant { .. })
    ));

    let mut uncited_pct = valid_minutes;
    uncited_pct.decisions[0].claim = "预算削减 80%".into();
    assert!(matches!(
        validate_minutes_grounding(&uncited_pct, &spine),
        Err(MinutesValidationError::UncitedPercentageNumber { .. })
    ));
}
