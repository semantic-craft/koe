//! Real partial-write regression in a disposable child: never change the test runner's limits.
#![cfg(unix)]
#![allow(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
use koe_runtime::KoeRuntime;
use serde_json::{json, Value};
fn send(r: &mut KoeRuntime, v: Value) -> Value {
    serde_json::from_str(&r.dispatch_json(&v.to_string(), 100)).unwrap()
}
fn event(r: &mut KoeRuntime, t: &Value, lane: &str, mut v: Value) -> Value {
    v["recordId"] = t["recordId"].clone();
    v["sessionId"] = t["sessionId"].clone();
    v["lane"] = json!(lane);
    send(r, v)
}
#[test]
fn append_retry_preserves_forced_stop_reason() {
    if std::env::var_os("KOE_APPEND_FAILURE_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "append_retry_preserves_forced_stop_reason",
                "--nocapture",
            ])
            .env("KOE_APPEND_FAILURE_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }

    let root = std::env::temp_dir().join(format!("koe-append-review-{}", std::process::id()));
    let mut r = KoeRuntime::open(&root).unwrap();
    let t = send(
        &mut r,
        json!({"type":"start_microphone","inputId":"fixture","includeSystem":true}),
    )["microphone"]
        .clone();
    for lane in ["microphone", "system"] {
        event(
            &mut r,
            &t,
            lane,
            json!({"type":"microphone_started","sampleRate":16000}),
        );
    }
    let mut previous = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: previous is a valid mutable rlimit struct and SIG_IGN is a valid POSIX signal disposition in this disposable child test process.
    unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut previous), 0);
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
    let limited = libc::rlimit {
        rlim_cur: 100,
        rlim_max: previous.rlim_max,
    };
    // SAFETY: limited is a valid rlimit struct bounded by previous.rlim_max in this disposable child test process.
    unsafe {
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limited), 0);
    }
    r.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
        record_id: t["recordId"].as_str().unwrap(),
        session_id: t["sessionId"].as_str().unwrap(),
        lane: "microphone",
        sequence: 0,
        samples: &vec![7; 160],
        timing: None,
        last_projected_now_sec: 0,
        now: 100,
    });
    // SAFETY: previous was initialized by getrlimit above and restores the child's original RLIMIT_FSIZE.
    unsafe {
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &previous), 0);
    }
    let failed = r.snapshot(100);
    assert!(
        failed["error"].is_string(),
        "must reproduce a real append failure"
    );
    assert_eq!(failed["microphone"]["phase"], "stopping");
    for lane in ["microphone", "system"] {
        r.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
            record_id: t["recordId"].as_str().unwrap(),
            session_id: t["sessionId"].as_str().unwrap(),
            lane,
            sequence: 0,
            samples: &vec![7; 160],
            timing: None,
            last_projected_now_sec: 0,
            now: 100,
        });
        let s = r.snapshot(100);
        assert!(s["error"].is_null(), "retry failed: {}", s["error"]);
    }
    for lane in ["microphone", "system"] {
        event(
            &mut r,
            &t,
            lane,
            json!({"type":"microphone_stopped","sequence":1}),
        );
    }
    let record = r
        .workspace()
        .record(t["recordId"].as_str().unwrap())
        .unwrap();
    let incomplete = record
        .capture_lanes
        .iter()
        .any(|l| l.interruption.is_some());
    assert_eq!(record.capture_lanes.len(), 2);
    for lane in &record.capture_lanes {
        let bytes = std::fs::read(
            root.join("audio")
                .join(format!("{}.wav", lane.asset_id.as_ref().unwrap())),
        )
        .unwrap();
        assert_eq!(&bytes[44..], vec![7i16.to_le_bytes(); 160].concat());
    }
    drop(r);
    std::fs::remove_dir_all(&root).unwrap();
    assert!(
        incomplete,
        "append failure forced an early session stop but saved outcomes claim complete capture"
    );
}

fn assert_crash_recovery(microphone: bool, empty_microphone: bool, published_wav: bool) {
    struct Sandbox(std::path::PathBuf);
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let root = Sandbox(std::env::temp_dir().join(format!(
        "koe-dual-crash-{}-{microphone}-{empty_microphone}-{published_wav}",
        std::process::id()
    )));
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    let started = send(
        &mut runtime,
        json!({"type":"start_microphone","inputId":"fixture","includeSystem":true}),
    );
    assert!(started["error"].is_null(), "{started}");
    let t = &started["microphone"];
    let id = t["recordId"].as_str().unwrap();
    if microphone || empty_microphone {
        assert!(event(
            &mut runtime,
            t,
            "microphone",
            json!({"type":"microphone_started","sampleRate":16000}),
        )["error"]
            .is_null());
    } else {
        event(
            &mut runtime,
            t,
            "microphone",
            json!({"type":"microphone_failed","message":"permission denied"}),
        );
        event(
            &mut runtime,
            t,
            "microphone",
            json!({"type":"microphone_stopped","sequence":0}),
        );
    }
    assert!(event(
        &mut runtime,
        t,
        "system",
        json!({"type":"microphone_started","sampleRate":48000}),
    )["error"]
        .is_null());
    let lanes = if microphone {
        vec![
            ("microphone", id.to_owned(), 16000, 160, 7i16),
            ("system", format!("{id}-system"), 48000, 960, 9),
        ]
    } else {
        vec![("system", format!("{id}-system"), 48000, 960, 9)]
    };
    for &(lane, ref asset_id, _, count, sample) in &lanes {
        runtime.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
            record_id: id,
            session_id: t["sessionId"].as_str().unwrap(),
            lane,
            sequence: 0,
            samples: &vec![sample; count],
            timing: None,
            last_projected_now_sec: 0,
            now: 100,
        });
        assert!(runtime.snapshot(100)["error"].is_null());
        assert!(root
            .0
            .join("audio")
            .join(format!("{asset_id}.capture"))
            .is_file());
    }
    // Drop without stop/save, leaving only the durable callback checkpoints.
    drop(runtime);
    if published_wav {
        let path = root.0.join("audio").join(format!("{id}-system.capture"));
        let mut wav = std::fs::read(&path).unwrap();
        // Existing validated WAV has the same byte rate and duration, with stereo PCM.
        wav[22..24].copy_from_slice(&2u16.to_le_bytes());
        wav[24..28].copy_from_slice(&24_000u32.to_le_bytes());
        wav[32..34].copy_from_slice(&4u16.to_le_bytes());
        std::fs::write(path.with_extension("wav"), wav).unwrap();
    }
    for _ in 0..2 {
        let reopened = KoeRuntime::open(&root.0).unwrap();
        let record = reopened
            .workspace()
            .record(id)
            .expect("accepted system PCM must have a durable record identity");
        assert_eq!(record.aggregate.duration_ms, 20);
        for &(lane, ref asset_id, rate, count, sample) in &lanes {
            let outcome = record
                .capture_lanes
                .iter()
                .find(|l| l.lane == lane)
                .expect("recovered lane missing from record");
            assert_eq!(outcome.asset_id.as_deref(), Some(asset_id.as_str()));
            assert_eq!(outcome.sample_rate, Some(if published_wav && lane == "system" { 24_000 } else { rate }));
            assert_eq!(
                outcome.duration_ms,
                if lane == "microphone" { 10 } else { 20 }
            );
            assert!(outcome.interruption.is_some());
            assert!(!root
                .0
                .join("audio")
                .join(format!("{asset_id}.capture"))
                .exists());
            let wav = std::fs::read(root.0.join("audio").join(format!("{asset_id}.wav"))).unwrap();
            assert_eq!(&wav[44..], vec![sample.to_le_bytes(); count].concat());
        }
        assert!(record.title.contains("双路录音"), "{}", record.title);
        if !microphone {
            assert!(!root.0.join("audio").join(format!("{id}.wav")).exists());
            assert!(!root.0.join("audio").join(format!("{id}.capture")).exists());
            assert!(!record
                .capture_lanes
                .iter()
                .any(|l| l.lane == "microphone" && l.asset_id.is_some()));
        }
    }
}

#[test]
fn wave_a3_recovers_both_capture_lanes_after_crash() {
    assert_crash_recovery(true, false, false);
}
#[test]
fn wave_a3_recovers_system_only_when_microphone_denied() {
    assert_crash_recovery(false, false, false);
}
#[test]
fn wave_a3_recovers_system_only_when_microphone_spool_is_empty() {
    assert_crash_recovery(false, true, false);
}

#[test]
fn wave_a3_recovery_reads_authoritative_published_wav_rate() {
    assert_crash_recovery(true, false, true);
}
