//! Resume only confirmed provider output on explicit retries.
use super::*;
use crate::tests::common::{accept_provider_request, poll_until};

// A loopback-only server. Progress the real provider pool while waiting for
// each request so a missing upload fails the test rather than hanging accept.
fn deepseek_listener(runtime: &mut KoeRuntime) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/v1/tools/asr", listener.local_addr().unwrap());
    for command in [
        json!({"type": "set_meeting_audio_policy", "policy": "cloud_allowed"}),
        json!({"type": "configure_speech", "engine": "cloud"}),
        json!({"type": "configure_provider", "asrProvider": "deepseek", "asrEndpoint": endpoint, "model": "deepseek-flash"}),
    ] {
        let reply = dispatch(runtime, command);
        assert!(reply["error"].is_null(), "{}", reply["error"]);
    }
    listener
}

fn accept_deepseek_chunk(
    runtime: &mut KoeRuntime,
    listener: &TcpListener,
    index: usize,
) -> std::net::TcpStream {
    let mut stream = accept_provider_request(runtime, listener);
    let request = read_http_request(&mut stream);
    assert!(request.starts_with("POST /v1/tools/asr HTTP/1.1"));
    let filename = request
        .split("filename=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert_eq!(
        filename,
        format!("chunk-{index}.wav"),
        "must skip committed chunks"
    );
    stream
}

fn reply_deepseek(
    runtime: &mut KoeRuntime,
    listener: &TcpListener,
    index: usize,
    reply: Option<&str>,
) {
    let mut stream = accept_deepseek_chunk(runtime, listener, index);
    let status = if reply.is_some() {
        "200 OK"
    } else {
        "503 Down"
    };
    let body = json!({"text": reply}).to_string();
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
}

fn drain_deepseek(runtime: &mut KoeRuntime, id: &str) {
    poll_until(runtime, Duration::from_secs(12), |rt| {
        rt.poll_provider();
        (!rt.processing.has_pending_transcription(id)).then_some(())
    });
}

#[test]
fn deepseek_checkpoint_explicit_retry_skips_successful_chunk_on_original_timeline() {
    let dir = Sandbox::new("deepseek-chunk-retry");
    let id = "long-recording";
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let listener = deepseek_listener(&mut runtime);
    runtime
        .commit(|w| {
            w.insert_record(
                id.into(),
                "Long recording".into(),
                RecordOrigin::ImportedAudio,
                0,
                NOW,
                140_000,
            )
        })
        .unwrap();
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(140 * 32_000, 16_000).to_vec();
    wav.resize(44 + 140 * 32_000, 23);
    // Squeezing this pause removes 9.5s before the silence splitter cuts.
    wav[44 + 30 * 32_000..44 + 40 * 32_000].fill(0);
    recording_assets::save_audio(&dir.0, id, &wav).unwrap();
    runtime.start_transcription(id).unwrap();
    reply_deepseek(&mut runtime, &listener, 0, Some("已完成"));
    reply_deepseek(&mut runtime, &listener, 1, None);
    drain_deepseek(&mut runtime, id);
    assert!(runtime.error_str().unwrap().contains("503"));
    assert!(runtime.record(id).unwrap().aggregate.spine.is_empty());
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 1);
    drop(runtime);

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.set_meeting_audio_policy("local_only").unwrap();
    assert!(runtime.start_transcription(id).is_err());
    runtime.set_meeting_audio_policy("cloud_allowed").unwrap();
    runtime.processing.test_auto_transcribe_insert(id.into());
    for _ in 0..4 {
        runtime.drive_analysis_queue();
    }
    assert!(!runtime.processing.has_pending_transcription(id));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    runtime.start_transcription(id).unwrap();
    reply_deepseek(&mut runtime, &listener, 1, Some("补充"));
    drain_deepseek(&mut runtime, id);
    let record = runtime.record(id).unwrap();
    let segments: Vec<_> = record
        .aggregate
        .spine
        .iter()
        .map(|s| (s.text.as_str(), s.start_ms, s.end_ms))
        .collect();
    assert_eq!(
        segments,
        vec![("已完成", 0, 119_400), ("补充", 119_400, 140_000)]
    );
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 0);
}

#[test]
fn deepseek_checkpoint_survives_interruption_across_identical_tracks_and_windows() {
    use koe_engine::product::{CaptureLaneRecord, CaptureSpan};
    let dir = Sandbox::new("deepseek-dual");
    let id = "dual-checkpoint";
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let listener = deepseek_listener(&mut runtime);
    let mut lanes = Vec::new();
    for (lane, asset, start_ns) in [
        ("microphone", id.into(), 0),
        ("system", format!("{id}-system"), 3_200_000_000),
    ] {
        // Identical PCM on both tracks and both windows must not alias.
        save_test_wav(&dir.0, &asset, 2 * 16_000);
        lanes.push(CaptureLaneRecord {
            lane: lane.into(),
            asset_id: Some(asset),
            sample_rate: Some(16_000),
            duration_ms: 2_000,
            interruption: None,
            timeline: vec![CaptureSpan {
                epoch: 0,
                start_ns,
                sample_offset: 0,
                sample_count: 32_000,
            }],
        });
    }
    runtime
        .commit(|w| {
            w.insert_record(
                id.into(),
                "双轨".into(),
                RecordOrigin::Microphone,
                0,
                NOW,
                5_200,
            )?;
            w.set_capture_lanes(id, lanes)
        })
        .unwrap();
    let detail = dispatch(&mut runtime, json!({"type":"select_record","recordId":id}));
    assert_eq!(detail["detail"]["source"], "麦克风与系统音频");
    runtime.processing.set_transcription_window_ms(1_000);
    runtime.start_transcription(id).unwrap();
    reply_deepseek(&mut runtime, &listener, 0, Some("麦克风一"));
    reply_deepseek(&mut runtime, &listener, 0, Some("麦克风二"));
    let unknown = accept_deepseek_chunk(&mut runtime, &listener, 0);
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 2);
    drop(runtime);
    drop(unknown);

    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.processing.set_transcription_window_ms(1_000);
    assert!(matches!(
        runtime.record(id).unwrap().analysis,
        AnalysisState::Interrupted { .. }
    ));
    for _ in 0..4 {
        runtime.drive_analysis_queue();
    }
    assert!(!runtime.processing.has_pending_transcription(id));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    runtime.start_transcription(id).unwrap();
    reply_deepseek(&mut runtime, &listener, 0, None);
    drain_deepseek(&mut runtime, id);
    assert!(matches!(
        runtime.record(id).unwrap().analysis,
        AnalysisState::Failed { .. }
    ));
    assert!(runtime.record(id).unwrap().aggregate.spine.is_empty());
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 2);
    runtime.start_transcription(id).unwrap();
    reply_deepseek(&mut runtime, &listener, 0, Some("系统一"));
    reply_deepseek(&mut runtime, &listener, 0, Some("系统二"));
    drain_deepseek(&mut runtime, id);
    let record = runtime.record(id).unwrap();
    let rows: Vec<_> = record
        .aggregate
        .spine
        .iter()
        .map(|s| (s.text.as_str(), s.speaker.as_deref(), s.start_ms, s.end_ms))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("麦克风一", Some("我"), 0, 1_000),
            ("麦克风二", Some("我"), 1_000, 2_000),
            ("系统一", Some("对方"), 3_200, 4_200),
            ("系统二", Some("对方"), 4_200, 5_200),
        ]
    );
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 0);
}

#[test]
fn deepseek_checkpoint_failure_and_no_speech_keep_the_original_and_retry_one_copy() {
    let dir = Sandbox::new("deepseek-original");
    let id = "original-checkpoint";
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let listener = deepseek_listener(&mut runtime);
    seed_bean_record(&mut runtime, &dir.0, id, 200, true);
    runtime
        .commit(|w| {
            let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
            w.accept_transcript(&key, "original", "已核对原文", 0, 100, "local")?;
            w.finish_transcription(&key)
        })
        .unwrap();
    runtime.start_transcription(id).unwrap();
    let copy = runtime.selection.location.record.clone().unwrap();
    assert_ne!(id, copy);
    reply_deepseek(&mut runtime, &listener, 0, None);
    drain_deepseek(&mut runtime, &copy);
    assert_eq!(
        runtime
            .record(id)
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .text,
        "已核对原文"
    );
    assert!(matches!(
        runtime.record(&copy).unwrap().analysis,
        AnalysisState::Failed { .. }
    ));
    runtime.start_transcription(&copy).unwrap();
    reply_deepseek(&mut runtime, &listener, 0, Some("   "));
    drain_deepseek(&mut runtime, &copy);
    assert_eq!(
        runtime.selection.location.record.as_deref(),
        Some(copy.as_str())
    );
    assert_eq!(
        runtime
            .record(id)
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .text,
        "已核对原文"
    );
    assert!(matches!(
        runtime.record(&copy).unwrap().analysis,
        AnalysisState::NoSpeech { .. }
    ));
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, &copy), 0);
}

#[test]
fn deepseek_checkpoint_changed_audio_or_endpoint_requires_fresh_results() {
    let dir = Sandbox::new("deepseek-binding");
    let id = "changed-checkpoint";
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let listener = deepseek_listener(&mut runtime);
    runtime.processing.set_transcription_window_ms(1_000);
    seed_bean_record(&mut runtime, &dir.0, id, 201, false);
    save_test_wav(&dir.0, id, 32_000);
    for expected in ["原音", "更新后的音频"] {
        runtime.start_transcription(id).unwrap();
        reply_deepseek(&mut runtime, &listener, 0, Some(expected));
        reply_deepseek(&mut runtime, &listener, 0, None);
        drain_deepseek(&mut runtime, id);
        assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 1);
        if expected == "原音" {
            // Simulate a source replacement at the same path, length and duration.
            let path = recording_assets::audio_path(&dir.0, id).unwrap();
            let mut wav = fs::read(&path).unwrap();
            wav[44..44 + 32_000].fill(42);
            fs::write(path, wav).unwrap();
        }
    }
    let replacement = deepseek_listener(&mut runtime);
    runtime.start_transcription(id).unwrap();
    reply_deepseek(&mut runtime, &replacement, 0, Some("新端点第一段"));
    reply_deepseek(&mut runtime, &replacement, 0, Some("新端点第二段"));
    drain_deepseek(&mut runtime, id);
    let record = runtime.record(id).unwrap();
    assert_eq!(
        record
            .aggregate
            .spine
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>(),
        vec!["新端点第一段", "新端点第二段"]
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn deepseek_checkpoint_final_store_fault_reopens_with_no_new_uploads() {
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
    let dir = Sandbox::new("deepseek-final-save");
    let id = "checkpoint-save";
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let listener = deepseek_listener(&mut runtime);
    seed_bean_record(&mut runtime, &dir.0, id, 202, true);
    runtime.start_transcription(id).unwrap();
    reply_deepseek(&mut runtime, &listener, 0, Some("完整转写"));
    {
        let _fault = arm_fs_fault(FsFaultPoint::AtomicWrite, 0, "test final write");
        poll_until(&mut runtime, Duration::from_secs(12), |rt| {
            rt.poll_provider();
            rt.drain_error.as_ref().map(|_| ())
        });
    }
    assert!(runtime.record(id).unwrap().aggregate.spine.is_empty());
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 1);
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime.start_transcription(id).unwrap();
    drain_deepseek(&mut runtime, id);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        runtime
            .record(id)
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .text,
        "完整转写"
    );
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 0);
}

#[test]
fn deepseek_checkpoint_incomplete_response_exposes_only_progress_and_purge_clears_it() {
    let dir = Sandbox::new("deepseek-purge");
    let id = "checkpoint-purge";
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let listener = deepseek_listener(&mut runtime);
    runtime.processing.set_transcription_window_ms(1_000);
    seed_bean_record(&mut runtime, &dir.0, id, 203, false);
    save_test_wav(&dir.0, id, 32_000);
    runtime.open_record(id, None).unwrap();
    runtime.start_transcription(id).unwrap();
    reply_deepseek(&mut runtime, &listener, 0, Some("尚未提交的内容"));
    let mut stream = accept_deepseek_chunk(&mut runtime, &listener, 0);
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    )
    .unwrap();
    drop(stream);
    drain_deepseek(&mut runtime, id);
    let snapshot = runtime.snapshot(NOW);
    assert!(matches!(
        runtime.record(id).unwrap().analysis,
        AnalysisState::Failed { .. }
    ));
    assert_eq!(snapshot["detail"]["completedCloudChunks"], 1);
    assert!(!snapshot.to_string().contains("尚未提交的内容"));
    dispatch(
        &mut runtime,
        json!({"type": "trash_record", "recordId": id}),
    );
    let purged = dispatch(
        &mut runtime,
        json!({"type": "purge_record", "recordId": id}),
    );
    assert!(purged["error"].is_null(), "{}", purged["error"]);
    assert!(runtime.record(id).is_none());
    assert_eq!(processing::cloud_asr::completed_chunks(&dir.0, id), 0);
}

enum InterruptedAudio {
    Bean,
    SystemOnly,
}

fn transfer_interrupted_file(
    destination: &mut KoeRuntime,
    engine: SpeechEngine,
    with_text: bool,
    audio: InterruptedAudio,
) -> &'static str {
    use koe_engine::product::{CaptureLaneRecord, CaptureSpan};
    use crate::tests::library_backup::{restore_from, success};
    let source = Sandbox::new("interrupted-source");
    let mut rt = KoeRuntime::open(&source.0).unwrap();
    let id = "transferred-local";
    match audio {
        InterruptedAudio::Bean => seed_bean_record(&mut rt, &source.0, id, 246, true),
        InterruptedAudio::SystemOnly => {
            let asset = format!("{id}-system");
            save_test_wav(&source.0, &asset, 16_000);
            rt.commit(|w| {
                w.insert_record(
                    id.into(),
                    "仅系统音频".into(),
                    RecordOrigin::Microphone,
                    0,
                    NOW,
                    1_000,
                )?;
                w.set_capture_lanes(
                    id,
                    vec![CaptureLaneRecord {
                        lane: "system".into(),
                        asset_id: Some(asset),
                        sample_rate: Some(16_000),
                        duration_ms: 1_000,
                        interruption: None,
                        timeline: vec![CaptureSpan {
                            epoch: 0,
                            start_ns: 0,
                            sample_offset: 0,
                            sample_count: 16_000,
                        }],
                    }],
                )
            })
            .unwrap();
        }
    }
    rt.commit(|w| {
        w.bind_speech_engine(id, engine)?;
        let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
        if with_text {
            w.accept_transcript(&key, "original", "中断前的原文", 0, 80, "apple-speech")?;
        }
        assert!(w.interrupt_pending());
        Ok(())
    })
    .unwrap();
    let backup = success(&mut rt, json!({"type":"create_library_backup"}));
    assert_eq!(backup["entries"][0]["audioCount"], 1);
    restore_from(destination, &backup["entries"][0]["path"]);
    id
}

#[test]
fn transferred_apple_interruption_stays_actionable_after_android_restarts() {
    let dir = Sandbox::new("android-apple-restart");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let id = transfer_interrupted_file(
        &mut rt,
        SpeechEngine::AppleSpeech,
        false,
        InterruptedAudio::Bean,
    );
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    dispatch(
        &mut rt,
        json!({"type":"sync_app_metadata","version":"2.10.0","build":"101","platform":"android"}),
    );
    dispatch(
        &mut rt,
        json!({"type":"local_asr_readiness","state":"unavailable","message":"Android"}),
    );
    let listener = deepseek_listener(&mut rt);
    rt.drive_analysis_queue();
    let snapshot = rt.snapshot(NOW);
    assert_eq!(
        snapshot["pendingQueue"]["items"][0]["recordId"], id,
        "{}",
        snapshot["pendingQueue"]
    );
    assert_eq!(snapshot["pendingQueue"]["items"][0]["action"], "transcribe");
    assert!(!rt.processing.is_transcription_pending(id));
    assert_eq!(rt.record_speech_engine(id), SpeechEngine::AppleSpeech);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn transferred_system_only_audio_discloses_cloud_retry_and_keeps_original_text() {
    for with_text in [false, true] {
        let dir = Sandbox::new("android-system-only");
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        let listener = deepseek_listener(&mut rt);
        dispatch(
            &mut rt,
            json!({"type":"sync_app_metadata","version":"2.10.0","build":"101","platform":"android"}),
        );
        let id = transfer_interrupted_file(
            &mut rt,
            SpeechEngine::AppleSpeech,
            with_text,
            InterruptedAudio::SystemOnly,
        );
        let opened = dispatch(&mut rt, json!({"type":"open_pending","recordId":id}));
        assert!(opened["error"].is_null(), "{}", opened["error"]);
        let detail = &opened["detail"];
        assert_eq!(detail["source"], "系统音频");
        assert!(detail["audioPath"].is_null());
        assert_eq!(detail["canRetranscribe"], true);
        let hint = detail["retryEngineHint"].as_str().unwrap();
        assert!(hint.contains("上传") && hint.contains("计费"), "{hint}");
        assert_eq!(hint.contains("副本"), with_text);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let retry = dispatch(&mut rt, json!({"type":"transcribe","recordId":id}));
        assert!(retry["error"].is_null(), "{}", retry["error"]);
        let target = rt.selection.location.record.clone().unwrap();
        assert_eq!(target != id, with_text);
        reply_deepseek(&mut rt, &listener, 0, Some("仅系统音轨"));
        drain_deepseek(&mut rt, &target);
        assert_eq!(
            rt.record(&target)
                .unwrap()
                .aggregate
                .spine
                .first()
                .unwrap()
                .text,
            "仅系统音轨"
        );
        if with_text {
            assert_eq!(
                rt.record(id).unwrap().aggregate.spine.first().unwrap().text,
                "中断前的原文"
            );
        }
    }
}

#[test]
fn transferred_apple_job_on_android_needs_consent_and_an_explicit_retry() {
    for with_text in [false, true] {
        let dir = Sandbox::new("android-retry");
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        let listener = deepseek_listener(&mut rt);
        dispatch(
            &mut rt,
            json!({"type":"sync_app_metadata","version":"2.10.0","build":"101","platform":"android"}),
        );
        dispatch(
            &mut rt,
            json!({"type":"local_asr_readiness","state":"unavailable","message":"Android"}),
        );
        let id = transfer_interrupted_file(
            &mut rt,
            SpeechEngine::AppleSpeech,
            with_text,
            InterruptedAudio::Bean,
        );
        rt.processing.test_auto_transcribe_insert(id.into());
        rt.drive_analysis_queue();
        assert!(!rt.processing.has_pending_transcription(id));
        assert_eq!(rt.record_speech_engine(id), SpeechEngine::AppleSpeech);
        dispatch(
            &mut rt,
            json!({"type":"set_meeting_audio_policy","policy":"local_only"}),
        );
        let locked = dispatch(&mut rt, json!({"type":"select_record","recordId":id}));
        let hint = locked["detail"]["retryEngineHint"].as_str().unwrap();
        assert!(
            hint.contains("音频只留本机") && !hint.contains("重试会上传"),
            "{hint}"
        );
        let blocked = dispatch(&mut rt, json!({"type":"transcribe","recordId":id}));
        assert!(
            blocked["error"].as_str().unwrap().contains("音频只留本机"),
            "{}",
            blocked["error"]
        );
        assert_eq!(rt.record_speech_engine(id), SpeechEngine::AppleSpeech);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        dispatch(
            &mut rt,
            json!({"type":"set_meeting_audio_policy","policy":"cloud_allowed"}),
        );
        let before = dispatch(&mut rt, json!({"type":"select_record","recordId":id}));
        let hint = before["detail"]["retryEngineHint"].as_str().unwrap();
        assert!(hint.contains("云端") && hint.contains("上传") && hint.contains("计费"));
        assert_eq!(hint.contains("副本"), with_text);
        assert!(!rt.processing.has_pending_transcription(id));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let retry = dispatch(&mut rt, json!({"type":"transcribe","recordId":id}));
        assert!(retry["error"].is_null(), "{}", retry["error"]);
        let target = rt.selection.location.record.clone().unwrap();
        assert_eq!(target != id, with_text);
        reply_deepseek(&mut rt, &listener, 0, Some("从原音转写完成"));
        drain_deepseek(&mut rt, &target);
        assert_eq!(
            rt.record(&target)
                .unwrap()
                .aggregate
                .spine
                .first()
                .unwrap()
                .text,
            "从原音转写完成"
        );
        if with_text {
            assert_eq!(
                rt.record(id).unwrap().aggregate.spine.first().unwrap().text,
                "中断前的原文"
            );
        }
    }
}

#[test]
fn transferred_desktop_model_can_retry_with_native_speech_on_ios() {
    for with_text in [true, false] {
        let dir = Sandbox::new("ios-retry");
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        dispatch(
            &mut rt,
            json!({"type":"sync_app_metadata","version":"2.10.0","build":"101","platform":"ios"}),
        );
        dispatch(
            &mut rt,
            json!({"type":"configure_speech","engine":"apple_speech"}),
        );
        dispatch(
            &mut rt,
            json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
        );
        dispatch(
            &mut rt,
            json!({"type":"set_meeting_audio_policy","policy":"local_only"}),
        );
        let id = transfer_interrupted_file(
            &mut rt,
            SpeechEngine::Downloaded("sensevoice-small".into()),
            with_text,
            InterruptedAudio::Bean,
        );
        let before = dispatch(&mut rt, json!({"type":"select_record","recordId":id}));
        let hint = before["detail"]["retryEngineHint"]
            .as_str()
            .unwrap_or_default();
        assert!(hint.contains("本机") && !hint.contains("上传"), "{hint}");
        let retry = dispatch(&mut rt, json!({"type":"transcribe","recordId":id}));
        assert!(retry["error"].is_null(), "{}", retry["error"]);
        assert!(rt
            .drain_local_asr_effects()
            .iter()
            .any(|effect| matches!(effect, LocalAsrEffect::Start { .. })));
        let target = rt.selection.location.record.clone().unwrap();
        assert_eq!(target != id, with_text);
        assert_eq!(
            rt.record(&target).unwrap().speech_engine,
            Some(SpeechEngine::AppleSpeech)
        );
        if with_text {
            assert_eq!(
                rt.record(id).unwrap().aggregate.spine.first().unwrap().text,
                "中断前的原文"
            );
        }
    }
}

#[test]
fn ios_cloud_uncertain_batch_needs_explicit_retry() {
    let dir = Sandbox::new("ios-explicit-cloud");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    let listener = deepseek_listener(&mut rt);
    let id = transfer_interrupted_file(&mut rt, SpeechEngine::Cloud, false, InterruptedAudio::Bean);
    rt.processing.test_auto_transcribe_insert(id.to_owned());
    rt.drive_analysis_queue();
    assert!(!rt.processing.has_pending_transcription(id));
    assert!(listener.accept().is_err());
    let s = dispatch(
        &mut rt,
        json!({"type":"resolve_speech_and_transcribe","engine":"cloud","allowCloudAudio":true,"recordId":id}),
    );
    assert!(s["error"].is_null(), "{}", s["error"]);
    assert!(rt.processing.has_pending_transcription(id));
    reply_deepseek(&mut rt, &listener, 0, Some("确认转写"));
    drain_deepseek(&mut rt, id);
    assert_eq!(rt.store.record_header(id).unwrap().segment_count(), 1);
}

#[test]
fn ios_interrupted_binding_blocker_rebind_and_resume() {
    for engine in [
        SpeechEngine::Cloud,
        SpeechEngine::Downloaded("sensevoice-small".into()),
    ] {
        let dir = Sandbox::new("ios-legacy-bound");
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
        let id = transfer_interrupted_file(&mut rt, engine, false, InterruptedAudio::Bean);
        dispatch(&mut rt, json!({"type":"select_record","recordId":id}));
        let s = dispatch(
            &mut rt,
            json!({"type":"local_asr_readiness","state":"ready","message":"ok"}),
        );
        assert_eq!(s["speech"]["blocker"], "cloud_selected_local_only");
        let s = dispatch(
            &mut rt,
            json!({"type":"resolve_speech_and_transcribe","engine":"apple_speech","recordId":id}),
        );
        assert!(s["error"].is_null(), "{}", s["error"]);
        assert_eq!(s["speech"]["engine"], "apple_speech");
        assert!(s["speech"]["blocker"].is_null());
        assert_eq!(s["detail"]["recordStage"], "transcribing");
        assert_eq!(
            rt.record(id).unwrap().speech_engine,
            Some(SpeechEngine::AppleSpeech)
        );
    }
}

#[test]
fn ios_cloud_consent_excludes_previously_blocked_audio() {
    let dir = Sandbox::new("ios-cloud-consent");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    let listener = deepseek_listener(&mut rt);
    dispatch(
        &mut rt,
        json!({"type":"set_meeting_audio_policy","policy":"local_only"}),
    );
    dispatch(
        &mut rt,
        json!({"type":"configure_speech","engine":"apple_speech"}),
    );
    for (id, file) in [("earlier", 1), ("target", 2)] {
        seed_bean_record(&mut rt, &dir.0, id, file, true);
        rt.enqueue_speech_members(vec![id.into()]);
    }
    rt.drive_analysis_queue();
    assert!(rt.processing.is_auto_transcribe_queued("earlier"));
    assert!(listener.accept().is_err());
    let snap = dispatch(
        &mut rt,
        json!({"type":"resolve_speech_and_transcribe","engine":"cloud","allowCloudAudio":true,"recordId":"target"}),
    );
    assert!(snap["error"].is_null(), "{}", snap["error"]);
    assert!(!rt.processing.has_pending_transcription("earlier"));
    assert!(!rt.processing.is_auto_transcribe_queued("earlier"));
    assert!(rt.processing.has_pending_transcription("target"));
    reply_deepseek(&mut rt, &listener, 0, Some("已确认"));
    drain_deepseek(&mut rt, "target");
    rt.drive_analysis_queue();
    assert_eq!(rt.store.record_header("target").unwrap().segment_count(), 1);
    assert!(!rt.processing.has_pending_transcription("earlier"));
    assert!(listener.accept().is_err());
}

#[test]
fn ios_cloud_consent_excludes_in_flight_bean_audio_until_explicit_retry() {
    check_bean_consent(BeanPull::Continuous);
}

#[test]
fn ios_cloud_consent_excludes_bean_resume_after_disconnect() {
    check_bean_consent(BeanPull::Disconnect);
}

#[test]
fn ios_cloud_consent_excludes_bean_resume_after_release_and_restart() {
    check_bean_consent(BeanPull::ReleaseAndRestart);
}

#[test]
fn ios_cloud_consent_excludes_bean_checkpoint_already_on_disk() {
    check_bean_consent(BeanPull::CheckpointOnly);
}

#[test]
fn ios_cloud_consent_excludes_bean_checkpoint_after_restart_before_reconnect() {
    check_bean_consent(BeanPull::RestartBeforeConsent);
}

enum BeanPull {
    Continuous,
    Disconnect,
    ReleaseAndRestart,
    CheckpointOnly,
    RestartBeforeConsent,
}

fn check_bean_consent(pull: BeanPull) {
    use crate::tests::common;
    use koe_engine::commands::DeviceCommands;
    use koe_engine::models::OfflineFileEntry;

    let dir = Sandbox::new("ios-cloud-in-flight");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    let listener = deepseek_listener(&mut rt);
    rt.set_meeting_audio_policy("local_only").unwrap();
    seed_bean_record(&mut rt, &dir.0, "target", 2, true);
    dispatch(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":false}),
    );
    let telemetry = common::build_telemetry_rx_with(b"D3200COLLAR00001", 8, 0, 0);
    let key =
        common::connect_simulated_bean_raw(&mut rt, "bean", NOW, Some(&telemetry), false, false);
    let file_id = NOW as u32;
    let catalog = common::catalog_1b0e_rx(&[OfflineFileEntry {
        file_id,
        duration_ms: 800,
        end_time: Some(file_id + 1),
    }]);
    rt.ingest_ble_chunk(&catalog, NOW);
    let queue = json!({"type":"queue_bean_recording","fileId":file_id});
    let snap = dispatch(&mut rt, queue.clone());
    assert_eq!(snap["device"]["files"][0]["queuedForTranscribe"], true);
    rt.ingest_ble_chunk(
        &common::build_head_rx(&key, file_id, 40 * 166, &[7; 32], &[8; 16], &[9; 16]),
        NOW,
    );
    rt.ingest_ble_chunk(
        &common::build_encrypted_slices_rx(&[7; 32], &[8; 16], 0..20),
        NOW,
    );
    assert_eq!(
        rt.device.test_session().active_offline_file_id(),
        Some(file_id)
    );
    if matches!(
        pull,
        BeanPull::CheckpointOnly | BeanPull::RestartBeforeConsent
    ) {
        let snap = dispatch(&mut rt, json!({"type":"device_disconnect"}));
        assert_eq!(snap["device"]["connected"], false);
        assert_eq!(rt.device.test_session().active_offline_file_id(), None);
    }
    if matches!(pull, BeanPull::RestartBeforeConsent) {
        drop(rt);
        rt = KoeRuntime::open(&dir.0).unwrap();
        rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    }

    let snap = dispatch(
        &mut rt,
        json!({"type":"resolve_speech_and_transcribe","engine":"cloud","allowCloudAudio":true,"recordId":"target"}),
    );
    assert!(snap["error"].is_null(), "{}", snap["error"]);
    reply_deepseek(&mut rt, &listener, 0, Some("已确认"));
    drain_deepseek(&mut rt, "target");
    assert_eq!(rt.store.record_header("target").unwrap().segment_count(), 1);

    let action = match pull {
        BeanPull::Disconnect => Some("device_disconnect"),
        BeanPull::ReleaseAndRestart => Some("device_release"),
        BeanPull::Continuous | BeanPull::CheckpointOnly | BeanPull::RestartBeforeConsent => None,
    };
    if let Some(action) = action {
        let snap = dispatch(&mut rt, json!({"type":action}));
        assert_eq!(snap["device"]["connected"], false);
    }
    if matches!(pull, BeanPull::ReleaseAndRestart | BeanPull::CheckpointOnly) {
        drop(rt);
        rt = KoeRuntime::open(&dir.0).unwrap();
        rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    }
    if !matches!(pull, BeanPull::Continuous) {
        dispatch(
            &mut rt,
            json!({"type":"set_bean_auto_download","enabled":true}),
        );
        let key = common::connect_simulated_bean_raw(
            &mut rt,
            "again",
            NOW,
            Some(&telemetry),
            false,
            false,
        );
        rt.ingest_ble_chunk(&catalog, NOW);
        assert!(rt.drain_outbound_ble_frames().contains(
            &DeviceCommands::start_transport_audio_file(file_id, 20 * 166, 0)
        ));
        rt.ingest_ble_chunk(
            &common::build_head_rx(&key, file_id, 40 * 166, &[7; 32], &[8; 16], &[9; 16]),
            NOW,
        );
    }

    // Inspect the save before the scheduler can consume a mistaken queue entry.
    rt.device.ingest_ble_chunk(
        &common::build_encrypted_slices_rx(&[7; 32], &[8; 16], 20..40),
        NOW,
    );
    rt.device.ingest_ble_chunk(
        &common::build_rx_frame(0x1a, 0x0a, &file_id.to_le_bytes()),
        NOW,
    );
    rt.save_device_recordings(NOW).unwrap();
    let snap = rt.snapshot(NOW);
    let id = snap["device"]["files"][0]["entryRecordId"]
        .as_str()
        .unwrap();
    assert!(!fs::read(recording_assets::opus_path(&dir.0, id).unwrap())
        .unwrap()
        .is_empty());
    assert!(!rt.processing.is_auto_transcribe_queued(id));
    rt.drive_analysis_queue();
    assert!(!rt.processing.has_pending_transcription(id));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let snap = dispatch(&mut rt, queue);
    assert!(snap["error"].is_null(), "{}", snap["error"]);
    reply_deepseek(&mut rt, &listener, 0, Some("主动转写"));
    drain_deepseek(&mut rt, id);
    assert_eq!(rt.store.record_header(id).unwrap().segment_count(), 1);
}
