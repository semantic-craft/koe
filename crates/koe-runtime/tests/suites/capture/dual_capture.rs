#![allow(clippy::unwrap_used, clippy::expect_used)]

use koe_runtime::{KoeRuntime, RecordQuery};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "koe-dual-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn send(r: &mut KoeRuntime, v: Value) -> Value {
    serde_json::from_str(&r.dispatch_json(&v.to_string(), 100)).unwrap()
}
fn begin(r: &mut KoeRuntime) -> Value {
    let s = send(
        r,
        json!({"type":"start_microphone","inputId":"fixture","includeSystem":true}),
    );
    assert!(s["error"].is_null(), "{}", s["error"]);
    s["microphone"].clone()
}
fn event(r: &mut KoeRuntime, t: &Value, lane: &str, mut v: Value) -> Value {
    v["recordId"] = t["recordId"].clone();
    v["sessionId"] = t["sessionId"].clone();
    v["lane"] = json!(lane);
    send(r, v)
}
fn start(r: &mut KoeRuntime, t: &Value, lane: &str) {
    let s = event(
        r,
        t,
        lane,
        json!({"type":"microphone_started","sampleRate":16000}),
    );
    assert!(s["error"].is_null(), "{}", s["error"]);
}
fn chunk(r: &mut KoeRuntime, t: &Value, lane: &str, seq: u64, n: i16) -> Value {
    let samples = vec![n; 160];
    r.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
        record_id: t["recordId"].as_str().unwrap(),
        session_id: t["sessionId"].as_str().unwrap(),
        lane,
        sequence: seq,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: 100,
    });
    r.snapshot(100)
}
fn stop(r: &mut KoeRuntime, t: &Value, lane: &str, seq: u64) -> Value {
    event(
        r,
        t,
        lane,
        json!({"type":"microphone_stopped","sequence":seq}),
    )
}
fn audio(p: &Sandbox, id: &str) -> Vec<u8> {
    fs::read(p.0.join("audio").join(format!("{id}.wav"))).unwrap()[44..].to_vec()
}
#[test]
fn independent_sequences_tail_barrier_and_reopen_preserve_both_assets() {
    let p = Sandbox::new();
    let mut r = KoeRuntime::open(&p.0).unwrap();
    let t = begin(&mut r);
    start(&mut r, &t, "system");
    start(&mut r, &t, "microphone");
    assert!(chunk(&mut r, &t, "system", 1, 9)["error"].is_string());
    chunk(&mut r, &t, "system", 0, 2);
    chunk(&mut r, &t, "microphone", 0, 1);
    send(&mut r, json!({"type":"request_quit"}));
    stop(&mut r, &t, "microphone", 1);
    assert!(r
        .record(t["recordId"].as_str().unwrap())
        .unwrap()
        .capture_lanes
        .is_empty());
    assert_eq!(r.snapshot(100)["lifecycle"]["quitPhase"], "draining");
    assert!(stop(&mut r, &t, "system", 2)["error"].is_string());
    chunk(&mut r, &t, "system", 1, 3);
    stop(&mut r, &t, "system", 2);
    assert_eq!(r.snapshot(100)["lifecycle"]["quitPhase"], "ready");
    let id = t["recordId"].as_str().unwrap();
    assert_eq!(audio(&p, id), vec![1i16.to_le_bytes(); 160].concat());
    assert_eq!(
        audio(&p, &format!("{id}-system")),
        [
            vec![2i16.to_le_bytes(); 160].concat(),
            vec![3i16.to_le_bytes(); 160].concat()
        ]
        .concat()
    );
    drop(r);
    let r = KoeRuntime::open(&p.0).unwrap();
    let record = r.record(id).unwrap();
    assert_eq!(record.capture_lanes.len(), 2);
    assert_eq!(record.capture_lanes[0].asset_id.as_deref(), Some(id));
    assert_eq!(
        record.capture_lanes[1].asset_id.as_deref(),
        Some(format!("{id}-system").as_str())
    );
    assert_eq!(record.capture_lanes[1].duration_ms, 20);
}
#[test]
fn failed_lane_is_persisted_as_incomplete_and_old_callbacks_are_isolated() {
    let p = Sandbox::new();
    let mut r = KoeRuntime::open(&p.0).unwrap();
    let t = begin(&mut r);
    start(&mut r, &t, "microphone");
    chunk(&mut r, &t, "microphone", 0, 1);
    event(
        &mut r,
        &t,
        "system",
        json!({"type":"microphone_failed","message":"permission denied"}),
    );
    stop(&mut r, &t, "system", 0);
    assert!(r
        .record(t["recordId"].as_str().unwrap())
        .unwrap()
        .capture_lanes
        .is_empty());
    stop(&mut r, &t, "microphone", 1);
    let rec = r.record(t["recordId"].as_str().unwrap()).unwrap();
    let system = rec
        .capture_lanes
        .iter()
        .find(|l| l.lane == "system")
        .unwrap();
    assert_eq!(system.interruption.as_deref(), Some("permission denied"));
    assert!(system.asset_id.is_none());
    assert_eq!(r.snapshot(100)["detail"]["status"], "采集不完整");
    assert_eq!(
        r.snapshot(100)["detail"]["captureLanes"][1]["interruption"],
        "permission denied"
    );
    let new = begin(&mut r);
    start(&mut r, &new, "microphone");
    start(&mut r, &new, "system");
    chunk(&mut r, &t, "system", 0, 9);
    stop(&mut r, &t, "system", 0);
    assert_eq!(
        r.snapshot(100)["microphone"]["lanes"]["system"]["nextSequence"],
        0
    );
    send(&mut r, json!({"type":"cancel_microphone"}));
    stop(&mut r, &new, "system", 0);
    stop(&mut r, &new, "microphone", 0);
    assert_eq!(r.query_records(RecordQuery::All).len(), 1);
}
#[test]
fn publication_retry_keeps_each_lane_and_cancel_quit_keeps_session() {
    let p = Sandbox::new();
    let mut r = KoeRuntime::open(&p.0).unwrap();
    let t = begin(&mut r);
    for lane in ["microphone", "system"] {
        start(&mut r, &t, lane);
        chunk(&mut r, &t, lane, 0, 4);
    }
    let id = t["recordId"].as_str().unwrap();
    let target = p.0.join("audio").join(format!("{id}-system.wav"));
    fs::create_dir(&target).unwrap();
    send(&mut r, json!({"type":"request_quit"}));
    stop(&mut r, &t, "microphone", 1);
    stop(&mut r, &t, "system", 1);
    assert!(r
        .record(t["recordId"].as_str().unwrap())
        .unwrap()
        .capture_lanes
        .is_empty());
    assert_eq!(r.snapshot(100)["lifecycle"]["quitPhase"], "blocked");
    send(&mut r, json!({"type":"cancel_quit"}));
    assert_eq!(r.snapshot(100)["microphone"]["recordId"], t["recordId"]);
    assert!(send(&mut r, json!({"type":"cancel_microphone"}))["error"].is_string());
    fs::remove_dir(&target).unwrap();
    let s = send(&mut r, json!({"type":"retry_microphone_save"}));
    assert!(s["error"].is_null(), "{}", s["error"]);
    assert_eq!(r.query_records(RecordQuery::All).len(), 1);
    assert_eq!(audio(&p, id), audio(&p, &format!("{id}-system")));
}
#[test]
fn cancellation_waits_for_both_producers_and_allows_a_new_session() {
    let p = Sandbox::new();
    let mut r = KoeRuntime::open(&p.0).unwrap();
    let t = begin(&mut r);
    for lane in ["microphone", "system"] {
        start(&mut r, &t, lane);
        chunk(&mut r, &t, lane, 0, 7);
    }
    send(&mut r, json!({"type":"cancel_microphone"}));
    stop(&mut r, &t, "system", 1);
    assert!(r.snapshot(100)["microphone"].is_object());
    chunk(&mut r, &t, "microphone", 1, 8);
    stop(&mut r, &t, "microphone", 2);
    assert!(r.query_records(RecordQuery::All).is_empty());
    assert!(r.snapshot(100)["microphone"].is_null());
    assert_eq!(fs::read_dir(p.0.join("audio")).unwrap().count(), 0);
    begin(&mut r);
}

fn timed(r: &mut KoeRuntime, t: &Value, lane: &str, mut v: Value, epoch: u64) -> Value {
    v["epoch"] = json!(epoch);
    let s = event(r, t, lane, v);
    assert!(s["error"].is_null(), "{lane}: {}", s["error"]);
    s
}

fn timed_chunk(r: &mut KoeRuntime, t: &Value, lane: &str, seq: u64, epoch: u64, ns: u64, n: i16) {
    let count = if lane == "system" { 480 } else { 160 };
    let samples = vec![n; count];
    r.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
        record_id: t["recordId"].as_str().unwrap(),
        session_id: t["sessionId"].as_str().unwrap(),
        lane,
        sequence: seq,
        samples: &samples,
        timing: Some((epoch, ns)),
        last_projected_now_sec: 0,
        now: 100,
    });
    let s = r.snapshot(100);
    assert!(s["error"].is_null(), "{lane} chunk {seq}: {}", s["error"]);
}

#[test]
fn single_lane_permission_failure_keeps_other_lane_recording_and_marks_incomplete() {
    for (denied, healthy) in [("system", "microphone"), ("microphone", "system")] {
        let p = Sandbox::new();
        let mut r = KoeRuntime::open(&p.0).unwrap();
        let t = begin(&mut r);
        let prepared = send(
            &mut r,
            json!({"type":"microphone_prepared","recordId":t["recordId"],"sessionId":t["sessionId"],
                "epoch":0,"clockNs":1_000_000_000u64}),
        );
        assert!(prepared["error"].is_null(), "{}", prepared["error"]);
        let rate = if healthy == "system" { 48000 } else { 16000 };
        let started = event(
            &mut r,
            &t,
            healthy,
            json!({"type":"microphone_started","sampleRate":rate}),
        );
        assert!(started["error"].is_null(), "{}", started["error"]);
        timed(
            &mut r,
            &t,
            denied,
            json!({"type":"microphone_failed","message":"permission denied"}),
            0,
        );
        let s = timed(
            &mut r,
            &t,
            denied,
            json!({"type":"microphone_stopped","sequence":0}),
            0,
        );
        assert_eq!(
            s["microphone"]["phase"], "recording",
            "{denied} denial must not stop the healthy {healthy} lane"
        );
        assert_eq!(s["microphone"]["interruption"], "permission denied");
        timed_chunk(&mut r, &t, healthy, 0, 0, 1_000_000_000, 3);
        assert!(send(&mut r, json!({"type":"pause_microphone"}))["error"].is_null());
        let s = timed(
            &mut r,
            &t,
            healthy,
            json!({"type":"microphone_paused","sequence":1}),
            0,
        );
        assert_eq!(s["microphone"]["phase"], "paused");
        let resumed = send(
            &mut r,
            json!({"type":"resume_microphone","clockNs":5_000_000_000u64}),
        );
        assert!(resumed["error"].is_null(), "{}", resumed["error"]);
        timed_chunk(&mut r, &t, healthy, 1, 1, 5_000_000_000, 4);
        assert!(send(&mut r, json!({"type":"stop_microphone"}))["error"].is_null());
        timed(
            &mut r,
            &t,
            healthy,
            json!({"type":"microphone_stopped","sequence":2}),
            1,
        );
        let id = t["recordId"].as_str().unwrap();
        let record = r.record(id).expect("surviving lane is saved");
        let survivor = record
            .capture_lanes
            .iter()
            .find(|l| l.lane == healthy)
            .unwrap();
        let failed = record
            .capture_lanes
            .iter()
            .find(|l| l.lane == denied)
            .unwrap();
        assert_eq!(survivor.timeline.len(), 2);
        assert!(survivor.interruption.is_none());
        assert_eq!(failed.interruption.as_deref(), Some("permission denied"));
        assert!(failed.asset_id.is_none());
        let asset = survivor.asset_id.clone().unwrap();
        let count = if healthy == "system" { 480 } else { 160 };
        assert_eq!(
            audio(&p, &asset),
            [
                vec![3i16.to_le_bytes(); count].concat(),
                vec![4i16.to_le_bytes(); count].concat()
            ]
            .concat()
        );
        assert_eq!(r.snapshot(100)["detail"]["status"], "采集不完整");
    }
}

#[test]
fn empty_failed_capture_preserves_actionable_permission_reason() {
    let p = Sandbox::new();
    let mut r = KoeRuntime::open(&p.0).unwrap();
    let t = begin(&mut r);
    event(
        &mut r,
        &t,
        "microphone",
        json!({"type":"microphone_failed","message":"microphone permission denied"}),
    );
    event(
        &mut r,
        &t,
        "system",
        json!({"type":"microphone_failed","message":"system permission denied"}),
    );
    stop(&mut r, &t, "microphone", 0);
    let s = stop(&mut r, &t, "system", 0);
    assert!(s["notice"]
        .as_str()
        .unwrap()
        .contains("system permission denied"));
    assert!(s["notice"]
        .as_str()
        .unwrap()
        .contains("microphone permission denied"));
    assert!(r.query_records(RecordQuery::All).is_empty());
}

#[test]
fn mark_active_capture_uses_audio_position_and_survives_finalization() {
    let p = Sandbox::new();
    let mut r = KoeRuntime::open(&p.0).unwrap();
    let t = begin(&mut r);
    start(&mut r, &t, "microphone");
    start(&mut r, &t, "system");
    chunk(&mut r, &t, "microphone", 0, 8);
    assert!(send(&mut r, json!({"type":"mark_active_capture"}))["error"].is_null());
    send(&mut r, json!({"type":"capture_action","action":"end"}));
    stop(&mut r, &t, "microphone", 1);
    stop(&mut r, &t, "system", 0);
    let id = t["recordId"].as_str().unwrap();
    assert_eq!(
        r.record(id).unwrap().aggregate.bookmarks,
        vec![10]
    );
    assert!(send(&mut r, json!({"type":"mark_active_capture"}))["error"].is_string());
}

#[test]
fn system_audio_meeting_shortcut_arms_both_lanes_without_changing_preferences() {
    let p = Sandbox::new();
    let mut rt = KoeRuntime::open(&p.0).unwrap();
    send(
        &mut rt,
        json!({"type":"select_capture_source","source":"bean"}),
    );
    let started = send(&mut rt, json!({"type":"start_system_audio_meeting"}));
    assert!(started["error"].is_null(), "{}", started["error"]);
    assert_eq!(started["activeCapture"]["mode"], "meeting");
    assert!(started["microphone"]["lanes"]["system"].is_object());
    assert!(started["microphone"]["lanes"]["microphone"].is_object());
    assert_eq!(started["capture"]["includeSystemAudio"], false);
}

#[test]
fn dual_capture_real_code_trace_replay() {
    use koe_client_services::capture_asset::CaptureAsset;
    use koe_runtime::{MicrophonePcmChunk, PcmIngestStatus};

    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let started = send(
        &mut rt,
        json!({"type":"start_microphone","inputId":"mic-1","includeSystem":true,"clockNs":1_000_000_000u64}),
    );
    assert!(started["error"].is_null(), "{started}");
    let mic = started["microphone"].clone();
    let record_id = mic["recordId"].as_str().unwrap().to_string();
    let session_id = mic["sessionId"].as_str().unwrap().to_string();

    event(
        &mut rt,
        &mic,
        "microphone",
        json!({"type":"microphone_started","sampleRate":16000}),
    );
    event(
        &mut rt,
        &mic,
        "system",
        json!({"type":"microphone_started","sampleRate":16000}),
    );

    let samples = vec![500i16; 160];
    let r0 = rt.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 0,
        samples: &samples,
        timing: Some((0, 1_000_000_000)),
        last_projected_now_sec: 0,
        now: 1_800_000_000,
    });
    assert_eq!(r0.status, PcmIngestStatus::Accepted);
    let r1 = rt.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "system",
        sequence: 0,
        samples: &samples,
        timing: Some((0, 1_000_000_000)),
        last_projected_now_sec: 0,
        now: 1_800_000_000,
    });
    assert_eq!(r1.status, PcmIngestStatus::Accepted);

    send(&mut rt, json!({"type":"pause_microphone"}));
    event(
        &mut rt,
        &mic,
        "microphone",
        json!({"type":"microphone_paused","sequence":1,"epoch":0}),
    );
    assert_eq!(rt.snapshot(1_800_000_000)["microphone"]["phase"], "pausing");
    event(
        &mut rt,
        &mic,
        "system",
        json!({"type":"microphone_paused","sequence":1,"epoch":0}),
    );
    assert_eq!(rt.snapshot(1_800_000_000)["microphone"]["phase"], "paused");

    let resumed = send(
        &mut rt,
        json!({"type":"resume_microphone","clockNs":3_000_000_000u64}),
    );
    assert_eq!(resumed["microphone"]["phase"], "recording");
    assert_eq!(resumed["microphone"]["epoch"], 1);

    event(
        &mut rt,
        &mic,
        "microphone",
        json!({"type":"microphone_failed","message":"stale-epoch-0","epoch":0}),
    );
    event(
        &mut rt,
        &mic,
        "microphone",
        json!({"type":"microphone_stopped","sequence":1}),
    );
    assert_eq!(
        rt.snapshot(1_800_000_000)["microphone"]["phase"],
        "recording",
        "PR #624: stale epoch 0 and untagged terminal callbacks must be ignored"
    );

    event(
        &mut rt,
        &mic,
        "system",
        json!({"type":"microphone_failed","message":"system-audio-lost","epoch":1}),
    );
    event(
        &mut rt,
        &mic,
        "system",
        json!({"type":"microphone_stopped","sequence":1,"epoch":1}),
    );
    assert_eq!(
        rt.snapshot(1_800_000_000)["microphone"]["phase"],
        "recording",
        "PR #715: single lane failure must not kill healthy microphone lane"
    );

    let r2 = rt.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 1,
        samples: &samples,
        timing: Some((1, 3_000_000_000)),
        last_projected_now_sec: 0,
        now: 1_800_000_001,
    });
    assert_eq!(r2.status, PcmIngestStatus::Accepted);

    event(
        &mut rt,
        &mic,
        "microphone",
        json!({"type":"microphone_failed","message":"transient-mic-warn","epoch":1}),
    );
    let r3 = rt.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &record_id,
        session_id: &session_id,
        lane: "microphone",
        sequence: 2,
        samples: &samples,
        timing: Some((1, 3_010_000_000)),
        last_projected_now_sec: 0,
        now: 1_800_000_001,
    });
    assert_eq!(r3.status, PcmIngestStatus::Accepted);
    assert_eq!(
        rt.snapshot(1_800_000_001)["microphone"]["lanes"]["microphone"]["interruption"],
        "transient-mic-warn",
        "PR #621: subsequent chunk write must preserve lane interruption"
    );

    event(
        &mut rt,
        &mic,
        "microphone",
        json!({"type":"microphone_stopped","sequence":3,"epoch":1}),
    );
    assert!(rt.snapshot(1_800_000_001)["microphone"].is_null());
    let rec = rt.record(&record_id).unwrap();
    assert_eq!(rec.capture_lanes.len(), 2);
    assert!(dir.0.join("audio").join(format!("{record_id}.wav")).exists());
    drop(rt);

    let rec_dir = Sandbox::new();
    let mut rt_rec = KoeRuntime::open(&rec_dir.0).unwrap();
    let note = send(
        &mut rt_rec,
        json!({"type":"create_note","title":"Crash spool","text":"initial line"}),
    );
    let crashed_id = note["selectedRecordId"].as_str().unwrap().to_string();
    drop(rt_rec);

    let mut asset = CaptureAsset::create(&rec_dir.0, &crashed_id, 16_000).unwrap();
    asset.append(&[100i16; 320]).unwrap();
    drop(asset);
    let staging = rec_dir.0.join("audio").join(format!("{crashed_id}.capture"));
    let target = rec_dir.0.join("audio").join(format!("{crashed_id}.wav"));
    assert!(staging.exists());
    assert!(!target.exists());

    let recovered_ms = CaptureAsset::recover(&rec_dir.0, &crashed_id).unwrap();
    assert_eq!(recovered_ms, Some(20));
    assert!(target.exists());
    assert!(
        staging.exists(),
        "PR #663: CaptureAsset::recover must leave .capture intact until workspace metadata commits"
    );

    let reopened = KoeRuntime::open(&rec_dir.0).unwrap();
    assert_eq!(
        reopened
            .record(&crashed_id)
            .unwrap()
            .aggregate
            .duration_ms,
        20
    );
    assert!(
        !staging.exists(),
        "PR #663: KoeRuntime::open releases .capture only after committing duration"
    );
}
