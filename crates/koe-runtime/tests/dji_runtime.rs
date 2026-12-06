#![allow(clippy::unwrap_used)]
use koe_engine::dji::duml::{crc16_duml, crc8_duml};
use koe_runtime::KoeRuntime;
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
        json!({"type":"remember_dji_volume","volumeId":"case"}),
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
        json!({"type":"import_dji_volume","volumeId":"case"}),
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
        json!({"type":"import_dji_volume","volumeId":"case"}),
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
    send(&mut rt, mounted("case"));
    send(
        &mut rt,
        json!({"type":"import_dji_volume","volumeId":"case"}),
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
        json!({"type":"import_dji_volume","volumeId":"case"}),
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
        json!({"type":"import_dji_volume","volumeId":"case"}),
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
        json!({"type":"import_dji_volume","volumeId":"case"}),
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
        json!({"type":"set_dji_auto_import","enabled":false}),
    );
    drop(rt);
    let mut rt = KoeRuntime::open(&tmp.0).unwrap();
    let s = send(&mut rt, volumes);
    assert_eq!(s["dji"]["autoImportEnabled"], false);
    assert_eq!(s["dji"]["volumes"][0]["remembered"], true);
    send(
        &mut rt,
        json!({"type":"set_dji_auto_import","enabled":true}),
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
        json!({"type":"import_dji_volume","volumeId":"case"}),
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
        .workspace()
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
    assert!(!rt.workspace().records().values().any(|record| matches!(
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

    send(
        &mut rt,
        json!({"type":"import_dji_volume","volumeId":"3C35181C-7160-3858-9662-BFE39C09932A"}),
    );
    let s = wait_for_import(&mut rt);
    assert_eq!(s["dji"]["volumes"][0]["lastImportedCount"], 1);
    assert_eq!(s["dji"]["volumes"][0]["lastFailedCount"], 0);
    send(
        &mut rt,
        json!({"type":"import_dji_volume","volumeId":"E05A1B7C-C0E6-35B1-AAB8-5CBAA3ACA191"}),
    );
    let s = wait_for_import(&mut rt);
    assert_eq!(s["dji"]["volumes"][1]["lastImportedCount"], 1);
    assert_eq!(s["dji"]["volumes"][1]["lastFailedCount"], 0);
    assert_eq!(s["records"].as_array().unwrap().len(), 2);
    assert!(s["records"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["durationMs"] == 1000));
}
