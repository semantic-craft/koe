use crate::capture::{
    BeanCaptureAction, MicChunkStep, MicDelivery, MicSavePrep, UnsavedBeanAction,
};
use crate::command::{
    search_scope, source_ref, AdapterEvent, CaptureAction, CaptureOrigin, CaptureTiming,
    DispatchMessage, DjiActionKind, DjiVolumeBatch, DjiVolumeDescriptor, HostIntent, Location,
    Page,
};
use crate::device::{
    AudioInventoryUpdate, BeanControlOwner, BleCommand, DjiConfigPatch, DjiImportContext,
    DjiTxRecordingIntent, DjiUsbAdapterEvent, DjiUsbIngestOutcome, DjiUsbInput,
};
use crate::inbox_bridge::{
    InboxPollMode, InboxStepOutcome, RetentionGuardUpdate,
};
use crate::observability::lifecycle;
use crate::KoeRuntime;
use koe_client_services::recording_assets;
use koe_engine::product::*;
use std::collections::BTreeSet;
use std::path::Path;

struct DjiActionParams {
    action: DjiActionKind,
    slot: Option<usize>,
    active: Option<bool>,
    volume_id: Option<String>,
    expected_count: Option<usize>,
    confirm_token: Option<String>,
}

impl KoeRuntime {
    pub(crate) fn dispatch_message(&mut self, message: DispatchMessage, now: u64) -> Result<(), String> {
        let _ = self.enter_runtime_step(now);
        let allowed_while_quitting = match &message {
            DispatchMessage::Intent(intent) => intent.allowed_while_quitting(),
            DispatchMessage::Adapter(event) => event.allowed_while_quitting(),
        };
        if self.is_quitting() && !allowed_while_quitting {
            return Err("正在退出，请先取消退出再开始新操作".into());
        }
        let previous_request = self.selection.playback.request_id;
        match message {
            DispatchMessage::Intent(intent) => self.dispatch_intent(intent, now)?,
            DispatchMessage::Adapter(event) => self.dispatch_adapter_event(event, now)?,
        }
        if self.selection.playback.request_id != previous_request {
            self.listening.flush();
        }
        self.capture
            .reconcile_session(&self.root, &self.store, &self.device, &self.speech);
        let _ = self.reconcile_mobile_outbox_if_needed(now);
        Ok(())
    }

    fn dispatch_adapter_event(&mut self, event: AdapterEvent, now: u64) -> Result<(), String> {
        match event {
            AdapterEvent::DjiUsbConnected { product_id } => {
                self.device
                    .handle_dji_usb_event(DjiUsbAdapterEvent::Connected { product_id });
            }
            AdapterEvent::DjiUsbDisconnected => {
                self.device
                    .handle_dji_usb_event(DjiUsbAdapterEvent::Disconnected);
            }
            AdapterEvent::DjiUsbPacket { .. } => return Err("DJI 数据必须通过 JSON 边界".into()),
            AdapterEvent::DjiOutboundAck { up_to_seq } => {
                self.device
                    .handle_dji_usb_event(DjiUsbAdapterEvent::OutboundAck { up_to_seq });
            }
            AdapterEvent::DjiVolumesChanged { volumes, batch } => self.dji_volumes_changed(volumes, batch, now)?,
            AdapterEvent::SyncAudioInputs { inputs } => self.capture.sync_audio_inputs(inputs)?,
            AdapterEvent::SyncAppMetadata {
                version,
                build,
                update_endpoint,
                platform,
                host_display_name,
                supports_system_audio,
                supports_self_update,
                native_speech_label,
            } => self.sync_app_metadata(
                &version,
                &build,
                update_endpoint.as_deref(),
                crate::host::platform::PlatformMetadataPatch {
                    platform: platform.as_deref(),
                    host_display_name: host_display_name.as_deref(),
                    supports_system_audio,
                    supports_self_update,
                    native_speech_label: native_speech_label.as_deref(),
                },
            )?,
            AdapterEvent::MicrophonePrepared {
                record_id,
                session_id,
                epoch,
                clock_ns,
            } => self
                .capture
                .microphone_prepared(&record_id, &session_id, epoch, clock_ns)?,
            AdapterEvent::ResumeMicrophone { clock_ns } => {
                self.capture.resume_microphone(clock_ns)?
            }
            AdapterEvent::MicrophoneStarted {
                record_id,
                session_id,
                lane,
                sample_rate,
            } => self
                .capture
                .microphone_started(&self.root, &record_id, &session_id, &lane, sample_rate)?,
            AdapterEvent::MicrophonePaused {
                record_id,
                session_id,
                lane,
                sequence,
                epoch,
            } => self
                .capture
                .microphone_paused(&record_id, &session_id, &lane, sequence, epoch)?,
            AdapterEvent::MicrophoneStopped {
                record_id,
                session_id,
                lane,
                sequence,
                epoch,
            } => self.microphone_stopped(&record_id, &session_id, &lane, sequence, epoch)?,
            AdapterEvent::MicrophoneFailed {
                record_id,
                session_id,
                lane,
                message,
                epoch,
            } => self
                .capture
                .microphone_failed(&record_id, &session_id, &lane, message, epoch),
            AdapterEvent::LocalAsrReadiness { state, message } => {
                self.local_asr_readiness(state, message)?;
                if state == crate::command::Readiness::Ready && self.is_ios() {
                    self.drive_analysis_queue();
                }
            }
            AdapterEvent::LocalAsrResult {
                operation_id,
                text,
                start_ms,
                end_ms,
                is_final,
            } => self.local_asr_result(operation_id, text, start_ms, end_ms, is_final)?,
            AdapterEvent::LocalAsrFinished { operation_id } => self.local_asr_finished(operation_id),
            AdapterEvent::LocalAsrFailed {
                operation_id,
                message,
            } => self.local_asr_failed(operation_id, message),
            AdapterEvent::DeviceEvent {
                event,
                connection_id,
                device_name,
            } => {
                self.device.apply_ble_command(
                    BleCommand::AdapterEvent {
                        event: &event,
                        connection_id: &connection_id,
                        device_name: device_name.as_deref(),
                    },
                    &self.env,
                )?;
                self.save_captures(now)?;
            }
            AdapterEvent::DeviceDisconnect => {
                self.disconnect_device_session(now)?;
            }
            AdapterEvent::RequestQuit => self.request_quit(),
            AdapterEvent::CancelQuit => {
                self.quit = lifecycle::QuitState::Running;
                let quitting = self.is_quitting();
                self.device
                    .apply_ble_command(BleCommand::ResetFailedIfIdle { quitting }, &self.env)?;
            }
        }
        Ok(())
    }

    fn dispatch_intent(&mut self, intent: HostIntent, now: u64) -> Result<(), String> {
        match intent {
            HostIntent::ConfigureDji {
                auto_stereo_on_dual_tx,
                auto_import,
                tx_quick_note_sync,
                primary_tx_slot,
                tx_slot,
                tx_float32,
                mic_led_off,
                noise_cancellation,
                tx_auto_record_mode,
                tx_low_battery_auto_record,
                rx_channel_mode,
                rx_safety_track,
            } => {
                let locked = !self.capture.view().is_idle || self.is_bean_meeting_recording();
                self.device.apply_dji_config(
                    &self.root,
                    DjiConfigPatch {
                        auto_stereo_on_dual_tx,
                        auto_import,
                        tx_quick_note_sync,
                        primary_tx_slot,
                        tx_slot,
                        tx_float32,
                        mic_led_off,
                        noise_cancellation,
                        tx_auto_record_mode,
                        tx_low_battery_auto_record,
                        rx_channel_mode,
                        rx_safety_track,
                    },
                    locked,
                )?;
            }
            HostIntent::DjiAction {
                action,
                slot,
                active,
                volume_id,
                expected_count,
                confirm_token,
            } => self.dispatch_dji_action(
                DjiActionParams {
                    action,
                    slot,
                    active,
                    volume_id,
                    expected_count,
                    confirm_token,
                },
                now,
            )?,
            HostIntent::StartSystemAudioMeeting => {
                let quitting = self.is_quitting();
                self.capture.start_system_audio_meeting(
                    crate::capture::CaptureFlowDeps {
                        device: &mut self.device,
                        store: &self.store,
                        selection: &mut self.selection,
                        platform: &self.platform,
                        env: &self.env,
                        quitting,
                        now,
                    },
                )?;
            }
            HostIntent::MarkActiveCapture => self.mark_active_capture()?,
            HostIntent::PromoteRecordToMeeting { record_id } => {
                self.promote_record_to_meeting(&record_id)?
            }
            HostIntent::StartCaptureMode { mode, stay_on_page } => {
                let quitting = self.is_quitting();
                self.capture.start_capture_mode(
                    mode,
                    stay_on_page,
                    crate::capture::CaptureFlowDeps {
                        device: &mut self.device,
                        store: &self.store,
                        selection: &mut self.selection,
                        platform: &self.platform,
                        env: &self.env,
                        quitting,
                        now,
                    },
                )?;
            }
            HostIntent::CaptureAction { action, clock_ns } => {
                self.capture_action(action, clock_ns)?
            }
            HostIntent::StartMicrophone {
                input_id,
                include_system,
                clock_ns,
            } => self.start_microphone(input_id, include_system, clock_ns, now)?,
            HostIntent::SelectCaptureSource { source } => {
                let bean_recording = self.is_bean_meeting_recording();
                self.capture.select_capture_source(&source, bean_recording)?;
            }
            HostIntent::SetCaptureSystemAudio { enabled } => {
                let bean_recording = self.is_bean_meeting_recording();
                self.capture.set_capture_system_audio(
                    enabled,
                    self.platform.supports_system_audio,
                    bean_recording,
                )?;
            }
            HostIntent::PauseMicrophone => self.capture.pause_microphone()?,
            HostIntent::StopMicrophone => self.stop_microphone(false)?,
            HostIntent::CancelMicrophone => self.stop_microphone(true)?,
            HostIntent::RetryMicrophoneSave => self.save_microphone()?,
            HostIntent::Navigate { section } => self.go(Location {
                page: section,
                ..self.selection.location.clone()
            }),
            HostIntent::Back => {
                self.selection.pop_back();
                if let Some(id) = self.selection.location.record.clone() {
                    let _ = self.ensure_opus_preview(&id);
                }
            }
            HostIntent::SelectRecord { record_id } => self.open_record(&record_id, None)?,
            HostIntent::OpenPending { record_id } => self.open_pending(&record_id)?,
            HostIntent::NextPending { record_id } => self.next_pending(&record_id)?,
            HostIntent::ResumeListening { record_id } => self.resume_listening(&record_id)?,
            HostIntent::OpenSource {
                record_id,
                segment_id,
            } => self.open_source(source_ref(&record_id, &segment_id)?, None, None, None)?,
            HostIntent::OpenVoiceSource {
                record_id,
                segment_id,
                input_version,
                mark_ms,
                detail_id,
            } => self.open_source(
                source_ref(&record_id, &segment_id)?,
                Some(input_version),
                mark_ms,
                detail_id,
            )?,
            HostIntent::CreateNote {
                title,
                text,
                stay_on_page,
            } => {
                let id = self.create_quick_note(title, &text, true, now)?;
                if !stay_on_page {
                    self.open_record(&id, None)?;
                }
            }
            HostIntent::ImportFile { path } => {
                if self.env.is_replay_mode() {
                    return Ok(());
                }
                let imported = recording_assets::import_selected_recording(
                    &self.root,
                    Path::new(&path),
                    now,
                    self.store.state().revision,
                )?;
                if imported.has_audio {
                    self.refresh_audio_storage_summary();
                }
                let id = imported.id.clone();
                if let Some(existing) = self.store.record_header(&id) {
                    if existing.is_trashed() {
                        self.commit_record(&id, |w| w.restore_record(&id))?;
                        self.clear_undo_trash_for(&id);
                    }
                } else {
                    self.commit_record(&id, |workspace| {
                        let origin = if imported.has_audio {
                            RecordOrigin::ImportedAudio
                        } else {
                            RecordOrigin::ImportedText
                        };
                        workspace.insert_record(
                            id.clone(),
                            imported.title,
                            origin,
                            0,
                            imported.created_at,
                            imported.duration_ms,
                        )?;
                        for paragraph in imported.paragraphs {
                            workspace.append_transcript(&id, &paragraph, 0, 0, "import")?;
                        }
                        if let Some(minutes) = imported.minutes {
                            let key = workspace.begin_analysis(&id, AnalysisStage::Summarizing)?;
                            workspace.complete_summary(&key, minutes)?;
                        }
                        Ok(())
                    })?;
                }
                self.open_record(&id, None)?;
                self.notice = Some("导入完成".into());
            }
            HostIntent::RenameRecord { record_id, title } => {
                self.commit_record(&record_id, |w| w.rename_record(&record_id, &title))?
            }
            HostIntent::SetRecordProject { record_id, project } => {
                self.set_record_project(&record_id, project.as_deref())?
            }
            HostIntent::SelectQuickNoteRecord { record_id } => {
                self.select_quick_note_record(record_id)?
            }
            HostIntent::SelectAllDayDate { date } => self.select_all_day_date(&date)?,
            HostIntent::GenerateDailyRollup { date } => self.start_daily_rollup(&date, now)?,
            HostIntent::SelectLiveMinutesRecord { record_id } => {
                self.select_live_minutes_record(record_id)?
            }
            HostIntent::SetRecordWindow { window_days } => {
                self.selection.set_record_window(window_days)?
            }
            HostIntent::SearchRecords { query, limit } => {
                self.selection.set_record_search(&query, limit);
            }
            HostIntent::SetRecordArchived {
                record_id,
                archived,
            } => self.handle_set_record_archived(&record_id, archived)?,
            HostIntent::BatchSetRecordArchived {
                record_ids,
                archived,
            } => self.handle_batch_set_record_archived(&record_ids, archived)?,
            HostIntent::BatchSetRecordProject {
                record_ids,
                project,
            } => self.batch_set_record_project(&record_ids, project.as_deref())?,
            HostIntent::TrashRecord { record_id } => self.handle_trash_record(&record_id, now)?,
            HostIntent::BatchTrashRecords { record_ids } => {
                self.handle_batch_trash_records(&record_ids, now)?
            }
            HostIntent::RestoreRecord { record_id } => self.handle_restore_record(&record_id)?,
            HostIntent::BatchRestoreRecords { record_ids } => {
                self.handle_batch_restore_records(&record_ids)?
            }
            HostIntent::PurgeRecord { record_id } => self.handle_purge_record(&record_id)?,
            HostIntent::EmptyTrash => self.handle_empty_trash()?,
            HostIntent::DismissUndoTrash => self.handle_dismiss_undo_trash(),
            HostIntent::ExportWorkspaceMarkdown {
                record_id,
                date,
                path,
                include_analysis,
                include_sources,
            } => self.export_workspace_markdown(
                record_id.as_deref(),
                date.as_deref(),
                Path::new(&path),
                include_analysis,
                include_sources,
            )?,
            HostIntent::ExportRecordsMarkdown {
                record_ids,
                directory,
                include_analysis,
                include_sources,
            } => self.export_records_markdown(
                &record_ids,
                Path::new(&directory),
                include_analysis,
                include_sources,
            )?,
            HostIntent::ReviewItem { item_id, decision } => {
                let decision = match decision.as_str() {
                    "accept" => ReviewDecision::Accept,
                    "dismiss" => ReviewDecision::Dismiss,
                    "reset" => ReviewDecision::Reset,
                    _ => return Err("无效的确认操作".into()),
                };
                self.commit_item(&item_id, |w| w.review_item(&item_id, decision))?;
            }
            HostIntent::CompleteTask { item_id, completed } => {
                self.commit_item(&item_id, |w| w.complete_task(&item_id, completed))?
            }
            HostIntent::EditItem { item_id, text, due } => {
                self.commit_item(&item_id, |w| w.edit_item(&item_id, &text, due))?
            }
            HostIntent::SaveMemory {
                record_id,
                segment_id,
            } => {
                let _ = self.accept_segment_item(ItemKind::Memory, &record_id, &segment_id)?;
            }
            HostIntent::CreateTask {
                record_id,
                segment_id,
            } => {
                let _ = self.accept_segment_item(ItemKind::Task, &record_id, &segment_id)?;
            }
            HostIntent::AddHighlight {
                record_id,
                segment_id,
            } => self.highlight_segment(&record_id, &segment_id)?,
            HostIntent::EditSegmentText {
                record_id,
                segment_id,
                text,
            } => self.edit_segment_text(&record_id, &segment_id, &text)?,
            HostIntent::SetSegmentSpeaker {
                record_id,
                segment_id,
                speaker,
            } => self.set_segment_speaker(&record_id, &segment_id, speaker.as_deref())?,
            HostIntent::RenameSpeaker {
                record_id,
                from_speaker,
                to_speaker,
            } => {
                let _ = self.rename_speaker(&record_id, &from_speaker, &to_speaker)?;
            }
            HostIntent::AdoptMinuteTerm { record_id, term } => {
                let _ = self.adopt_minute_term(&record_id, &term)?;
            }
            HostIntent::Ask {
                question,
                scope,
                record_id,
            } => {
                self.start_ask(search_scope(&scope, record_id)?, &question, now)?;
                self.go(Location {
                    page: Page::Ask,
                    ..self.selection.location.clone()
                });
            }
            HostIntent::SetAskScope { scope, record_id } => {
                let scope = search_scope(&scope, record_id)?;
                match &scope {
                    SearchScope::All => self.commit_meta_and_items(|w| w.set_ask_scope(scope))?,
                    SearchScope::Record(id) => {
                        let id = id.clone();
                        self.commit_record(&id, |w| w.set_ask_scope(scope))?;
                    }
                }
            }
            HostIntent::ConfigureSpeech { engine, model_id } => {
                self.configure_speech(&engine, model_id)?
            }
            HostIntent::PrepareSpeechModel { model_id } => self.prepare_speech_model(&model_id)?,
            HostIntent::CancelSpeechModel => self.cancel_speech_model(),
            HostIntent::StartAllDay { source, input_id } => {
                let quitting = self.is_quitting();
                self.capture.start_all_day(
                    &source,
                    input_id.unwrap_or_default(),
                    crate::capture::CaptureFlowDeps {
                        device: &mut self.device,
                        store: &self.store,
                        selection: &mut self.selection,
                        platform: &self.platform,
                        env: &self.env,
                        quitting,
                        now,
                    },
                )?;
            }
            HostIntent::StopAllDay => self.capture.stop_all_day(&mut self.device, &self.env)?,
            HostIntent::RequestLocalSpeechPrepare { record_id } => {
                self.resolve_speech("apple_speech", record_id.as_deref(), false, true)?;
            }
            HostIntent::ResolveSpeechAndTranscribe {
                engine,
                record_id,
                allow_cloud_audio,
            } => {
                self.resolve_speech(&engine, record_id.as_deref(), allow_cloud_audio, false)?;
            }
            HostIntent::SetTextSummaryConsent {
                consent,
                record_id,
                remember,
            } => {
                self.set_text_summary_consent(&consent, record_id.as_deref(), remember)?;
            }
            HostIntent::Transcribe { record_id } => self.start_transcription(&record_id)?,
            HostIntent::SetMeetingAudioPolicy { policy } => {
                self.set_meeting_audio_policy(&policy)?
            }
            HostIntent::EditOrganizedText {
                record_id,
                input_version,
                revision,
                text,
            } => {
                self.edit_organized_text(&record_id, input_version, revision, text)?;
            }
            HostIntent::ReviewSummary {
                record_id,
                input_version,
                draft_id,
                accept,
                accepted_change_ids,
            } => {
                self.review_summary(
                    &record_id,
                    input_version,
                    draft_id,
                    accept,
                    &accepted_change_ids,
                )?;
            }
            HostIntent::Summarize { record_id } => {
                if !self.voice_note_members_ready(&record_id) {
                    return Err("这篇录音还有缺段或片段未处理完成".into());
                }
                self.note_incomplete_transcription_before_summary(&record_id);
                self.start_summary(&record_id)?;
            }
            HostIntent::ConfigureProvider {
                api_key,
                deepseek_api_key,
                doubao_api_key,
                clear_doubao_api_key,
                asr_provider,
                asr_model,
                llm_provider,
                model,
                enable_thinking,
                qwen_workspace_id,
                asr_endpoint,
                chat_endpoint,
                minutes_vocabulary,
            } => self.configure_provider(crate::processing::ConfigureProviderParams {
                api_key,
                deepseek_api_key,
                doubao_api_key,
                clear_doubao_api_key,
                asr_provider,
                asr_model,
                llm_provider,
                model,
                enable_thinking,
                qwen_workspace_id,
                asr_endpoint,
                chat_endpoint,
                minutes_vocabulary,
            })?,
            HostIntent::ClearProviderCredential { provider } => {
                self.clear_credential(provider.as_deref())?
            }
            HostIntent::RetryProviderCredentials { authorize } => self.retry_credentials(authorize)?,
            HostIntent::CheckAppUpdate => self.check_app_update(now)?,
            HostIntent::ClearError => {}
            HostIntent::Seek { position_ms } => self.seek_playback(position_ms)?,
            HostIntent::Playback { is_playing } => self.set_playback(is_playing)?,
            HostIntent::SelectPlaybackLane { lane } => self.select_playback_lane(lane)?,
            HostIntent::SetPlaybackRate { rate } => self.set_playback_rate(rate),
            HostIntent::DeviceOpenGuide => {
                if !self.store.state().ble_auto_connect {
                    self.commit_meta_and_items(|w| {
                        w.set_ble_auto_connect(true);
                        Ok(())
                    })?;
                }
                self.device
                    .apply_ble_command(BleCommand::OpenGuide, &self.env)?;
            }
            HostIntent::DeviceOnboardingNext => self
                .device
                .apply_ble_command(BleCommand::OnboardingNext, &self.env)?,
            HostIntent::DeviceCloseGuide => self
                .device
                .apply_ble_command(BleCommand::CloseGuide, &self.env)?,
            HostIntent::DeviceRefresh => {
                let quitting = self.is_quitting();
                self.device
                    .apply_ble_command(BleCommand::ResetFailedIfIdle { quitting }, &self.env)?;
                self.device
                    .apply_ble_command(BleCommand::Refresh { now }, &self.env)?;
            }
            HostIntent::DeviceRelease => {
                if let Some(reason) = self.release_to_phone_block_reason() {
                    return Err(reason.into());
                }
                if self.bean_control_owner() != BeanControlOwner::Released
                    || self.device.view().ble_offline_pull_suspended
                {
                    self.commit_meta_and_items(|w| {
                        w.set_ble_auto_connect(false);
                        Ok(())
                    })?;
                    self.reset_bean_preference_if_needed();
                    self.disconnect_device_session(now)?;
                    self.notice = Some("已释放录音豆蓝牙控制权".into());
                } else {
                    self.device.clear_pull_requests();
                }
            }
            HostIntent::SetBeanAutoDownload { enabled } => {
                self.device.set_auto_download(&self.root, enabled)?;
                if enabled {
                    self.maybe_start_auto_offline_pull();
                }
            }
            HostIntent::SetBleAutoConnect { enabled } => {
                if !enabled {
                    if let Some(reason) = self.release_to_phone_block_reason() {
                        return Err(reason.into());
                    }
                }
                self.commit_meta_and_items(|w| {
                    w.set_ble_auto_connect(enabled);
                    Ok(())
                })?;
                if !enabled {
                    self.reset_bean_preference_if_needed();
                    if self.device.view().ble_offline_pull_suspended {
                        self.disconnect_device_session(now)?;
                    } else {
                        self.device.clear_pull_requests();
                    }
                }
            }
            HostIntent::DeviceDownload { file_id } => self.request_bean_file(file_id, None, now)?,
            HostIntent::QueueBeanRecording {
                file_id,
                prioritize,
            } => {
                self.request_bean_file(file_id, Some(prioritize), now)?;
            }
            HostIntent::DeviceDownloadAll => {
                if !self.device.view().ble_connected {
                    return Err("请先连接录音豆".into());
                }
                let quitting = self.is_quitting();
                self.device
                    .apply_ble_command(BleCommand::ResetFailedIfIdle { quitting }, &self.env)?;
                self.ensure_device_idle()?;
                self.device
                    .apply_ble_command(BleCommand::DownloadAll, &self.env)?;
                if self.maybe_start_auto_offline_pull() {
                    self.notice = Some("已开始取回录音豆离线文件".into());
                } else {
                    self.notice = Some("没有待取回的离线录音文件".into());
                }
            }
            HostIntent::DeviceStart => {
                let quitting = self.is_quitting();
                self.capture.start_device_recording(
                    &mut self.device,
                    &self.env,
                    quitting,
                    self.store.requires_reopen(),
                    now,
                )?;
            }
            HostIntent::DeviceStop => {
                self.stop_device_recording();
            }
            HostIntent::ConfigureLibraryBackup {
                interval_days,
                keep_count,
                include_audio,
            } => {
                self.configure_library_backup(interval_days, keep_count, include_audio)?;
            }
            HostIntent::CreateLibraryBackup => self.create_library_backup(now, false)?,
            HostIntent::DeleteLibraryBackup { id } => self.delete_library_backup(&id)?,
            HostIntent::PreviewLibraryRestore { path } => self.preview_library_restore(&path)?,
            HostIntent::CancelLibraryRestore => self.cancel_library_restore()?,
            HostIntent::ConfirmLibraryRestore { token } => self.confirm_library_restore(&token)?,
            HostIntent::SetLocalAudioRetentionDays { days } => {
                self.set_local_audio_retention_days(days, now)?;
            }
            HostIntent::ConfigureInboxSync { enabled, inbox_dir } => {
                self.configure_inbox_sync(enabled, inbox_dir, now)?;
            }
            HostIntent::PollInboxSync => {
                self.poll_inbox_sync_intent(now)?;
            }
            HostIntent::AckInboxOutboxExport { file_name, error } => {
                self.ack_inbox_outbox_export(&file_name, error, now)?;
            }
        }
        Ok(())
    }

    fn request_bean_file(
        &mut self,
        file_id: u32,
        prioritize: Option<bool>,
        now: u64,
    ) -> Result<(), String> {
        let quitting = self.is_quitting();
        let eff_now = self.effective_now_sec(now);
        let store = &mut self.store;
        let processing = &mut self.processing;
        let retention = &mut self.retention;
        let root = &self.root;
        let synced = self.device.download_ble_file_with_options(
            file_id,
            prioritize,
            quitting,
            root,
            store,
            eff_now,
            |store, fid| {
                if store.state().is_bean_file_purged(fid) {
                    store
                        .transact_meta_and_items(|w| {
                            w.clear_purged_bean_file_id(fid);
                            Ok(())
                        })
                        .map_err(|e| {
                            if matches!(
                                e,
                                koe_client_services::product_store::StoreError::CommitUncertain(_)
                                    | koe_client_services::product_store::StoreError::Unavailable
                            ) {
                                processing.mark_reopen_required();
                            }
                            e.to_string()
                        })?;
                }
                retention.update_guard(
                    root,
                    RetentionGuardUpdate::ManualBeanRestore {
                        file_id: fid,
                        now_sec: eff_now,
                    },
                )?;
                Ok(())
            },
        )?;
        if let Some(id) = synced {
            self.enqueue_speech_members(self.pending_members(&id));
            self.device.finish_transcribe_file(file_id);
            if prioritize == Some(true) && self.selection.location.record.is_none() {
                self.open_record(&id, None)?;
            }
            self.drive_analysis_queue();
        }
        Ok(())
    }

    fn dispatch_dji_action(&mut self, params: DjiActionParams, now: u64) -> Result<(), String> {
        match params.action {
            DjiActionKind::SetTxInternalRecording => {
                if params.volume_id.is_some()
                    || params.expected_count.is_some()
                    || params.confirm_token.is_some()
                {
                    return Err("DJI 内录指令包含不适用参数".into());
                }
                let slot = params.slot.ok_or("缺少 DJI 发射器槽位")?;
                let active = params.active.ok_or("缺少 DJI 内录开关状态")?;
                self.device.set_dji_tx_internal_recording(slot, active, now)
            }
            DjiActionKind::ImportVolume => {
                if params.slot.is_some()
                    || params.active.is_some()
                    || params.expected_count.is_some()
                    || params.confirm_token.is_some()
                {
                    return Err("DJI 充电仓导入指令包含不适用参数".into());
                }
                let volume_id = params.volume_id.as_deref().ok_or("缺少 DJI 充电仓卷标识")?;
                self.queue_case_import(volume_id, now)
            }
            DjiActionKind::RememberVolume => {
                if params.slot.is_some()
                    || params.active.is_some()
                    || params.expected_count.is_some()
                    || params.confirm_token.is_some()
                {
                    return Err("DJI 充电仓记忆指令包含不适用参数".into());
                }
                let volume_id = params.volume_id.as_deref().ok_or("缺少 DJI 充电仓卷标识")?;
                self.device.remember_dji_volume(&self.root, volume_id)
            }
            DjiActionKind::CleanVerifiedVolume => {
                if params.slot.is_some() || params.active.is_some() {
                    return Err("DJI 充电仓清理指令包含不适用参数".into());
                }
                let volume_id = params.volume_id.as_deref().ok_or("缺少 DJI 充电仓卷标识")?;
                let confirm_token = params
                    .confirm_token
                    .as_deref()
                    .ok_or("缺少安全清理确认令牌")?;
                self.clean_verified_dji_volume(volume_id, params.expected_count, confirm_token)
            }
        }
    }

    fn apply_dji_usb_step(&mut self, now: u64, input: DjiUsbInput<'_>) -> (bool, u64) {
        self.env.note_now_sec(now);
        let entry = self.enter_runtime_step(now);
        let now = self.env.effective_now(now, 0);
        let mut outcome = match self
            .device
            .ingest_dji_usb_input(input, now, self.env.tz_offset_secs())
        {
            Ok(result) => result,
            Err(error) => {
                self.set_error(error);
                DjiUsbIngestOutcome::default()
            }
        };
        for (slot, active) in outcome.tx_recording_changes {
            outcome.changed |= self.handle_dji_tx_internal_recording_changed(slot, active, now);
        }
        let locked = !self.capture.view().is_idle || self.is_bean_meeting_recording();
        match self.device.reconcile_dji_auto_stereo(locked) {
            Ok(stereo_changed) => outcome.changed |= stereo_changed,
            Err(error) => {
                self.set_error(error);
                outcome.changed = true;
            }
        }
        let step_changed = self.finish_runtime_step(entry, outcome.changed);
        if !outcome.safe_hex.is_empty() || step_changed {
            self.flight_recorder.record(
                crate::RuntimeInput::DispatchJson {
                    command: serde_json::json!({"type":"dji_usb_packet","hex":outcome.safe_hex}),
                    now,
                },
                self.generation,
            );
        }
        (step_changed, now)
    }

    pub(crate) fn ingest_dji_usb_bytes_inner(&mut self, bytes: &[u8], now: u64) -> bool {
        self.apply_dji_usb_step(now, DjiUsbInput::Bytes(bytes)).0
    }

    pub(crate) fn dispatch_dji_packet(&mut self, hex: &str, now: u64) -> String {
        let (_, eff_now) = self.apply_dji_usb_step(now, DjiUsbInput::Hex(hex));
        self.snapshot_json(eff_now)
    }

    fn handle_dji_tx_internal_recording_changed(
        &mut self,
        slot: usize,
        active: bool,
        now: u64,
    ) -> bool {
        let cap = self.capture.view();
        let bean_recording = self.is_bean_meeting_recording();
        let active_idle = cap.is_idle;
        let can_start = !self.is_quitting()
            && !self.store.requires_reopen()
            && self.device.view().dji_audio_ready
            && cap.dji_audio_input_id.is_some()
            && active_idle
            && !bean_recording;
        let quicknote_record_id = cap.dji_quicknote_record_id.map(str::to_owned);

        match self.device.begin_dji_tx_recording_step(
            slot,
            active,
            active_idle,
            can_start,
            quicknote_record_id.as_deref(),
        ) {
            DjiTxRecordingIntent::None => false,
            DjiTxRecordingIntent::StartQuickNote => {
                let dev = self.device.view();
                if let Some(record_id) = self.capture.start_dji_quicknote(
                    slot,
                    now,
                    &dev,
                    &self.platform,
                    self.store.requires_reopen(),
                    self.env.next_nonce(),
                ) {
                    self.notice = Some(self.device.complete_dji_quicknote(slot, Some(record_id)));
                    true
                } else {
                    false
                }
            }
            DjiTxRecordingIntent::EndQuickNote => {
                if self.capture_action(CaptureAction::End, None).is_ok() {
                    self.notice = Some(self.device.complete_dji_quicknote(slot, None));
                    true
                } else {
                    false
                }
            }
        }
    }

    pub(crate) fn poll_dji(&mut self, elapsed: u64) -> bool {
        let recording = self.capture.view().mic_recording_for_dji;
        let (changed, pause) = self.device.poll_dji_tick(elapsed, recording);
        let pause_ok = pause.then(|| self.capture.pause_microphone().is_ok());
        let locked = !self.capture.view().is_idle || self.is_bean_meeting_recording();
        let outcome = self.device.finish_dji_poll(locked, pause_ok);
        if let Some(error) = outcome.error {
            self.set_error(error);
        }
        if let Some(notice) = outcome.notice {
            self.notice = Some(notice);
        }
        changed || outcome.changed
    }

    pub(crate) fn dji_volumes_changed(
        &mut self,
        volumes: Vec<DjiVolumeDescriptor>,
        batch: Option<DjiVolumeBatch>,
        now: u64,
    ) -> Result<(), String> {
        let engine = (!self.is_quitting() && !self.env.is_replay_mode())
            .then(|| self.store.state().provider.speech_engine.clone());
        self.device.handle_dji_volumes(volumes, batch, now, engine)
    }

    pub(crate) fn queue_case_import(&mut self, id: &str, now: u64) -> Result<(), String> {
        let speech_engine = self.store.state().provider.speech_engine.clone();
        self.device
            .queue_dji_case_import(id, now, speech_engine, self.env.is_replay_mode())
    }

    pub(crate) fn poll_dji_import(&mut self) -> bool {
        let cloud_asr_authorized =
            self.ensure_meeting_audio_upload().is_ok() && !self.active_asr_key().is_empty();
        let is_active_mic_record = |id: &str| self.capture.is_active_mic_record(id);
        let update = self.device.poll_dji_case_import(DjiImportContext {
            root: &self.root,
            store: &mut self.store,
            tz_offset: self.env.tz_offset_secs(),
            is_active_mic_record: &is_active_mic_record,
            cloud_asr_authorized,
        });
        if update.store_reopen_required {
            self.processing.mark_reopen_required();
        }
        if let Some(error) = update.error {
            self.set_error(error);
        }
        if let Some(notice) = update.notice {
            self.notice = Some(notice);
        }
        self.processing.enqueue_auto_transcribe(update.auto_transcribe_ids);
        match update.inventory {
            AudioInventoryUpdate::Reconcile => self.reconcile_orphan_audio(),
            AudioInventoryUpdate::Refresh => self.refresh_audio_storage_summary(),
            AudioInventoryUpdate::None => {}
        }
        update.changed
    }

    pub(crate) fn clean_verified_dji_volume(
        &mut self,
        volume_id: &str,
        expected_count: Option<usize>,
        confirm_token: &str,
    ) -> Result<(), String> {
        if let Some(notice) = self.device.clean_verified_dji_volume(
            &self.root,
            &self.store,
            self.env.is_replay_mode(),
            volume_id,
            expected_count,
            confirm_token,
        )? {
            self.notice = Some(notice);
        }
        Ok(())
    }

    pub(crate) fn stop_device_recording(&mut self) {
        let _ = self.device.apply_ble_command(
            BleCommand::StopRecording {
                only_if_active: false,
            },
            &self.env,
        );
    }

    pub(crate) fn ingest_all_day_bean_ble(&mut self, bytes: &[u8], now: u64) -> bool {
        let mut frames = self.device.reassemble_ble_frames(bytes).into_iter();
        let mut changed = frames.len() != 0;
        loop {
            self.capture.enqueue_bean_ble_frames(&mut frames);
            let (progress, drained) = self.drain_all_day_bean_ble(now);
            changed |= progress;
            if frames.len() == 0 {
                break;
            }
            let (full, stop_device) = self.capture.note_bean_backpressure(drained);
            if full {
                if stop_device {
                    self.stop_device_recording();
                }
                self.set_error("录音豆音频持续保存失败，缓冲已满，已请求停止录音");
                break;
            }
        }
        changed
    }

    pub(crate) fn drain_all_day_bean_ble(&mut self, now: u64) -> (bool, bool) {
        let mut changed = false;
        loop {
            // FILE_DONE and timer-driven finalization must see the buffer after checkpointing.
            if let Err(error) = self.save_captures(now) {
                self.set_error(error);
                return (changed, false);
            }
            let Some(step_changed) = self
                .capture
                .pop_and_apply_bean_frame(&mut self.device, now)
            else {
                return (changed, true);
            };
            changed |= step_changed;
        }
    }

    pub(crate) fn close_all_day_bean_ble(&mut self, now: u64) {
        let drained = !self.capture.view().all_day_is_bean || self.drain_all_day_bean_ble(now).1;
        self.capture
            .close_bean_ble_step(drained, &mut self.device, now);
    }

    pub(crate) fn capture_action(
        &mut self,
        action: CaptureAction,
        clock_ns: Option<u64>,
    ) -> Result<(), String> {
        let cap = self.capture.view();
        if !cap.has_microphone
            && self.is_bean_meeting_recording()
            && matches!(action, CaptureAction::Pause | CaptureAction::Resume)
        {
            return self.device.apply_ble_command(
                BleCommand::SetRealtimePaused(matches!(action, CaptureAction::Pause)),
                &self.env,
            );
        }
        match action {
            CaptureAction::Pause => self.capture.pause_microphone(),
            CaptureAction::Resume => self
                .capture
                .resume_microphone(clock_ns.ok_or("缺少恢复录音的采样时钟")?),
            CaptureAction::End => {
                if cap.all_day_active {
                    self.capture.stop_all_day(&mut self.device, &self.env)
                } else if cap.has_microphone {
                    self.stop_microphone(false)
                } else if self.is_bean_meeting_recording() {
                    self.stop_device_recording();
                    Ok(())
                } else {
                    Ok(())
                }
            }
            CaptureAction::RetryStop => {
                self.stop_device_recording();
                Ok(())
            }
            CaptureAction::RetrySave => self.save_microphone(),
            CaptureAction::Cancel => self.stop_microphone(true),
        }
    }

    pub(crate) fn start_microphone(
        &mut self,
        input_id: String,
        include_system: bool,
        clock_ns: Option<u64>,
        now: u64,
    ) -> Result<(), String> {
        let dev = self.device.view();
        self.capture.start_microphone_session(
            input_id,
            include_system,
            clock_ns,
            &dev,
            &self.platform,
            (self.store.requires_reopen(), now, self.env.next_nonce()),
        )
    }

    pub(crate) fn stop_microphone(&mut self, cancel: bool) -> Result<(), String> {
        if let Some(current_id) = self.capture.begin_stop_microphone(cancel)? {
            self.device.clear_dji_quicknote_if_matches(&current_id);
        }
        Ok(())
    }

    pub(crate) fn microphone_chunk(
        &mut self,
        identity: (&str, &str, &str),
        sequence: u64,
        samples: &[i16],
        timing: Option<CaptureTiming>,
    ) -> Result<(), String> {
        let Some(mut driver) =
            self.capture
                .begin_mic_chunk(identity, sequence, samples.len(), timing)?
        else {
            return Ok(());
        };
        let (_, _, lane) = identity;
        loop {
            match self.capture.step_mic_chunk(
                &mut driver,
                lane,
                samples,
                timing,
                &self.store,
                self.last_now_sec,
            )? {
                MicChunkStep::Done => return Ok(()),
                MicChunkStep::Deliver(delivery) => {
                    let pending = &samples[delivery.start..delivery.end];
                    if let Err(error) = self.deliver_microphone_pcm(lane, delivery, pending) {
                        return self.capture.fail_mic_chunk_delivery(lane, error);
                    }
                }
                MicChunkStep::Rotate => {
                    self.rotate_microphone_segment()?;
                }
            }
        }
    }

    fn deliver_microphone_pcm(
        &mut self,
        lane: &str,
        delivery: MicDelivery,
        samples: &[i16],
    ) -> Result<(), String> {
        let id = delivery.record_id;
        if self.store.record_header(&id).is_none() {
            let group = self
                .capture
                .all_day_group(&self.store, CaptureOrigin::Microphone);
            let mic_mode = delivery.mic_mode;
            let record_title = if delivery.dji_stereo_split {
                "DJI 双人分轨录音".to_owned()
            } else if delivery.dual {
                self.platform.dual_recording_label()
            } else if let Some(slot) = delivery.dji_tx_slot {
                format!("DJI TX{} 闪记", slot + 1)
            } else {
                self.platform.mic_recording_label()
            };
            if delivery.uses_dji_input {
                let _ = self.device.remember_dji_live_record(&self.root, &id);
            }
            self.commit_record(&id, |w| {
                w.insert_record(
                    id.clone(),
                    record_title,
                    RecordOrigin::Microphone,
                    0,
                    delivery.created,
                    0,
                )?;
                if let Some(group) = group {
                    if w.record(&id).is_some_and(|r| r.all_day.is_none()) {
                        w.group_all_day(&id, group)?;
                    }
                } else if let Some(cm) = mic_mode {
                    w.set_record_mode(&id, cm)?;
                }
                Ok(())
            })?;
        }
        if delivery.dji_stereo_split || !matches!(lane, "microphone" | "system") {
            return Ok(());
        }
        let pcm: Vec<u8> = if delivery.rate == koe_engine::wav::ASR_SAMPLE_RATE {
            samples.iter().flat_map(|s| s.to_le_bytes()).collect()
        } else {
            koe_engine::wav::resample_mono_to_16khz(samples, delivery.rate)
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect()
        };
        if delivery.include_system {
            self.feed_dual_lane_speech(
                &id,
                lane,
                delivery.offset_ms,
                &pcm,
                Some(CaptureOrigin::Microphone),
            )?;
        } else if lane == "microphone" {
            self.feed_speech(&id, &pcm, Some(CaptureOrigin::Microphone))?;
        }
        Ok(())
    }

    pub(crate) fn microphone_stopped(
        &mut self,
        record: &str,
        session: &str,
        lane: &str,
        sequence: u64,
        epoch: Option<u64>,
    ) -> Result<(), String> {
        if self
            .capture
            .mark_mic_lane_stopped(record, session, lane, sequence, epoch)?
        {
            self.save_microphone()?;
        }
        Ok(())
    }

    pub(crate) fn save_microphone(&mut self) -> Result<(), String> {
        let cancel_uncommitted_id = match self.capture.prepare_mic_save(&self.root, &self.store)? {
            MicSavePrep::Done => return Ok(()),
            MicSavePrep::CancelUncommitted(id) => {
                self.cancel_capture_speech(&id);
                Some(id)
            }
            MicSavePrep::Continue => None,
        };
        let mut reopen_required = false;
        let (storage_changed, result) = self.capture.complete_mic_save(
            &self.root,
            &mut self.store,
            &mut reopen_required,
            &mut self.device,
            &mut self.selection,
            &self.platform,
        );
        if reopen_required {
            self.processing.mark_reopen_required();
        }
        if storage_changed {
            self.refresh_audio_storage_summary();
        }
        if let Some(id) = cancel_uncommitted_id {
            if self.store.record_header(&id).is_none() {
                self.detach_records_from_session(&BTreeSet::from([id]));
            }
        }
        let outcome = result?;
        if let Some(id) = outcome.finish_speech_id {
            self.finish_speech(&id);
            self.capture_saved(&id);
            self.poll_captures();
            if outcome.dji_stereo_split {
                let engine = self.record_speech_engine(&id);
                let cloud_allowed =
                    engine != SpeechEngine::Cloud || self.ensure_meeting_audio_upload().is_ok();
                if self.speech_ready(&engine) && cloud_allowed {
                    self.processing.enqueue_auto_transcribe([id]);
                }
            }
        }
        if let Some(notice) = outcome.notice {
            self.notice = Some(notice);
        }
        if let Some(record_id) = outcome.open_record_id {
            self.open_record(&record_id, None)?;
        }
        Ok(())
    }

    fn rotate_microphone_segment(&mut self) -> Result<(), String> {
        let mut reopen_required = false;
        let (published_audio, dji_stereo_split, result) = self.capture.rotate_mic_segment(
            &self.root,
            &mut self.store,
            &mut reopen_required,
        );
        if reopen_required {
            self.processing.mark_reopen_required();
        }
        if published_audio {
            self.refresh_audio_storage_summary();
        }
        let old_id = result?;
        if !old_id.is_empty() {
            self.finish_speech(&old_id);
            self.capture_saved(&old_id);
            self.poll_captures();
            if dji_stereo_split {
                let engine = self.record_speech_engine(&old_id);
                let cloud_allowed =
                    engine != SpeechEngine::Cloud || self.ensure_meeting_audio_upload().is_ok();
                if self.speech_ready(&engine) && cloud_allowed {
                    self.processing.enqueue_auto_transcribe([old_id]);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn mark_active_capture(&mut self) -> Result<(), String> {
        let dev = self.device.view();
        let (id, position) = if let Some(target) = self.capture.active_mic_mark_target()? {
            target
        } else {
            if !self.is_bean_meeting_recording()
                || dev.ble_awaiting_stop
                || dev.ble_quiet_draining
                || dev.ble_realtime_paused
            {
                return Err("当前没有进行中的录音".into());
            }
            let (id, position) = self.live_bean_capture_progress();
            (id.ok_or("当前录音尚未就绪")?.to_owned(), position)
        };
        self.commit_record(&id, |w| w.finish_capture(&id, position, &[position]))?;
        self.notice = Some("已标记重点".into());
        Ok(())
    }

    pub(crate) fn process_capture_events(&mut self, now: u64) -> Result<(), String> {
        loop {
            let mut reopen_required = false;
            let action = self.capture.step_bean_capture_event(
                &mut self.device,
                &mut self.store,
                &mut reopen_required,
                &mut self.selection,
                &mut self.flight_recorder,
                now,
            );
            if reopen_required {
                self.processing.mark_reopen_required();
            }
            match action? {
                BeanCaptureAction::Done => break,
                BeanCaptureAction::Continue => {}
                BeanCaptureAction::Feed {
                    id,
                    prefix,
                    tail,
                    checkpoint_finish,
                } => {
                    self.feed_speech(&id, &prefix, Some(CaptureOrigin::Bean))?;
                    if checkpoint_finish {
                        self.finish_speech(&id);
                        self.save_device_recordings(now)?;
                    } else if !tail.is_empty() {
                        self.feed_speech(&id, &tail, Some(CaptureOrigin::Bean))?;
                    }
                }
                BeanCaptureAction::Finish { id } => {
                    self.finish_speech(&id);
                }
            }
        }
        self.clean_unsaved_bean_records(now)
    }

    fn clean_unsaved_bean_records(&mut self, now: u64) -> Result<(), String> {
        let candidates = self.capture.unsaved_cleanup_candidates();
        let mut cursor = 0;
        loop {
            let mut reopen_required = false;
            let action = self.capture.step_unsaved_bean_cleanup(
                &self.root,
                &mut self.store,
                &mut reopen_required,
                &self.device,
                &mut self.speech,
                (&candidates, &mut cursor, now),
            );
            if reopen_required {
                self.processing.mark_reopen_required();
            }
            match action? {
                UnsavedBeanAction::Done => return Ok(()),
                UnsavedBeanAction::PollSpeech => {
                    self.poll_captures();
                }
                UnsavedBeanAction::DetachedPurged(id) => {
                    self.detach_records_from_session(&BTreeSet::from([id]));
                }
            }
        }
    }

    pub(crate) fn effective_audio_retention_days(&self) -> u32 {
        self.retention.effective_days(self.platform.kind)
    }

    pub(crate) fn set_local_audio_retention_days(
        &mut self,
        days: u32,
        now: u64,
    ) -> Result<(), String> {
        let _ = self.retention.set_retention_days(&self.root, days)?;
        if days > 0 && !self.env.is_replay_mode() {
            let eff_now = self.effective_now_sec(now);
            let _ = self.sweep_expired_local_audio(eff_now);
        }
        self.notice = Some(if days == 0 {
            "已关闭本机音频到期自动清理".into()
        } else {
            format!("已设置本机音频保留 {days} 天")
        });
        Ok(())
    }

    pub(crate) fn sweep_expired_local_audio(
        &mut self,
        now: u64,
    ) -> recording_assets::AudioRetentionEvictSummary {
        // A scheduled backup starts in this same tick. Keep its source files
        // stable until the worker returns, then resume the normal sweep.
        if self.env.is_replay_mode()
            || self.is_quitting()
            || self.library_backup.busy()
            || !self.capture.view().is_idle
            || self.is_device_busy()
            || self.device.defer_dji_audio_cleanup()
            || now == 0
        {
            return recording_assets::AudioRetentionEvictSummary::default();
        }
        let active_filenames = self.active_runtime_audio_filenames();
        let active_selected: Vec<String> = self
            .selection
            .active_record_ids()
            .into_iter()
            .flatten()
            .map(str::to_owned)
            .collect();
        let non_deletable: BTreeSet<String> = self
            .store
            .query_headers(koe_client_services::product_store::RecordQuery::Live)
            .into_iter()
            .filter_map(|h| {
                let id = h.id();
                (self.processing.is_transcription_pending(id)
                    || self.ensure_record_deletable(id).is_err())
                .then(|| id.to_owned())
            })
            .collect();
        let (summary, newly_evicted_bean_ids, mutated) = self.retention.sweep_expired(
            &self.root,
            &self.store,
            self.platform.kind,
            now,
            active_filenames,
            active_selected,
            |id| !non_deletable.contains(id),
        );
        if mutated {
            if !newly_evicted_bean_ids.is_empty() {
                self.device.retain_custody_receipts(&newly_evicted_bean_ids);
            }
            self.refresh_audio_storage_summary();
        }
        summary
    }

    fn note_incomplete_transcription_before_summary(&mut self, id: &str) {
        if !self.env.is_replay_mode()
            && self.store.record_header(id).is_some_and(
                koe_client_services::product_store::RecordHeader::is_transcription_interrupted_or_failed,
            )
        {
            let _ = self.retention.update_guard(
                &self.root,
                RetentionGuardUpdate::IncompleteTranscription {
                    record_id: id,
                    incomplete: true,
                },
            );
        }
    }

    fn apply_inbox_step_outcome(&mut self, outcome: &InboxStepOutcome) {
        if outcome.reopen_required {
            self.processing.mark_reopen_required();
        }
        for record_id in &outcome.ingested_record_ids {
            self.reset_poll_retry_backoff();
            if self.store.record_header(record_id).is_some_and(|h| {
                h.segment_count() > 0 && !h.has_recoverable_partial_transcription()
            }) {
                self.processing
                    .cancel_all_transcriptions_for_record(record_id);
                self.cancel_capture_speech(record_id);
                let _ = self.retention.update_guard(
                    &self.root,
                    RetentionGuardUpdate::IncompleteTranscription {
                        record_id,
                        incomplete: false,
                    },
                );
            }
            self.clear_undo_trash_for(record_id);
        }
    }

    pub(crate) fn configure_inbox_sync(
        &mut self,
        enabled: bool,
        inbox_dir: Option<String>,
        now: u64,
    ) -> Result<(), String> {
        let eff_now = self.effective_now_sec(now);
        let host_flags = (self.platform.kind, self.env.is_replay_mode(), self.is_quitting());
        let outcome = self.inbox_bridge.configure(
            &self.root,
            &mut self.store,
            host_flags,
            enabled,
            inbox_dir,
            eff_now,
        )?;
        self.apply_inbox_step_outcome(&outcome);
        Ok(())
    }

    pub(crate) fn poll_inbox_sync_intent(&mut self, now: u64) -> Result<(), String> {
        let _ = self.poll_inbox_manual(now)?;
        Ok(())
    }

    pub(crate) fn poll_inbox_manual(&mut self, now: u64) -> Result<InboxStepOutcome, String> {
        let eff_now = self.effective_now_sec(now);
        let host_flags = (self.platform.kind, self.env.is_replay_mode(), self.is_quitting());
        let res = self.inbox_bridge.poll_step(
            &self.root,
            &mut self.store,
            host_flags,
            InboxPollMode::Manual,
            eff_now,
        );
        if let Ok(ref outcome) = res {
            self.apply_inbox_step_outcome(outcome);
        }
        res
    }

    pub(crate) fn reconcile_mobile_outbox_if_needed(&mut self, now: u64) -> bool {
        let eff_now = self.effective_now_sec(now);
        let host_flags = (self.platform.kind, self.env.is_replay_mode(), self.is_quitting());
        self.inbox_bridge
            .poll_step(
                &self.root,
                &mut self.store,
                host_flags,
                InboxPollMode::ReconcileOutbox,
                eff_now,
            )
            .map(|o| {
                self.apply_inbox_step_outcome(&o);
                o.state_changed
            })
            .unwrap_or(false)
    }

    pub(crate) fn poll_inbox_on_timer(&mut self, elapsed_ms: u64, now: u64) -> bool {
        let eff_now = self.effective_now_sec(now);
        let host_flags = (self.platform.kind, self.env.is_replay_mode(), self.is_quitting());
        self.inbox_bridge
            .poll_step(
                &self.root,
                &mut self.store,
                host_flags,
                InboxPollMode::Timer { elapsed_ms },
                eff_now,
            )
            .map(|o| {
                self.apply_inbox_step_outcome(&o);
                o.state_changed
            })
            .unwrap_or(false)
    }

    pub(crate) fn ack_inbox_outbox_export(
        &mut self,
        file_name: &str,
        error: Option<String>,
        now: u64,
    ) -> Result<(), String> {
        let eff_now = self.effective_now_sec(now);
        self.inbox_bridge
            .ack_outbox_export(&self.root, file_name, error, eff_now)
    }
}

#[cfg(test)]
#[test]
fn manual_wav_imports_keep_independent_records_and_audio() {
    use crate::observability::env::RuntimeEnv;
    use crate::processing::credentials::IsolatedCredentials;
    use koe_engine::wav::OpusWave;
    use std::fs;

    struct Sandbox(std::path::PathBuf);
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let now = 1_800_000_000;
    let root = std::env::temp_dir().join(format!("koe-manual-wav-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let _sandbox = Sandbox(root.clone());
    let open = |time| {
        KoeRuntime::open_with_env(
            &root,
            Box::<IsolatedCredentials>::default(),
            RuntimeEnv::deterministic(time, 42, Some(0)),
        )
        .unwrap()
    };
    let source = root.join("meeting.wav");
    let mut wav = OpusWave::wav_header_with_rate(32_000, 16_000).to_vec();
    wav.extend([1u8; 32_000]);
    fs::write(&source, &wav).unwrap();
    let import = || HostIntent::ImportFile {
        path: source.to_string_lossy().into_owned(),
    };
    let mut runtime = open(now);
    runtime.dispatch_intent(import(), now).unwrap();
    let first = runtime.selection.location.record.clone().unwrap();
    runtime
        .dispatch_intent(
            HostIntent::RenameRecord {
                record_id: first.clone(),
                title: "已校订".into(),
            },
            now,
        )
        .unwrap();
    // Simulate WAV publication followed by a failed record transaction.
    let pending = recording_assets::import_selected_recording(
        &root,
        &source,
        now,
        runtime.store.state().revision,
    )
    .unwrap();
    let target = recording_assets::audio_path(&root, &pending.id).unwrap();
    let mut conflicting = wav.clone();
    conflicting[44] ^= 1;
    fs::write(&target, &conflicting).unwrap();
    assert!(runtime.dispatch_intent(import(), now).is_err());
    assert_eq!(fs::read(&target).unwrap(), conflicting);
    fs::write(&target, &wav).unwrap();
    runtime.dispatch_intent(import(), now).unwrap();
    let second = runtime.selection.location.record.clone().unwrap();
    assert_ne!(first, second);
    assert_eq!(pending.id, second);
    let audio = |id: &str| fs::read(recording_assets::audio_path(&root, id).unwrap()).unwrap();
    assert_eq!(audio(&first), wav);
    assert_eq!(audio(&second), wav);
    runtime
        .dispatch_intent(
            HostIntent::TrashRecord {
                record_id: first.clone(),
            },
            now,
        )
        .unwrap();
    drop(runtime);

    let tomorrow = now + 86_400;
    let mut runtime = open(tomorrow);
    fs::write(&source, b"invalid").unwrap();
    assert!(runtime.dispatch_intent(import(), tomorrow).is_err());
    fs::write(&source, &wav).unwrap();
    runtime.dispatch_intent(import(), tomorrow).unwrap();
    let third = runtime.selection.location.record.clone().unwrap();
    assert_ne!(third, first);
    assert_ne!(third, second);
    let original = runtime.record_header(&first).unwrap();
    assert!(original.is_trashed());
    assert_eq!(original.title(), "已校订");
    assert_eq!(audio(&first), wav);
    runtime
        .dispatch_intent(HostIntent::PurgeRecord { record_id: first }, tomorrow)
        .unwrap();
    assert!(runtime.record_header(&second).unwrap().is_live());
    assert_eq!(audio(&second), wav);
    assert_eq!(audio(&third), wav);
    let auto = recording_assets::import_recording(&root, &source, tomorrow).unwrap();
    assert_ne!(auto.id, second);
    assert_ne!(auto.id, third);
    let retry =
        recording_assets::import_recording_checked(&root, &source, tomorrow + 1, &|_| Ok(()))
            .unwrap();
    assert_eq!(auto.id, retry.id);
}
