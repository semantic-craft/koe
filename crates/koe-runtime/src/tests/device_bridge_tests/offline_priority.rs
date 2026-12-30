use super::*;
use crate::host::platform::HostPlatformKind;
use koe_client_services::product_store::RecordQuery;

const LONG: u32 = NOW as u32 - 60;
const FIRST: u32 = LONG + 1;
const SECOND: u32 = LONG + 2;
const OLD: u32 = NOW as u32 - 31 * 86_400;
const KEY: [u8; 32] = [0x31; 32];
const NONCE: [u8; 16] = [0x42; 16];

fn command(rt: &mut KoeRuntime, intent: Value) -> Value {
    let snap: Value = serde_json::from_str(&rt.dispatch_json(&intent.to_string(), NOW)).unwrap();
    assert!(snap["error"].is_null(), "{intent}: {}", snap["error"]);
    snap["device"].clone()
}

fn download(rt: &mut KoeRuntime, fid: u32) -> Value {
    command(rt, json!({"type":"device_download","fileId":fid}))
}

fn pulls(rt: &mut KoeRuntime) -> Vec<(u32, u32)> {
    extract_1a07_pull_requests(&rt.drain_outbound_ble_frames())
}

fn catalog(rt: &mut KoeRuntime, ids: &[u32]) {
    let entries: Vec<_> = ids
        .iter()
        .map(|&id| {
            let duration = if id == LONG { 3_600_000 } else { 800 };
            (id, duration, NOW as u32)
        })
        .collect();
    rt.ingest_ble_chunk(&build_catalog_1b0e_rx(&entries), NOW);
}

fn send_audio(rt: &mut KoeRuntime, sk: &[u8; 32], fid: u32, start: u32, end: u32) {
    rt.ingest_ble_chunk(&build_head_rx(sk, fid, 40 * 166, &KEY, &NONCE), NOW);
    rt.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(
            &KEY,
            &NONCE,
            start,
            end - start,
            &REAL_OPUS_20MS_440HZ_PACKET,
            Some(10),
        ),
        NOW,
    );
    if end == 40 {
        rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x0a, &fid.to_le_bytes()), NOW);
    }
}

fn background(rt: &mut KoeRuntime) -> [u8; 32] {
    rt.device.test_session_mut().reconnect_on_busy = true;
    let sk = connect_simulated_bean(rt, "bean", NOW);
    catalog(rt, &[LONG]);
    assert_eq!(pulls(rt), [(LONG, 0)]);
    send_audio(rt, &sk, LONG, 0, 20);
    catalog(rt, &[LONG, FIRST, SECOND]);
    assert!(pulls(rt).is_empty());
    sk
}

fn interrupt(rt: &mut KoeRuntime) {
    command(
        rt,
        json!({"type":"device_event","event":"disconnected","connectionId":"bean"}),
    );
    assert!(pulls(rt).is_empty());
}

#[test]
fn manual_fifo_preempts_once_before_catalog_then_restores_marked_checkpoint() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    background(&mut rt);
    for fid in [FIRST, FIRST, SECOND, SECOND] {
        let device = download(&mut rt, fid);
        assert_eq!(device["transferPhase"], "reconnecting");
        assert_eq!(device["files"][0]["queued"], false);
        assert_eq!(device["files"][1]["queued"], true);
        assert!(pulls(&mut rt).is_empty());
    }
    interrupt(&mut rt);
    let sk = connect_simulated_bean_raw(&mut rt, "reconnected", NOW, 0);
    assert!(rt.device.test_session().is_catalog_loading());
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    assert_eq!(
        rt.device.test_session().transfer.expected_wire_bytes,
        40 * 166
    );
    let device = download(&mut rt, FIRST);
    assert_eq!(device["files"][1]["queued"], false);
    assert_eq!(device["files"][1]["downloading"], true);
    assert_eq!(
        download(&mut rt, SECOND)["transferPhase"],
        "pulling_offline"
    );
    assert!(pulls(&mut rt).is_empty());
    send_audio(&mut rt, &sk, FIRST, 0, 40);
    assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
    catalog(&mut rt, &[LONG, FIRST, SECOND, SECOND + 1]);
    send_audio(&mut rt, &sk, SECOND, 0, 40);
    assert_eq!(pulls(&mut rt), [(LONG, 20 * 166)]);
    assert_eq!(rt.device.test_session().transfer.mark_count, 1);
    send_audio(&mut rt, &sk, LONG, 20, 40);
    assert_eq!(pulls(&mut rt), [(SECOND + 1, 0)]);
    let records = rt.query_records(RecordQuery::All);
    assert_eq!(records.len(), 3);
    assert!(records.iter().all(|r| r.aggregate.bookmarks == [200]));
}

#[test]
fn promoted_manual_pull_and_disabled_auto_connect_both_prevent_preemption() {
    for promote in [false, true] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        let sk = background(&mut rt);
        if promote {
            download(&mut rt, LONG);
            download(&mut rt, LONG);
        } else {
            command(
                &mut rt,
                json!({"type":"set_ble_auto_connect","enabled":false}),
            );
        }
        let device = download(&mut rt, FIRST);
        assert_eq!(device["transferPhase"], "pulling_offline");
        assert_eq!(device["files"][1]["queued"], true);
        assert!(pulls(&mut rt).is_empty());
        rt.ingest_ble_chunk(
            &build_encrypted_custom_slices_rx(
                &KEY,
                &NONCE,
                20,
                20,
                &REAL_OPUS_20MS_440HZ_PACKET,
                None,
            ),
            NOW,
        );
        rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x0a, &LONG.to_le_bytes()), NOW);
        assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
        send_audio(&mut rt, &sk, FIRST, 0, 40);
        assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
        if !promote {
            interrupt(&mut rt);
            rt.poll_timers(30_000, NOW + 30);
            assert_eq!(rt.snapshot(NOW)["device"]["autoConnect"], false);
            assert!(pulls(&mut rt).is_empty());
        }
    }
}

#[test]
fn unexpected_disconnect_resumes_without_waiting_for_catalog() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    background(&mut rt);
    interrupt(&mut rt);
    connect_simulated_bean_raw(&mut rt, "reconnected", NOW, 0);
    assert_eq!(pulls(&mut rt), [(LONG, 20 * 166)]);
    assert_eq!(rt.device.test_session().transfer.mark_count, 1);
}

#[test]
fn release_during_pull_or_preemption_preserves_disk_progress_and_drops_queue() {
    for queued in [false, true] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        background(&mut rt);
        if queued {
            download(&mut rt, FIRST);
        }
        let device = command(&mut rt, json!({"type":"device_release"}));
        assert_eq!(device["connected"], false);
        assert_eq!(device["autoConnect"], false);
        assert_eq!(device["transferPhase"], "idle");
        assert!(device["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["queued"] == false));
        rt.poll_timers(30_000, NOW + 30);
        assert!(pulls(&mut rt).is_empty());
        drop(rt);
        let mut reopened = KoeRuntime::open(&dir.0).unwrap();
        connect_simulated_bean(&mut reopened, "new", NOW);
        let later = NOW + 40 * 86_400;
        reopened.ingest_ble_chunk(
            &build_catalog_1b0e_rx(&[
                (LONG, 3_600_000, NOW as u32),
                (later as u32, 800, later as u32),
            ]),
            later,
        );
        assert_eq!(pulls(&mut reopened), [(LONG, 20 * 166)]);
        assert_eq!(reopened.device.test_session().transfer.mark_count, 1);
    }
}

#[test]
fn retention_includes_exact_cutoff_and_rechecks_policy_even_when_idle() {
    for (kind, days) in [
        (HostPlatformKind::Macos, 30),
        (HostPlatformKind::Ios, 7),
        (HostPlatformKind::Android, 7),
    ] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        rt.platform.kind = kind;
        let sk = connect_simulated_bean(&mut rt, "bean", NOW);
        let cutoff = NOW as u32 - days * 86_400;
        catalog(&mut rt, &[cutoff - 1, cutoff, 71]);
        assert_eq!(pulls(&mut rt), [(cutoff, 0)]);
        send_audio(&mut rt, &sk, cutoff, 0, 40);
        assert_eq!(pulls(&mut rt), [(71, 0)]);
        send_audio(&mut rt, &sk, 71, 0, 40);
        assert!(pulls(&mut rt).is_empty());
        command(
            &mut rt,
            json!({"type":"set_local_audio_retention_days","days":0}),
        );
        rt.poll_timers(0, NOW);
        assert_eq!(pulls(&mut rt), [(cutoff - 1, 0)]);
    }
}

#[test]
fn manual_old_file_and_download_all_bypass_cutoff_only_until_exhausted() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean(&mut rt, "bean", NOW);
    catalog(&mut rt, &[OLD, OLD - 1, OLD - 2]);
    assert!(pulls(&mut rt).is_empty());
    download(&mut rt, OLD - 1);
    assert_eq!(pulls(&mut rt), [(OLD - 1, 0)]);
    send_audio(&mut rt, &sk, OLD - 1, 0, 40);
    assert!(pulls(&mut rt).is_empty());
    command(&mut rt, json!({"type":"device_download_all"}));
    for fid in [OLD, OLD - 2] {
        assert_eq!(pulls(&mut rt), [(fid, 0)]);
        send_audio(&mut rt, &sk, fid, 0, 40);
    }
    catalog(&mut rt, &[OLD - 3]);
    assert!(pulls(&mut rt).is_empty());
}

#[test]
fn disabling_auto_connect_cancels_pending_switch_and_explicit_disconnect_drops_queue() {
    for action in [
        json!({"type":"set_ble_auto_connect","enabled":false}),
        json!({"type":"device_disconnect"}),
    ] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        background(&mut rt);
        download(&mut rt, FIRST);
        let device = command(&mut rt, action);
        assert_ne!(device["transferPhase"], "reconnecting");
        assert!(device["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["queued"] == false));
        rt.poll_timers(10_000, NOW + 10);
        assert!(pulls(&mut rt).is_empty());
    }
}

#[test]
fn draining_quit_does_not_start_queued_history() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    background(&mut rt);
    download(&mut rt, LONG);
    download(&mut rt, FIRST);
    command(&mut rt, json!({"type":"request_quit"}));
    rt.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(&KEY, &NONCE, 20, 20, &REAL_OPUS_20MS_440HZ_PACKET, None),
        NOW,
    );
    rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x0a, &LONG.to_le_bytes()), NOW);
    assert!(pulls(&mut rt).is_empty());
    assert_eq!(rt.snapshot(NOW)["lifecycle"]["quitPhase"], "ready");
}

#[test]
fn full_queue_rejects_only_new_ids_and_skips_completed_entries() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean(&mut rt, "bean", NOW);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 40);
    let ids: Vec<_> = (FIRST..=FIRST + 66).collect();
    for page in ids.chunks(10) {
        catalog(&mut rt, page);
    }
    let current = FIRST + 66;
    assert_eq!(pulls(&mut rt), [(current, 0)]);
    download(&mut rt, current);
    for &fid in &ids[..65] {
        download(&mut rt, fid);
    }
    download(&mut rt, FIRST);
    let device = download(&mut rt, SECOND);
    assert_eq!(device["files"][0]["synced"], true);
    assert_eq!(device["files"][0]["queued"], false);
    assert_eq!(device["files"][1]["queued"], true);
    let rejected: Value = serde_json::from_str(&rt.dispatch_json(
        &json!({"type":"device_download", "fileId": FIRST + 65}).to_string(),
        NOW,
    ))
    .unwrap();
    assert!(rejected["error"].is_string());
    assert!(pulls(&mut rt).is_empty());
    send_audio(&mut rt, &sk, current, 0, 40);
    assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
}

#[test]
fn download_all_grant_ends_at_link_loss_even_when_current_file_resumes() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    connect_simulated_bean(&mut rt, "bean", NOW);
    catalog(&mut rt, &[OLD, OLD - 1]);
    command(&mut rt, json!({"type":"device_download_all"}));
    assert_eq!(pulls(&mut rt), [(OLD, 0)]);
    interrupt(&mut rt);
    let sk = connect_simulated_bean_raw(&mut rt, "new", NOW, 0);
    assert_eq!(pulls(&mut rt), [(OLD, 0)]);
    catalog(&mut rt, &[OLD, OLD - 1]);
    send_audio(&mut rt, &sk, OLD, 0, 40);
    assert!(pulls(&mut rt).is_empty());
}

#[test]
fn deleting_queued_record_cancels_pull_until_explicit_restore() {
    use koe_engine::product::RecordOrigin;

    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        w.insert_record("pending".into(), "Bean".into(), RecordOrigin::Bean, OLD, NOW, 400)
    })
    .unwrap();
    let sk = connect_simulated_bean(&mut rt, "bean", NOW);
    catalog(&mut rt, &[OLD, OLD - 1, OLD - 2]);
    download(&mut rt, OLD - 1);
    assert_eq!(pulls(&mut rt), [(OLD - 1, 0)]);
    assert_eq!(download(&mut rt, OLD)["files"][0]["queued"], true);
    let trash = command(&mut rt, json!({"type":"trash_record","recordId":"pending"}));
    assert_eq!(trash["files"][0]["queued"], false);
    command(&mut rt, json!({"type":"purge_record","recordId":"pending"}));
    download(&mut rt, OLD - 2);
    send_audio(&mut rt, &sk, OLD - 1, 0, 40);
    assert_eq!(pulls(&mut rt), [(OLD - 2, 0)]);
    assert!(rt.store.state().is_bean_file_purged(OLD));
    download(&mut rt, OLD);
    assert!(!rt.store.state().is_bean_file_purged(OLD));
    send_audio(&mut rt, &sk, OLD - 2, 0, 40);
    assert_eq!(pulls(&mut rt), [(OLD, 0)]);
}

#[test]
fn dequeue_rechecks_purge_and_trash_even_without_catalog() {
    use koe_engine::product::RecordOrigin;

    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    connect_simulated_bean(&mut rt, "bean", NOW);
    catalog(&mut rt, &[LONG]);
    assert_eq!(pulls(&mut rt), [(LONG, 0)]);
    catalog(&mut rt, &[LONG, FIRST, SECOND, OLD]);
    for fid in [FIRST, SECOND, OLD] {
        download(&mut rt, fid);
    }
    rt.commit(|w| {
        w.record_purged_bean_file_id(FIRST);
        w.insert_record("gone".into(), "Bean".into(), RecordOrigin::Bean, SECOND, NOW, 400)?;
        w.trash_record("gone", NOW * 1000)
    })
    .unwrap();
    interrupt(&mut rt);
    connect_simulated_bean_raw(&mut rt, "new", NOW, 0);
    assert_eq!(pulls(&mut rt), [(OLD, 0)]);
}

#[test]
fn host_without_reconnect_finishes_background_before_manual_pull() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.device.test_session_mut().reconnect_on_busy = false;
    let sk = connect_simulated_bean(&mut rt, "bean", NOW);
    catalog(&mut rt, &[LONG]);
    assert_eq!(pulls(&mut rt), [(LONG, 0)]);
    catalog(&mut rt, &[LONG, FIRST]);
    let device = download(&mut rt, FIRST);
    assert_eq!(device["transferPhase"], "pulling_offline");
    assert_eq!(device["files"][1]["queued"], true);
    send_audio(&mut rt, &sk, LONG, 0, 40);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
}

#[test]
fn manual_fifo_resumes_old_head_before_second_even_without_first_slice() {
    for received in [0, 20] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        let sk = connect_simulated_bean(&mut rt, "bean", NOW);
        catalog(&mut rt, &[OLD, OLD - 1]);
        download(&mut rt, OLD);
        assert_eq!(pulls(&mut rt), [(OLD, 0)]);
        if received > 0 {
            send_audio(&mut rt, &sk, OLD, 0, received);
        }
        download(&mut rt, OLD - 1);
        interrupt(&mut rt);
        let sk = connect_simulated_bean_raw(&mut rt, "new", NOW, 0);
        assert_eq!(pulls(&mut rt), [(OLD, received * 166)]);
        assert_eq!(rt.device.test_session().transfer.expected_wire_bytes, 40 * 166);
        send_audio(&mut rt, &sk, OLD, received, 40);
        assert_eq!(pulls(&mut rt), [(OLD - 1, 0)]);
    }
}

#[test]
fn preemption_stays_visible_through_link_reset_and_handshake() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    background(&mut rt);
    download(&mut rt, FIRST);
    for (event, link) in [("disconnected", "bean"), ("connecting", "new"), ("ready", "new")] {
        let device = command(&mut rt, json!({"type":"device_event","event":event,"connectionId":link}));
        assert_eq!(device["connected"], false);
        assert_eq!(device["transferPhase"], "reconnecting");
        assert_eq!(device["transferErrorCode"], 0);
        assert!(device["state"].as_str().unwrap().contains("重新连接"));
        assert!(!device["statusDetail"].as_str().unwrap().contains("未连接"));
    }
}

#[test]
fn synced_request_does_not_interrupt_download_all_or_cancel_history() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean(&mut rt, "bean", NOW);
    catalog(&mut rt, &[FIRST, OLD, OLD - 1]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 40);
    command(&mut rt, json!({"type":"device_download_all"}));
    assert_eq!(pulls(&mut rt), [(OLD, 0)]);
    let device = download(&mut rt, FIRST);
    assert_eq!(device["files"][0]["synced"], true);
    assert_eq!(device["transferPhase"], "pulling_offline");
    send_audio(&mut rt, &sk, OLD, 0, 40);
    assert_eq!(pulls(&mut rt), [(OLD - 1, 0)]);
}

#[test]
fn trashing_or_purging_one_segment_cancels_queued_pull_while_manual_re_request_still_works() {
    use koe_engine::product::RecordOrigin;

    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean(&mut rt, "bean", NOW);
    // Two records sharing the same bean file_id (split long recording segments B1, B2) without local audio.
    rt.commit(|w| {
        for (id, ord) in [("seg-b1", 1u64), ("seg-b2", 2u64)] {
            w.insert_record(
                id.into(),
                format!("分段 {ord}"),
                RecordOrigin::Bean,
                OLD,
                NOW - 10,
                2_000,
            )?;
        }
        Ok(())
    })
    .unwrap();
    catalog(&mut rt, &[OLD - 1, OLD]);
    download(&mut rt, OLD - 1);
    assert_eq!(pulls(&mut rt), [(OLD - 1, 0)]);
    let queued = download(&mut rt, OLD);
    assert_eq!(queued["files"][1]["queued"], true);

    // Trashing just one segment (seg-b1) while seg-b2 stays live must cancel the earlier queued pull.
    let _ = command(&mut rt, json!({"type":"trash_record","recordId":"seg-b1"}));
    assert_eq!(rt.snapshot(NOW)["device"]["files"][1]["queued"], false);

    // Re-requesting OLD *after* a soft trash must enqueue and execute once OLD-1 finishes
    // (even though saving OLD-1 bumps store revision).
    let re_queued = download(&mut rt, OLD);
    assert_eq!(re_queued["files"][1]["queued"], true);
    send_audio(&mut rt, &sk, OLD - 1, 0, 40);
    assert_eq!(pulls(&mut rt), [(OLD, 0)]);
}

#[test]
fn local_staging_stall_does_not_block_preview_transcription_guard() {
    use koe_engine::product::RecordOrigin;

    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let _sk = connect_simulated_bean(&mut rt, "bean", NOW);
    rt.commit(|w| {
        w.insert_record(
            "live-preview".into(),
            "Live".into(),
            RecordOrigin::Bean,
            OLD - 1,
            NOW,
            400,
        )
    })
    .unwrap();
    catalog(&mut rt, &[OLD, OLD - 1]);
    download(&mut rt, OLD);
    assert_eq!(pulls(&mut rt), [(OLD, 0)]);
    assert!(rt.device.awaiting_bean_original(&rt.store, "live-preview"));
    // Simulate a local staging error (Suspended without disconnect or reconnect reset).
    rt.device.test_session_mut().runtime_state =
        koe_engine::session::TransferRuntimeState::Suspended {
            file_id: OLD,
            expected_wire_bytes: 40 * 166,
            retries_used: 0,
        };
    assert!(!rt.device.awaiting_bean_original(&rt.store, "live-preview"));
}

#[cfg(target_vendor = "apple")]
#[test]
fn busy_err4_reset_keeps_reconnecting_phase_across_disconnect_until_ready() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let _sk = connect_simulated_bean(&mut rt, "bean", NOW);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    // Simulate firmware err=4 busy head on first pull (no manual queue, preempting=false).
    let mut busy_head = FIRST.to_le_bytes().to_vec();
    busy_head.extend_from_slice(&u32::MAX.to_le_bytes());
    busy_head.push(4);
    let frame = build_rx_frame(0x1A, 0x07, &busy_head);
    rt.ingest_ble_chunk(&frame, NOW);
    assert_eq!(rt.snapshot(NOW)["device"]["transferPhase"], "reconnecting");
    let after_disc = command(
        &mut rt,
        json!({"type":"device_event","event":"disconnected","connectionId":"bean"}),
    );
    assert_eq!(after_disc["transferPhase"], "reconnecting");
}

#[test]
fn auto_download_setting_is_durable_and_does_not_gate_manual_pulls() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let dev = rt.snapshot(NOW)["device"].clone();
    assert_eq!(dev["autoDownload"], true);
    let off = command(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":false}),
    );
    assert_eq!(off["autoDownload"], false);
    assert_eq!(dev["autoConnect"], off["autoConnect"]);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST, SECOND, OLD]);
    assert_eq!(rt.snapshot(NOW)["device"]["autoDownload"], false);
    assert!(pulls(&mut rt).is_empty());
    download(&mut rt, SECOND);
    assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
    send_audio(&mut rt, &sk, SECOND, 0, 40);
    assert!(pulls(&mut rt).is_empty());
    command(&mut rt, json!({"type":"device_download_all"}));
    for id in [FIRST, OLD] {
        assert_eq!(pulls(&mut rt), [(id, 0)]);
        send_audio(&mut rt, &sk, id, 0, 40);
    }
    catalog(&mut rt, &[LONG]);
    assert!(pulls(&mut rt).is_empty());
    command(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":true}),
    );
    rt.poll_timers(5, NOW);
    assert_eq!(pulls(&mut rt), [(LONG, 0)]);
}

#[test]
fn auto_download_off_completes_the_in_flight_file_without_starting_another() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST, SECOND]);
    assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
    command(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":false}),
    );
    send_audio(&mut rt, &sk, SECOND, 0, 40);
    assert!(pulls(&mut rt).is_empty());
    assert_eq!(rt.store.query_headers(RecordQuery::All).len(), 1);
}

#[test]
fn catalog_history_is_scoped_to_identified_devices_and_only_full_lists() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST, SECOND]);
    let snapshot = rt.snapshot(NOW);
    let history = &snapshot["device"]["catalogHistory"];
    assert_eq!(history["knownCount"], 2);
    assert_eq!(history["current"], true);
    assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
    send_audio(&mut rt, &sk, SECOND, 0, 40);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    interrupt(&mut rt);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let snapshot = rt.snapshot(NOW);
    assert_eq!(snapshot["device"]["catalogHistory"]["current"], false);
    let telemetry = common::build_telemetry_rx_with(b"D3200COLLAR00002", 8, 0, 0);
    common::connect_simulated_bean_raw(&mut rt, "bean", NOW, Some(&telemetry), false, false);
    assert!(rt.snapshot(NOW)["device"]["catalogHistory"].is_null());
    catalog(&mut rt, &[OLD]);
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
        1
    );
    interrupt(&mut rt);
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &(1..=10).map(|i| OLD - i).collect::<Vec<_>>());
    let snap = rt.snapshot(NOW);
    let last = &snap["device"]["catalogHistory"];
    assert_eq!(last["current"], false);
    assert_eq!(last["notListedCount"], 0);
    catalog(&mut rt, &[]);
    let snap = rt.snapshot(NOW);
    let h = &snap["device"]["catalogHistory"];
    assert_eq!(h["current"], true);
    assert_eq!(h["notListedCount"], 2);
    assert_eq!(h["neverSavedCount"], 1);
    assert_eq!(h["knownCount"], 12);
    let second = h["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == SECOND)
        .unwrap();
    assert_eq!(second["saved"], true);
    assert!(second["recordId"].is_string());
}

#[test]
fn catalog_history_ignores_malformed_lists_and_locally_deleted_originals() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 40);
    rt.ingest_ble_chunk(&build_rx_frame(0x1b, 0x0e, &[1, 0, 2]), NOW);
    let snap = rt.snapshot(NOW);
    assert_eq!(snap["device"]["catalogHistory"]["current"], false);
    assert_eq!(snap["device"]["catalogHistory"]["notListedCount"], 0);
    catalog(&mut rt, &[]);
    interrupt(&mut rt);
    let snap = rt.snapshot(NOW);
    let history = &snap["device"]["catalogHistory"];
    assert_eq!(history["entries"][0]["status"], "上次未列出 · 曾保存到本机");
    let id = history["entries"][0]["recordId"].as_str().unwrap();
    for action in ["trash_record", "purge_record"] {
        let dev = command(&mut rt, json!({"type":action,"recordId":id}));
        assert_eq!(dev["catalogHistory"]["knownCount"], 0);
        assert_eq!(dev["catalogHistory"]["notListedCount"], 0);
    }
}

#[test]
fn catalog_history_excludes_originals_trashed_before_first_listing() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        w.insert_record(
            "gone".into(),
            "Bean".into(),
            koe_engine::product::RecordOrigin::Bean,
            FIRST,
            NOW,
            800,
        )?;
        w.trash_record("gone", NOW * 1000)
    })
    .unwrap();
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
        0
    );
    catalog(&mut rt, &[]);
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["notListedCount"],
        0
    );
    rt.commit(|w| w.restore_record("gone")).unwrap();
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
        1
    );
}

#[test]
fn catalog_history_same_number_on_another_device_requires_its_own_receipt() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 40);
    let snap = rt.snapshot(NOW);
    let original = &snap["device"]["catalogHistory"]["entries"][0];
    assert_eq!(original["saved"], true);
    command(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":false}),
    );
    interrupt(&mut rt);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_other_bean(&mut rt);
    catalog(&mut rt, &[FIRST]);
    let dev = &rt.snapshot(NOW)["device"];
    let other = &dev["catalogHistory"]["entries"][0];
    assert_eq!(other["saved"], false);
    assert!(other["recordId"].is_null());
    assert_eq!(dev["files"][0]["synced"], false);
    download(&mut rt, FIRST);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 40);
    let snap = rt.snapshot(NOW);
    let checked = &snap["device"]["catalogHistory"]["entries"][0];
    assert_eq!(checked["saved"], true);
    assert_eq!(checked["recordId"], original["recordId"]);
    assert_eq!(rt.store.query_headers(RecordQuery::All).len(), 1);

    // Both receipts now identify the same local audio. Restore from trash
    // must work until expiry, then neither device should flag it as missing.
    let id = checked["recordId"].as_str().unwrap();
    command(&mut rt, json!({"type":"trash_record","recordId":id}));
    let restored = command(&mut rt, json!({"type":"restore_record","recordId":id}));
    assert_eq!(restored["catalogHistory"]["entries"][0]["recordId"], id);
    command(&mut rt, json!({"type":"trash_record","recordId":id}));
    rt.poll_timers(250, NOW + 31 * 86_400);
    assert!(rt.record(id).is_none());
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
        0
    );
    interrupt(&mut rt);
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[]);
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
        0
    );
}

#[test]
fn auto_download_off_resumes_only_the_interrupted_file_on_a_new_link() {
    for download_all in [false, true] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
        let pause = json!({"type":"set_bean_auto_download","enabled":false});
        if download_all {
            command(&mut rt, pause.clone());
        }
        catalog(&mut rt, &[FIRST, SECOND]);
        if download_all {
            command(&mut rt, json!({"type":"device_download_all"}));
        } else {
            command(&mut rt, pause);
        }
        assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
        send_audio(&mut rt, &sk, SECOND, 0, 20);
        interrupt(&mut rt);
        let sk = connect_simulated_bean_raw(&mut rt, "reconnected", NOW, 0);
        assert_eq!(
            pulls(&mut rt),
            [(SECOND, 20 * 166)],
            "download_all={download_all}"
        );
        catalog(&mut rt, &[FIRST, SECOND]);
        send_audio(&mut rt, &sk, SECOND, 20, 40);
        assert_eq!(rt.query_headers(RecordQuery::All).len(), 1);
        assert!(pulls(&mut rt).is_empty());
    }
}

fn connect_other_bean(rt: &mut KoeRuntime) -> [u8; 32] {
    let telemetry = common::build_telemetry_rx_with(b"D3200COLLAR00002", 8, 0, 0);
    common::connect_simulated_bean_raw(rt, "bean", NOW, Some(&telemetry), false, false)
}

#[test]
fn bean_identity_new_link_does_not_inherit_suspended_pulls_or_manual_queue() {
    for manual in [false, true] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
        catalog(&mut rt, &[FIRST, SECOND]);
        assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
        command(
            &mut rt,
            json!({"type":"set_bean_auto_download","enabled":false}),
        );
        if manual {
            download(&mut rt, SECOND);
            download(&mut rt, FIRST);
        }
        send_audio(&mut rt, &sk, SECOND, 0, 20);
        interrupt(&mut rt);
        // The new handshake precedes fresh telemetry. The previous serial is stale.
        let other = common::connect_simulated_bean_raw(&mut rt, "bean", NOW, None, false, false);
        assert_eq!(
            pulls(&mut rt),
            [],
            "no pull until this link supplies a serial"
        );
        let telemetry = common::build_telemetry_rx_with(b"D3200COLLAR00002", 8, 0, 0);
        rt.ingest_ble_chunk(&telemetry, NOW);
        catalog(&mut rt, &[FIRST, SECOND]);
        assert!(pulls(&mut rt).is_empty());
        download(&mut rt, SECOND);
        assert_eq!(pulls(&mut rt), [(SECOND, 0)]);
        send_audio(&mut rt, &other, SECOND, 0, 40);
        assert!(
            pulls(&mut rt).is_empty(),
            "the first device owns the queued pull"
        );
        interrupt(&mut rt);
        connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
        catalog(&mut rt, &[SECOND]);
        download(&mut rt, SECOND);
        assert_eq!(pulls(&mut rt), [(SECOND, 20 * 166)]);
    }
}

#[test]
fn bean_identity_disk_progress_and_marks_are_scoped_after_reopen() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 20);
    interrupt(&mut rt);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let other = connect_other_bean(&mut rt);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    assert_eq!(rt.device.test_session().transfer.mark_count, 0);
    send_audio(&mut rt, &other, FIRST, 0, 12);
    interrupt(&mut rt);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 20 * 166)]);
    assert_eq!(rt.device.test_session().transfer.mark_count, 1);
    interrupt(&mut rt);
    connect_other_bean(&mut rt);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 12 * 166)]);
}

#[test]
fn bean_identity_unattributed_progress_is_never_adopted_by_another_link() {
    let dir = Sandbox::new();
    let staging = dir.0.join(".bean-pull-staging");
    fs::create_dir_all(&staging).unwrap();
    let legacy = staging.join(format!("{FIRST}.part"));
    let bytes = vec![33; 20 * OPUS_FRAME_BYTES];
    fs::write(&legacy, &bytes).unwrap();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let unknown = common::build_telemetry_rx_with(b"0000000000000000", 8, 0, 0);
    let sk = common::connect_simulated_bean_raw(&mut rt, "bean", NOW, Some(&unknown), false, false);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 10);
    interrupt(&mut rt);
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    assert!(pulls(&mut rt).is_empty());
    catalog(&mut rt, &[FIRST]);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    assert_eq!(fs::read(legacy).unwrap(), bytes);
}

#[test]
fn bean_identity_long_recording_does_not_claim_another_devices_number() {
    use koe_client_services::recording_assets::opus_path;

    for (second_duration, different_audio) in
        [(400, false), (600, false), (800, true), (800, false)]
    {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        rt.set_offline_all_day_min_duration_ms(600);
        let first_id = save_first_on_original_bean(&mut rt);
        let first_note = rt.store.voice_note_for_record(&first_id).unwrap().clone();
        let first_path = opus_path(&dir.0, &first_id).unwrap();
        let first_audio = fs::read(&first_path).unwrap();
        let sk = connect_other_bean(&mut rt);
        rt.ingest_ble_chunk(
            &build_catalog_1b0e_rx(&[(FIRST, second_duration, NOW as u32)]),
            NOW,
        );
        assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
        let slices = second_duration / 20;
        let mut packet = REAL_OPUS_20MS_440HZ_PACKET;
        if different_audio {
            packet[8] ^= 1;
        }
        let receive = |rt: &mut KoeRuntime, sk: &[u8; 32]| {
            rt.ingest_ble_chunk(&build_head_rx(sk, FIRST, slices * 166, &KEY, &NONCE), NOW);
            rt.ingest_ble_chunk(
                &build_encrypted_custom_slices_rx(&KEY, &NONCE, 0, slices, &packet, None),
                NOW,
            );
            rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x0a, &FIRST.to_le_bytes()), NOW);
        };
        receive(&mut rt, &sk);
        assert_eq!(
            rt.query_headers(RecordQuery::All).len(),
            2,
            "{:?}",
            rt.error_str()
        );
        let snap = rt.snapshot(NOW);
        let other_id = snap["device"]["catalogHistory"]["entries"][0]["recordId"]
            .as_str()
            .unwrap();
        assert_ne!(first_id, other_id);
        let note = rt.store.voice_note_for_record(other_id).cloned();
        assert_eq!(note.is_some(), second_duration >= 600);
        if let Some(note) = &note {
            assert_ne!(note.batch_id, first_note.batch_id);
        }
        catalog(&mut rt, &[SECOND]);
        assert_eq!(
            pulls(&mut rt),
            [(SECOND, 0)],
            "subsequent downloads still work"
        );
        interrupt(&mut rt);
        drop(rt);
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        let sk = connect_other_bean(&mut rt);
        rt.ingest_ble_chunk(
            &build_catalog_1b0e_rx(&[(FIRST, second_duration, NOW as u32)]),
            NOW,
        );
        assert!(pulls(&mut rt).is_empty());
        let snap = rt.snapshot(NOW);
        let listed = snap["device"]["catalogHistory"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == FIRST)
            .unwrap();
        assert_eq!(listed["recordId"], other_id);
        assert_eq!(listed["saved"], true);
        // A repeated transfer must still reuse B's cuts under the default
        // duration threshold, even when both notes contain identical audio.
        rt.device
            .test_session_mut()
            .begin_offline_pull(FIRST, second_duration);
        receive(&mut rt, &sk);
        assert_eq!(rt.query_headers(RecordQuery::All).len(), 2);
        assert!(rt.error_str().is_none(), "{:?}", rt.error_str());
        assert_eq!(rt.store.voice_note_for_record(other_id), note.as_ref());
        interrupt(&mut rt);
        connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
        catalog(&mut rt, &[FIRST]);
        assert!(pulls(&mut rt).is_empty());
        assert_eq!(
            rt.snapshot(NOW)["device"]["catalogHistory"]["entries"][0]["recordId"],
            first_id
        );
        assert_eq!(rt.store.voice_note_for_record(&first_id), Some(&first_note));
        assert_eq!(fs::read(first_path).unwrap(), first_audio);
    }
}

#[test]
fn bean_identity_duplicate_terminal_page_does_not_erase_the_full_listing() {
    for tail in [vec![], vec![FIRST]] {
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        command(
            &mut rt,
            json!({"type":"set_bean_auto_download","enabled":false}),
        );
        connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
        catalog(&mut rt, &(1..=10).map(|i| OLD - i).collect::<Vec<_>>());
        catalog(&mut rt, &tail);
        assert_eq!(
            rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
            10 + tail.len()
        );
        catalog(&mut rt, &tail);
        let device = &rt.snapshot(NOW)["device"];
        assert_eq!(device["catalogHistory"]["notListedCount"], 0);
        assert_eq!(device["files"].as_array().unwrap().len(), 10 + tail.len());
        command(&mut rt, json!({"type":"device_refresh"}));
        catalog(&mut rt, &tail);
        assert_eq!(
            rt.snapshot(NOW)["device"]["catalogHistory"]["notListedCount"],
            10
        );
    }
}

fn save_first_on_original_bean(rt: &mut KoeRuntime) -> String {
    let sk = connect_simulated_bean_raw(rt, "bean", NOW, 0);
    catalog(rt, &[FIRST]);
    assert_eq!(pulls(rt), [(FIRST, 0)]);
    send_audio(rt, &sk, FIRST, 0, 40);
    let id = rt.query_headers(RecordQuery::All)[0].id().to_owned();
    interrupt(rt);
    id
}

#[test]
fn catalog_purge_protects_only_its_device_across_restarts_and_another_manual_download() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let id = save_first_on_original_bean(&mut rt);
    command(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":false}),
    );
    command(&mut rt, json!({"type":"trash_record","recordId":id}));
    command(&mut rt, json!({"type":"purge_record","recordId":id}));
    drop(rt);

    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_other_bean(&mut rt);
    catalog(&mut rt, &[FIRST]);
    catalog(&mut rt, &[]);
    let snap = rt.snapshot(NOW);
    let other = &snap["device"]["catalogHistory"];
    assert_eq!(other["knownCount"], 1);
    assert_eq!(other["neverSavedCount"], 1);
    assert!(other["entries"][0]["recordId"].is_null());
    catalog(&mut rt, &[FIRST]);
    download(&mut rt, FIRST);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 40);
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["entries"][0]["saved"],
        true
    );
    interrupt(&mut rt);
    drop(rt);

    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[]);
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
        0
    );
    catalog(&mut rt, &[FIRST]);
    command(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":true}),
    );
    assert!(pulls(&mut rt).is_empty());
}

#[test]
fn catalog_purge_preserves_another_record_with_the_same_number() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let id = save_first_on_original_bean(&mut rt);
    let sk = connect_other_bean(&mut rt);
    rt.ingest_ble_chunk(&build_catalog_1b0e_rx(&[(FIRST, 400, NOW as u32)]), NOW);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    rt.ingest_ble_chunk(&build_head_rx(&sk, FIRST, 20 * 166, &KEY, &NONCE), NOW);
    rt.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(&KEY, &NONCE, 0, 20, &REAL_OPUS_20MS_440HZ_PACKET, None),
        NOW,
    );
    rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x0a, &FIRST.to_le_bytes()), NOW);
    assert_eq!(rt.query_headers(RecordQuery::All).len(), 2);
    let snap = rt.snapshot(NOW);
    let other_id = snap["device"]["catalogHistory"]["entries"][0]["recordId"]
        .as_str()
        .unwrap();
    assert_ne!(other_id, id);
    command(&mut rt, json!({"type":"trash_record","recordId":id}));
    let dev = command(&mut rt, json!({"type":"empty_trash"}));
    assert_eq!(dev["catalogHistory"]["entries"][0]["recordId"], other_id);
    interrupt(&mut rt);
    drop(rt);

    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let sk = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST]);
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
        0
    );
    assert!(pulls(&mut rt).is_empty());
    download(&mut rt, FIRST);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
    send_audio(&mut rt, &sk, FIRST, 0, 40);
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["entries"][0]["recordId"],
        id
    );
    assert_eq!(rt.query_headers(RecordQuery::All).len(), 2);
}

#[test]
fn catalog_purge_without_a_device_receipt_keeps_the_legacy_download_guard() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        w.record_purged_bean_file_id(FIRST);
        Ok(())
    })
    .unwrap();
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST]);
    assert!(pulls(&mut rt).is_empty());
    assert_eq!(
        rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
        0
    );
    download(&mut rt, FIRST);
    assert_eq!(pulls(&mut rt), [(FIRST, 0)]);
}

#[test]
fn catalog_retry_keeps_prior_history_until_a_fresh_complete_listing() {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    command(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":false}),
    );
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    catalog(&mut rt, &[FIRST, SECOND]);
    interrupt(&mut rt);
    drop(rt);

    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    let files: Vec<_> = (FIRST..FIRST + 10)
        .map(|id| (id, 800, NOW as u32))
        .collect();
    let first_page = build_catalog_1b0e_rx(&files);
    rt.ingest_ble_chunk(&first_page, NOW);
    rt.poll_timers(3_000, NOW + 3);
    rt.ingest_ble_chunk(&build_catalog_1b0e_rx(&[(OLD, 800, NOW as u32)]), NOW + 3);
    let snap = rt.snapshot(NOW + 3);
    let history = &snap["device"]["catalogHistory"];
    assert_eq!(history["current"], false);
    assert_eq!(history["knownCount"], 2);
    assert_eq!(history["notListedCount"], 0);

    rt.ingest_ble_chunk(&first_page, NOW + 4);
    rt.ingest_ble_chunk(&build_catalog_1b0e_rx(&[]), NOW + 4);
    let snap = rt.snapshot(NOW + 4);
    let history = &snap["device"]["catalogHistory"];
    assert_eq!(history["current"], true);
    assert_eq!(history["knownCount"], 10);
    assert_eq!(history["notListedCount"], 0);
}
