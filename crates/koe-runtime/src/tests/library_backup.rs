use super::common::{command_at, poll_until, Sandbox, NOW};
use crate::KoeRuntime;
use koe_client_services::product_store::library_backup::{LibrarySource, RestoreTarget};
use koe_client_services::{product_store::ProductStore, recording_assets};
use koe_engine::product::{RecordMode, RecordOrigin};
use serde_json::{json, Value};
use std::fs;
use std::time::Duration;

fn fixture() -> (Sandbox, KoeRuntime) {
    let dir = Sandbox::new("koe-library-archive");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        for id in ["saved", "trashed"] {
            w.insert_record(
                id.into(),
                id.into(),
                RecordOrigin::ImportedAudio,
                0,
                NOW,
                1000,
            )?;
            w.set_record_mode(id, RecordMode::Meeting)?;
            w.append_transcript(id, "黄河的支流", 0, 900, "fixture")?;
        }
        w.trash_record("trashed", NOW * 1000)?;
        Ok(())
    })
    .unwrap();
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(32_000, 16_000).to_vec();
    wav.resize(32_044, 0);
    recording_assets::save_audio(&dir.0, "saved", &wav).unwrap();
    (dir, rt)
}

fn finish(rt: &mut KoeRuntime, now: u64) -> Value {
    poll_until(rt, Duration::from_secs(20), |rt| {
        rt.poll_timers(10, now);
        let snap = rt.snapshot(now);
        (snap["libraryBackup"]["busy"] != true).then_some(snap)
    })
}

pub(super) fn success(rt: &mut KoeRuntime, command: Value) -> Value {
    command_at(rt, command, NOW);
    let snap = finish(rt, NOW);
    assert!(snap["error"].is_null(), "{}", snap["error"]);
    snap["libraryBackup"].clone()
}

fn dispatch(rt: &mut KoeRuntime, command: Value) -> Value {
    let snap: Value = serde_json::from_str(&rt.dispatch_json(&command.to_string(), NOW)).unwrap();
    if snap["libraryBackup"]["busy"] == true {
        finish(rt, NOW)
    } else {
        snap
    }
}

fn configure(rt: &mut KoeRuntime, days: u64, audio: bool) {
    command_at(
        rt,
        json!({"type":"configure_library_backup","intervalDays":days,"keepCount":2,"includeAudio":audio}),
        NOW,
    );
}

#[test]
fn backup_is_portable_preflighted_and_keeps_destination_settings_and_writer_lock() {
    let (dir, mut rt) = fixture();
    command_at(
        &mut rt,
        json!({"type":"configure_provider","model":"private-local-model","chatEndpoint":"http://127.0.0.1:8888/chat/completions"}),
        NOW,
    );
    fs::write(dir.0.join("confidential.txt"), "private-file-sentinel").unwrap();
    fs::create_dir_all(dir.0.join("cloud-asr-checkpoints")).unwrap();
    fs::write(
        dir.0.join("cloud-asr-checkpoints").join("checkpoint.json"),
        "private-checkpoint-sentinel",
    )
    .unwrap();
    let backup = success(&mut rt, json!({"type":"create_library_backup"}));
    let entry = &backup["entries"][0];
    assert_eq!(entry["audioCount"], 1);
    assert_eq!(entry["recordCount"], 2);
    let path = entry["path"].as_str().unwrap();
    let bytes = fs::read(path).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("private-"));
    assert!(!String::from_utf8_lossy(&bytes).contains("127.0.0.1:8888"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
    }
    let other = Sandbox::new("koe-receive-backup");
    let mut dest = KoeRuntime::open(&other.0).unwrap();
    command_at(
        &mut dest,
        json!({"type":"set_ble_auto_connect","enabled":false}),
        NOW,
    );
    dest.commit(|w| {
        w.insert_record(
            "before".into(),
            "本地".into(),
            RecordOrigin::ImportedAudio,
            0,
            NOW,
            1000,
        )
    })
    .unwrap();
    let copy = other.0.join("transfer.koebackup");
    fs::write(&copy, &bytes).unwrap();
    let pre = success(
        &mut dest,
        json!({"type":"preview_library_restore","path":copy}),
    );
    fs::remove_file(&copy).unwrap();
    assert!(dest.store.record("before").is_some());
    assert_eq!(pre["preview"]["currentRecordCount"], 1);
    assert_eq!(pre["preview"]["recordCount"], 2);
    let confirm = json!({"type":"confirm_library_restore","token":pre["preview"]["token"]});
    let done = success(&mut dest, confirm.clone());
    assert!(done["preview"].is_null());
    assert!(ProductStore::open(&other.0).is_err());
    assert!(dest.store.record("before").is_none());
    assert!(dest.store.record_header("trashed").unwrap().is_trashed());
    assert_eq!(dest.snapshot(NOW)["device"]["autoConnect"], false);
    assert_eq!(
        fs::read(other.0.join("audio/saved.wav")).unwrap(),
        fs::read(dir.0.join("audio/saved.wav")).unwrap()
    );
    assert!(dispatch(&mut dest, confirm)["error"].is_string());
    drop(dest);
    let mut dest = KoeRuntime::open(&other.0).unwrap();
    let result = command_at(
        &mut dest,
        json!({"type":"search_records","query":"黄河"}),
        NOW,
    );
    assert_eq!(result["recordSearch"]["totalHits"], 1);
    assert!(!dest.store.state().ble_auto_connect);
}

#[test]
fn corrupt_truncated_stale_and_cancelled_restores_never_replace_the_library() {
    let (dir, mut rt) = fixture();
    let backup = success(&mut rt, json!({"type":"create_library_backup"}));
    let entry = &backup["entries"][0];
    let path = entry["path"].as_str().unwrap();
    let bytes = fs::read(path).unwrap();
    let bad = dir.0.join("bad.koebackup");
    for mode in 0..3 {
        let mut blob = bytes.clone();
        match mode {
            0 => blob[100] ^= 1,
            1 => {
                blob.truncate(blob.len() / 2);
            }
            _ => {
                blob.push(0);
            }
        }
        fs::write(&bad, blob).unwrap();
        let snap = dispatch(
            &mut rt,
            json!({"type":"preview_library_restore","path":bad}),
        );
        assert!(snap["error"].is_string());
        assert!(snap["libraryBackup"]["preview"].is_null());
    }
    for cancel in [true, false] {
        let pre = success(
            &mut rt,
            json!({"type":"preview_library_restore","path":path}),
        );
        if cancel {
            success(&mut rt, json!({"type":"cancel_library_restore"}));
        } else {
            rt.commit(|w| w.set_record_project("saved", Some("校对")))
                .unwrap();
        }
        let bad = dispatch(
            &mut rt,
            json!({"type":"confirm_library_restore","token":pre["preview"]["token"]}),
        );
        assert!(bad["error"].is_string());
        assert!(dir.0.join("audio/saved.wav").exists());
    }
    assert_eq!(
        rt.store.record_header("saved").unwrap().project(),
        Some("校对")
    );
    assert!(dispatch(
        &mut rt,
        json!({"type":"delete_library_backup","id":"../workspace.db"})
    )["error"]
        .is_string());
    success(
        &mut rt,
        json!({"type":"delete_library_backup","id":entry["id"]}),
    );
    assert!(!std::path::Path::new(path).exists());
}

#[test]
fn scheduled_text_only_backups_rotate_only_automatic_entries_and_survive_restart() {
    let (dir, mut rt) = fixture();
    configure(&mut rt, 0, false);
    let manual = success(&mut rt, json!({"type":"create_library_backup"}));
    assert_eq!(manual["entries"][0]["audioCount"], 0);
    configure(&mut rt, 1, false);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(rt.snapshot(NOW)["libraryBackup"]["intervalDays"], 1);
    for day in 1..=3 {
        let now = NOW + day * 86400;
        rt.poll_timers(60_000, now);
        let result = finish(&mut rt, now);
        assert!(result["error"].is_null(), "{}", result["error"]);
        assert_eq!(result["libraryBackup"]["lastSuccessEpochSec"], now);
        assert_eq!(
            result["libraryBackup"]["entries"].as_array().unwrap().len(),
            1 + day.min(2) as usize
        );
    }
    let path = &manual["entries"][0]["path"];
    assert!(std::path::Path::new(path.as_str().unwrap()).is_file());
    configure(&mut rt, 0, false);
    let pre = success(
        &mut rt,
        json!({"type":"preview_library_restore","path":path}),
    );
    assert_eq!(pre["preview"]["includeAudio"], false);
    success(
        &mut rt,
        json!({"type":"confirm_library_restore","token":pre["preview"]["token"]}),
    );
    assert!(rt.store.record("saved").is_some());
    assert!(!dir.0.join("audio/saved.wav").exists());
}

#[test]
fn automatic_backup_keeps_expiring_audio_until_the_replacement_is_readable() {
    let (dir, mut rt) = fixture();
    let audio = dir.0.join("audio/saved.wav");
    let original = fs::read(&audio).unwrap();
    rt.retention.set_retention_days(&dir.0, 7).unwrap();
    rt.configure_library_backup(7, 1, true).unwrap();
    let old = LibrarySource::capture(&rt.store, rt.retention.incomplete_transcription_ids())
        .unwrap()
        .create(NOW, true, true)
        .unwrap();
    drop(rt);

    // First tick after a week away starts the worker and runs the due sweep.
    // The worker cannot publish its result to the runtime until another tick.
    let due = NOW + 7 * 86_400;
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.poll_timers(1_000, due);
    assert!(rt.library_backup.busy());
    assert!(audio.exists(), "expired audio was removed during backup");
    let done = finish(&mut rt, due);
    assert!(done["error"].is_null(), "{}", done["error"]);
    assert!(!audio.exists(), "the deferred sweep did not resume");
    assert!(!old.path.exists());
    let entries = done["libraryBackup"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["createdEpochSec"], due);
    let dest = Sandbox::new("koe-retention-backup");
    let mut other = KoeRuntime::open(&dest.0).unwrap();
    restore_from(&mut other, &entries[0]["path"]);
    assert_eq!(fs::read(dest.0.join("audio/saved.wav")).unwrap(), original);
}

#[test]
fn reopening_cleans_only_abandoned_managed_backup_writes_under_the_writer_lock() {
    use koe_client_base::atomic_fs::write_atomic_private;

    let (dir, rt) = fixture();
    let finished = LibrarySource::capture(&rt.store, rt.retention.incomplete_transcription_ids())
        .unwrap()
        .create(NOW, false, true)
        .unwrap();
    let folder = dir.0.join("library-backups");
    let bytes = fs::read(&finished.path).unwrap();
    let abandoned = folder.join(".koe-1800000000-0001.koebackup.221.42.tmp");
    write_atomic_private(&abandoned, &bytes[..100]).unwrap();
    let unrelated = folder.join(".other.koebackup.221.42.tmp");
    write_atomic_private(&unrelated, &bytes[..100]).unwrap();
    let foreign = folder.join(".koe-1800000000-0002.koebackup.221.42.tmp");
    write_atomic_private(&foreign, b"unrelated bytes").unwrap();
    let nested = folder.join(".koe-1800000000-0003.koebackup.221.42.tmp");
    fs::create_dir(&nested).unwrap();
    #[cfg(unix)]
    let link = folder.join(".koe-1800000000-0004.koebackup.221.42.tmp");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&finished.path, &link).unwrap();
    assert!(KoeRuntime::open(&dir.0).is_err());
    assert!(abandoned.exists());
    drop(rt);
    let reopened = KoeRuntime::open(&dir.0).unwrap();
    assert!(
        !abandoned.exists(),
        "interrupted backup still occupies space"
    );
    assert_eq!(fs::read(&finished.path).unwrap(), bytes);
    assert_eq!(fs::read(unrelated).unwrap(), &bytes[..100]);
    assert_eq!(fs::read(foreign).unwrap(), b"unrelated bytes");
    assert!(nested.is_dir());
    #[cfg(unix)]
    assert!(link.is_symlink());
    assert_eq!(
        reopened.snapshot(NOW)["libraryBackup"]["entries"][0]["id"],
        finished.id
    );
}

#[test]
fn reopen_rolls_back_an_interrupted_library_switch_before_normal_migration() {
    for install_audio in [false, true] {
        let (dir, mut rt) = fixture();
        rt.configure_inbox_sync(true, Some(dir.0.to_string_lossy().into_owned()), NOW)
            .unwrap();
        drop(rt);
        let empty = Sandbox::new("koe-aborted-candidate");
        drop(KoeRuntime::open(&empty.0).unwrap());
        let work = dir.0.join(".koe-library-restore");
        let old = work.join("previous");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(work.join("new")).unwrap();
        fs::write(work.join("owner"), "koe-library-v1").unwrap();
        fs::write(work.join("installing"), br#"["workspace.db","audio"]"#).unwrap();
        fs::rename(dir.0.join("workspace.db"), old.join("workspace.db")).unwrap();
        fs::copy(empty.0.join("workspace.db"), dir.0.join("workspace.db")).unwrap();
        if install_audio {
            fs::rename(dir.0.join("audio"), old.join("audio")).unwrap();
            fs::create_dir(dir.0.join("audio")).unwrap();
        }
        let restored = KoeRuntime::open(&dir.0).unwrap();
        assert!(restored.store.record("saved").is_some());
        assert!(
            restored.inbox_sync_dto(NOW).enabled,
            "legacy journals never owned inbox state"
        );
        assert!(dir.0.join("audio/saved.wav").exists());
        assert!(!work.exists());
    }
}

#[test]
fn failed_install_and_staging_mutations_preserve_current_data_and_allow_retry() {
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
    let (dir, mut rt) = fixture();
    let backup = LibrarySource::capture(&rt.store, rt.retention.incomplete_transcription_ids())
        .unwrap()
        .create(NOW, false, true)
        .unwrap();
    rt.commit(|w| w.set_record_project("saved", Some("本地修改")))
        .unwrap();
    mark_incomplete(&mut rt, "saved");
    rt.configure_inbox_sync(true, Some(dir.0.to_string_lossy().into_owned()), NOW)
        .unwrap();
    let retention = dir.0.join("retention-settings.json");
    let inbox = dir.0.join("inbox-bridge.json");
    let original_retention = fs::read(&retention).unwrap();
    let original_inbox = fs::read(&inbox).unwrap();
    for (point, skip) in [
        (FsFaultPoint::AtomicRename, 1),
        (FsFaultPoint::AtomicRename, 2),
        (FsFaultPoint::AtomicRename, 4),
        (FsFaultPoint::StoreDirSync, 0),
    ] {
        let candidate = RestoreTarget::try_from(&rt.store)
            .unwrap()
            .prepare(&backup.path, "fixture")
            .unwrap()
            .with_local_settings(b"{}", Some(b"{}"))
            .unwrap()
            .verify()
            .unwrap();
        let fault = arm_fs_fault(point, skip, "simulated install failure");
        let result = rt.store.install_library(candidate);
        drop(fault);
        assert!(result.is_err());
        assert!(!rt.store.requires_reopen());
        assert_eq!(fs::read(&retention).unwrap(), original_retention);
        assert_eq!(fs::read(&inbox).unwrap(), original_inbox);
        assert_eq!(
            rt.store.record_header("saved").unwrap().project(),
            Some("本地修改")
        );
        assert!(dir.0.join("audio/saved.wav").exists());
        assert!(!dir.0.join(".koe-library-restore").exists());
        assert!(ProductStore::open(&dir.0).is_err());
    }
    for name in ["saved.wav", "rogue.wav"] {
        let staged = RestoreTarget::try_from(&rt.store)
            .unwrap()
            .prepare(&backup.path, "fixture")
            .unwrap();
        fs::write(
            dir.0.join(".koe-library-restore/new/audio").join(name),
            b"changed",
        )
        .unwrap();
        assert!(staged.verify().is_err(), "{name}");
    }
    drop(rt);
    let rt = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(
        rt.store.record_header("saved").unwrap().project(),
        Some("本地修改")
    );
}

#[test]
fn restoring_old_recordings_restarts_the_local_retention_window() {
    let (_dir, rt) = fixture();
    let archive = LibrarySource::capture(&rt.store, rt.retention.incomplete_transcription_ids())
        .unwrap()
        .create(NOW, false, true)
        .unwrap();
    let dest = Sandbox::new("koe-restored-old");
    let mut other = KoeRuntime::open(&dest.0).unwrap();
    let now = NOW + 400 * 86400;
    command_at(
        &mut other,
        json!({"type":"preview_library_restore","path":archive.path}),
        now,
    );
    let check = finish(&mut other, now);
    let token = &check["libraryBackup"]["preview"]["token"];
    command_at(
        &mut other,
        json!({"type":"confirm_library_restore","token":token}),
        now,
    );
    let result = finish(&mut other, now);
    assert!(result["error"].is_null(), "{}", result["error"]);
    assert!(dest.0.join("audio/saved.wav").exists());
    drop(other);
    let mut other = KoeRuntime::open(&dest.0).unwrap();
    other.poll_timers(1000, now + 1000);
    assert!(dest.0.join("audio/saved.wav").exists());
}

#[test]
fn damaged_payload_must_not_count_as_a_completed_scheduled_backup() {
    use koe_client_base::fault_injection::{run_at_fs_fault, FsFaultPoint};
    let (dir, rt) = fixture();
    let folder = dir.0.join("library-backups");
    let fault = run_at_fs_fault(FsFaultPoint::AtomicRename, move || {
        let tmp = fs::read_dir(&folder)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut bytes = fs::read(&tmp).unwrap();
        bytes[12] ^= 1; // Header and manifest intact, first payload damaged.
        fs::write(tmp, bytes).unwrap();
    });
    let result = LibrarySource::capture(&rt.store, rt.retention.incomplete_transcription_ids())
        .unwrap()
        .create(NOW, true, true);
    drop(fault);
    assert!(result.is_err());
    assert!(
        koe_client_services::product_store::library_backup::list(&dir.0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn reopening_recovers_interrupted_owner_creation_and_final_cleanup_only() {
    for (folder, tmp) in [
        (".koe-library-restore", None),
        (".koe-library-restore", Some(".owner.221.42.tmp")),
        (".koe-library-retired", None),
    ] {
        let (dir, rt) = fixture();
        drop(rt);
        let path = dir.0.join(folder);
        fs::create_dir(&path).unwrap();
        if let Some(tmp) = tmp {
            fs::write(path.join(tmp), b"koe-libr").unwrap();
        }
        let opened = KoeRuntime::open(&dir.0).unwrap();
        assert!(opened.store.record("saved").is_some());
        assert!(!path.exists());
    }
    let (dir, rt) = fixture();
    drop(rt);
    let work = dir.0.join(".koe-library-restore");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("unknown"), "keep").unwrap();
    assert!(KoeRuntime::open(&dir.0).is_err());
    assert_eq!(fs::read(work.join("unknown")).unwrap(), b"keep");
}

#[test]
fn lost_previous_database_during_restore_does_not_create_an_empty_workspace() {
    let (dir, rt) = fixture();
    drop(rt);
    let work = dir.0.join(".koe-library-restore");
    fs::create_dir_all(work.join("previous")).unwrap();
    fs::create_dir(work.join("new")).unwrap();
    fs::write(work.join("owner"), "koe-library-v1").unwrap();
    fs::write(work.join("installing"), br#"["workspace.db","audio"]"#).unwrap();
    fs::rename(dir.0.join("workspace.db"), dir.0.join("held.db")).unwrap();
    assert!(KoeRuntime::open(&dir.0).is_err());
    assert!(work.join("installing").exists());
    assert!(!dir.0.join("workspace.db").exists());
}

#[test]
fn changes_after_background_verification_invalidate_the_install() {
    let (dir, rt) = fixture();
    let mut store = rt.store;
    let backup = LibrarySource::capture(&store, rt.retention.incomplete_transcription_ids())
        .unwrap()
        .create(NOW, false, true)
        .unwrap();
    for name in [
        ".koe-library-restore/new/audio/saved.wav",
        ".koe-library-restore/new/audio/extra.wav",
        "retention-settings.json",
        "inbox-bridge.json",
    ] {
        let checked = RestoreTarget::try_from(&store)
            .unwrap()
            .prepare(&backup.path, "fixture")
            .unwrap()
            .with_local_settings(b"{}", None)
            .unwrap()
            .verify()
            .unwrap();
        fs::write(dir.0.join(name), b"changed").unwrap();
        assert!(store.install_library(checked).is_err(), "{name}");
        assert_eq!(
            fs::metadata(dir.0.join("audio/saved.wav")).unwrap().len(),
            32_044
        );
        assert!(!dir.0.join(".koe-library-restore").exists());
    }
}

#[test]
fn opus_only_system_and_dji_lanes_restore_with_original_bytes_and_decode_after_reopen() {
    use koe_engine::product::CaptureLaneRecord;
    let source = Sandbox::new("koe-opus-source");
    let mut rt = KoeRuntime::open(&source.0).unwrap();
    let assets = [
        ("dual", "microphone", "dual"),
        ("dual", "system", "dual-system"),
        ("dji", "dji_tx1", "dji-dji-tx1"),
        ("dji", "dji_tx2", "dji-dji-tx2"),
    ];
    rt.commit(|w| {
        for id in ["dual", "dji"] {
            w.insert_record(id.into(), id.into(), RecordOrigin::Microphone, 0, NOW, 1000)?;
            w.set_capture_lanes(
                id,
                assets
                    .iter()
                    .filter(|(owner, _, _)| *owner == id)
                    .map(|(_, lane, asset)| CaptureLaneRecord {
                        lane: (*lane).into(),
                        asset_id: Some((*asset).into()),
                        sample_rate: Some(16_000),
                        duration_ms: 1000,
                        interruption: None,
                        timeline: vec![],
                    })
                    .collect(),
            )?;
        }
        Ok(())
    })
    .unwrap();
    let decoder = Some(koe_opus::create_libopus_decoder as koe_engine::wav::OpusDecoderFactory);
    for (index, (_, _, id)) in assets.iter().enumerate() {
        let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(32_000, 16_000).to_vec();
        for i in 0..16_000 {
            let sample = if i % (32 + index) < 16 {
                8000i16
            } else {
                -8000i16
            };
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        recording_assets::save_audio(&source.0, id, &wav).unwrap();
        recording_assets::compact_wav_lane_to_opus(
            &source.0,
            id,
            Some(koe_opus::create_libopus_encoder),
            decoder,
        )
        .unwrap();
    }
    let reclaimed = recording_assets::reclaim_redundant_opus_wavs(
        &source.0,
        &Default::default(),
        &Default::default(),
        0,
        decoder,
    )
    .unwrap();
    assert_eq!(reclaimed.removed_files, 4);
    let backup = success(&mut rt, json!({"type":"create_library_backup"}));
    let dest = Sandbox::new("koe-opus-dest");
    let mut other = KoeRuntime::open(&dest.0).unwrap();
    restore_from(&mut other, &backup["entries"][0]["path"]);
    drop(other);
    let other = KoeRuntime::open(&dest.0).unwrap();
    for (owner, _, id) in assets {
        let path = recording_assets::opus_path(&dest.0, id).unwrap();
        assert!(path.is_file(), "missing restored {id}.opus");
        assert_eq!(
            fs::read(path).unwrap(),
            fs::read(recording_assets::opus_path(&source.0, id).unwrap()).unwrap()
        );
        assert!(!recording_assets::audio_path(&dest.0, id).unwrap().exists());
        let pcm = recording_assets::transcription_pcm_with_decoder(&dest.0, id, decoder).unwrap();
        assert!(pcm.len().abs_diff(32_000) < 1_600 && pcm.iter().any(|&b| b != 0));
        assert!(other
            .store
            .record(owner)
            .unwrap()
            .owned_audio_filenames()
            .contains(&format!("{id}.opus")));
    }
    assert_eq!(backup["entries"][0]["audioCount"], 4);
}

pub(super) fn restore_from(rt: &mut KoeRuntime, path: &Value) {
    let pre = success(rt, json!({"type":"preview_library_restore","path":path}));
    success(
        rt,
        json!({"type":"confirm_library_restore","token":pre["preview"]["token"]}),
    );
}

fn mark_incomplete(rt: &mut KoeRuntime, id: &str) {
    rt.retention
        .update_guard(
            &rt.root,
            crate::inbox_bridge::RetentionGuardUpdate::IncompleteTranscription {
                record_id: id,
                incomplete: true,
            },
        )
        .unwrap();
}

#[test]
fn partial_transcript_guard_follows_the_library_after_summary_and_local_expiration() {
    use koe_engine::{minutes::parse_meeting_minutes_json, product::AnalysisStage};
    let (source, mut rt) = fixture();
    rt.retention.set_retention_days(&source.0, 0).unwrap();
    rt.commit(|w| {
        w.insert_record(
            "partial".into(),
            "缺段".into(),
            RecordOrigin::ImportedAudio,
            0,
            NOW,
            1000,
        )?;
        let key = w.begin_analysis("partial", AnalysisStage::Transcribing)?;
        w.accept_transcript(&key, "seg-1", "先核对上半段", 0, 300, "asr")?;
        w.fail_analysis(&key, "中断")
    })
    .unwrap();
    mark_incomplete(&mut rt, "partial");
    mark_incomplete(&mut rt, "private-purged-id");
    rt.commit(|w| {
        let key = w.begin_analysis("partial", AnalysisStage::Summarizing)?;
        let minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"缺段整理","overview":"先核对上半段","topics":[{"text":"核对","sources":["S1"]}]}"#,
            &w.record("partial").unwrap().aggregate.spine,
        ).unwrap();
        w.complete_summary(&key, minutes)
    }).unwrap();
    assert!(!rt
        .store
        .record_header("partial")
        .unwrap()
        .has_recoverable_partial_transcription());
    recording_assets::clone_audio(&source.0, "saved", "partial").unwrap();
    let backup = success(&mut rt, json!({"type":"create_library_backup"}));
    let path = &backup["entries"][0]["path"];
    let bytes = fs::read(path.as_str().unwrap()).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("private-purged-id"));
    assert!(!String::from_utf8_lossy(&bytes).contains("configuredRetentionDays"));

    let (dest, mut other) = fixture();
    other.retention.set_retention_days(&dest.0, 7).unwrap();
    mark_incomplete(&mut other, "saved");
    restore_from(&mut other, path);
    drop(other);
    let mut other = KoeRuntime::open(&dest.0).unwrap();
    assert_eq!(other.inbox_sync_dto(NOW).local_audio_retention_days, 7);
    other.sweep_expired_local_audio(NOW + 8 * 86_400);
    let has_audio = |id| {
        ["wav", "opus"]
            .iter()
            .any(|ext| dest.0.join(format!("audio/{id}.{ext}")).is_file())
    };
    assert!(
        has_audio("partial"),
        "summarized partial recording lost its source audio"
    );
    assert!(
        !has_audio("saved"),
        "an old local guard leaked into a replacement library"
    );
}

#[test]
fn inbox_can_replay_a_text_pack_into_an_older_empty_record_once_even_after_restart() {
    let (_src, mut phone) = fixture();
    command_at(
        &mut phone,
        json!({"type":"sync_app_metadata","version":"1","build":"1","platform":"ios"}),
        NOW,
    );
    let inbox = Sandbox::new("koe-transfer-inbox");
    phone
        .configure_inbox_sync(true, Some(inbox.0.to_string_lossy().into_owned()), NOW)
        .unwrap();
    let pack = fs::read(&phone.inbox_sync_dto(NOW).outbox_pending_files[0]).unwrap();
    let transit = inbox.0.join("saved.koepack");
    let dir = Sandbox::new("koe-transfer-desktop");
    let mut desktop = KoeRuntime::open(&dir.0).unwrap();
    desktop
        .commit(|w| {
            w.insert_record(
                "saved".into(),
                "桌面".into(),
                RecordOrigin::ImportedAudio,
                0,
                NOW,
                1000,
            )
        })
        .unwrap();
    let backup = success(&mut desktop, json!({"type":"create_library_backup"}));
    desktop
        .configure_inbox_sync(true, Some(inbox.0.to_string_lossy().into_owned()), NOW)
        .unwrap();
    fs::write(&transit, &pack).unwrap();
    assert_eq!(desktop.poll_inbox_manual(NOW).unwrap().newly_ingested, 1);
    let pending = dir.0.join("inbox-outbox/pending.koepack");
    fs::create_dir_all(pending.parent().unwrap()).unwrap();
    fs::write(&pending, &pack).unwrap();
    for restart in [false, true] {
        restore_from(&mut desktop, &backup["entries"][0]["path"]);
        if restart {
            drop(desktop);
            desktop = KoeRuntime::open(&dir.0).unwrap();
        }
        let sync = desktop.inbox_sync_dto(NOW);
        assert!(sync.enabled);
        assert_eq!(sync.inbox_dir.as_deref(), inbox.0.to_str());
        assert_eq!(fs::read(&pending).unwrap(), pack);
        assert_eq!(
            desktop
                .store
                .record_header("saved")
                .unwrap()
                .segment_count(),
            0
        );
        fs::write(&transit, &pack).unwrap();
        let result = desktop.poll_inbox_manual(NOW).unwrap();
        assert_eq!(
            result.newly_ingested, 1,
            "pack was incorrectly discarded after restore, restart={restart}"
        );
        assert_eq!(
            desktop
                .store
                .record("saved")
                .unwrap()
                .aggregate
                .spine
                .first()
                .unwrap()
                .text,
            "黄河的支流"
        );
        assert!(!transit.exists());
        fs::write(&transit, &pack).unwrap();
        let result = desktop.poll_inbox_manual(NOW).unwrap();
        assert_eq!((result.newly_ingested, result.removed_duplicates), (0, 1));
    }
}

#[test]
fn legacy_manifest_loads_but_unknown_or_duplicate_transcription_guards_are_rejected() {
    let (dir, rt) = fixture();
    let backup = LibrarySource::capture(&rt.store, rt.retention.incomplete_transcription_ids())
        .unwrap()
        .create(NOW, false, false)
        .unwrap();
    let raw = fs::read(&backup.path).unwrap();
    let end = raw.len() - 72;
    let size = u64::from_le_bytes(raw[raw.len() - 8..].try_into().unwrap()) as usize;
    let mut manifest: Value = serde_json::from_slice(&raw[end - size..end]).unwrap();
    let path = dir.0.join("edited.koebackup");
    for ids in [
        None,
        Some(json!(["saved"])),
        Some(json!(["unknown"])),
        Some(json!(["saved", "saved"])),
    ] {
        if let Some(value) = &ids {
            manifest["incomplete_transcription_ids"] = value.clone();
        } else {
            manifest
                .as_object_mut()
                .unwrap()
                .remove("incomplete_transcription_ids");
        }
        let mut bytes = raw[..end - size].to_vec();
        let footer = serde_json::to_vec(&manifest).unwrap();
        bytes.extend_from_slice(&footer);
        bytes.extend_from_slice(koe_engine::hash::sha256_hex(&footer).as_bytes());
        bytes.extend_from_slice(&(footer.len() as u64).to_le_bytes());
        fs::write(&path, bytes).unwrap();
        let preview = RestoreTarget::try_from(&rt.store)
            .unwrap()
            .prepare(&path, "fixture");
        if ids.is_none() || ids == Some(json!(["saved"])) {
            preview.unwrap().cancel().unwrap();
        } else {
            assert!(preview.is_err());
        }
        assert!(!dir.0.join(".koe-library-restore").exists());
        assert!(rt.store.record("saved").is_some());
    }
}

#[test]
fn ios_consent_stays_with_destination_on_restore() {
    let (_dir, mut source) = fixture();
    let other = Sandbox::new("consent-destination");
    let mut dest = KoeRuntime::open(&other.0).unwrap();
    for (rt, value) in [(&mut source, "allowed"), (&mut dest, "local_only")] {
        let snap = dispatch(
            rt,
            json!({"type":"set_text_summary_consent","consent":value}),
        );
        assert_eq!(snap["provider"]["textSummaryConsent"], value);
    }
    let backup = success(&mut source, json!({"type":"create_library_backup"}));
    let path = &backup["entries"][0]["path"];
    let bytes = fs::read(path.as_str().unwrap()).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("text_summary_consent"));
    let pre = success(
        &mut dest,
        json!({"type":"preview_library_restore","path":path}),
    );
    success(
        &mut dest,
        json!({"type":"confirm_library_restore","token":pre["preview"]["token"]}),
    );
    drop(dest);
    let dest = KoeRuntime::open(&other.0).unwrap();
    assert_eq!(
        dest.snapshot(NOW)["provider"]["textSummaryConsent"],
        "local_only"
    );
}
