use crate::command::{AdapterEvent, DispatchMessage, HostIntent, Location, Page};
use crate::device::{BleCommand, DjiSettingInput, DjiUsbAdapterEvent};
use crate::observability::lifecycle;
use crate::projection::mode_workspaces;
use crate::KoeRuntime;
use koe_client_services::recording_assets;
use koe_engine::domain::SegmentId;
use koe_engine::product::*;
use std::path::Path;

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
        match message {
            DispatchMessage::Intent(intent) => self.dispatch_intent(intent, now)?,
            DispatchMessage::Adapter(event) => self.dispatch_adapter_event(event, now)?,
        }
        self.capture
            .reconcile_session(&self.root, &self.store, &self.device);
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
                crate::workspace::platform::PlatformMetadataPatch {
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
                self.local_asr_readiness(state, message)?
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
            HostIntent::ImportDjiVolume { volume_id } => self.queue_case_import(&volume_id, now)?,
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
            HostIntent::SetDjiAutoStereoOnDualTx { enabled } => self.apply_dji_setting_intent(
                DjiSettingInput::AutoStereoOnDualTx(enabled),
                now,
            )?,
            HostIntent::SetDjiAutoImport { enabled } => {
                self.apply_dji_setting_intent(DjiSettingInput::AutoImport(enabled), now)?
            }
            HostIntent::SetDjiTxQuickNoteSync { enabled } => {
                self.apply_dji_setting_intent(DjiSettingInput::TxQuickNoteSync(enabled), now)?
            }
            HostIntent::SetDjiPrimaryTxSlot { slot } => {
                self.apply_dji_setting_intent(DjiSettingInput::PrimaryTxSlot(slot), now)?
            }
            HostIntent::SetDjiTxFloat32 { slot, enabled } => self
                .apply_dji_setting_intent(DjiSettingInput::TxFloat32 { slot, enabled }, now)?,
            HostIntent::SetDjiMicLedOff { enabled } => {
                self.apply_dji_setting_intent(DjiSettingInput::MicLedOff { enabled }, now)?
            }
            HostIntent::SetDjiNoiseCancellation { level } => self.apply_dji_setting_intent(
                DjiSettingInput::NoiseCancellation { level: &level },
                now,
            )?,
            HostIntent::SetDjiTxAutoRecordMode { slot, mode } => self.apply_dji_setting_intent(
                DjiSettingInput::TxAutoRecordMode { slot, mode: &mode },
                now,
            )?,
            HostIntent::SetDjiTxLowBatteryAutoRecord { slot, enabled } => self
                .apply_dji_setting_intent(
                    DjiSettingInput::TxLowBatteryAutoRecord { slot, enabled },
                    now,
                )?,
            HostIntent::SetDjiRxChannelMode { mode } => self
                .apply_dji_setting_intent(DjiSettingInput::RxChannelMode { mode: &mode }, now)?,
            HostIntent::SetDjiRxSafetyTrack { enabled } => {
                self.apply_dji_setting_intent(DjiSettingInput::RxSafetyTrack { enabled }, now)?
            }
            HostIntent::SetDjiTxInternalRecording { slot, active } => self
                .apply_dji_setting_intent(
                    DjiSettingInput::TxInternalRecording { slot, active },
                    now,
                )?,
            HostIntent::RememberDjiVolume { volume_id } => self.apply_dji_setting_intent(
                DjiSettingInput::RememberVolume {
                    volume_id: &volume_id,
                },
                now,
            )?,
            HostIntent::CleanVerifiedDjiVolume {
                volume_id,
                expected_count,
                confirm_token,
            } => self.clean_verified_dji_volume(&volume_id, expected_count, &confirm_token)?,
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
            HostIntent::OpenSource {
                record_id,
                segment_id,
            } => {
                let source = self
                    .store
                    .resolve_live_source(&source_ref(&record_id, &segment_id)?)
                    .map_err(|e| e.to_string())?;
                self.open_record(&record_id, Some(segment_id))?;
                self.seek_playback(source.start_ms)?;
            }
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
                let imported =
                    recording_assets::import_recording(&self.root, Path::new(&path), now)?;
                if imported.has_audio {
                    self.refresh_audio_storage_summary();
                }
                let id = imported.id.clone();
                if let Some(existing) = self.store.record(&id) {
                    if existing.is_trashed() {
                        self.commit(|w| w.restore_record(&id))?;
                        self.clear_undo_trash_for(&id);
                    }
                } else {
                    self.commit(|workspace| {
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
                self.commit(|w| w.rename_record(&record_id, &title))?
            }
            HostIntent::SetRecordProject { record_id, project } => {
                self.set_record_project(&record_id, project.as_deref())?
            }
            HostIntent::SelectQuickNoteRecord { record_id } => {
                self.select_quick_note_record(record_id)?
            }
            HostIntent::SelectAllDayDate { date } => self.select_all_day_date(&date)?,
            HostIntent::SelectLiveMinutesRecord { record_id } => {
                self.select_live_minutes_record(record_id)?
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
                self.commit(|w| w.review_item(&item_id, decision))?;
            }
            HostIntent::CompleteTask { item_id, completed } => {
                self.commit(|w| w.complete_task(&item_id, completed))?
            }
            HostIntent::EditItem { item_id, text, due } => {
                self.commit(|w| w.edit_item(&item_id, &text, due))?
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
                self.commit(|w| w.set_ask_scope(scope))?;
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
            HostIntent::Transcribe { record_id } => self.start_transcription(&record_id)?,
            HostIntent::SetMeetingAudioPolicy { policy } => self.set_meeting_audio_policy(&policy)?,
            HostIntent::Summarize { record_id } => self.start_summary(&record_id)?,
            HostIntent::ConfigureProvider {
                api_key,
                deepseek_api_key,
                asr_provider,
                asr_model,
                llm_provider,
                model,
                enable_thinking,
                qwen_workspace_id,
                asr_endpoint,
                chat_endpoint,
                minutes_vocabulary,
            } => self.configure_provider(
                crate::processing::ConfigureProviderParams {
                    api_key,
                    deepseek_api_key,
                    asr_provider,
                    asr_model,
                    llm_provider,
                    model,
                    enable_thinking,
                    qwen_workspace_id,
                    asr_endpoint,
                    chat_endpoint,
                    minutes_vocabulary,
                },
            )?,
            HostIntent::ClearProviderCredential { provider } => {
                self.clear_credential(provider.as_deref())?
            }
            HostIntent::RetryProviderCredentials { authorize } => self.retry_credentials(authorize)?,
            HostIntent::CheckAppUpdate => self.check_app_update(now)?,
            HostIntent::ClearError => {}
            HostIntent::Seek { position_ms } => self.seek_playback(position_ms)?,
            HostIntent::Playback { is_playing } => self.set_playback(is_playing)?,
            HostIntent::SelectPlaybackLane { lane } => self.select_playback_lane(lane)?,
            HostIntent::DeviceOpenGuide => {
                if !self.store.state().ble_auto_connect {
                    self.commit(|w| {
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
                    .apply_ble_command(BleCommand::Refresh, &self.env)?;
            }
            HostIntent::DeviceRelease => {
                if let Some(reason) = self.release_to_phone_block_reason() {
                    return Err(reason.into());
                }
                if self.bean_control_owner() != mode_workspaces::BeanControlOwner::Released {
                    self.commit(|w| {
                        w.set_ble_auto_connect(false);
                        Ok(())
                    })?;
                    self.reset_bean_preference_if_needed();
                    self.disconnect_device_session(now)?;
                    self.notice = Some("已释放录音豆蓝牙控制权".into());
                }
            }
            HostIntent::SetBleAutoConnect { enabled } => {
                if !enabled {
                    if let Some(reason) = self.release_to_phone_block_reason() {
                        return Err(reason.into());
                    }
                }
                self.commit(|w| {
                    w.set_ble_auto_connect(enabled);
                    Ok(())
                })?;
                if !enabled {
                    self.reset_bean_preference_if_needed();
                }
            }
            HostIntent::DeviceDownload { file_id } => {
                let quitting = self.is_quitting();
                let store = &mut self.store;
                let processing = &mut self.processing;
                self.device.download_ble_file(file_id, quitting, |fid| {
                    if store.state().is_bean_file_purged(fid) {
                        store
                            .transact(|w| {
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
                    Ok(())
                })?;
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
                    .apply_ble_command(BleCommand::ClearAutoPullAttempts, &self.env)?;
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
        }
        Ok(())
    }

    fn apply_dji_setting_intent(
        &mut self,
        setting: DjiSettingInput<'_>,
        now: u64,
    ) -> Result<(), String> {
        let locked = !self.capture.view().is_idle || self.is_bean_meeting_recording();
        self.device
            .apply_dji_setting(&self.root, setting, locked, now)
    }

}

pub(crate) fn source_ref(record: &str, segment: &str) -> Result<SourceRef, String> {
    Ok(SourceRef {
        record_id: record.into(),
        segment_id: SegmentId::parse_citation(segment).ok_or("原文片段标识无效")?,
    })
}

pub(crate) fn search_scope(scope: &str, id: Option<String>) -> Result<SearchScope, String> {
    match scope {
        "all" => Ok(SearchScope::All),
        "record" => Ok(SearchScope::Record(id.ok_or("先选择一条记录")?)),
        _ => Err("无效的问答范围".into()),
    }
}
