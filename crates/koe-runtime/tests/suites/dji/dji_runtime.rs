#![allow(clippy::unwrap_used)]
use koe_engine::dji::duml::{crc16_duml, crc8_duml};
use koe_runtime::{KoeRuntime, RecordQuery};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

const NOW: u64 = 1_800_000_000;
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
            "koe-dji-{}-{}",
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
fn send(rt: &mut KoeRuntime, msg: Value) -> Value {
    serde_json::from_str(&rt.dispatch_json(&msg.to_string(), NOW)).unwrap()
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn frame(set: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    let n = (payload.len() + 13) as u16;
    let mut b = vec![
        0x55,
        n as u8,
        (n >> 8) as u8 | 4,
        0,
        0x5a,
        2,
        1,
        0,
        0,
        set,
        id,
    ];
    b[3] = crc8_duml(&b[..3]);
    b.extend(payload);
    b.extend(crc16_duml(&b).to_le_bytes());
    b
}
fn packet(rt: &mut KoeRuntime, b: &[u8]) -> Value {
    send(rt, json!({"type":"dji_usb_packet","hex":hex(b)}))
}
fn tx(charging: bool) -> Vec<u8> {
    let mut p = RX[11..52].to_vec();
    let mut slot = [0; 32];
    slot[0] = 2;
    slot[1] = 1;
    slot[7] = 4 | (if charging { 2 } else { 0 });
    p.extend(slot);
    frame(0x5b, 3, &p)
}
fn connected(rt: &mut KoeRuntime) {
    send(
        rt,
        json!({"type":"sync_audio_inputs","inputs":[{"id":"2CA3:4015","name":"Wireless Mic Rx","transport":"usb","isDefault":true},{"id":"builtin","name":"Built-in","transport":"built_in","isDefault":false}]}),
    );
    send(rt, json!({"type":"dji_usb_connected","productId":16405}));
}
#[test]
fn auto_source_and_debounce() {
    let tmp = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    connected(&mut rt);
    assert_eq!(
        packet(&mut rt, &RX)["capture"]["selectedInputId"],
        "builtin"
    );
    assert_eq!(
        packet(&mut rt, &tx(false))["capture"]["selectedInputId"],
        "2CA3:4015"
    );
    let s = send(
        &mut rt,
        json!({"type":"start_microphone","inputId":"2CA3:4015","clockNs":1000}),
    );
    let m = &s["microphone"];
    let s = send(
        &mut rt,
        json!({"type":"microphone_started","recordId":m["recordId"],"sessionId":m["sessionId"],"lane":"microphone","sampleRate":16000}),
    );
    assert_eq!(s["microphone"]["phase"], "recording");
    packet(&mut rt, &tx(true));
    rt.poll_timers(2000, NOW);
    packet(&mut rt, &tx(false));
    rt.poll_timers(3000, NOW);
    assert_eq!(rt.snapshot(NOW)["microphone"]["phase"], "recording");
    packet(&mut rt, &tx(true));
    rt.poll_timers(2999, NOW);
    assert_eq!(rt.snapshot(NOW)["microphone"]["phase"], "recording");
    rt.poll_timers(1, NOW);
    let s = rt.snapshot(NOW);
    assert_eq!(s["microphone"]["phase"], "pausing");
    assert_eq!(s["notice"], "DJI 发射器在充电仓中，已暂停录音，避免录空");
}
#[test]
fn heartbeat_ack_and_privacy() {
    let tmp = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    connected(&mut rt);
    packet(&mut rt, &RX);
    rt.poll_timers(250, NOW);
    let s = rt.snapshot(NOW);
    let out = &s["dji"]["pendingOutbound"][0];
    assert_eq!(&out["hex"].as_str().unwrap()[32..34], "33");
    let s = send(
        &mut rt,
        json!({"type":"dji_outbound_ack","upToSeq":out["seq"]}),
    );
    assert_eq!(s["dji"]["pendingOutbound"], json!([]));
    let s = send(&mut rt, json!({"type":"invalid_test_command"}));
    let generation = s["generation"].clone();
    assert_eq!(packet(&mut rt, &RX)["generation"], generation);
    let s = packet(&mut rt, &frame(0x5b, 3, &[0, 0, 0, 5, 1, 0, 0, 0, 0, 42]));
    assert_eq!(s["generation"], generation);
    assert!(!s["error"].is_null());
    let serial = b"SN_TEST_123456";
    packet(&mut rt, &frame(0, 0x32, serial));
    let mut identity = vec![0; 45];
    identity[3] = 1;
    identity[13..27].copy_from_slice(serial);
    packet(&mut rt, &frame(0x5b, 3, &identity));
    let diag = rt.export_diagnostics_json(NOW);
    assert!(!diag.contains("SN_TEST_123456"));
    assert!(!diag.contains(&hex(serial)));
}
fn wav(format: u16, bits: u16, sample: &[u8]) -> Vec<u8> {
    let mut b = b"RIFF".to_vec();
    b.extend((36 + sample.len() as u32).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(format.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(16000u32.to_le_bytes());
    b.extend((16000 * u32::from(bits) / 8).to_le_bytes());
    b.extend((bits / 8).to_le_bytes());
    b.extend(bits.to_le_bytes());
    b.extend(b"data");
    b.extend((sample.len() as u32).to_le_bytes());
    b.extend(sample);
    b
}
fn wait_for_import(rt: &mut KoeRuntime) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        rt.poll_timers(0, NOW);
        let snapshot = rt.snapshot(NOW);
        if !snapshot["dji"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["importing"] == true)
        {
            return snapshot;
        }
        assert!(std::time::Instant::now() < deadline, "{snapshot}");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn remembered_case_dispatch_defers_io_and_skips_unchanged_wav() {
    use std::fs::{File, FileTimes, Permissions};
    use std::os::unix::fs::PermissionsExt;

    let tmp = Temp::new();
    let case = Temp::new();
    let name = "DJI_01_20261120_103000.wav";
    let source = case.0.join(name);
    let original = wav(3, 32, &0.5f32.to_le_bytes());
    fs::write(&source, &original).unwrap();
    let volumes = json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"case","label":"DJI","mountPath":case.0,"isRemovable":true,"relativeWavPaths":[name]}]});
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    send(&mut rt, volumes.clone());
    send(
        &mut rt,
        json!({"type":"dji_action","action":"remember_volume","volumeId":"case"}),
    );
    send(&mut rt, json!({"type":"dji_volumes_changed","volumes":[]}));
    let accepted = send(&mut rt, volumes);
    assert_eq!(
        accepted["records"],
        json!([]),
        "mount dispatch did the import"
    );
    assert_eq!(accepted["dji"]["volumes"][0]["importing"], true);
    let complete = wait_for_import(&mut rt);
    assert_eq!(complete["dji"]["volumes"][0]["lastImportedCount"], 1);
    assert_ne!(complete["generation"], accepted["generation"]);
    let id = complete["records"][0]["id"].as_str().unwrap();
    let owned = tmp.0.join("audio").join(format!("{id}.wav"));
    let saved = fs::read(&owned).unwrap();
    fs::set_permissions(&owned, Permissions::from_mode(0o200)).unwrap();
    assert!(File::open(&owned).is_err());
    send(
        &mut rt,
        json!({"type":"dji_action","action":"import_volume","volumeId":"case"}),
    );
    let repeated = wait_for_import(&mut rt);
    assert_eq!(repeated["dji"]["volumes"][0]["lastSkippedCount"], 1);
    assert_eq!(repeated["dji"]["volumes"][0]["lastFailedCount"], 0);
    fs::set_permissions(&owned, Permissions::from_mode(0o600)).unwrap();

    let mtime = fs::metadata(&source).unwrap().modified().unwrap();
    let changed = wav(3, 32, &0.25f32.to_le_bytes());
    fs::write(&source, &changed).unwrap();
    File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_times(FileTimes::new().set_modified(mtime))
        .unwrap();
    send(
        &mut rt,
        json!({"type":"dji_action","action":"import_volume","volumeId":"case"}),
    );
    let changed_snapshot = wait_for_import(&mut rt);
    assert_eq!(
        changed_snapshot["dji"]["volumes"][0]["lastImportedCount"],
        1
    );
    assert_eq!(changed_snapshot["records"].as_array().unwrap().len(), 2);
    assert_eq!(fs::read(&owned).unwrap(), saved);
    assert_eq!(fs::read(&source).unwrap(), changed);
}

fn wait_for_prepared_asset(root: &std::path::Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if fs::read_dir(root.join("audio")).is_ok_and(|files| {
            files
                .flatten()
                .any(|file| file.path().extension().is_some_and(|ext| ext == "wav"))
        }) {
            return;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn removed_case_discards_prepared_import() {
    verify_case_replacement(true);
}

#[test]
fn replacement_at_same_mount_path_invalidates_running_import() {
    verify_case_replacement(false);
}

fn verify_case_replacement(notify: bool) {
    let tmp = Temp::new();
    let volumes = Temp::new();
    let mount = volumes.0.join("case");
    fs::create_dir(&mount).unwrap();
    let paths: Vec<_> = (0u16..12)
        .map(|i| {
            let name = format!("DJI_01_20261203_1200{i:02}.wav");
            fs::write(mount.join(&name), wav(1, 16, &i.to_le_bytes())).unwrap();
            name
        })
        .collect();
    let mounted = |id: &str| {
        json!({"type":"dji_volumes_changed","volumes":[{
            "volumeId":id,"label":"DJI","mountPath":mount,"isRemovable":true,"relativeWavPaths":paths
        }]})
    };
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    send(&mut rt, json!({"type":"configure_dji","autoImport":false}));
    send(&mut rt, mounted("case"));
    send(
        &mut rt,
        json!({"type":"dji_action","action":"import_volume","volumeId":"case"}),
    );
    rt.poll_timers(0, NOW);
    wait_for_prepared_asset(&tmp.0);

    fs::rename(&mount, volumes.0.join("removed")).unwrap();
    fs::create_dir(&mount).unwrap();
    for name in &paths {
        fs::write(mount.join(name), wav(1, 16, &255u16.to_le_bytes())).unwrap();
    }
    if notify {
        send(&mut rt, json!({"type":"dji_volumes_changed","volumes":[]}));
        send(&mut rt, mounted("different-case"));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        rt.poll_timers(0, NOW);
        let s = rt.snapshot(NOW);
        assert_eq!(
            s["records"],
            json!([]),
            "stale import published a recording"
        );
        if s["lifecycle"]["keepAwake"] == false {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{s}");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(fs::read_dir(tmp.0.join("audio")).unwrap().count(), 0);
}

#[test]
fn queued_case_does_not_adopt_a_replacement_mount() {
    let tmp = Temp::new();
    let volumes = Temp::new();
    let mount = volumes.0.join("case");
    fs::create_dir(&mount).unwrap();
    let name = "DJI_01_20261203_120000.wav";
    fs::write(mount.join(name), wav(1, 16, &1u16.to_le_bytes())).unwrap();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    send(
        &mut rt,
        json!({"type":"dji_volumes_changed","volumes":[{
            "volumeId":"case","label":"DJI","mountPath":mount,"isRemovable":true,"relativeWavPaths":[name]
        }]}),
    );
    send(
        &mut rt,
        json!({"type":"dji_action","action":"import_volume","volumeId":"case"}),
    );

    fs::rename(&mount, volumes.0.join("removed")).unwrap();
    fs::create_dir(&mount).unwrap();
    fs::write(mount.join(name), wav(1, 16, &2u16.to_le_bytes())).unwrap();
    let done = wait_for_import(&mut rt);
    assert_eq!(
        done["records"],
        json!([]),
        "queued import adopted a different mount"
    );
}

#[test]
fn append_only_import_and_persistence() {
    let tmp = Temp::new();
    let volume_parent = Temp::new();
    let volume = volume_parent.0.join("case");
    fs::create_dir(&volume).unwrap();
    let a = "DJI_01_20261120_103000.wav";
    let b = "DJI_01_20261120_103001.wav";
    let x = wav(1, 24, &[0, 0, 1, 0, 0, 2]);
    let y = wav(3, 32, &0.5f32.to_le_bytes());
    fs::write(volume.join(a), &x).unwrap();
    fs::write(volume.join(b), &y).unwrap();
    let escape = wav(1, 24, &[0, 0, 3, 0, 0, 4]);
    fs::write(volume_parent.0.join("escape.wav"), &escape).unwrap();
    let volumes = json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"case","label":"DJI","mountPath":volume,"isRemovable":true,"relativeWavPaths":[b,"../escape.wav",a]}]});
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    send(&mut rt, volumes.clone());
    send(
        &mut rt,
        json!({"type":"dji_action","action":"import_volume","volumeId":"case"}),
    );
    let s = wait_for_import(&mut rt);
    assert_eq!(s["dji"]["volumes"][0]["lastImportedCount"], 2);
    assert_eq!(s["dji"]["volumes"][0]["lastFailedCount"], 1);
    assert_eq!(s["records"].as_array().unwrap().len(), 2);
    assert!(
        s["records"][0]["createdAtEpochSec"].as_u64().unwrap()
            > s["records"][1]["createdAtEpochSec"].as_u64().unwrap()
    );
    send(
        &mut rt,
        json!({"type":"dji_action","action":"import_volume","volumeId":"case"}),
    );
    let s = wait_for_import(&mut rt);
    assert_eq!(s["dji"]["volumes"][0]["lastImportedCount"], 0);
    assert_eq!(s["dji"]["volumes"][0]["lastSkippedCount"], 2);
    assert_eq!(
        fs::read(volume_parent.0.join("escape.wav")).unwrap(),
        escape
    );
    assert_eq!(s["records"].as_array().unwrap().len(), 2);
    assert_eq!(fs::read(volume.join(a)).unwrap(), x);
    assert_eq!(fs::read(volume.join(b)).unwrap(), y);
    send(
        &mut rt,
        json!({"type":"configure_dji","autoImport":false}),
    );
    drop(rt);
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    let s = send(&mut rt, volumes);
    assert_eq!(s["dji"]["autoImportEnabled"], false);
    assert_eq!(s["dji"]["volumes"][0]["remembered"], true);
    send(
        &mut rt,
        json!({"type":"configure_dji","autoImport":true}),
    );
    send(&mut rt, json!({"type":"dji_volumes_changed","volumes":[]}));
    let c = "DJI_01_20261120_103002.wav";
    fs::write(volume.join(c), wav(1, 24, &[0, 0, 5, 0, 0, 6])).unwrap();
    send(
        &mut rt,
        json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"case","label":"unlabeled","mountPath":volume,"isRemovable":true,"relativeWavPaths":[a,b,c]}]}),
    );
    let s = wait_for_import(&mut rt);
    assert_eq!(s["dji"]["volumes"][0]["lastImportedCount"], 1);
    assert_eq!(s["dji"]["volumes"][0]["lastSkippedCount"], 2);
    assert_eq!(s["records"].as_array().unwrap().len(), 3);
}

#[test]
fn volume_scan_rejects_missing_pages_and_redacts_recording_paths() {
    let tmp = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    let page = |index: usize, last: bool, path: &str| {
        json!({
            "type": "dji_volumes_changed",
            "batch": {"index": index, "last": last},
            "volumes": [{
                "volumeId": "case", "label": "DJI", "mountPath": "/Volumes/PrivateCaseName",
                "isRemovable": true, "relativeWavPaths": [path]
            }]
        })
    };

    let s = send(&mut rt, page(0, false, "PrivateFirst.wav"));
    assert_eq!(s["dji"]["volumes"], json!([]));
    let s = send(&mut rt, page(2, true, "PrivateLast.wav"));
    assert!(!s["error"].is_null());
    assert_eq!(s["dji"]["volumes"], json!([]));

    send(&mut rt, page(0, false, "PrivateFirst.wav"));
    let s = send(&mut rt, page(1, true, "PrivateLast.wav"));
    assert_eq!(s["dji"]["volumes"][0]["wavCount"], 2);
    let diagnostics = rt.export_diagnostics_json(NOW);
    for sensitive in ["PrivateCaseName", "PrivateFirst", "PrivateLast"] {
        assert!(
            !diagnostics.contains(sensitive),
            "export exposed {sensitive}"
        );
    }
}

#[test]
fn disconnect_with_removed_input_still_pauses() {
    let tmp = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    connected(&mut rt);
    packet(&mut rt, &tx(false));
    let s = send(
        &mut rt,
        json!({"type":"start_microphone","inputId":"2CA3:4015","clockNs":1000}),
    );
    let m = &s["microphone"];
    send(
        &mut rt,
        json!({"type":"microphone_started","recordId":m["recordId"],"sessionId":m["sessionId"],"lane":"microphone","sampleRate":16000}),
    );
    send(&mut rt, json!({"type":"dji_usb_disconnected"}));
    send(
        &mut rt,
        json!({"type":"sync_audio_inputs","inputs":[{"id":"builtin","name":"Built-in","transport":"built_in","isDefault":true}]}),
    );
    rt.poll_timers(2999, NOW);
    assert_eq!(rt.snapshot(NOW)["microphone"]["phase"], "recording");
    rt.poll_timers(1, NOW);
    assert_eq!(rt.snapshot(NOW)["microphone"]["phase"], "pausing");
}

#[test]
fn unprojected_gain_change_does_not_publish_generation() {
    let tmp = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    connected(&mut rt);
    let s = packet(&mut rt, &RX);
    let mut p = RX[11..52].to_vec();
    p[11] = 33;
    let changed = packet(&mut rt, &frame(0x5b, 3, &p));
    assert_eq!(s["dji"], changed["dji"]);
    assert_eq!(s["generation"], changed["generation"]);
}

#[test]
fn calibration_uses_injected_clock_when_timestamp_missing() {
    let tmp = Temp::new();
    let mut rt = KoeRuntime::open_with_env(
        &tmp.0,
        Box::<koe_runtime::credentials::IsolatedCredentials>::default(),
        koe_runtime::RuntimeEnv::deterministic(1_767_225_600, 1, Some(8 * 3600)),
    )
    .unwrap();
    connected(&mut rt);
    let s: Value = serde_json::from_str(&rt.dispatch_json(
        &json!({"type":"dji_usb_packet","hex":hex(&RX)}).to_string(),
        0,
    ))
    .unwrap();
    let out = s["dji"]["pendingOutbound"][0]["hex"].as_str().unwrap();
    assert_eq!(&out[40..52], "1a0101080000");
}

#[test]
fn first_mount_auto_import_respects_the_configured_speech_engine() {
    for engine in ["cloud", "apple_speech"] {
        let tmp = Temp::new();
        let volume = Temp::new();
        let name = "TX02_MIC001_20261207_072209_orig.wav";
        fs::write(volume.0.join(name), wav(1, 16, &vec![1; 640])).unwrap();
        let mut rt = KoeRuntime::open(&tmp.0).unwrap();
        send(&mut rt, json!({"type":"configure_speech","engine":engine}));
        send(&mut rt, json!({"type":"local_asr_readiness","state":"ready","message":"ready"}));
        let mounted = json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"case",
            "label":"DJI","mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name]}]});
        send(&mut rt, mounted);
        let imported = wait_for_import(&mut rt);
        assert_eq!(imported["dji"]["volumes"][0]["remembered"], true);
        let detail = send(&mut rt, json!({"type":"select_record","recordId":imported["records"][0]["id"]}));
        assert_eq!(detail["detail"]["source"], "DJI Mic Mini 2S");
        if engine == "cloud" {
            assert_eq!(detail["detail"]["status"], "待手动转写");
        } else {
            assert!(rt.drain_local_asr_effects().iter().any(|e| matches!(e, koe_runtime::LocalAsrEffect::Start { .. })));
        }
    }
}

#[test]
fn automatic_local_transcription_recovers_without_switching_to_cloud() {
    let tmp = Temp::new();
    let volume = Temp::new();
    let name = "DJI_01_20261120_103000.wav";
    fs::write(volume.0.join(name), wav(1, 16, &vec![0; 640])).unwrap();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    send(
        &mut rt,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    send(
        &mut rt,
        json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"case","label":"DJI","mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name]}]}),
    );
    send(
        &mut rt,
        json!({"type":"dji_action","action":"import_volume","volumeId":"case"}),
    );
    let s = wait_for_import(&mut rt);
    let id = s["records"][0]["id"].as_str().unwrap().to_owned();
    // Reopen before the speech adapter becomes ready.
    drop(rt);
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    send(
        &mut rt,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
    );
    rt.poll_timers(0, NOW);
    let operation = rt
        .drain_local_asr_effects()
        .iter()
        .find_map(|effect| match effect {
            koe_runtime::LocalAsrEffect::Start { operation_id, .. } => Some(*operation_id),
            _ => None,
        })
        .unwrap();
    send(
        &mut rt,
        json!({"type":"local_asr_result","operationId":operation,"text":"DJI 本机识别","startMs":0,"endMs":20,"isFinal":true}),
    );
    send(
        &mut rt,
        json!({"type":"local_asr_finished","operationId":operation}),
    );
    assert!(!rt
        .record(&id)
        .unwrap()
        .aggregate
        .spine
        .is_empty());

    // A different pending DJI recording must not become a cloud job when the
    // user changes their default engine before the local queue is admitted.
    let second = "DJI_01_20261120_103001.wav";
    fs::write(volume.0.join(second), wav(1, 16, &vec![1; 640])).unwrap();
    send(
        &mut rt,
        json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"case","label":"DJI","mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name,second]}]}),
    );
    let s = send(&mut rt, json!({"type":"configure_speech","engine":"cloud"}));
    assert!(s["error"].is_null());
    let s = wait_for_import(&mut rt);
    assert!(s["error"].is_null(), "{:?}", s["error"]);
    assert_eq!(s["records"].as_array().unwrap().len(), 2);
    assert!(!rt.query_records(RecordQuery::All).into_iter().any(|record| matches!(
        record.analysis,
        koe_engine::product::AnalysisState::Pending { .. }
    )));
}

#[test]
fn imports_real_dji_no_name_tx_volumes_with_header_inclusive_pcm24_wavs() {
    let tmp = Temp::new();
    let tx1_root = Temp::new();
    let tx2_root = Temp::new();
    let tx1_rel = "TX_MIC001_20261204_013447/TX01_MIC001_20261204_013447_orig.wav";
    let tx2_rel = "TX_MIC001_20261206_220408/TX02_MIC002_20261206_222206_orig.wav";
    let make_dji_bwf = |fill: u8| {
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend([1, 0, 1, 0]);
        bytes.extend(48_000u32.to_le_bytes());
        bytes.extend(144_000u32.to_le_bytes());
        bytes.extend([3, 0, 24, 0]);
        for (tag, len) in [
            (*b"bext", 602usize),
            (*b"iXML", 998),
            (*b"cue ", 28),
            (*b"PAD ", 31_072),
        ] {
            bytes.extend(tag);
            bytes.extend((len as u32).to_le_bytes());
            bytes.resize(bytes.len() + len, 0);
        }
        let payload = vec![fill; 144_000];
        bytes.extend(b"data");
        bytes.extend(((payload.len() + 8) as u32).to_le_bytes());
        bytes.extend(payload);
        let total = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&total.to_le_bytes());
        bytes
    };
    fs::create_dir_all(tx1_root.0.join("TX_MIC001_20261204_013447")).unwrap();
    fs::create_dir_all(tx2_root.0.join("TX_MIC001_20261206_220408")).unwrap();
    fs::write(tx1_root.0.join(tx1_rel), make_dji_bwf(0x20)).unwrap();
    fs::write(tx2_root.0.join(tx2_rel), make_dji_bwf(0x40)).unwrap();

    let mut rt = KoeRuntime::open_with_env(
        &tmp.0,
        Box::<koe_runtime::credentials::IsolatedCredentials>::default(),
        koe_runtime::RuntimeEnv::deterministic(NOW, 1, Some(8 * 3600)),
    )
    .unwrap();
    let s = send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [
                {
                    "volumeId": "3C35181C-7160-3858-9662-BFE39C09932A",
                    "label": "NO NAME",
                    "mountPath": tx1_root.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx1_rel]
                },
                {
                    "volumeId": "E05A1B7C-C0E6-35B1-AAB8-5CBAA3ACA191",
                    "label": "NO NAME",
                    "mountPath": tx2_root.0,
                    "isRemovable": true,
                    "relativeWavPaths": [tx2_rel]
                }
            ]
        }),
    );
    let volumes = s["dji"]["volumes"].as_array().unwrap();
    assert_eq!(volumes.len(), 2);
    assert_eq!(volumes[0]["label"], "DJI TX1");
    assert_eq!(volumes[1]["label"], "DJI TX2");

    let s = wait_for_import(&mut rt);
    assert_eq!(s["dji"]["volumes"][0]["lastImportedCount"], 1);
    assert_eq!(s["dji"]["volumes"][0]["lastFailedCount"], 0);
    assert_eq!(s["dji"]["volumes"][1]["lastImportedCount"], 1);
    assert_eq!(s["dji"]["volumes"][1]["lastFailedCount"], 0);
    assert_eq!(s["records"].as_array().unwrap().len(), 2);
    assert!(s["records"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["durationMs"] == 1000));
}

fn connect_bean(rt: &mut KoeRuntime, connection_id: &str, name: &str) {
    use koe_engine::{crypto::DeviceCrypto, frame::ProtocolFrame};
    let rx_frame = |cmd_type: u8, cmd_id: u8, payload: &[u8]| -> Vec<u8> {
        let mut frame = koe_engine::frame::RX_MAGIC.to_vec();
        frame.extend_from_slice(&[1, cmd_type, cmd_id]);
        frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
        frame.extend_from_slice(payload);
        frame.push(ProtocolFrame::checksum(&frame));
        frame
    };
    send(
        rt,
        json!({
            "type": "device_event",
            "event": "connecting",
            "connectionId": connection_id,
            "deviceName": name,
        }),
    );
    send(
        rt,
        json!({
            "type": "device_event",
            "event": "ready",
            "connectionId": connection_id,
        }),
    );
    let outbound = rt.drain_outbound_ble_frames();
    let ecdh_tx = outbound
        .iter()
        .find(|f| f.len() >= 75 && f[5] == 0x2e && f[6] == 0x01)
        .unwrap();
    let host_pub = &ecdh_tx[9..74];
    let bean_priv = [0x42u8; 32];
    let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
    let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, host_pub).unwrap();

    let mut telemetry = vec![0u8; 40];
    telemetry[0] = 1;
    telemetry[1] = 8;
    telemetry[2] = 1;
    telemetry[3..8].copy_from_slice(b"4.92.");
    telemetry[8..24].copy_from_slice(b"007f1d04cca30000");
    telemetry[24..28].copy_from_slice(&65536u32.to_le_bytes());
    telemetry[28..32].copy_from_slice(&32768u32.to_le_bytes());
    telemetry[33..38].copy_from_slice(b"1.0.0");
    telemetry[38] = 9;
    rt.ingest_ble_chunk(&rx_frame(0x01, 0x01, &telemetry), NOW);

    let mut ecdh_reply = Vec::with_capacity(97);
    ecdh_reply.extend_from_slice(&bean_pub);
    ecdh_reply.extend_from_slice(&shared);
    rt.ingest_ble_chunk(&rx_frame(0x2e, 0x01, &ecdh_reply), NOW);
    rt.drain_outbound_ble_frames();
    assert_eq!(rt.snapshot(NOW)["device"]["connected"], true);
}

#[test]
fn auto_switches_from_docked_dji_to_physical_mic_despite_loopback_default() {
    let tmp = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    send(
        &mut rt,
        json!({"type": "sync_audio_inputs", "inputs": [
            {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb"},
            {"id": "loop", "name": "BlackHole 2ch", "transport": "external", "isDefault": true},
            {"id": "builtin", "name": "MacBook Pro Microphone", "transport": "built_in"},
            {"id": "usb", "name": "Blue Yeti", "transport": "usb"}
        ]}),
    );
    send(
        &mut rt,
        json!({"type": "dji_usb_connected", "productId": 16405}),
    );
    packet(&mut rt, &RX);
    let ready = packet(&mut rt, &tx(false));
    assert_eq!(ready["capture"]["selectedSource"], "dji");
    let docked = packet(&mut rt, &tx(true));
    assert_eq!(docked["capture"]["selectedSource"], "input:usb");
    assert_eq!(docked["capture"]["canStart"], true);
}

#[test]
fn dji_first_auto_priority_and_anti_record_air_guard() {
    let tmp = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();

    send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true},
                {"id": "shure-usb", "name": "Shure MV7", "transport": "usb", "isDefault": false},
                {"id": "builtin", "name": "MacBook Pro 麦克风", "transport": "built_in", "isDefault": false},
                {"id": "airpods", "name": "AirPods Pro", "transport": "bluetooth", "isDefault": false}
            ]
        }),
    );
    connect_bean(&mut rt, "bean-1", "soundcore Work (CC:A3)");
    send(&mut rt, json!({"type": "dji_usb_connected", "productId": 16405}));
    let rx_only = packet(&mut rt, &RX);

    assert_eq!(rx_only["capture"]["selectedSource"], "bean");
    assert_eq!(rx_only["capture"]["canStart"], true);
    assert_eq!(rx_only["workspaces"]["picker"]["primaryHardwareKind"], "bean");
    assert_eq!(rx_only["workspaces"]["picker"]["secondaryDjiReady"], true);

    let both_ready = packet(&mut rt, &tx(false));
    assert_eq!(both_ready["capture"]["selectedSource"], "bean");
    assert_eq!(both_ready["workspaces"]["picker"]["primaryHardwareKind"], "bean");
    assert_eq!(both_ready["workspaces"]["picker"]["secondaryDjiReady"], true);
    assert_eq!(both_ready["workspaces"]["picker"]["canSwitchToDji"], true);

    let dji_when_bean_offline = send(&mut rt, json!({"type": "device_disconnect"}));
    assert_eq!(dji_when_bean_offline["capture"]["selectedSource"], "dji");
    assert_eq!(dji_when_bean_offline["capture"]["selectedInputId"], "2CA3:4015");
    assert_eq!(dji_when_bean_offline["capture"]["selectedBadge"], "DJI 专属");
    assert_eq!(dji_when_bean_offline["capture"]["canStart"], true);
    assert_eq!(
        dji_when_bean_offline["workspaces"]["picker"]["primaryHardwareKind"],
        "dji"
    );
    assert_eq!(
        dji_when_bean_offline["workspaces"]["picker"]["secondaryDjiReady"],
        false
    );

    let docked_with_bt = packet(&mut rt, &tx(true));
    assert_eq!(docked_with_bt["capture"]["selectedSource"], "input:airpods");
    assert_eq!(docked_with_bt["capture"]["canStart"], true);

    let no_bt = send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true},
                {"id": "shure-usb", "name": "Shure MV7", "transport": "usb", "isDefault": false},
                {"id": "builtin", "name": "MacBook Pro 麦克风", "transport": "built_in", "isDefault": false}
            ]
        }),
    );
    assert_eq!(no_bt["capture"]["selectedSource"], "input:shure-usb");
    assert_eq!(no_bt["capture"]["canStart"], true);

    let no_usb = send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true},
                {"id": "builtin", "name": "MacBook Pro 麦克风", "transport": "built_in", "isDefault": false}
            ]
        }),
    );
    assert_eq!(no_usb["capture"]["selectedSource"], "input:builtin");
    assert_eq!(no_usb["capture"]["canStart"], true);

    connect_bean(&mut rt, "bean-only-dji", "soundcore Work (CC:A3)");
    let only_dji_with_bean = send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true}
            ]
        }),
    );
    assert_eq!(only_dji_with_bean["capture"]["selectedSource"], "bean");
    assert_eq!(only_dji_with_bean["capture"]["canStart"], true);

    let blocked_air = send(&mut rt, json!({"type": "device_disconnect"}));
    assert_eq!(blocked_air["capture"]["selectedSource"], "system_default");
    assert_eq!(blocked_air["capture"]["canStart"], false);

    let manual_sys_default_blocked = send(
        &mut rt,
        json!({"type": "select_capture_source", "source": "system_default"}),
    );
    assert_eq!(
        manual_sys_default_blocked["capture"]["selectedSource"],
        "system_default"
    );
    assert_eq!(
        manual_sys_default_blocked["capture"]["selectionMode"],
        "manual"
    );
    assert_eq!(manual_sys_default_blocked["capture"]["canStart"], false);
    send(&mut rt, json!({"type": "select_capture_source", "source": "auto"}));

    connect_bean(&mut rt, "bean-2", "soundcore Work (CC:A3)");
    packet(&mut rt, &tx(false));
    let manual_dji = send(&mut rt, json!({"type": "select_capture_source", "source": "dji"}));
    assert_eq!(manual_dji["capture"]["selectedSource"], "dji");
    assert_eq!(manual_dji["capture"]["selectionMode"], "manual");
    assert_eq!(manual_dji["capture"]["canStart"], true);
    assert_eq!(manual_dji["capture"]["canIncludeSystemAudio"], true);
    let docked_manual = packet(&mut rt, &tx(true));
    assert_eq!(docked_manual["capture"]["selectedSource"], "dji");
    assert_eq!(docked_manual["capture"]["canStart"], false);

    let manual_bean = send(&mut rt, json!({"type": "select_capture_source", "source": "bean"}));
    assert_eq!(manual_bean["capture"]["selectedSource"], "bean");
    assert_eq!(manual_bean["capture"]["selectionMode"], "manual");
    assert_eq!(manual_bean["capture"]["canStart"], true);
    assert_eq!(manual_bean["capture"]["canIncludeSystemAudio"], false);
}

#[test]
fn mode_picker_projects_dji_ready_case_mounted_and_disconnected_states() {
    let tmp = Temp::new();
    let case_root = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();

    let disconnected = send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "builtin", "name": "MacBook Pro 麦克风", "transport": "built_in", "isDefault": true}
            ]
        }),
    );
    let picker = &disconnected["workspaces"]["picker"];
    assert_eq!(picker["djiState"], "disconnected");
    assert_eq!(picker["djiBadge"], "DJI 未连接");
    assert_eq!(picker["djiBadgeTone"], "muted");
    assert_eq!(picker["primaryHardwareKind"], "system");
    assert_eq!(picker["primaryHardwareTitle"], "MacBook Pro 麦克风");
    assert_eq!(picker["primaryHardwareBadge"], "本机内置");
    assert_eq!(picker["secondaryDjiReady"], false);
    assert_eq!(
        picker["guidanceText"],
        "当前使用「MacBook Pro 麦克风」，可连接录音豆随身记录，或直接打开下方模式开关。"
    );

    send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": true},
                {"id": "builtin", "name": "MacBook Pro 麦克风", "transport": "built_in", "isDefault": false}
            ]
        }),
    );
    send(&mut rt, json!({"type": "dji_usb_connected", "productId": 16405}));
    let ready = packet(&mut rt, &tx(false));
    let picker = &ready["workspaces"]["picker"];
    assert_eq!(picker["djiState"], "rx_ready");
    assert_eq!(picker["djiBadge"], "DJI 已就绪");
    assert_eq!(picker["djiBadgeTone"], "success");
    assert_eq!(picker["sourceBadge"], "DJI 专属");
    assert_eq!(picker["canSwitchToDji"], false);
    assert!(
        picker["djiSummary"]
            .as_str()
            .is_some_and(|s| s.contains("TX1") && !s.contains('·')),
        "unexpected djiSummary: {}",
        picker["djiSummary"]
    );
    assert_eq!(
        picker["guidanceText"],
        "DJI Mic Mini 2S 已就绪，可打开下方模式开关，或按 TX 电源键独立内录后回仓导入"
    );

    let manual_builtin = send(
        &mut rt,
        json!({"type": "select_capture_source", "source": "input:builtin"}),
    );
    assert_eq!(manual_builtin["workspaces"]["picker"]["canSwitchToDji"], true);
    send(&mut rt, json!({"type": "select_capture_source", "source": "auto"}));

    packet(&mut rt, &tx(true));
    let wav_rel = "TX_MIC001_20261206_100000/TX01_MIC001_20261206_100000_orig.wav";
    let mounted = send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-vol-1",
                "label": "NO NAME",
                "mountPath": case_root.0,
                "isRemovable": true,
                "relativeWavPaths": [wav_rel]
            }]
        }),
    );
    let picker = &mounted["workspaces"]["picker"];
    assert_eq!(picker["djiState"], "case_mounted");
    assert_eq!(picker["djiBadge"], "充电仓已挂载");
    assert_eq!(picker["djiBadgeTone"], "info");
    assert_eq!(picker["djiImportVolumeId"], "case-vol-1");
    assert!(
        picker["djiSummary"]
            .as_str()
            .is_some_and(|s| s.contains("DJI TX1") && s.contains("正在导入")),
        "unexpected djiSummary: {}",
        picker["djiSummary"]
    );
    assert!(
        picker["guidanceText"]
            .as_str()
            .is_some_and(|s| s.contains("只读导入") && s.contains("MacBook Pro 麦克风")),
        "unexpected guidanceText: {}",
        picker["guidanceText"]
    );

    send(&mut rt, json!({"type": "dji_volumes_changed", "volumes": []}));
    send(&mut rt, json!({"type": "dji_usb_disconnected"}));
    connect_bean(&mut rt, "bean-picker", "soundcore Work (63:9D)");
    let bean_connected = rt.snapshot(NOW);
    let picker = &bean_connected["workspaces"]["picker"];
    assert_eq!(picker["djiState"], "disconnected");
    assert_eq!(picker["primaryHardwareKind"], "bean");
    assert_eq!(picker["primaryHardwareTitle"], "soundcore Work (63:9D)");
    assert_eq!(picker["primaryHardwareBadge"], "录音豆 已连接");
    assert_eq!(picker["secondaryDjiReady"], false);
    assert_eq!(picker["canSwitchToBean"], false);
    assert_eq!(picker["beanBadge"], "录音豆 已连接");

    let manual_mac = send(
        &mut rt,
        json!({"type": "select_capture_source", "source": "input:builtin"}),
    );
    assert_eq!(manual_mac["workspaces"]["picker"]["primaryHardwareKind"], "bean");
    assert_eq!(manual_mac["workspaces"]["picker"]["canSwitchToBean"], true);
}

#[test]
fn mode_picker_guards_missing_usb_input_active_recording_and_stale_bean_release() {
    let tmp = Temp::new();
    let case_root = Temp::new();
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();

    // (1a) DUML reports TX online (audio_ready == true), but CoreAudio has NOT enumerated DJI USB input yet.
    send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "builtin", "name": "MacBook Pro 麦克风", "transport": "built_in", "isDefault": true}
            ]
        }),
    );
    send(&mut rt, json!({"type": "dji_usb_connected", "productId": 16405}));
    let missing_usb_input = packet(&mut rt, &tx(false));
    let picker = &missing_usb_input["workspaces"]["picker"];
    assert_eq!(picker["djiState"], "rx_waiting_tx");
    assert_eq!(picker["djiBadge"], "等待 USB 音频");
    assert_eq!(picker["djiBadgeTone"], "warning");
    assert_eq!(picker["canSwitchToDji"], false);
    assert!(
        !picker["guidanceText"].as_str().unwrap().contains("可点右侧切换"),
        "must not promise DJI switch button when USB input is missing: {}",
        picker["guidanceText"]
    );
    assert!(
        !picker["guidanceText"].as_str().unwrap().contains("可打开下方模式开关"),
        "must not claim DJI ready when USB input is missing: {}",
        picker["guidanceText"]
    );

    // (1b) Enumerate DJI USB input so dji_ready == true, then start recording on builtin mic.
    send(
        &mut rt,
        json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "2CA3:4015", "name": "Wireless Mic Rx", "transport": "usb", "isDefault": false},
                {"id": "builtin", "name": "MacBook Pro 麦克风", "transport": "built_in", "isDefault": true}
            ]
        }),
    );
    let recording_builtin = send(
        &mut rt,
        json!({"type": "start_microphone", "inputId": "builtin", "clockNs": 1_000_000_000u64}),
    );
    let picker = &recording_builtin["workspaces"]["picker"];
    assert_eq!(picker["djiState"], "rx_ready");
    assert_eq!(picker["canSwitchToDji"], false);
    assert!(
        !picker["guidanceText"].as_str().unwrap().contains("可点右侧切换"),
        "must not promise DJI switch button while actively recording: {}",
        picker["guidanceText"]
    );
    let mic = recording_builtin["microphone"].clone();
    send(&mut rt, json!({"type": "cancel_microphone"}));
    send(
        &mut rt,
        json!({
            "type": "microphone_stopped",
            "recordId": mic["recordId"],
            "sessionId": mic["sessionId"],
            "lane": "microphone",
            "sequence": 0,
            "epoch": 0
        }),
    );

    // (2) Stale bean phone-handoff release must NOT shadow DJI-first guidance when DJI RX or case is active.
    send(&mut rt, json!({"type": "dji_usb_disconnected"}));
    let released = send(&mut rt, json!({"type": "device_release"}));
    assert_eq!(released["workspaces"]["picker"]["beanControlOwner"], "phone");
    assert!(released["workspaces"]["picker"]["guidanceText"]
        .as_str()
        .unwrap()
        .contains("iPhone 飞书妙记"));

    // Plugging in DJI RX ready supersedes stale bean release copy.
    send(&mut rt, json!({"type": "dji_usb_connected", "productId": 16405}));
    let dji_after_release = packet(&mut rt, &tx(false));
    assert_eq!(dji_after_release["workspaces"]["picker"]["djiState"], "rx_ready");
    assert_eq!(
        dji_after_release["workspaces"]["picker"]["guidanceText"],
        "DJI Mic Mini 2S 已就绪，可打开下方模式开关，或按 TX 电源键独立内录后回仓导入"
    );

    // Mounting charging case also supersedes stale bean release copy.
    packet(&mut rt, &tx(true));
    let case_after_release = send(
        &mut rt,
        json!({
            "type": "dji_volumes_changed",
            "volumes": [{
                "volumeId": "case-rel-1",
                "label": "NO NAME",
                "mountPath": case_root.0,
                "isRemovable": true,
                "relativeWavPaths": ["TX_MIC001_20261206_100000/TX01_MIC001_20261206_100000_orig.wav"]
            }]
        }),
    );
    assert_eq!(
        case_after_release["workspaces"]["picker"]["djiState"],
        "case_mounted"
    );
    assert!(
        case_after_release["workspaces"]["picker"]["guidanceText"]
            .as_str()
            .unwrap()
            .contains("只读导入"),
        "expected case_mounted guidance after bean release, got: {}",
        case_after_release["workspaces"]["picker"]["guidanceText"]
    );
}

#[test]
fn case_cloud_auto_upload_requires_both_an_audio_key_and_permission() {
    for (policy, has_key) in [("cloud_allowed", false), ("local_only", true)] {
        let tmp = Temp::new();
        let volume = Temp::new();
        let name = "TX01_MIC001_20261207_072209_orig.wav";
        fs::write(volume.0.join(name), wav(1, 16, &[1; 640])).unwrap();
        let mut rt = KoeRuntime::open(&tmp.0).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut config = json!({"type":"configure_provider","asrProvider":"deepseek",
            "asrEndpoint":format!("http://{}/asr",listener.local_addr().unwrap()),"model":"fixture"});
        if has_key {
            config["deepseekApiKey"] = json!("fixture");
        }
        assert!(send(&mut rt, config)["error"].is_null());
        send(&mut rt, json!({"type":"configure_speech","engine":"cloud"}));
        send(
            &mut rt,
            json!({"type":"set_meeting_audio_policy","policy":policy}),
        );
        send(
            &mut rt,
            json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"case","label":"NO NAME",
            "mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name]}]}),
        );
        let imported = wait_for_import(&mut rt);
        assert_eq!(imported["records"][0]["status"], "待手动转写");
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    }
}

#[test]
fn auto_discovered_case_remembers_only_recorder_named_audio_across_restart() {
    let tmp = Temp::new();
    let volume = Temp::new();
    let name = "TX01_MIC001_20261207_072209_orig.wav";
    fs::write(volume.0.join(name), wav(1, 16, &[1; 640])).unwrap();
    fs::write(volume.0.join("private.wav"), wav(1, 16, &[2; 640])).unwrap();
    let mount = json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"case","label":"NO NAME",
        "mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name,"private.wav"]}]});
    for _ in 0..2 {
        let mut rt = KoeRuntime::open(&tmp.0).unwrap();
        send(&mut rt, mount.clone());
        let done = wait_for_import(&mut rt);
        assert_eq!(done["records"].as_array().unwrap().len(), 1);
        assert_eq!(done["dji"]["volumes"][0]["remembered"], true);
    }
}

#[test]
fn transient_dji_mount_imports_named_wav_without_persisting_identity() {
    let root = Temp::new();
    let volume = Temp::new();
    let name = "TX01_MIC001_20261207_072209_orig.wav";
    fs::write(volume.0.join(name), wav(1, 16, &[1; 640])).unwrap();
    let mut rt = KoeRuntime::open(&root.0).unwrap();
    send(&mut rt, json!({"type":"dji_volumes_changed","volumes":[{"volumeId":"transient:test","label":"NO NAME",
        "mountPath":volume.0,"isRemovable":true,"relativeWavPaths":[name]}]}));
    let done = wait_for_import(&mut rt);
    assert_eq!(done["records"].as_array().unwrap().len(), 1);
    assert_eq!(done["dji"]["volumes"][0]["remembered"], false);
}

#[test]
fn binary_dji_usb_ingest_elides_unchanged_and_replays_cleanly() {
    let live = Temp::new();
    let mut rt = KoeRuntime::open_with_env(
        &live.0,
        Box::<koe_runtime::credentials::IsolatedCredentials>::default(),
        koe_runtime::RuntimeEnv::deterministic(NOW, 7, Some(8 * 3600)),
    )
    .unwrap();
    connected(&mut rt);
    let gen0 = rt.generation();

    let gen1 = rt.ingest_dji_usb_packet(&RX, NOW);
    assert_eq!(gen1, gen0 + 1);
    let snap1 = rt.snapshot(NOW);
    assert_eq!(snap1["dji"]["pendingOutbound"].as_array().unwrap().len(), 1);
    let seq = snap1["dji"]["pendingOutbound"][0]["seq"].as_u64().unwrap();
    send(&mut rt, json!({"type": "dji_outbound_ack", "upToSeq": seq}));
    let steady = rt.generation();

    assert_eq!(rt.ingest_dji_usb_packet(&RX, NOW), steady);
    assert_eq!(rt.ingest_dji_usb_packet(&[], NOW), steady);

    let tx_packet = tx(false);
    let gen2 = rt.ingest_dji_usb_packet(&tx_packet, NOW);
    assert_eq!(gen2, steady + 1);
    assert_eq!(rt.snapshot(NOW)["dji"]["audioReady"], true);
    assert_eq!(rt.ingest_dji_usb_packet(&tx_packet, NOW), gen2);

    let bundle = rt.export_diagnostics_bundle(NOW);
    let replay = Temp::new();
    let report = KoeRuntime::replay_bundle(&replay.0, &bundle).unwrap();
    assert_eq!(
        Some(report.final_generation),
        bundle.doctor["generation"].as_u64()
    );
    assert_eq!(report.doctor["dji"], bundle.doctor["dji"]);
}
