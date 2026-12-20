#![allow(clippy::unwrap_used)]

use koe_engine::dji::duml::DjiChannelMode;
use koe_runtime::{KoeRuntime, MicrophonePcmChunk, RecordQuery};
use serde_json::{json, Value};
use std::fs;

use super::common::{
    connect_dji_ready, finish_live_dji_quicknote, make_pcm16_wav, open_rt, packet, send,
    start_live_dji_quicknote, status_packet, volume_json, wait_for_import, TxSpec, NOW,
};

struct Temp(std::path::PathBuf, #[allow(dead_code)] super::common::Temp);
impl Temp {
    fn new() -> Self {
        let inner = super::common::Temp::new("koe-dji-w2");
        let root = inner.0.clone();
        Self(root, inner)
    }
}
impl std::ops::Deref for Temp {
    type Target = std::path::PathBuf;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn tx_packet(charging: bool, internal_recording: bool) -> Vec<u8> {
    status_packet(
        DjiChannelMode::Mono,
        false,
        &[TxSpec { slot: 0, charging, internal_recording, ..Default::default() }],
    )
}

fn record_live_dji_quicknote(rt: &mut KoeRuntime, start_sec: u64, duration_sec: u64) -> String {
    let (record_id, session_id, total_chunks) =
        start_live_dji_quicknote(rt, start_sec, duration_sec, 1200);
    finish_live_dji_quicknote(rt, &record_id, &session_id, total_chunks, start_sec + duration_sec);
    record_id
}

#[test]
fn tx_button_toggles_desktop_quicknote_and_guards_meeting_and_offline() {
    let tmp = Temp::new();
    let mut rt = open_rt(&tmp.0);
    connect_dji_ready(&mut rt);

    // 1. Initial observation with internal_recording=true must NOT spuriously start QuickNote.
    let initial = packet(&mut rt, &tx_packet(false, true));
    assert!(initial["activeCapture"].is_null());
    assert!(initial["microphone"].is_null());

    // Transition true -> false when no TX-triggered QuickNote is active does nothing.
    let idle_after_stop = packet(&mut rt, &tx_packet(false, false));
    assert!(idle_after_stop["activeCapture"].is_null());

    // 2. Live transition false -> true starts a desktop QuickNote using DJI input.
    let started = packet(&mut rt, &tx_packet(false, true));
    assert_eq!(started["activeCapture"]["mode"], "quick_note");
    assert_eq!(started["microphone"]["inputId"], "2CA3:4015");
    assert_eq!(started["microphone"]["phase"], "starting");

    let rec_id = started["microphone"]["recordId"]
        .as_str()
        .unwrap()
        .to_owned();
    let sess_id = started["microphone"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    send(
        &mut rt,
        json!({
            "type": "microphone_started",
            "recordId": rec_id,
            "sessionId": sess_id,
            "lane": "microphone",
            "sampleRate": 16_000
        }),
    );
    let samples = vec![500i16; 4_000];
    let receipt = rt.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &rec_id,
        session_id: &sess_id,
        lane: "microphone",
        sequence: 0,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: NOW + 1,
    });
    assert_eq!(receipt.next_sequence, 1);

    // 3. Live transition true -> false stops that TX-triggered QuickNote.
    let stopped = packet(&mut rt, &tx_packet(false, false));
    assert_eq!(stopped["microphone"]["phase"], "stopping");
    send(
        &mut rt,
        json!({
            "type": "microphone_stopped",
            "recordId": rec_id,
            "sessionId": sess_id,
            "lane": "microphone",
            "sequence": 1,
            "epoch": 0
        }),
    );
    let saved = rt.snapshot(NOW + 2);
    assert!(saved["activeCapture"].is_null());
    let saved_rec = rt.record(&rec_id).unwrap();
    assert_eq!(saved_rec.mode, koe_engine::product::RecordMode::QuickNote);
    assert_eq!(saved_rec.title, "DJI TX1 闪记");

    // 4. Guard: active Meeting must NOT be interrupted or stopped by TX button toggles.
    let mtg = send(
        &mut rt,
        json!({"type": "start_capture_mode", "mode": "meeting", "stayOnPage": true}),
    );
    assert_eq!(mtg["activeCapture"]["mode"], "meeting");
    let mtg_id = mtg["microphone"]["recordId"].as_str().unwrap().to_owned();
    let mtg_sess = mtg["microphone"]["sessionId"].as_str().unwrap().to_owned();
    send(
        &mut rt,
        json!({
            "type": "microphone_started",
            "recordId": mtg_id,
            "sessionId": mtg_sess,
            "lane": "microphone",
            "sampleRate": 16_000
        }),
    );
    let during_start = packet(&mut rt, &tx_packet(false, true));
    assert_eq!(during_start["activeCapture"]["mode"], "meeting");
    assert_eq!(during_start["microphone"]["recordId"], mtg_id);
    assert_eq!(during_start["microphone"]["phase"], "recording");
    let during_stop = packet(&mut rt, &tx_packet(false, false));
    assert_eq!(during_stop["activeCapture"]["mode"], "meeting");
    assert_eq!(during_stop["microphone"]["phase"], "recording");

    // Cancel the meeting to return to idle.
    send(&mut rt, json!({"type": "capture_action", "action": "cancel"}));
    send(
        &mut rt,
        json!({
            "type": "microphone_stopped",
            "recordId": mtg_id,
            "sessionId": mtg_sess,
            "lane": "microphone",
            "sequence": 0,
            "epoch": 0
        }),
    );

    // 5. Guard: disabling txQuickNoteSyncEnabled prevents TX button from starting QuickNote.
    let disabled = send(
        &mut rt,
        json!({"type": "configure_dji", "txQuickNoteSync": false}),
    );
    assert_eq!(disabled["dji"]["txQuickNoteSyncEnabled"], false);
    let no_start = packet(&mut rt, &tx_packet(false, true));
    assert!(no_start["activeCapture"].is_null());
    packet(&mut rt, &tx_packet(false, false));

    // Re-enable, then test guard when TX is charging (!dji_ready).
    send(
        &mut rt,
        json!({"type": "configure_dji", "txQuickNoteSync": true}),
    );
    packet(&mut rt, &tx_packet(true, false));
    let charging_rec = packet(&mut rt, &tx_packet(true, true));
    assert!(charging_rec["activeCapture"].is_null());
}

#[test]
fn charging_case_routes_short_to_quicknote_and_long_to_allday_and_promotes_to_meeting() {
    let tmp = Temp::new();
    let case = Temp::new();
    let short_name = "TX01_MIC001_20260101_080500_orig.wav";
    let long_name_1 = "TX01_MIC002_20260101_081500_orig.wav";
    let long_name_2 = "TX01_MIC003_20260101_090000_orig.wav";

    // Threshold overridden to 2_000 ms: 1s -> QuickNote; 2s and 3s -> AllDay.
    fs::write(case.0.join(short_name), make_pcm16_wav(8_000, 1, 100)).unwrap();
    fs::write(case.0.join(long_name_1), make_pcm16_wav(8_000, 2, 200)).unwrap();
    fs::write(case.0.join(long_name_2), make_pcm16_wav(8_000, 3, 300)).unwrap();

    let mut rt = open_rt(&tmp.0);
    rt.set_dji_import_all_day_threshold_ms(2_000);
    send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-route",
                "label": "NO NAME",
                "mountPath": case.0,
                "isRemovable": true,
                "relativeWavPaths": [short_name, long_name_1, long_name_2]
            }]
        }),
    );
    send(
        &mut rt,
        json!({"type": "dji_action", "action": "import_volume", "volumeId": "case-route"}),
    );
    let done = wait_for_import(&mut rt);
    assert_eq!(done["dji"]["volumes"][0]["lastImportedCount"], 3);
    assert_eq!(done["records"].as_array().unwrap().len(), 3);

    let short_rec = rt
        .query_records(RecordQuery::All).into_iter()
        .find(|r| r.title.contains("080500"))
        .unwrap()
        .clone();
    let long_rec_1 = rt
        .query_records(RecordQuery::All).into_iter()
        .find(|r| r.title.contains("081500"))
        .unwrap()
        .clone();
    let long_rec_2 = rt
        .query_records(RecordQuery::All).into_iter()
        .find(|r| r.title.contains("090000"))
        .unwrap()
        .clone();

    assert_eq!(short_rec.mode, koe_engine::product::RecordMode::QuickNote);
    assert!(short_rec.all_day.is_none());
    assert!(short_rec.is_quick_note_inbox());

    assert_eq!(long_rec_1.mode, koe_engine::product::RecordMode::AllDay);
    assert_eq!(
        long_rec_1.all_day.as_ref().map(|s| (s.run_id.as_str(), s.ordinal)),
        Some(("dji-day-20260101", 1))
    );
    assert_eq!(long_rec_2.mode, koe_engine::product::RecordMode::AllDay);
    assert_eq!(
        long_rec_2.all_day.as_ref().map(|s| (s.run_id.as_str(), s.ordinal)),
        Some(("dji-day-20260101", 2))
    );

    // Promote imported AllDay segment to Meeting and verify all_day cleared & persists.
    // (Pure duration thresholds covered by koe-engine::dji_duml.)
    let promoted = send(
        &mut rt,
        json!({"type": "promote_record_to_meeting", "recordId": long_rec_1.aggregate.recording_id}),
    );
    assert!(promoted["error"].is_null(), "{promoted}");
    drop(rt);
    let rt = open_rt(&tmp);
    let persisted = rt.record(&long_rec_1.aggregate.recording_id).unwrap();
    assert_eq!(persisted.mode, koe_engine::product::RecordMode::Meeting);
    assert!(persisted.all_day.is_none());
}

#[test]
fn charging_case_deduplicates_overlapping_live_recording_and_preserves_tail_extension() {
    let tmp = Temp::new();
    let case = Temp::new();
    let mut rt = open_rt(&tmp.0);
    connect_dji_ready(&mut rt);
    packet(&mut rt, &tx_packet(false, false));

    // Record a 5-second live desktop DJI QuickNote starting at 2026-01-01 08:00:00 +08:00 (NOW).
    let live_id = record_live_dji_quicknote(&mut rt, NOW, 5);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
    assert_eq!(rt.record(&live_id).unwrap().aggregate.duration_ms, 5_000);

    // TX onboard WAV started at the same time (08:00:00) but continued for 20s (15s walk-away tail!).
    let overlap_wav = "TX01_MIC001_20260101_080000_orig.wav";
    fs::write(case.0.join(overlap_wav), make_pcm16_wav(8_000, 20, 777)).unwrap();
    let second = "TX02_MIC001_20260101_080001_orig.wav";
    fs::write(case.0.join(second), make_pcm16_wav(8_000, 4, 222)).unwrap();
    // Separate non-overlapping WAV at 08:10:00 (4s) must still import as a new QuickNote.
    let separate_wav = "TX01_MIC002_20260101_081000_orig.wav";
    fs::write(case.0.join(separate_wav), make_pcm16_wav(8_000, 4, 888)).unwrap();

    send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-dedup",
                "label": "NO NAME",
                "mountPath": case.0,
                "isRemovable": true,
                "relativeWavPaths": [overlap_wav, second, separate_wav]
            }]
        }),
    );
    send(
        &mut rt,
        json!({"type": "dji_action", "action": "import_volume", "volumeId": "case-dedup"}),
    );
    let done = wait_for_import(&mut rt);
    assert_eq!(done["dji"]["volumes"][0]["lastImportedCount"], 3);
    assert_eq!(done["dji"]["volumes"][0]["lastFailedCount"], 0);

    // Must have 2 records total (existing live record + separate WAV), NOT 3!
    assert_eq!(rt.query_records(RecordQuery::All).len(), 2);

    let live_rec = rt.record(&live_id).unwrap();
    assert_eq!(live_rec.aggregate.duration_ms, 20_000);
    let backup_lane = live_rec
        .capture_lanes
        .iter()
        .find(|l| l.lane == "dji_backup")
        .expect("dji_backup lane attached");
    assert_eq!(backup_lane.duration_ms, 20_000);
    let backup_asset_id = backup_lane.asset_id.clone().unwrap();
    assert!(backup_asset_id.starts_with("import-"));
    assert!(
        backup_lane
            .interruption
            .as_deref()
            .unwrap_or("")
            .contains("尾段"),
        "expected tail recovery note, got {:?}",
        backup_lane.interruption
    );

    // Playback exposes both microphone and dji_backup lanes and allows switching!
    let opened = send(&mut rt, json!({"type": "select_record", "recordId": live_id}));
    assert_eq!(opened["detail"]["source"], "DJI Mic Mini 2S");
    let lane_ids: Vec<_> = opened["playback"]["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert!(lane_ids.contains(&"dji_backup_tx2"));
    assert!(lane_ids.contains(&"microphone"));
    assert!(lane_ids.contains(&"dji_backup"));
    let switched = send(
        &mut rt,
        json!({"type": "select_playback_lane", "lane": "dji_backup_tx2"}),
    );
    assert!(switched["error"].is_null());
    assert_eq!(switched["playback"]["lane"], "dji_backup_tx2");

    // Re-importing the same volume must recognize the attached backup and skip it (no duplicate).
    send(
        &mut rt,
        json!({"type": "dji_action", "action": "import_volume", "volumeId": "case-dedup"}),
    );
    let repeated = wait_for_import(&mut rt);
    assert_eq!(repeated["dji"]["volumes"][0]["lastImportedCount"], 0);
    assert_eq!(repeated["dji"]["volumes"][0]["lastSkippedCount"], 3);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 2);

    // Reopening workspace preserves dji_backup lane and does NOT delete its audio as orphan.
    drop(rt);
    let rt = open_rt(&tmp.0);
    let reopened = rt.record(&live_id).unwrap();
    let second_asset = reopened.capture_lanes.iter().find(|lane| lane.lane == "dji_backup_tx2").unwrap().asset_id.as_ref().unwrap();
    assert!(tmp.0.join("audio").join(format!("{second_asset}.wav")).is_file());
    assert!(reopened
        .capture_lanes
        .iter()
        .any(|l| l.lane == "dji_backup" && l.asset_id.as_deref() == Some(&backup_asset_id)));
    assert!(tmp
        .0
        .join("audio")
        .join(format!("{backup_asset_id}.wav"))
        .is_file());
}

#[test]
fn legacy_slotless_tx2_accepts_a_later_tx1_backup() {
    let tmp = Temp::new();
    let case = Temp::new();
    let mut rt = open_rt(&tmp.0);
    connect_dji_ready(&mut rt);
    packet(&mut rt, &tx_packet(false, false));
    let id = record_live_dji_quicknote(&mut rt, NOW, 5);
    let import = |rt: &mut KoeRuntime, name: &str, sample| {
        fs::write(case.0.join(name), make_pcm16_wav(8_000, 5, sample)).unwrap();
        send(rt, json!({"type":"dji_volumes_changed","volumes":[{
            "volumeId":"case","label":"DJI","mountPath":case.0,
            "isRemovable":true,"relativeWavPaths":[name]}]}));
        send(rt, json!({"type":"dji_action","action":"import_volume","volumeId":"case"}));
        wait_for_import(rt);
    };
    import(&mut rt, "TX02_MIC001_20260101_080000_orig.wav", 123);
    drop(rt);

    // Pre-upgrade stores named even a TX2 backup dji_backup and had no slot metadata.
    let json = {
        let store = koe_client_services::product_store::ProductStore::open(&tmp.0).unwrap();
        store
            .export_json()
            .unwrap()
            .replace("dji_backup_tx2", "dji_backup")
    };
    for name in [
        "workspace.db",
        "workspace.db-wal",
        "workspace.db-shm",
        "product-workspace.json.bak",
    ] {
        let _ = fs::remove_file(tmp.0.join(name));
    }
    fs::write(tmp.0.join("product-workspace.json"), json).unwrap();
    let prefs = tmp.0.join("dji-preferences.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&prefs).unwrap()).unwrap();
    saved["importedTxMeta"] = json!({});
    fs::write(prefs, serde_json::to_vec(&saved).unwrap()).unwrap();

    let mut rt = open_rt(&tmp.0);
    import(&mut rt, "TX01_MIC002_20260101_080000_orig.wav", 456);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 1);
    let record = rt.record(&id).unwrap();
    assert!(record.capture_lanes.iter().any(|l| l.lane == "dji_backup_tx1"));
    assert!(record.capture_lanes.iter().any(|l| l.lane == "dji_backup"));
}

#[test]
fn safe_cleanup_enforces_three_checks_and_never_deletes_unverified_files() {
    use std::os::unix::fs::symlink;

    let tmp = Temp::new();
    let case = Temp::new();
    let outside = Temp::new();
    let mut rt = open_rt(&tmp.0);
    connect_dji_ready(&mut rt);
    packet(&mut rt, &tx_packet(false, false));

    // Create a live desktop recording at NOW (08:00:00, 5s) so one WAV attaches as dji_backup.
    let _live_id = record_live_dji_quicknote(&mut rt, NOW, 5);

    let f_backup = "TX02_MIC001_20260101_080000_orig.wav";
    let f_standalone = "TX01_MIC002_20260101_081500_orig.wav";
    let f_corrupted_local = "TX01_MIC003_20260101_082000_orig.wav";
    let f_trashed = "TX01_MIC004_20260101_082500_orig.wav";
    let f_swapped_local = "TX01_MIC007_20260101_082700_orig.wav";
    let f_unimported = "TX01_MIC005_20260101_083000_orig.wav";
    let f_symlink = "TX01_MIC006_20260101_083500_orig.wav";

    fs::write(case.0.join(f_backup), make_pcm16_wav(8_000, 5, 11)).unwrap();
    fs::write(case.0.join(f_standalone), make_pcm16_wav(8_000, 5, 22)).unwrap();
    fs::write(
        case.0.join(f_corrupted_local),
        make_pcm16_wav(8_000, 5, 33),
    )
    .unwrap();
    fs::write(case.0.join(f_trashed), make_pcm16_wav(8_000, 5, 44)).unwrap();
    fs::write(case.0.join(f_swapped_local), make_pcm16_wav(8_000, 5, 77)).unwrap();

    let outside_target = outside.0.join("secret.wav");
    fs::write(&outside_target, make_pcm16_wav(8_000, 5, 55)).unwrap();
    symlink(&outside_target, case.0.join(f_symlink)).unwrap();

    // Import first 5 real files (unimported not present yet).
    send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-clean",
                "label": "NO NAME",
                "mountPath": case.0,
                "isRemovable": true,
                "relativeWavPaths": [f_backup, f_standalone, f_corrupted_local, f_trashed, f_swapped_local]
            }]
        }),
    );
    send(
        &mut rt,
        json!({"type": "dji_action", "action": "import_volume", "volumeId": "case-clean"}),
    );
    let imported = wait_for_import(&mut rt);
    assert_eq!(imported["dji"]["volumes"][0]["lastImportedCount"], 5);

    // Default behavior is strictly read-only: all files must still exist on volume!
    for f in [
        f_backup,
        f_standalone,
        f_corrupted_local,
        f_trashed,
        f_swapped_local,
    ] {
        assert!(case.0.join(f).is_file(), "{f} must stay intact after import");
    }

    // Corrupt local copy of f_corrupted_local in Koe's audio/ dir.
    let corrupted_id = rt
        .query_records(RecordQuery::All).into_iter()
        .find(|r| r.title.contains("082000"))
        .unwrap()
        .aggregate
        .recording_id
        .clone();
    fs::write(tmp.0.join("audio").join(format!("{corrupted_id}.wav")), b"broken").unwrap();

    // Swap local copy of f_swapped_local with a DIFFERENT valid PCM16 WAV of the exact same length!
    let swapped_id = rt
        .query_records(RecordQuery::All).into_iter()
        .find(|r| r.title.contains("082700"))
        .unwrap()
        .aggregate
        .recording_id
        .clone();
    fs::write(
        tmp.0.join("audio").join(format!("{swapped_id}.wav")),
        make_pcm16_wav(8_000, 5, 99),
    )
    .unwrap();

    // Trash the record for f_trashed.
    let trashed_id = rt
        .query_records(RecordQuery::All).into_iter()
        .find(|r| r.title.contains("082500"))
        .unwrap()
        .aggregate
        .recording_id
        .clone();
    send(&mut rt, json!({"type": "trash_record", "recordId": trashed_id}));

    // Disable auto-import so adding f_unimported + f_symlink does NOT auto-import them.
    send(&mut rt, json!({"type": "configure_dji", "autoImport": false}));

    // Add f_unimported (never imported) and symlink to volume descriptor without importing them.
    fs::write(case.0.join(f_unimported), make_pcm16_wav(8_000, 5, 66)).unwrap();
    let ready_to_clean = send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-clean",
                "label": "NO NAME",
                "mountPath": case.0,
                "isRemovable": true,
                "relativeWavPaths": [
                    f_backup,
                    f_standalone,
                    f_corrupted_local,
                    f_trashed,
                    f_swapped_local,
                    f_unimported,
                    f_symlink
                ]
            }]
        }),
    );
    let token = ready_to_clean["dji"]["volumes"][0]["cleanConfirmToken"]
        .as_str()
        .expect("cleanConfirmToken present")
        .to_owned();

    // Reject wrong confirmation token without deleting anything.
    let rejected = send(
        &mut rt,
        json!({
            "type": "dji_action",
            "action": "clean_verified_volume",
            "volumeId": "case-clean",
            "confirmToken": "wrong-token"
        }),
    );
    assert!(!rejected["error"].is_null());
    assert!(case.0.join(f_standalone).is_file());
    assert!(case.0.join(f_backup).is_file());

    // Now execute safe cleanup with valid token!
    let cleaned = send(
        &mut rt,
        json!({
            "type": "dji_action",
            "action": "clean_verified_volume",
            "volumeId": "case-clean",
            "confirmToken": token
        }),
    );
    assert!(cleaned["error"].is_null(), "{cleaned}");
    assert_eq!(cleaned["dji"]["volumes"][0]["lastCleanedCount"], 2);

    // Verified standalone and verified dji_backup MUST be removed.
    assert!(!case.0.join(f_standalone).exists());
    assert!(!case.0.join(f_backup).exists());

    // Corrupted local, swapped valid local, trashed record, unimported file, and symlink (+ target) MUST be preserved!
    assert!(case.0.join(f_corrupted_local).is_file());
    assert!(case.0.join(f_swapped_local).is_file());
    assert!(case.0.join(f_trashed).is_file());
    assert!(case.0.join(f_unimported).is_file());
    assert!(fs::symlink_metadata(case.0.join(f_symlink)).is_ok());
    assert!(outside_target.is_file());

    // Replaying the used confirmation token MUST be rejected.
    let replayed = send(
        &mut rt,
        json!({
            "type": "dji_action",
            "action": "clean_verified_volume",
            "volumeId": "case-clean",
            "confirmToken": token
        }),
    );
    assert!(!replayed["error"].is_null());
}

#[test]
fn charging_case_does_not_attach_backup_to_in_flight_recording() {
    let tmp = Temp::new();
    let case = Temp::new();
    let mut rt = open_rt(&tmp.0);
    connect_dji_ready(&mut rt);
    packet(&mut rt, &tx_packet(false, false));

    let (rec_id, sess_id, total_chunks) = start_live_dji_quicknote(&mut rt, NOW, 5, 900);
    assert!(rt.record(&rec_id).is_some());

    let overlap_wav = "TX01_MIC001_20260101_080000_orig.wav";
    fs::write(case.join(overlap_wav), make_pcm16_wav(8_000, 10, 321)).unwrap();
    send(&mut rt, json!({"type": "dji_volumes_changed", "volumes": [volume_json("case-inflight", &case, &[overlap_wav])]}));
    send(&mut rt, json!({"type": "dji_action", "action": "import_volume", "volumeId": "case-inflight"}));
    assert_eq!(wait_for_import(&mut rt)["dji"]["volumes"][0]["lastImportedCount"], 1);

    assert!(rt.record(&rec_id).unwrap().capture_lanes.is_empty());
    assert_eq!(rt.query_records(RecordQuery::All).len(), 2);

    finish_live_dji_quicknote(&mut rt, &rec_id, &sess_id, total_chunks, NOW + 6);
    assert_eq!(rt.query_records(RecordQuery::All).len(), 2);
}

#[test]
fn safe_cleanup_preserves_accurate_pending_count_when_deducting_skipped_files() {
    let tmp = Temp::new();
    let case = Temp::new();
    let mut rt = open_rt(&tmp.0);

    let f1 = "TX01_MIC001_20260101_080500_orig.wav";
    let f2 = "TX01_MIC002_20260101_081000_orig.wav";
    let f_bad = "TX01_MIC003_20260101_081500_orig.wav";
    fs::write(case.0.join(f1), make_pcm16_wav(8_000, 3, 10)).unwrap();
    fs::write(case.0.join(f2), make_pcm16_wav(8_000, 3, 20)).unwrap();
    fs::write(case.0.join(f_bad), b"not-a-valid-wav").unwrap();

    send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-pending",
                "label": "NO NAME",
                "mountPath": case.0,
                "isRemovable": true,
                "relativeWavPaths": [f1, f2, f_bad]
            }]
        }),
    );
    // First pass imports f1 & f2, fails f_bad.
    send(
        &mut rt,
        json!({"type": "dji_action", "action": "import_volume", "volumeId": "case-pending"}),
    );
    let pass1 = wait_for_import(&mut rt);
    assert_eq!(pass1["dji"]["volumes"][0]["lastImportedCount"], 2);
    assert_eq!(pass1["dji"]["volumes"][0]["lastFailedCount"], 1);

    // Second pass skips f1 & f2 (imported=0, skipped=2) and still fails f_bad (pendingCount=1).
    send(
        &mut rt,
        json!({"type": "dji_action", "action": "import_volume", "volumeId": "case-pending"}),
    );
    let pass2 = wait_for_import(&mut rt);
    let vol2 = &pass2["dji"]["volumes"][0];
    assert_eq!(vol2["lastImportedCount"], 0);
    assert_eq!(vol2["lastSkippedCount"], 2);
    assert_eq!(vol2["pendingCount"], 1);
    let token = vol2["cleanConfirmToken"].as_str().unwrap().to_owned();

    // Safe cleanup deletes the 2 verified skipped files, leaving f_bad -> pendingCount MUST remain 1!
    let cleaned = send(
        &mut rt,
        json!({
            "type": "dji_action",
            "action": "clean_verified_volume",
            "volumeId": "case-pending",
            "confirmToken": token
        }),
    );
    let vol_after = &cleaned["dji"]["volumes"][0];
    assert_eq!(vol_after["lastCleanedCount"], 2);
    assert_eq!(vol_after["wavCount"], 1);
    assert_eq!(vol_after["importedCount"], 0);
    assert_eq!(vol_after["pendingCount"], 1);
    assert!(!case.0.join(f1).exists());
    assert!(!case.0.join(f2).exists());
    assert!(case.0.join(f_bad).is_file());
}
