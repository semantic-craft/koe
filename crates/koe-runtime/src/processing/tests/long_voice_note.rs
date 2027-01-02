use super::*;

fn long_voice_note(split: bool, auto: Option<&str>) -> (TempDir, KoeRuntime) {
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    let dir = TempDir::new("long-voice");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    configure_voice_test(&mut rt);
    let seed = |w: &mut koe_engine::product::ProductWorkspace| {
        for id in if split { &["a", "b"][..] } else { &["a"][..] } {
            let duration = if split { 600_000 } else { 1_200_000 };
            w.insert_record(
                (*id).into(),
                (*id).into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                duration,
            )?;
            w.set_record_mode(id, RecordMode::QuickNote)?;
            let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
            if *id == "a" {
                w.accept_transcript(&key, "one", "准备出发", 0, 1000, "test")?;
            }
            if !split || *id == "b" {
                let start = if split { 0 } else { 600_000 };
                w.accept_transcript(&key, "two", "改成明天走", start, start + 1000, "test")?;
            }
            if auto.is_some() {
                w.finish_transcription(&key)?;
            } else {
                w.interrupt_pending();
            }
        }
        Ok(())
    };
    if split {
        let members = ["a", "b"]
            .into_iter()
            .enumerate()
            .map(|(i, id)| VoiceNoteMember {
                record_id: id.into(),
                start_ms: i as u64 * 600_000,
                end_ms: (i as u64 + 1) * 600_000,
                file_offset_ms: 0,
            })
            .collect();
        rt.store
            .transact_voice_note(
                &["a", "b"],
                VoiceNoteMembers::new("batch".into(), 1_200_000, members, vec![]),
                seed,
            )
            .unwrap();
    } else {
        rt.commit(seed).unwrap();
    }
    (dir, rt)
}

fn card_can_summarize(rt: &mut KoeRuntime) -> bool {
    let now = 1_800_000_010;
    rt.dispatch_json(r#"{"type":"navigate","section":"notes"}"#, now);
    let snapshot = rt.snapshot(now);
    let card = &snapshot["workspaces"]["quickNote"]["cards"][0];
    assert_eq!(card["id"], "a");
    card["canSummarize"].as_bool().unwrap()
}

fn request_card_summary(rt: &mut KoeRuntime) -> bool {
    let reply = rt.dispatch_json(r#"{"type":"summarize","recordId":"a"}"#, 1_800_000_010);
    serde_json::from_str::<serde_json::Value>(&reply).unwrap()["error"].is_null()
}

#[test]
fn long_voice_note_card_waits_for_other_member() {
    let (_dir, mut rt) = long_voice_note(true, Some("a"));
    rt.commit(|w| w.begin_analysis("b", AnalysisStage::Transcribing))
        .unwrap();
    assert!(!card_can_summarize(&mut rt));
    assert!(!request_card_summary(&mut rt));
    assert!(rt.processing.pending.is_empty());
}

#[test]
fn long_voice_note_card_retries_whole_summary_after_auto_failure() {
    let (_dir, mut rt) = long_voice_note(true, Some("a"));
    assert!(card_can_summarize(&mut rt));
    for id in ["a", "b"] {
        rt.processing.queue_auto_summarize(id.into());
    }
    assert!(rt.drive_analysis_queue());
    assert!(!card_can_summarize(&mut rt));
    reply_note(&mut rt, Err("云端请求超时，结果未知；未自动重试"));
    assert!(card_can_summarize(&mut rt));
    assert!(request_card_summary(&mut rt));
    assert!(!card_can_summarize(&mut rt));
    for text in ["准备出发", "改成明天走", "改成明天走"] {
        reply_note_block(&mut rt, text);
    }
    assert!(rt.store.voice_note_edition("a").unwrap().is_some());
    assert!(card_can_summarize(&mut rt));
}

#[test]
fn long_voice_note_commits_one_edition_after_both_blocks() {
    for (split, auto) in [
        (true, Some("b")),
        (true, Some("a")),
        (false, Some("a")),
        (false, None),
        (true, None),
    ] {
        let (_dir, mut rt) = long_voice_note(split, auto);
        if let Some(id) = auto {
            rt.processing.queue_auto_summarize(id.into());
            if split {
                assert!(!rt.drive_analysis_queue());
                assert!(rt.processing.pending.is_empty());
                assert!(!rt
                    .processing
                    .has_queued_auto_work(&rt.store, |_| SpeechEngine::Cloud, true, rt.allows_auto_text_summary()));
                let other = if id == "a" { "b" } else { "a" };
                rt.processing.queue_auto_summarize(other.into());
            }
            assert!(rt.drive_analysis_queue());
            assert!(rt.processing.auto_summarize.is_empty());
        } else {
            rt.start_summary("a").unwrap();
        }
        for text in ["准备出发", "改成明天走", "改成明天走"] {
            assert!(rt.store.voice_note_progress("a").unwrap().is_some());
            assert!(rt.store.voice_note_edition("a").unwrap().is_none());
            reply_note_block(&mut rt, text);
        }
        assert!(rt.processing.pending.is_empty());
        assert!(rt.store.voice_note_progress("a").unwrap().is_none());
        assert!(rt.store.voice_note_edition("a").unwrap().is_some());
        for id in if split { &["a", "b"][..] } else { &["a"][..] } {
            rt.processing.queue_auto_summarize((*id).into());
        }
        rt.drive_analysis_queue();
        assert!(rt.processing.pending.is_empty());
        assert!(rt.processing.auto_summarize.is_empty());
    }
}

#[test]
fn auto_notes_skip_silence_gaps_cancellation_and_interrupted_publication() {
    check_auto_bean_note(RecordMode::QuickNote);
}

#[test]
fn offline_bean_auto_note_organizes_all_slices_with_original_sources() {
    check_auto_bean_note(RecordMode::AllDay);
}

#[test]
fn all_day_bean_without_an_offline_note_keeps_its_outline() {
    let dir = TempDir::new("all-day-bean");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    configure_voice_test(&mut rt);
    rt.commit(|w| {
        w.insert_record(
            "a".into(),
            "a".into(),
            RecordOrigin::Bean,
            84,
            1_800_000_000,
            9_000,
        )?;
        w.group_all_day(
            "a",
            AllDaySegment {
                run_id: "all-day".into(),
                ordinal: 1,
            },
        )?;
        let key = w.begin_analysis("a", AnalysisStage::Transcribing)?;
        w.accept_transcript(&key, "a", "准备出发", 0, 1000, "test")?;
        w.finish_transcription(&key)?;
        Ok(())
    })
    .unwrap();
    rt.processing.queue_auto_summarize("a".into());
    assert!(rt.drive_analysis_queue());
    let Some(ProviderTask::Chat { system, .. }) = rt.processing.captured_task.take() else {
        panic!("expected an all-day request");
    };
    assert_eq!(
        system,
        super::super::minutes_system_prompt(&rt.store, RecordMode::AllDay)
    );
    assert!(rt.store.voice_note_for_record("a").is_none());
}

fn check_auto_bean_note(mode: RecordMode) {
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    for case in ["short", "silence", "gap", "cancel", "reopen"] {
        let dir = TempDir::new(case);
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        configure_voice_test(&mut rt);
        let second_start = if case == "gap" { 20_000 } else { 9_000 };
        let members = [("a", 0), ("b", second_start)]
            .into_iter()
            .map(|(id, start_ms)| VoiceNoteMember {
                record_id: id.into(),
                start_ms,
                end_ms: start_ms + 9_000,
                file_offset_ms: 0,
            })
            .collect();
        rt.store
            .transact_voice_note(
                &["a", "b"],
                VoiceNoteMembers::new(
                    "bean-offline-84".into(),
                    second_start + 9_000,
                    members,
                    vec![],
                ),
                |w| {
                    for (id, ordinal, text) in [("a", 1, "准备出发"), ("b", 2, "改成明天走")] {
                        w.insert_record(
                            id.into(),
                            id.into(),
                            RecordOrigin::Bean,
                            84,
                            1_800_000_000 + if id == "b" { second_start / 1000 } else { 0 },
                            9_000,
                        )?;
                        if mode == RecordMode::AllDay {
                            w.group_all_day(
                                id,
                                AllDaySegment {
                                    run_id: "bean-day-20270115".into(),
                                    ordinal,
                                },
                            )?;
                        }
                        w.set_record_mode(id, mode)?;
                        let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                        if id == "b" && case == "silence" {
                            w.finish_transcription_no_speech(&key)?;
                        } else {
                            w.accept_transcript(&key, id, text, 0, 1000, "test")?;
                            w.finish_transcription(&key)?;
                        }
                    }
                    Ok(())
                },
            )
            .unwrap();
        if mode == RecordMode::QuickNote && matches!(case, "gap" | "silence") {
            assert!(!card_can_summarize(&mut rt));
            assert!(!request_card_summary(&mut rt));
        }
        rt.processing.queue_auto_summarize("a".into());
        if case == "cancel" {
            rt.processing.cancel_all_transcriptions_for_record("a");
        }
        rt.processing.queue_auto_summarize("b".into());
        rt.drive_analysis_queue();
        match case {
            "reopen" => {
                assert_eq!(rt.processing.pending.len(), 1);
                drop(rt);
                rt = KoeRuntime::open(&dir.0).unwrap();
                configure_voice_test(&mut rt);
                assert!(rt.store.voice_note_progress("a").unwrap().is_some());
                for id in ["a", "b"] {
                    rt.processing.queue_auto_summarize(id.into());
                }
                rt.drive_analysis_queue();
                assert!(rt.processing.auto_summarize.is_empty());
            }
            "short" => {
                assert_eq!(rt.processing.pending.len(), 1);
                let Some(ProviderTask::Chat { system, user }) = rt.processing.captured_task.take()
                else {
                    panic!("expected a note request");
                };
                assert_eq!(
                    system,
                    super::super::minutes_system_prompt(&rt.store, RecordMode::QuickNote)
                );
                assert!(user.contains("准备出发") && user.contains("改成明天走"));
                let reply = json!({"schemaVersion":2, "title":"出发时间", "overview":"改成明天走",
                    "topics":[{"text":"准备出发，改成明天走","sources":["S1","S2"]}]});
                reply_note(&mut rt, Ok(reply.to_string()));
                drop(rt);
                rt = KoeRuntime::open(&dir.0).unwrap();
                let edition = rt.store.voice_note_edition("a").unwrap().unwrap();
                assert_eq!(edition.overview, "改成明天走");
                let read = rt.store.voice_note_read("a").unwrap().unwrap();
                let sources = edition.topics[0]
                    .citations
                    .iter()
                    .map(|&id| read.source(id).unwrap().source.record_id.as_str())
                    .collect::<Vec<_>>();
                assert_eq!(sources, ["a", "b"]);
                assert_eq!(rt.store.record_header("a").unwrap().mode(), mode);
            }
            _ => assert!(rt.store.voice_note_progress("a").unwrap().is_none()),
        }
        assert!(rt.processing.pending.is_empty());
        assert!(!rt.drive_analysis_queue());
        assert!(!rt
            .processing
            .has_queued_auto_work(&rt.store, |_| SpeechEngine::Cloud, true, rt.allows_auto_text_summary()));
    }
}

fn reply_note_block(rt: &mut KoeRuntime, text: &str) {
    let reply = json!({"schemaVersion":2, "title":text, "overview":text,
        "topics":[{"text":text,"sources":["S1"]}]});
    reply_note(rt, Ok(reply.to_string()));
}

fn take_minutes_request(rt: &mut KoeRuntime) -> (String, String) {
    let Some(ProviderTask::Chat { system, user }) = rt.processing.captured_task.take() else {
        panic!("expected a minutes request");
    };
    (system, user)
}

fn uncited_paragraph() -> String {
    json!({"schemaVersion":2, "title":"原稿", "overview":"准备出发",
           "topics":[{"text":"准备出发","summary":"准备出发","sources":["S1"]}],
           "organized":["不可复用的无来源段落"]}).to_string()
}

#[test]
fn uncited_paragraph_retry_corrects_only_the_failed_block_and_preserves_progress() {
    let (_dir, mut rt) = long_voice_note(true, None);
    rt.start_summary("a").unwrap();
    reply_note_block(&mut rt, "准备出发");
    let (initial, block) = take_minutes_request(&mut rt);
    reply_note(&mut rt, Ok(uncited_paragraph()));
    let (retry, repeated) = take_minutes_request(&mut rt);
    assert_eq!(block, repeated);
    assert!(block.contains("改成明天走"));
    assert_ne!(initial, retry, "blind retry repeated the same instructions");
    assert!(retry.contains("organized") && retry.contains("sources") && retry.contains("字符串"));
    assert!(!retry.contains("不可复用"));
    reply_note_block(&mut rt, "改成明天走");
    let (assembly, _) = take_minutes_request(&mut rt);
    assert_eq!(assembly, initial);
    reply_note_block(&mut rt, "改成明天走");
    assert!(rt.store.voice_note_edition("a").unwrap().is_some());
    assert!(rt.processing.pending.is_empty());
}

#[test]
fn uncited_paragraph_twice_stops_with_specific_feedback_and_keeps_the_original() {
    let dir = TempDir::new("minutes-format");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    configure_voice_test(&mut rt);
    seed_cloud_audio_record(&mut rt, &dir.0, "a", true);
    rt.start_summary("a").unwrap();
    reply_note_block(&mut rt, "existing text");
    let old = rt.store.record("a").unwrap();
    assert!(old.published_minutes().is_some());
    rt.start_summary("a").unwrap();
    let (initial, original) = take_minutes_request(&mut rt);
    reply_note(&mut rt, Ok(uncited_paragraph()));
    let (retry, same) = take_minutes_request(&mut rt);
    assert_eq!(original, same);
    reply_note(&mut rt, Ok(uncited_paragraph()));
    assert!(rt.processing.pending.is_empty());
    let message = rt.error_str().unwrap();
    assert!(message.contains("段落") && message.contains("来源") && message.contains("重新整理"), "{message}");
    assert!(!message.contains("不可复用"));
    assert_ne!(initial, retry);
    let kept = rt.store.record("a").unwrap();
    assert_eq!(old.aggregate, kept.aggregate);
    assert_eq!(old.writing, kept.writing);
}

#[test]
fn long_voice_note_final_failure_keeps_only_sourced_sections() {
    let (_dir, mut rt) = long_voice_note(true, None);
    rt.start_summary("a").unwrap();
    reply_note_block(&mut rt, "准备出发");
    reply_note_block(&mut rt, "改成明天走");
    reply_note(&mut rt, Err("问答服务返回 HTTP 503；未自动重试"));
    let edition = rt.store.voice_note_edition("a").unwrap().unwrap();
    assert!(!edition.review_items.is_empty());
    assert!(!edition.topics.is_empty());
    assert!(edition.actions.is_empty());
    assert!(rt.store.voice_note_progress("a").unwrap().is_none());
    assert!(rt.processing.pending.is_empty());
}

#[test]
fn long_voice_note_invalid_extraction_retries_once_from_the_same_block() {
    let (_dir, mut rt) = long_voice_note(true, None);
    rt.start_summary("a").unwrap();
    reply_note_block(&mut rt, "准备出发");
    let before = rt.store.voice_note_progress("a").unwrap().unwrap();
    reply_note(&mut rt, Ok("{".into()));
    assert_eq!(rt.processing.pending.len(), 1);
    let after = rt.store.voice_note_progress("a").unwrap().unwrap();
    assert_eq!(before["drafts"], after["drafts"]);
    assert_ne!(before["attempt"], after["attempt"]);
    reply_note(&mut rt, Ok("{".into()));
    assert!(rt.processing.pending.is_empty());
    assert!(rt.store.voice_note_edition("a").unwrap().is_none());
    rt.start_summary("a").unwrap();
    reply_note_block(&mut rt, "改成明天走");
    reply_note_block(&mut rt, "改成明天走");
    assert!(rt.store.voice_note_edition("a").unwrap().is_some());
}

#[test]
fn long_voice_note_unknown_outcome_or_restart_needs_explicit_retry() {
    for interrupted in [true, false] {
        let (dir, mut rt) = long_voice_note(true, None);
        rt.start_summary("a").unwrap();
        reply_note_block(&mut rt, "准备出发");
        reply_note_block(&mut rt, "改成明天走");
        if !interrupted {
            reply_note(&mut rt, Err("云端请求超时，结果未知；未自动重试"));
            assert!(rt.processing.pending.is_empty());
        }
        drop(rt);
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        configure_voice_test(&mut rt);
        rt.drive_analysis_queue();
        assert!(rt.processing.pending.is_empty());
        assert!(rt.store.voice_note_edition("a").unwrap().is_none());
        assert!(rt.store.voice_note_progress("a").unwrap().is_some());
        rt.start_summary("a").unwrap();
        reply_note_block(&mut rt, "改成明天走");
        assert!(rt.store.voice_note_edition("a").unwrap().is_some());
    }
}

#[test]
fn long_voice_note_changed_member_releases_lane_without_clobbering_new_attempt() {
    for trash in [true, false] {
        let (_dir, mut rt) = long_voice_note(true, None);
        rt.start_summary("a").unwrap();
        let old = *rt.processing.pending.keys().next().unwrap();
        rt.store
            .transact_record("b", |w| {
                if trash {
                    w.trash_record("b", 1_800_000_000_000)
                } else {
                    w.append_transcript("b", "取消行程", 1000, 2000, "test")?;
                    Ok(())
                }
            })
            .unwrap();
        rt.reclaim_stale_summaries().unwrap();
        assert!(rt.processing.pending.is_empty());
        assert!(!rt.store.record_header("a").unwrap().is_analysis_pending());
        rt.start_summary("a").unwrap();
        let new = *rt.processing.pending.keys().next().unwrap();
        rt.processing.completed.push_back(ProviderEvent {
            operation_id: old,
            record_id: "a".into(),
            result: Err("问答服务未返回回答".into()),
        });
        rt.poll_timers(5, 1_800_000_000);
        assert!(rt.processing.pending.contains_key(&new));
        assert!(rt.store.voice_note_edition("a").unwrap().is_none());
    }
}

#[test]
fn long_voice_note_changed_model_drops_late_success_and_failure() {
    for failed in [false, true] {
        let (_dir, mut rt) = long_voice_note(true, None);
        rt.start_summary("a").unwrap();
        reply_note_block(&mut rt, "准备出发");
        reply_note_block(&mut rt, "改成明天走");
        let mut config = rt.store.state().provider.clone();
        rt.commit(|w| {
            config.model = "deepseek-reasoner".into();
            w.configure_provider(config)
        })
        .unwrap();
        if failed {
            reply_note(&mut rt, Err("问答服务返回 HTTP 500；未自动重试"));
        } else {
            reply_note_block(&mut rt, "改成明天走");
        }
        assert!(rt.store.voice_note_edition("a").unwrap().is_none());
        assert!(rt.processing.pending.is_empty());
        assert!(!rt.store.record_header("a").unwrap().is_analysis_pending());
        rt.start_summary("a").unwrap();
        let progress = rt.store.voice_note_progress("a").unwrap().unwrap();
        assert_eq!(progress["drafts"], json!([]));
    }
}

#[test]
fn long_voice_note_cancelled_attempt_cannot_publish_or_trigger_retry() {
    for failed in [false, true] {
        let (_dir, mut rt) = long_voice_note(true, None);
        rt.start_summary("a").unwrap();
        reply_note_block(&mut rt, "准备出发");
        reply_note_block(&mut rt, "改成明天走");
        rt.commit(|w| {
            w.interrupt_pending();
            Ok(())
        })
        .unwrap();
        if failed {
            reply_note(&mut rt, Err("问答服务未返回回答"));
        } else {
            reply_note_block(&mut rt, "改成明天走");
        }
        assert!(rt.processing.pending.is_empty());
        assert!(rt.store.voice_note_edition("a").unwrap().is_none());
        assert!(rt.store.voice_note_progress("a").unwrap().is_some());
    }
}

fn ios_command(rt: &mut KoeRuntime, cmd: Value) -> Value {
    serde_json::from_str(&rt.dispatch_json(&cmd.to_string(), 1_800_000_010)).unwrap()
}

#[test]
fn ios_consent_guards_scheduler_manual_prompt_and_next_block() {
    let (_dir, mut rt) = long_voice_note(true, Some("a"));
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    for id in ["a", "b"] {
        rt.processing.queue_auto_summarize(id.into());
    }
    assert!(!rt.processing.has_ready_work(
        &rt.store,
        &rt.device,
        &rt.speech,
        false,
        rt.allows_auto_text_summary(),
        false
    ));
    assert!(!rt.processing.has_queued_auto_work(
        &rt.store,
        |_| SpeechEngine::Cloud,
        true,
        rt.allows_auto_text_summary()
    ));
    assert!(!rt.drive_analysis_queue());
    let s = ios_command(&mut rt, json!({"type":"select_record","recordId":"a"}));
    assert_eq!(s["provider"]["textSummaryConsent"], "ask");
    assert_eq!(s["detail"]["needsTextSummaryConsent"], true);
    assert_eq!(s["detail"]["recordStage"], "needs_consent");
    let s = ios_command(
        &mut rt,
        json!({"type":"set_text_summary_consent","consent":"dismiss_once","recordId":"a"}),
    );
    assert_ne!(s["detail"]["needsTextSummaryConsent"], true);
    assert_eq!(s["provider"]["textSummaryConsent"], "ask");
    let s = ios_command(&mut rt, json!({"type":"summarize","recordId":"a"}));
    assert_eq!(s["detail"]["needsTextSummaryConsent"], true);
    assert!(rt.processing.pending.is_empty());
    let s = ios_command(
        &mut rt,
        json!({"type":"set_text_summary_consent","consent":"allowed","recordId":"b","remember":false}),
    );
    assert_eq!(s["provider"]["textSummaryConsent"], "ask");
    rt.drive_analysis_queue();
    assert_eq!(rt.processing.pending.len(), 1);
    reply_note_block(&mut rt, "准备出发");
    assert_eq!(rt.processing.pending.len(), 1);
    ios_command(
        &mut rt,
        json!({"type":"set_text_summary_consent","consent":"local_only"}),
    );
    reply_note_block(&mut rt, "改成明天走");
    assert!(rt.processing.pending.is_empty());
    assert!(!request_card_summary(&mut rt));
    assert!(rt.processing.pending.is_empty());
}

#[test]
fn ios_remember_only_selected_then_future_no_backfill() {
    let (dir, mut rt) = long_voice_note(false, Some("a"));
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    rt.commit(|w| {
        for id in ["old", "future"] {
            w.insert_record(
                id.into(),
                id.into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                1000,
            )?;
            w.append_transcript(id, "line", 0, 800, "fixture")?;
        }
        Ok(())
    })
    .unwrap();
    rt.processing.queue_auto_summarize("old".into());
    let s = ios_command(
        &mut rt,
        json!({"type":"set_text_summary_consent","consent":"allowed","recordId":"a"}),
    );
    assert_eq!(s["provider"]["textSummaryConsent"], "allowed");
    assert_eq!(
        rt.record_stage(rt.store.record_header("a").unwrap()),
        Some("summarizing")
    );
    rt.drive_analysis_queue();
    assert_eq!(rt.processing.pending.len(), 1);
    assert!(!rt.processing.auto_summarize.contains("old"));
    for text in ["准备出发", "改成明天走", "改成明天走"] {
        reply_note_block(&mut rt, text);
    }
    assert!(rt.processing.pending.is_empty());
    assert_eq!(
        rt.record_stage(rt.store.record_header("a").unwrap()),
        Some("ready")
    );
    rt.processing.queue_auto_summarize("future".into());
    assert!(rt.drive_analysis_queue());
    assert_eq!(rt.processing.pending.len(), 1);
    drop(rt);
    let rt = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(
        rt.snapshot(1_800_000_020)["provider"]["textSummaryConsent"],
        "allowed"
    );
}

#[test]
fn ios_consent_without_service_waits_and_one_time_expires_after_completion() {
    let dir = TempDir::new("ios-ask");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    assert!(rt.allows_auto_text_summary());
    assert!(rt.snapshot(1_800_000_000)["provider"]["textSummaryConsent"].is_null());
    rt.platform.kind = crate::host::platform::HostPlatformKind::Ios;
    rt.commit(|w| {
        w.insert_record(
            "a".into(),
            "first".into(),
            RecordOrigin::ImportedAudio,
            0,
            1_800_000_000,
            1000,
        )?;
        w.append_transcript("a", "line", 0, 800, "fixture")?;
        Ok(())
    })
    .unwrap();
    ios_command(
        &mut rt,
        json!({"type":"set_text_summary_consent","consent":"allowed","remember":false,"recordId":"a"}),
    );
    assert!(rt.processing.pending.is_empty());
    assert!(rt.processing.is_auto_summarize_queued("a"));
    configure_voice_test(&mut rt);
    rt.drive_analysis_queue();
    assert_eq!(rt.processing.pending.len(), 1);
    ios_command(
        &mut rt,
        json!({"type":"set_text_summary_consent","consent":"allowed","remember":false,"recordId":"a"}),
    );
    assert_eq!(rt.processing.pending.len(), 1);
    reply_note(&mut rt, Err("service unavailable"));
    assert!(!rt.allows_text_summary_for_record("a"));
    assert!(!rt.processing.is_auto_summarize_queued("a"));
    assert_eq!(
        rt.snapshot(1_800_000_010)["provider"]["textSummaryConsent"],
        "ask"
    );
}
