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
    let ids: Vec<_> = (FIRST..=FIRST + 65).collect();
    for page in ids.chunks(10) {
        catalog(&mut rt, page);
    }
    let current = FIRST + 65;
    assert_eq!(pulls(&mut rt), [(current, 0)]);
    download(&mut rt, current);
    for &fid in &ids[..64] {
        download(&mut rt, fid);
    }
    let device = download(&mut rt, SECOND);
    assert_eq!(device["files"][0]["synced"], true);
    assert_eq!(device["files"][0]["queued"], false);
    assert_eq!(device["files"][1]["queued"], true);
    let rejected: Value = serde_json::from_str(&rt.dispatch_json(
        &json!({"type":"device_download", "fileId": FIRST + 64}).to_string(),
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
