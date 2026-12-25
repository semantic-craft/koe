//! Read-only diagnostics bundle export and deterministic replay for [`crate::KoeRuntime`].

use crate::{
    credentials::IsolatedCredentials,
    device::{BleCommand, BleReplay, DeviceHub},
    observability::{
        env::RuntimeEnv,
        flight_recorder::{
            redact_json_value, redact_secret_patterns, BleGenerationPolicy, DiagnosticsBundle,
            ReplayReport, ReplaySnapshotSummary, RuntimeInput, BEAN_CHECKPOINT_BUDGET_BYTES,
            DIAGNOSTICS_BUNDLE_VERSION, INVALID_DISPATCH_SENTINEL, MAX_BLE_CLOCK_SEGMENTS,
            MAX_BLE_RUN_SLICES, MAX_FLIGHT_RECORDER_ENTRIES, MAX_NOTIFICATION_FRAMES,
            MAX_REPLAY_BLE_FRAMES, MAX_REPLAY_BLE_HANDSHAKES, MAX_REPLAY_BLE_HEX_BYTES,
            MAX_REPLAY_BLE_OTHER_FRAMES, MAX_REPLAY_BLE_SLICES, MAX_REPLAY_PCM_SAMPLES,
            MAX_REPLAY_TOTAL_METADATA_BYTES, MAX_TZ_OFFSET_SECS, OVERSIZED_ENTRY_SENTINEL,
        },
    },
    KoeRuntime, MicrophonePcmChunk,
};
use koe_engine::{frame::RX_MAGIC, transport::SLICE_RECORD_BYTES};
use serde_json::{json, Value};
use std::path::Path;

fn validate_audio_run(
    start: u32,
    count: u64,
    slices_per_frame: &[u16],
    timeline: &[(u64, u64, u64)],
) -> Result<u64, String> {
    if !(1..=MAX_BLE_RUN_SLICES).contains(&count)
        || u64::from(start) + count - 1 > u64::from(u32::MAX)
    {
        return Err(format!("无效的 BLE 音频片段计数或序号：{count}"));
    }
    let frame_slice_limit = (usize::from(u16::MAX) - 10) / SLICE_RECORD_BYTES;
    if slices_per_frame.is_empty()
        || slices_per_frame.len() as u64 > count
        || slices_per_frame
            .iter()
            .any(|&slices| !(1..=frame_slice_limit).contains(&usize::from(slices)))
    {
        return Err("无效的 BLE 音频帧布局".into());
    }
    let notification_size = slices_per_frame
        .iter()
        .map(|&slices| u64::from(slices))
        .sum::<u64>();
    if !count.is_multiple_of(notification_size) {
        return Err("BLE 音频帧布局与片段计数不一致".into());
    }
    let notifications = count / notification_size;
    if timeline.len() > MAX_BLE_CLOCK_SEGMENTS || timeline.first().is_none_or(|point| point.0 != 0)
    {
        return Err("无效的 BLE 音频时间轴".into());
    }
    for (index, &(start, now, step)) in timeline.iter().enumerate() {
        let end = timeline
            .get(index + 1)
            .map_or(notifications, |point| point.0);
        if end <= start
            || end > notifications
            || step
                .checked_mul(end - start - 1)
                .and_then(|span| now.checked_add(span))
                .is_none()
        {
            return Err("无效的 BLE 音频时间轴".into());
        }
    }
    Ok(notifications)
}

fn hex_to_bytes(hex: &str) -> Result<Vec<u8>, String> {
    if !hex.len().is_multiple_of(2) {
        return Err("无效的 BLE 十六进制长度".into());
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    for pair in raw.as_chunks::<2>().0 {
        let hi = decode_hex_nibble(pair[0]).ok_or("无效的 BLE 十六进制字符")?;
        let lo = decode_hex_nibble(pair[1]).ok_or("无效的 BLE 十六进制字符")?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

const fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

impl KoeRuntime {
    fn replay_audio_run(
        &mut self,
        ble: &mut BleReplay,
        packet: [u8; 3],
        start_sequence: u32,
        count: u64,
        slices_per_frame: &[u16],
        timeline: &[(u64, u64, u64)],
    ) -> Result<(), String> {
        let mut notification = Vec::new();
        let mut payload = Vec::new();
        let mut times = timeline.iter().peekable();
        let mut clock = (0, 0, 0);
        let mut sequence = u64::from(start_sequence);
        let mut offset = 0;
        while sequence < u64::from(start_sequence) + count {
            if let Some(next) = times.next_if(|point| point.0 == offset) {
                clock = *next;
            }
            let (start, now, step) = clock;
            sequence = self.device.build_ble_audio_run_notification(
                ble,
                packet,
                sequence,
                slices_per_frame,
                &mut notification,
                &mut payload,
            )?;
            self.ingest_ble_chunk(&notification, now + (offset - start) * step);
            self.device.sync_ble_replay_outbound(ble);
            offset += 1;
        }
        Ok(())
    }

    /// Advances timers and returns the diagnostic projection shared by CLI and local bridge.
    pub fn doctor_snapshot(&mut self, now: u64) -> Value {
        self.poll_timers(0, now);
        self.doctor_snapshot_readonly()
    }

    pub(crate) fn device_json(&self) -> Value {
        let (live_record_id, live_duration_ms) = self.live_bean_capture_progress();
        serde_json::to_value(
            self.device
                .snapshot_dtos(&self.root, &self.store, live_record_id, live_duration_ms)
                .0,
        )
        .unwrap_or(Value::Null)
    }

    pub(crate) fn device_status_mcp_json(&self, now: u64) -> Value {
        let mut device = self.device_json();
        if let Some(obj) = device.as_object_mut() {
            obj.insert(
                "secondaryHardware".into(),
                self.device.secondary_hardware_mcp_json(),
            );
            obj.insert(
                "inboxSyncStatus".into(),
                serde_json::to_value(self.inbox_sync_dto(now)).unwrap_or(Value::Null),
            );
        }
        device
    }

    pub(crate) fn record_has_highlights(&self, id: &str) -> bool {
        self.store
            .record_header(id)
            .is_some_and(koe_client_services::product_store::RecordHeader::has_highlights)
    }

    // Keep old physical links local. Only a visible entry represents the entire note.
    pub(crate) fn entry_has_highlights(&self, id: &str) -> bool {
        if self.store.voice_note_entry_id(id) != Some(id) {
            return self.record_has_highlights(id);
        }
        self.store.voice_note_for_record(id).is_some_and(|note| {
            !note.marks_ms.is_empty()
                || note.members.iter().any(|member| {
                    self.store
                        .record_header(&member.record_id)
                        .is_some_and(|header| header.is_live() && header.has_highlights())
                })
        })
    }

    /// Builds the expanded read-only doctor projection without advancing timers or mutating state.
    #[must_use]
    pub fn doctor_snapshot_readonly(&self) -> Value {
        let device = self.device_json();
        let error = self.error_str().map(redact_secret_patterns);
        let section = serde_json::to_value(self.selection.location.page)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "today".to_owned());
        let quit_blockers = self.quit_blocker_codes();
        let proc_view = self.processing.view(&self.store);
        let cap = self.capture.view();
        let runtime_state = json!({
            "generation": self.generation,
            "section": section,
            "activeCaptureTag": cap.active_tag,
            "devicePhase": device["phase"],
            "transferPhase": device["transferPhase"],
            "deviceBusy": self.is_device_busy(),
            "quitting": self.is_quitting(),
            "quitBlockers": quit_blockers,
            "requiresReopen": self.store.requires_reopen(),
            "pendingWorkCount": proc_view.pending_count,
            "completedQueueDepth": proc_view.completed_count,
            "speechSessionCount": self.speech.view().session_count,
            "captureLaneCount": cap.mic_lane_count,
            "flightRecorderEntries": self.flight_recorder.len(),
            "flightRecorderDropped": self.flight_recorder.dropped_count(),
        });
        json!({
            "workspaceReadable": true,
            "version": proc_view.app_version,
            "build": proc_view.app_build,
            "generation": self.generation,
            "appUpdate": self.app_update_dto(),
            "device": device,
            "provider": self.provider_json(),
            "error": error,
            "runtimeState": runtime_state,
        })
    }

    /// Exports a side-effect-free, redacted diagnostics bundle suitable for deterministic replay.
    #[must_use]
    pub fn export_diagnostics_bundle(&self, now: u64) -> DiagnosticsBundle {
        let eff_now = self.env.effective_now(now, self.last_now_sec);
        let doctor = redact_json_value(&self.doctor_snapshot_readonly());
        DiagnosticsBundle {
            bundle_version: DIAGNOSTICS_BUNDLE_VERSION,
            ble_generation_policy: BleGenerationPolicy::ThrottledV1,
            app_version: self.processing.view(&self.store).app_version,
            exported_at_epoch_sec: eff_now,
            env: self.env.metadata(),
            doctor,
            flight_recorder: self.flight_recorder.snapshot_redacted(),
        }
    }

    /// Exports a side-effect-free, redacted diagnostics bundle serialized as UTF-8 JSON.
    #[must_use]
    pub fn export_diagnostics_json(&self, now: u64) -> String {
        let bundle = self.export_diagnostics_bundle(now);
        serde_json::to_string(&bundle).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Deterministically replays a redacted [`DiagnosticsBundle`] into a clean workspace directory.
    pub fn replay_bundle(
        workspace_dir: &Path,
        bundle: &DiagnosticsBundle,
    ) -> Result<ReplayReport, String> {
        if bundle.bundle_version != DIAGNOSTICS_BUNDLE_VERSION {
            return Err(format!(
                "不支持的诊断包版本：{}（当前仅支持版本 {}）",
                bundle.bundle_version, DIAGNOSTICS_BUNDLE_VERSION
            ));
        }
        if bundle.flight_recorder.entries.len() > MAX_FLIGHT_RECORDER_ENTRIES {
            return Err(format!(
                "诊断包事件数 {} 超过上限 {}",
                bundle.flight_recorder.entries.len(),
                MAX_FLIGHT_RECORDER_ENTRIES
            ));
        }
        if let Some(offset) = bundle.env.tz_offset_secs {
            if !(-MAX_TZ_OFFSET_SECS..=MAX_TZ_OFFSET_SECS).contains(&offset)
                || chrono::FixedOffset::east_opt(offset).is_none()
            {
                return Err(format!("无效的时区偏移量：{offset}"));
            }
        }
        let mut ble_slices = 0u64;
        let mut ble_frames = 0u64;
        let mut other_ble_frames = 0u64;
        let mut handshakes = 0u64;
        let mut metadata_bytes = 0usize;
        let mut legacy_hex_bytes = 0usize;
        let mut legacy_tail = Vec::new();
        for entry in &bundle.flight_recorder.entries {
            match &entry.input {
                RuntimeInput::IngestMicrophonePcm { sample_count, .. }
                    if *sample_count > MAX_REPLAY_PCM_SAMPLES =>
                {
                    return Err(format!(
                        "音频片段采样数 {sample_count} 超过回放上限 {MAX_REPLAY_PCM_SAMPLES}"
                    ));
                }
                RuntimeInput::IngestBleChunk { bytes_hex, .. } => {
                    if bytes_hex.len() > MAX_REPLAY_BLE_HEX_BYTES {
                        return Err(format!(
                            "BLE 十六进制长度 {} 超过回放上限 {MAX_REPLAY_BLE_HEX_BYTES}",
                            bytes_hex.len(),
                        ));
                    }
                    legacy_hex_bytes = legacy_hex_bytes.saturating_add(bytes_hex.len());
                    if legacy_hex_bytes > 2 * MAX_REPLAY_BLE_HEX_BYTES {
                        return Err("诊断包的旧版 BLE 数据超过回放上限".into());
                    }
                    // Count candidate headers even across MTU boundaries and resyncs.
                    legacy_tail.extend(hex_to_bytes(bytes_hex)?);
                    for header in legacy_tail
                        .windows(7)
                        .filter(|header| header.starts_with(&RX_MAGIC))
                    {
                        ble_frames += 1;
                        other_ble_frames += u64::from(!matches!(
                            (header[5], header[6]),
                            (0x1A | 0x1B, 0x08 | 0x12)
                        ));
                        handshakes += u64::from(header[5..7] == [0x2E, 0x01]);
                    }
                    legacy_tail.drain(..legacy_tail.len().saturating_sub(6));
                }
                RuntimeInput::IngestScrubbedBle {
                    frames,
                    all_day_checkpoints,
                    ..
                } => {
                    if frames.len() as u64 > MAX_NOTIFICATION_FRAMES {
                        return Err("单条 BLE 通知的帧数超过回放上限".into());
                    }
                    let mut notification_frames = 0u64;
                    let mut audio_frames = 0;
                    for frame in frames {
                        let (count, audio, frame_slices, frame_meta, frame_handshake) =
                            frame.validate_for_replay()?;
                        ble_slices += frame_slices;
                        metadata_bytes += frame_meta;
                        if metadata_bytes > MAX_REPLAY_TOTAL_METADATA_BYTES {
                            return Err("诊断包的 BLE 元数据总量超过回放上限".into());
                        }
                        handshakes += frame_handshake;
                        notification_frames += count;
                        if notification_frames > MAX_NOTIFICATION_FRAMES {
                            return Err("单条 BLE 通知的帧数超过回放上限".into());
                        }
                        if audio {
                            audio_frames += 1;
                        } else {
                            other_ble_frames += count;
                        }
                    }
                    if !all_day_checkpoints.is_empty()
                        && (bundle.ble_generation_policy != BleGenerationPolicy::ThrottledV1
                            || all_day_checkpoints.len() > audio_frames
                            || all_day_checkpoints.iter().any(|cut| !cut.is_valid()))
                    {
                        return Err("无效的全天听记录音豆封段边界".into());
                    }
                    metadata_bytes += BEAN_CHECKPOINT_BUDGET_BYTES * all_day_checkpoints.len();
                    if metadata_bytes > MAX_REPLAY_TOTAL_METADATA_BYTES {
                        return Err("诊断包的 BLE 元数据总量超过回放上限".into());
                    }
                    ble_frames += notification_frames;
                }
                RuntimeInput::BleAudioRun {
                    packet,
                    start_sequence,
                    count,
                    slices_per_frame,
                    timeline,
                } => {
                    if !matches!(packet, [_, 0x1A | 0x1B, 0x08 | 0x12]) {
                        return Err("无效的 BLE 音频命令".into());
                    }
                    let notifications =
                        validate_audio_run(*start_sequence, *count, slices_per_frame, timeline)?;
                    ble_slices += *count;
                    ble_frames += notifications * slices_per_frame.len() as u64;
                }
                _ => {}
            }
            if ble_slices > MAX_REPLAY_BLE_SLICES {
                return Err("诊断包的 BLE 音频片段总数超过回放上限".into());
            }
            if ble_frames > MAX_REPLAY_BLE_FRAMES || other_ble_frames > MAX_REPLAY_BLE_OTHER_FRAMES
            {
                return Err("诊断包的 BLE 帧数超过回放上限".into());
            }
            if handshakes > MAX_REPLAY_BLE_HANDSHAKES {
                return Err("诊断包的 BLE 握手帧数超过回放上限".into());
            }
        }

        let env = RuntimeEnv::for_replay(&bundle.env);
        let credentials = Box::new(IsolatedCredentials::deterministic(bundle.env.replay_seed()));
        let mut runtime = Self::open_with_env(workspace_dir, credentials, env)?;
        let throttled = bundle.ble_generation_policy == BleGenerationPolicy::ThrottledV1;
        let _ = runtime.device.apply_ble_command(
            BleCommand::SetProgressThrottling(throttled),
            &runtime.env,
        );
        if throttled {
            runtime.flight_recorder.enable_bean_checkpoint_replay();
        }
        let mut ble = DeviceHub::new_ble_replay()?;

        for entry in &bundle.flight_recorder.entries {
            match &entry.input {
                RuntimeInput::DispatchJson { command, now } => {
                    let kind = command.get("type").and_then(Value::as_str);
                    if kind == Some(OVERSIZED_ENTRY_SENTINEL) {
                        continue;
                    }
                    let payload = if kind == Some(INVALID_DISPATCH_SENTINEL) {
                        "{invalid".to_owned()
                    } else {
                        command.to_string()
                    };
                    let _ = runtime.dispatch_json(&payload, *now);
                }
                RuntimeInput::IngestBleChunk { bytes_hex, now } => {
                    let bytes = hex_to_bytes(bytes_hex)?;
                    runtime.ingest_ble_chunk(&bytes, *now);
                }
                RuntimeInput::IngestScrubbedBle {
                    frames,
                    discarded_bytes,
                    all_day_checkpoints,
                    now,
                } => {
                    let active_bean_file = |runtime: &Self| {
                        runtime
                            .capture
                            .view()
                            .all_day_is_bean
                            .then(|| runtime.device.view().ble_realtime_file_id)
                            .flatten()
                    };
                    let notification = runtime.device.build_ble_replay_notification(
                        &mut ble,
                        frames,
                        *now,
                    )?;
                    let file_before = active_bean_file(&runtime);
                    runtime
                        .flight_recorder
                        .begin_scrubbed_ble_replay(*discarded_bytes, all_day_checkpoints);
                    runtime.ingest_ble_chunk(&notification, *now);
                    let file_after = active_bean_file(&runtime);
                    runtime.flight_recorder.finish_scrubbed_ble_replay(
                        bundle.flight_recorder.dropped_count,
                        file_before,
                        file_after,
                    )?;
                }
                RuntimeInput::BleAudioRun {
                    packet,
                    start_sequence,
                    count,
                    slices_per_frame,
                    timeline,
                } => {
                    runtime.replay_audio_run(
                        &mut ble,
                        *packet,
                        *start_sequence,
                        *count,
                        slices_per_frame,
                        timeline,
                    )?;
                }
                RuntimeInput::IngestMicrophonePcm {
                    record_id,
                    session_id,
                    lane,
                    sequence,
                    sample_count,
                    timing,
                    now,
                } => {
                    let synthesized: Vec<i16> = (0..*sample_count)
                        .map(|idx| ((idx % 64) as i16).wrapping_mul(16))
                        .collect();
                    let _ = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
                        record_id,
                        session_id,
                        lane,
                        sequence: *sequence,
                        samples: &synthesized,
                        timing: *timing,
                        last_projected_now_sec: 0,
                        now: *now,
                    });
                }
                RuntimeInput::ReportPlaybackProgress {
                    record_id,
                    request_id,
                    position_ms,
                    is_playing,
                    last_projected_now_sec,
                    now,
                } => {
                    let _ = runtime.report_playback_progress(
                        record_id,
                        *request_id,
                        *position_ms,
                        *is_playing,
                        *last_projected_now_sec,
                        *now,
                    );
                }
                RuntimeInput::PollTimers { elapsed_ms, now } => {
                    runtime.poll_timers(*elapsed_ms, *now);
                }
            }
            runtime.device.sync_ble_replay_outbound(&mut ble);
            let _ = runtime.drain_local_asr_effects();
        }

        let dropped_count = bundle.flight_recorder.dropped_count;
        let truncated = dropped_count > 0;
        let non_deterministic_ble_crypto = bundle.env.rng_seed.is_none()
            && bundle
                .flight_recorder
                .entries
                .iter()
                .any(|entry| matches!(entry.input, RuntimeInput::IngestBleChunk { .. }));
        let mut warnings = Vec::new();
        if truncated {
            warnings.push(format!(
                "flight_recorder_truncated: {dropped_count} entries were evicted or truncated before export"
            ));
        }
        if non_deterministic_ble_crypto {
            warnings.push(
                "non_deterministic_ble_crypto: bundle captured under system entropy without rngSeed"
                    .to_owned(),
            );
        }

        let doctor = redact_json_value(&runtime.doctor_snapshot_readonly());
        let snapshot_summary = runtime.replay_snapshot_summary(bundle.exported_at_epoch_sec);
        Ok(ReplayReport {
            entries_replayed: bundle.flight_recorder.entries.len(),
            final_generation: runtime.generation(),
            truncated,
            dropped_count,
            non_deterministic_ble_crypto,
            warnings,
            doctor,
            snapshot_summary,
        })
    }

    fn replay_snapshot_summary(&self, now: u64) -> ReplaySnapshotSummary {
        let snap = self.snapshot(now);
        ReplaySnapshotSummary {
            generation: self.generation,
            revision: self.store.state().revision,
            section: snap["section"].as_str().unwrap_or("today").to_owned(),
            record_count: snap["records"].as_array().map_or(0, Vec::len),
            trash_count: snap["trashRecords"].as_array().map_or(0, Vec::len),
            device_phase: snap["device"]["phase"]
                .as_str()
                .unwrap_or("disconnected")
                .to_owned(),
            device_connected: snap["device"]["connected"].as_bool().unwrap_or(false),
            device_busy: snap["device"]["busy"].as_bool().unwrap_or(false),
            device_stopping: snap["device"]["stopping"].as_bool().unwrap_or(false),
            transfer_phase: snap["device"]["transferPhase"]
                .as_str()
                .unwrap_or("idle")
                .to_owned(),
            quit_phase: snap["lifecycle"]["quitPhase"]
                .as_str()
                .unwrap_or("running")
                .to_owned(),
            error: self.error_str().map(redact_secret_patterns),
        }
    }
}
