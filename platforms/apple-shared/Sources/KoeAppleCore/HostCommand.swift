import Foundation

public enum ReviewDecision: String, Codable, Sendable, Equatable {
    case accept, dismiss, reset
}

public enum DjiActionKind: String, Codable, Sendable, Equatable {
    case setTxInternalRecording = "set_tx_internal_recording"
    case importVolume = "import_volume"
    case rememberVolume = "remember_volume"
    case cleanVerifiedVolume = "clean_verified_volume"
}

public struct DjiConfigPatch: Equatable, Sendable {
    public var autoStereoOnDualTx: Bool?
    public var autoImport: Bool?
    public var txQuickNoteSync: Bool?
    public var primaryTxSlot: Int?
    public var txSlot: Int?
    public var txFloat32: Bool?
    public var micLedOff: Bool?
    public var noiseCancellation: String?
    public var txAutoRecordMode: String?
    public var txLowBatteryAutoRecord: Bool?
    public var rxChannelMode: String?
    public var rxSafetyTrack: Bool?

    public init(
        autoStereoOnDualTx: Bool? = nil,
        autoImport: Bool? = nil,
        txQuickNoteSync: Bool? = nil,
        primaryTxSlot: Int? = nil,
        txSlot: Int? = nil,
        txFloat32: Bool? = nil,
        micLedOff: Bool? = nil,
        noiseCancellation: String? = nil,
        txAutoRecordMode: String? = nil,
        txLowBatteryAutoRecord: Bool? = nil,
        rxChannelMode: String? = nil,
        rxSafetyTrack: Bool? = nil
    ) {
        self.autoStereoOnDualTx = autoStereoOnDualTx
        self.autoImport = autoImport
        self.txQuickNoteSync = txQuickNoteSync
        self.primaryTxSlot = primaryTxSlot
        self.txSlot = txSlot
        self.txFloat32 = txFloat32
        self.micLedOff = micLedOff
        self.noiseCancellation = noiseCancellation
        self.txAutoRecordMode = txAutoRecordMode
        self.txLowBatteryAutoRecord = txLowBatteryAutoRecord
        self.rxChannelMode = rxChannelMode
        self.rxSafetyTrack = rxSafetyTrack
    }
}

public enum HostCommand: Encodable, Equatable, Sendable {
    case navigate(section: String)
    case back
    case clearError

    case selectRecord(recordId: String)
    case openPending(recordId: String)
    case nextPending(recordId: String)
    case resumeListening(recordId: String)
    case openVoiceSource(
        recordId: String, segmentId: String, inputVersion: UInt64, markMs: UInt64? = nil, detailId: String? = nil
    )
    case openSource(recordId: String, segmentId: String)
    case importFile(path: String)
    case configureDji(DjiConfigPatch)
    case djiAction(
        action: DjiActionKind,
        slot: Int? = nil,
        active: Bool? = nil,
        volumeId: String? = nil,
        expectedCount: Int? = nil,
        confirmToken: String? = nil
    )
    case startSystemAudioMeeting
    case markActiveCapture
    case promoteRecordToMeeting(recordId: String)
    case createNote(title: String, text: String, stayOnPage: Bool = false)
    case renameRecord(recordId: String, title: String)
    case setRecordProject(recordId: String, project: String? = nil)
    case selectQuickNoteRecord(recordId: String?)
    case selectAllDayDate(date: String)
    case generateDailyRollup(date: String)
    case selectLiveMinutesRecord(recordId: String?)
    case setRecordWindow(windowDays: UInt32?)
    case searchRecords(query: String, limit: UInt32? = nil)
    case setRecordArchived(recordId: String, archived: Bool)
    case batchSetRecordArchived(recordIds: [String], archived: Bool)
    case batchSetRecordProject(recordIds: [String], project: String? = nil)
    case trashRecord(recordId: String)
    case batchTrashRecords(recordIds: [String])
    case restoreRecord(recordId: String)
    case batchRestoreRecords(recordIds: [String])
    case purgeRecord(recordId: String)
    case emptyTrash
    case dismissUndoTrash
    case exportWorkspaceMarkdown(
        recordId: String? = nil,
        date: String? = nil,
        path: String,
        includeAnalysis: Bool = true,
        includeSources: Bool = true
    )
    case exportRecordsMarkdown(
        recordIds: [String],
        directory: String,
        includeAnalysis: Bool = true,
        includeSources: Bool = true
    )

    case reviewItem(itemId: String, decision: ReviewDecision)
    case completeTask(itemId: String, completed: Bool)
    case editItem(itemId: String, text: String, due: String?)
    case saveMemory(recordId: String, segmentId: String)
    case createTask(recordId: String, segmentId: String)
    case addHighlight(recordId: String, segmentId: String)
    case editSegmentText(recordId: String, segmentId: String, text: String)
    case setSegmentSpeaker(recordId: String, segmentId: String, speaker: String?)
    case renameSpeaker(recordId: String, fromSpeaker: String, toSpeaker: String)
    case adoptMinuteTerm(recordId: String, term: String)

    case setAskScope(scope: String, recordId: String?)
    case ask(question: String, scope: String, recordId: String?)
    case transcribe(recordId: String)
    case summarize(recordId: String)
    case editOrganizedText(recordId: String, inputVersion: UInt64, revision: UInt64, text: String)
    case reviewSummary(recordId: String, inputVersion: UInt64, draftId: UInt64, accept: Bool, acceptedChangeIds: [String])

    case playback(isPlaying: Bool)
    case selectPlaybackLane(lane: String)
    case setPlaybackRate(rate: Float)
    case seek(positionMs: UInt64)

    case startCaptureMode(mode: CaptureMode, stayOnPage: Bool = false)
    case captureAction(action: CaptureAction, clockNs: UInt64? = nil)
    case selectCaptureSource(source: String)
    case setCaptureSystemAudio(enabled: Bool)

    case deviceOpenGuide
    case deviceOnboardingNext
    case deviceCloseGuide
    case deviceRefresh
    case deviceRelease
    case queueBeanRecording(fileId: UInt32, prioritize: Bool)
    case requestLocalSpeechPrepare(recordId: String?)
    case resolveSpeechAndTranscribe(engine: String, recordId: String?, allowCloudAudio: Bool)
    case setTextSummaryConsent(consent: String, recordId: String?, remember: Bool?)
    case deviceDownload(fileId: UInt32)
    case deviceDownloadAll
    case setBleAutoConnect(enabled: Bool)
    case setBeanAutoDownload(enabled: Bool)

    case configureSpeech(engine: String, modelId: String? = nil)
    case prepareSpeechModel(modelId: String)
    case cancelSpeechModel
    case setMeetingAudioPolicy(policy: String)
    case configureProvider(
        apiKey: String? = nil,
        deepseekApiKey: String? = nil,
        doubaoApiKey: String? = nil,
        clearDoubaoApiKey: Bool? = nil,
        asrProvider: String? = nil,
        asrModel: String? = nil,
        llmProvider: String? = nil,
        model: String,
        enableThinking: Bool? = nil,
        qwenWorkspaceId: String? = nil,
        asrEndpoint: String? = nil,
        chatEndpoint: String? = nil
    )
    case retryProviderCredentials(authorize: Bool = false)
    case clearProviderCredential(provider: String? = nil)
    case checkAppUpdate
    case setLocalAudioRetentionDays(days: UInt32)
    case configureLibraryBackup(intervalDays: Int, keepCount: Int, includeAudio: Bool)
    case createLibraryBackup
    case previewLibraryRestore(path: String)
    case cancelLibraryRestore
    case confirmLibraryRestore(token: String)
    case deleteLibraryBackup(id: String)
    case configureInboxSync(enabled: Bool, inboxDir: String? = nil)
    case pollInboxSync
    case ackInboxOutboxExport(fileName: String, error: String? = nil)

    private enum CodingKeys: String, CodingKey {
        case autoStereoOnDualTx, autoImport, txQuickNoteSync, primaryTxSlot, txSlot, txFloat32
        case micLedOff, noiseCancellation, txAutoRecordMode, txLowBatteryAutoRecord, rxChannelMode, rxSafetyTrack
        case volumeId, expectedCount, confirmToken, slot, active
        case inputVersion, markMs, detailId
        case revision, draftId, accept, acceptedChangeIds
        case type, section, recordId, recordIds, segmentId, path, directory, title, text, stayOnPage
        case project, date, archived, includeAnalysis, includeSources
        case windowDays, query, limit
        case itemId, decision, completed, due, speaker, fromSpeaker, toSpeaker, term
        case question, scope, positionMs, isPlaying, lane, rate
        case enabled, mode, action, clockNs, source, fileId, prioritize, allowCloudAudio, consent, remember
        case engine, modelId, policy, apiKey, deepseekApiKey, doubaoApiKey, clearDoubaoApiKey, asrProvider, asrModel, llmProvider
        case model, enableThinking, qwenWorkspaceId, asrEndpoint, chatEndpoint, authorize, provider
        case days, inboxDir, fileName, error
        case id, token, intervalDays, keepCount, includeAudio
    }

    public var commandType: String {
        switch self {
        case .navigate: "navigate"
        case .back: "back"
        case .clearError: "clear_error"
        case .selectRecord: "select_record"
        case .openPending: "open_pending"
        case .nextPending: "next_pending"
        case .resumeListening: "resume_listening"
        case .openVoiceSource: "open_voice_source"
        case .openSource: "open_source"
        case .importFile: "import_file"
        case .configureDji: "configure_dji"
        case .djiAction: "dji_action"
        case .startSystemAudioMeeting: "start_system_audio_meeting"
        case .markActiveCapture: "mark_active_capture"
        case .promoteRecordToMeeting: "promote_record_to_meeting"
        case .createNote: "create_note"
        case .renameRecord: "rename_record"
        case .setRecordProject: "set_record_project"
        case .selectQuickNoteRecord: "select_quick_note_record"
        case .selectAllDayDate: "select_all_day_date"
        case .generateDailyRollup: "generate_daily_rollup"
        case .selectLiveMinutesRecord: "select_live_minutes_record"
        case .setRecordWindow: "set_record_window"
        case .searchRecords: "search_records"
        case .setRecordArchived: "set_record_archived"
        case .batchSetRecordArchived: "batch_set_record_archived"
        case .batchSetRecordProject: "batch_set_record_project"
        case .trashRecord: "trash_record"
        case .batchTrashRecords: "batch_trash_records"
        case .restoreRecord: "restore_record"
        case .batchRestoreRecords: "batch_restore_records"
        case .purgeRecord: "purge_record"
        case .emptyTrash: "empty_trash"
        case .dismissUndoTrash: "dismiss_undo_trash"
        case .exportWorkspaceMarkdown: "export_workspace_markdown"
        case .exportRecordsMarkdown: "export_records_markdown"
        case .reviewItem: "review_item"
        case .completeTask: "complete_task"
        case .editItem: "edit_item"
        case .saveMemory: "save_memory"
        case .createTask: "create_task"
        case .addHighlight: "add_highlight"
        case .editSegmentText: "edit_segment_text"
        case .setSegmentSpeaker: "set_segment_speaker"
        case .renameSpeaker: "rename_speaker"
        case .adoptMinuteTerm: "adopt_minute_term"
        case .setAskScope: "set_ask_scope"
        case .ask: "ask"
        case .transcribe: "transcribe"
        case .summarize: "summarize"
        case .editOrganizedText: "edit_organized_text"
        case .reviewSummary: "review_summary"
        case .playback: "playback"
        case .selectPlaybackLane: "select_playback_lane"
        case .setPlaybackRate: "set_playback_rate"
        case .seek: "seek"
        case .startCaptureMode: "start_capture_mode"
        case .captureAction: "capture_action"
        case .selectCaptureSource: "select_capture_source"
        case .setCaptureSystemAudio: "set_capture_system_audio"
        case .deviceOpenGuide: "device_open_guide"
        case .deviceOnboardingNext: "device_onboarding_next"
        case .deviceCloseGuide: "device_close_guide"
        case .deviceRefresh: "device_refresh"
        case .deviceRelease: "device_release"
        case .queueBeanRecording: "queue_bean_recording"
        case .requestLocalSpeechPrepare: "request_local_speech_prepare"
        case .resolveSpeechAndTranscribe: "resolve_speech_and_transcribe"
        case .setTextSummaryConsent: "set_text_summary_consent"
        case .deviceDownload: "device_download"
        case .deviceDownloadAll: "device_download_all"
        case .setBleAutoConnect: "set_ble_auto_connect"
        case .setBeanAutoDownload: "set_bean_auto_download"
        case .configureSpeech: "configure_speech"
        case .prepareSpeechModel: "prepare_speech_model"
        case .cancelSpeechModel: "cancel_speech_model"
        case .setMeetingAudioPolicy: "set_meeting_audio_policy"
        case .configureProvider: "configure_provider"
        case .retryProviderCredentials: "retry_provider_credentials"
        case .clearProviderCredential: "clear_provider_credential"
        case .checkAppUpdate: "check_app_update"
        case .setLocalAudioRetentionDays: "set_local_audio_retention_days"
        case .configureLibraryBackup: "configure_library_backup"
        case .createLibraryBackup: "create_library_backup"
        case .previewLibraryRestore: "preview_library_restore"
        case .cancelLibraryRestore: "cancel_library_restore"
        case .confirmLibraryRestore: "confirm_library_restore"
        case .deleteLibraryBackup: "delete_library_backup"
        case .configureInboxSync: "configure_inbox_sync"
        case .pollInboxSync: "poll_inbox_sync"
        case .ackInboxOutboxExport: "ack_inbox_outbox_export"
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(commandType, forKey: .type)
        switch self {
        case .startSystemAudioMeeting, .markActiveCapture, .back, .clearError, .emptyTrash, .dismissUndoTrash,
             .deviceOpenGuide, .deviceOnboardingNext, .deviceCloseGuide, .deviceRefresh, .deviceRelease,
             .deviceDownloadAll, .cancelSpeechModel, .checkAppUpdate, .pollInboxSync,
             .createLibraryBackup, .cancelLibraryRestore:
            break
        case let .navigate(section):
            try c.encode(section, forKey: .section)
        case let .selectRecord(recordId),
             let .openPending(recordId),
             let .nextPending(recordId),
             let .resumeListening(recordId),
             let .promoteRecordToMeeting(recordId),
             let .trashRecord(recordId),
             let .restoreRecord(recordId),
             let .purgeRecord(recordId),
             let .transcribe(recordId),
             let .summarize(recordId):
            try c.encode(recordId, forKey: .recordId)
        case let .openVoiceSource(recordId, segmentId, inputVersion, markMs, detailId):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(segmentId, forKey: .segmentId)
            try c.encode(inputVersion, forKey: .inputVersion)
            try c.encodeIfPresent(markMs, forKey: .markMs)
            try c.encodeIfPresent(detailId, forKey: .detailId)
        case let .openSource(recordId, segmentId),
             let .saveMemory(recordId, segmentId),
             let .createTask(recordId, segmentId),
             let .addHighlight(recordId, segmentId):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(segmentId, forKey: .segmentId)
        case let .configureDji(patch):
            try c.encodeIfPresent(patch.autoStereoOnDualTx, forKey: .autoStereoOnDualTx)
            try c.encodeIfPresent(patch.autoImport, forKey: .autoImport)
            try c.encodeIfPresent(patch.txQuickNoteSync, forKey: .txQuickNoteSync)
            try c.encodeIfPresent(patch.primaryTxSlot, forKey: .primaryTxSlot)
            try c.encodeIfPresent(patch.txSlot, forKey: .txSlot)
            try c.encodeIfPresent(patch.txFloat32, forKey: .txFloat32)
            try c.encodeIfPresent(patch.micLedOff, forKey: .micLedOff)
            try c.encodeIfPresent(patch.noiseCancellation, forKey: .noiseCancellation)
            try c.encodeIfPresent(patch.txAutoRecordMode, forKey: .txAutoRecordMode)
            try c.encodeIfPresent(patch.txLowBatteryAutoRecord, forKey: .txLowBatteryAutoRecord)
            try c.encodeIfPresent(patch.rxChannelMode, forKey: .rxChannelMode)
            try c.encodeIfPresent(patch.rxSafetyTrack, forKey: .rxSafetyTrack)
        case let .djiAction(action, slot, active, volumeId, expectedCount, confirmToken):
            try c.encode(action, forKey: .action)
            try c.encodeIfPresent(slot, forKey: .slot)
            try c.encodeIfPresent(active, forKey: .active)
            try c.encodeIfPresent(volumeId, forKey: .volumeId)
            try c.encodeIfPresent(expectedCount, forKey: .expectedCount)
            try c.encodeIfPresent(confirmToken, forKey: .confirmToken)
        case let .importFile(path), let .previewLibraryRestore(path):
            try c.encode(path, forKey: .path)
        case let .createNote(title, text, stayOnPage):
            try c.encode(title, forKey: .title)
            try c.encode(text, forKey: .text)
            try c.encode(stayOnPage, forKey: .stayOnPage)
        case let .renameRecord(recordId, title):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(title, forKey: .title)
        case let .setRecordProject(recordId, project):
            try c.encode(recordId, forKey: .recordId)
            try c.encodeIfPresent(project, forKey: .project)
        case let .selectQuickNoteRecord(recordId),
             let .selectLiveMinutesRecord(recordId):
            try c.encodeIfPresent(recordId, forKey: .recordId)
        case let .selectAllDayDate(date),
             let .generateDailyRollup(date):
            try c.encode(date, forKey: .date)
        case let .setRecordWindow(windowDays):
            try c.encodeIfPresent(windowDays, forKey: .windowDays)
        case let .searchRecords(query, limit):
            try c.encode(query, forKey: .query)
            try c.encodeIfPresent(limit, forKey: .limit)
        case let .setRecordArchived(recordId, archived):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(archived, forKey: .archived)
        case let .batchSetRecordArchived(recordIds, archived):
            try c.encode(recordIds, forKey: .recordIds)
            try c.encode(archived, forKey: .archived)
        case let .batchSetRecordProject(recordIds, project):
            try c.encode(recordIds, forKey: .recordIds)
            try c.encodeIfPresent(project, forKey: .project)
        case let .batchTrashRecords(recordIds),
             let .batchRestoreRecords(recordIds):
            try c.encode(recordIds, forKey: .recordIds)
        case let .exportWorkspaceMarkdown(recordId, date, path, includeAnalysis, includeSources):
            try c.encodeIfPresent(recordId, forKey: .recordId)
            try c.encodeIfPresent(date, forKey: .date)
            try c.encode(path, forKey: .path)
            try c.encode(includeAnalysis, forKey: .includeAnalysis)
            try c.encode(includeSources, forKey: .includeSources)
        case let .exportRecordsMarkdown(recordIds, directory, includeAnalysis, includeSources):
            try c.encode(recordIds, forKey: .recordIds)
            try c.encode(directory, forKey: .directory)
            try c.encode(includeAnalysis, forKey: .includeAnalysis)
            try c.encode(includeSources, forKey: .includeSources)
        case let .reviewItem(itemId, decision):
            try c.encode(itemId, forKey: .itemId)
            try c.encode(decision, forKey: .decision)
        case let .completeTask(itemId, completed):
            try c.encode(itemId, forKey: .itemId)
            try c.encode(completed, forKey: .completed)
        case let .editItem(itemId, text, due):
            try c.encode(itemId, forKey: .itemId)
            try c.encode(text, forKey: .text)
            try c.encodeIfPresent(due, forKey: .due)
        case let .editOrganizedText(recordId, inputVersion, revision, text):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(inputVersion, forKey: .inputVersion)
            try c.encode(revision, forKey: .revision)
            try c.encode(text, forKey: .text)
        case let .reviewSummary(recordId, inputVersion, draftId, accept, acceptedChangeIds):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(inputVersion, forKey: .inputVersion)
            try c.encode(draftId, forKey: .draftId)
            try c.encode(accept, forKey: .accept)
            try c.encode(acceptedChangeIds, forKey: .acceptedChangeIds)
        case let .editSegmentText(recordId, segmentId, text):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(segmentId, forKey: .segmentId)
            try c.encode(text, forKey: .text)
        case let .setSegmentSpeaker(recordId, segmentId, speaker):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(segmentId, forKey: .segmentId)
            try c.encodeIfPresent(speaker, forKey: .speaker)
        case let .renameSpeaker(recordId, fromSpeaker, toSpeaker):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(fromSpeaker, forKey: .fromSpeaker)
            try c.encode(toSpeaker, forKey: .toSpeaker)
        case let .adoptMinuteTerm(recordId, term):
            try c.encode(recordId, forKey: .recordId)
            try c.encode(term, forKey: .term)
        case let .setAskScope(scope, recordId):
            try c.encode(scope, forKey: .scope)
            try c.encodeIfPresent(recordId, forKey: .recordId)
        case let .ask(question, scope, recordId):
            try c.encode(question, forKey: .question)
            try c.encode(scope, forKey: .scope)
            try c.encodeIfPresent(recordId, forKey: .recordId)
        case let .playback(isPlaying):
            try c.encode(isPlaying, forKey: .isPlaying)
        case let .selectPlaybackLane(lane):
            try c.encode(lane, forKey: .lane)
        case let .setPlaybackRate(rate):
            try c.encode(rate, forKey: .rate)
        case let .seek(positionMs):
            try c.encode(positionMs, forKey: .positionMs)
        case let .startCaptureMode(mode, stayOnPage):
            try c.encode(mode, forKey: .mode)
            try c.encode(stayOnPage, forKey: .stayOnPage)
        case let .captureAction(action, clockNs):
            try c.encode(action, forKey: .action)
            try c.encodeIfPresent(clockNs, forKey: .clockNs)
        case let .selectCaptureSource(source):
            try c.encode(source, forKey: .source)
        case let .setCaptureSystemAudio(enabled),
             let .setBleAutoConnect(enabled),
             let .setBeanAutoDownload(enabled):
            try c.encode(enabled, forKey: .enabled)
        case let .queueBeanRecording(fileId, prioritize):
            try c.encode(fileId, forKey: .fileId)
            try c.encode(prioritize, forKey: .prioritize)
        case let .requestLocalSpeechPrepare(recordId):
            try c.encodeIfPresent(recordId, forKey: .recordId)
        case let .resolveSpeechAndTranscribe(engine, recordId, allowCloudAudio):
            try c.encode(engine, forKey: .engine)
            try c.encodeIfPresent(recordId, forKey: .recordId)
            try c.encode(allowCloudAudio, forKey: .allowCloudAudio)
        case let .setTextSummaryConsent(consent, recordId, remember):
            try c.encode(consent, forKey: .consent)
            try c.encodeIfPresent(recordId, forKey: .recordId)
            try c.encodeIfPresent(remember, forKey: .remember)
        case let .deviceDownload(fileId):
            try c.encode(fileId, forKey: .fileId)
        case let .configureSpeech(engine, modelId):
            try c.encode(engine, forKey: .engine)
            try c.encodeIfPresent(modelId, forKey: .modelId)
        case let .prepareSpeechModel(modelId):
            try c.encode(modelId, forKey: .modelId)
        case let .setMeetingAudioPolicy(policy):
            try c.encode(policy, forKey: .policy)
        case let .configureProvider(
            apiKey, deepseekApiKey, doubaoApiKey, clearDoubaoApiKey, asrProvider, asrModel, llmProvider,
            model, enableThinking, qwenWorkspaceId, asrEndpoint, chatEndpoint
        ):
            try c.encodeIfPresent(apiKey, forKey: .apiKey)
            try c.encodeIfPresent(deepseekApiKey, forKey: .deepseekApiKey)
            try c.encodeIfPresent(doubaoApiKey, forKey: .doubaoApiKey)
            try c.encodeIfPresent(clearDoubaoApiKey, forKey: .clearDoubaoApiKey)
            try c.encodeIfPresent(asrProvider, forKey: .asrProvider)
            try c.encodeIfPresent(asrModel, forKey: .asrModel)
            try c.encodeIfPresent(llmProvider, forKey: .llmProvider)
            try c.encode(model, forKey: .model)
            try c.encodeIfPresent(enableThinking, forKey: .enableThinking)
            try c.encodeIfPresent(qwenWorkspaceId, forKey: .qwenWorkspaceId)
            try c.encodeIfPresent(asrEndpoint, forKey: .asrEndpoint)
            try c.encodeIfPresent(chatEndpoint, forKey: .chatEndpoint)
        case let .clearProviderCredential(provider):
            try c.encodeIfPresent(provider, forKey: .provider)
        case let .retryProviderCredentials(authorize):
            try c.encode(authorize, forKey: .authorize)
        case let .setLocalAudioRetentionDays(days):
            try c.encode(days, forKey: .days)
        case let .configureLibraryBackup(intervalDays, keepCount, includeAudio):
            try c.encode(intervalDays, forKey: .intervalDays)
            try c.encode(keepCount, forKey: .keepCount)
            try c.encode(includeAudio, forKey: .includeAudio)
        case let .confirmLibraryRestore(token):
            try c.encode(token, forKey: .token)
        case let .deleteLibraryBackup(id):
            try c.encode(id, forKey: .id)
        case let .configureInboxSync(enabled, inboxDir):
            try c.encode(enabled, forKey: .enabled)
            try c.encodeIfPresent(inboxDir, forKey: .inboxDir)
        case let .ackInboxOutboxExport(fileName, error):
            try c.encode(fileName, forKey: .fileName)
            try c.encodeIfPresent(error, forKey: .error)
        }
    }
}
