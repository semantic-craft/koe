import Foundation

public enum KoeAccessibilityID {
    private static func token(_ raw: String) -> String {
        guard !raw.isEmpty else { return "%empty" }
        var encoded = ""
        encoded.reserveCapacity(raw.utf8.count)
        for scalar in raw.unicodeScalars {
            let v = scalar.value
            let isSafeASCII = (v >= 0x30 && v <= 0x39)
                || (v >= 0x41 && v <= 0x5A)
                || (v >= 0x61 && v <= 0x7A)
                || v == 0x2D
                || v == 0x5F
            let isSafeUnicode = v > 0x7F
                && !scalar.properties.isWhitespace
                && !scalar.properties.isDefaultIgnorableCodePoint
                && scalar.properties.generalCategory != .control
            if isSafeASCII || isSafeUnicode {
                encoded.unicodeScalars.append(scalar)
            } else {
                for byte in String(scalar).utf8 {
                    let hi = byte >> 4
                    let lo = byte & 0x0F
                    encoded.append("%")
                    encoded.append(hexDigit(hi))
                    encoded.append(hexDigit(lo))
                }
            }
        }
        return encoded
    }

    private static func hexDigit(_ nibble: UInt8) -> Character {
        let code: UInt8 = nibble < 10 ? (0x30 + nibble) : (0x41 + nibble - 10)
        return Character(UnicodeScalar(code))
    }

    public enum Sidebar {
        public static let container = "koe.sidebar.container"
        public static let versionButton = "koe.sidebar.version-button"
        public static let beanDockButton = "koe.sidebar.bean-dock"
        public static let djiDockButton = "koe.sidebar.dji-dock"

        public static func navItem(_ section: String) -> String {
            "koe.sidebar.nav.\(section)"
        }
    }

    public enum Workspace {
        public static let root = "koe.workspace.root"
        public static let toolbar = "koe.workspace.toolbar"
        public static let backButton = "koe.workspace.back"
        public static let sectionTitle = "koe.workspace.section-title"
        public static let askRecordButton = "koe.workspace.ask-record"
        public static let exportRecordButton = "koe.workspace.export-record"
        public static let errorBanner = "koe.workspace.error-banner"
        public static let errorDismissButton = "koe.workspace.error-dismiss"
        public static let noticeBanner = "koe.workspace.notice-banner"
        public static let undoTrashBar = "koe.workspace.undo-trash-bar"
        public static let undoTrashRestoreButton = "koe.workspace.undo-trash-restore"
        public static let undoTrashDismissButton = "koe.workspace.undo-trash-dismiss"
    }

    public enum Today {
        public static let page = "koe.today.page"
        public static let sourceStrip = "koe.today.source-strip"
        public static let sourceTitleButton = "koe.today.source-title"
        public static let beanGuideButton = "koe.today.bean-guide"
        public static let djiGuideButton = "koe.today.dji-guide"
        public static let startQuickNoteButton = "koe.today.start-quick-note"
        public static let startAllDayButton = "koe.today.start-all-day"
        public static let startMeetingButton = "koe.today.start-meeting"
        public static let timelineSection = "koe.today.timeline"
        public static let timelineLatestButton = "koe.today.timeline-latest"
        public static let timelineViewRecordsButton = "koe.today.timeline-view-records"
        public static let pendingActionsSection = "koe.today.pending-actions"
        public static let viewAllTasksButton = "koe.today.view-all-tasks"

        public static func timelineRow(_ recordId: String) -> String {
            "koe.today.timeline-row.\(recordId)"
        }

        public static func timelinePromoteButton(_ recordId: String) -> String {
            "koe.today.timeline-promote.\(recordId)"
        }

        public static func pendingTaskAction(_ itemId: String) -> String {
            "koe.today.pending-task-action.\(itemId)"
        }
    }

    public enum QuickNote {
        public static let page = "koe.quick-note.page"
        public static let captureToggleButton = "koe.quick-note.capture-toggle"
        public static let filterAll = "koe.quick-note.filter.all"
        public static let filterInbox = "koe.quick-note.filter.inbox"
        public static let inspector = "koe.quick-note.inspector"
        public static let askButton = "koe.quick-note.ask"
        public static let openDetailButton = "koe.quick-note.open-detail"
        public static let existingProjectsMenu = "koe.quick-note.existing-projects"
        public static let projectField = "koe.quick-note.project-field"
        public static let assignProjectButton = "koe.quick-note.assign-project"
        public static let moveToInboxButton = "koe.quick-note.move-to-inbox"
        public static let exportButton = "koe.quick-note.export"
        public static let exportIncludeAnalysisToggle = "koe.quick-note.export-include-analysis"
        public static let exportIncludeSourcesToggle = "koe.quick-note.export-include-sources"
        public static let exportConfirmButton = "koe.quick-note.export-confirm"
        public static let summarizeButton = "koe.quick-note.summarize"
        public static let createTaskFromFirstSegmentButton = "koe.quick-note.create-task-first"
        public static let saveMemoryFromFirstSegmentButton = "koe.quick-note.save-memory-first"

        public static func filterProject(_ name: String) -> String {
            "koe.quick-note.filter.project.\(KoeAccessibilityID.token(name))"
        }

        public static func card(_ recordId: String) -> String {
            "koe.quick-note.card.\(recordId)"
        }

        public static func segmentRow(_ segmentId: String) -> String {
            "koe.quick-note.segment.\(segmentId)"
        }
    }

    public enum AllDay {
        public static let page = "koe.all-day.page"
        public static let startButton = "koe.all-day.start"
        public static let pauseButton = "koe.all-day.pause"
        public static let resumeButton = "koe.all-day.resume"
        public static let endButton = "koe.all-day.end"
        public static let exportButton = "koe.all-day.export"
        public static let exportIncludeAnalysisToggle = "koe.all-day.export-include-analysis"
        public static let exportIncludeSourcesToggle = "koe.all-day.export-include-sources"
        public static let exportConfirmButton = "koe.all-day.export-confirm"
        public static let timelineSection = "koe.all-day.timeline"
        public static let dailyRollupCard = "koe.all-day.daily-rollup"
        public static let generateDailyRollupButton = "koe.all-day.generate-daily-rollup"

        public static func datePill(_ date: String) -> String {
            "koe.all-day.date.\(date)"
        }

        public static func eventCard(_ spanId: String) -> String {
            "koe.all-day.event.\(spanId)"
        }

        public static func eventOpenSourceButton(_ spanId: String) -> String {
            "koe.all-day.event-open-source.\(spanId)"
        }

        public static func sliceChip(_ sliceId: String) -> String {
            "koe.all-day.slice.\(sliceId)"
        }

        public static func reviewTab(_ tab: String) -> String {
            "koe.all-day.review-tab.\(tab)"
        }
    }

    public enum LiveMinutes {
        public static let page = "live-minutes-page"
        public static let startButton = "koe.live-minutes.start"
        public static let markHighlightButton = "koe.live-minutes.mark-highlight"
        public static let summarizeButton = "koe.live-minutes.summarize"
        public static let askButton = "koe.live-minutes.ask"
        public static let openDetailButton = "koe.live-minutes.open-detail"
        public static let exportButton = "koe.live-minutes.export"
        public static let exportIncludeAnalysisToggle = "koe.live-minutes.export-include-analysis"
        public static let exportIncludeSourcesToggle = "koe.live-minutes.export-include-sources"
        public static let exportConfirmButton = "koe.live-minutes.export-confirm"
        public static let coverageSlot = "koe.live-minutes.coverage-slot"
        public static let coverageTranscriptCard = "koe.live-minutes.coverage-transcript"
        public static let coverageMinutesCard = "koe.live-minutes.coverage-minutes"
        public static let coverageConsolidationCard = "koe.live-minutes.coverage-consolidation"
        public static let openSettingsButton = "koe.live-minutes.open-settings"

        public static func actionButton(_ action: String) -> String {
            "koe.live-minutes.action.\(action)"
        }

        public static func pastMeetingCard(_ recordId: String) -> String {
            "koe.live-minutes.past-meeting.\(recordId)"
        }

        public static func narrowPaneTab(_ pane: String) -> String {
            "koe.live-minutes.narrow-pane.\(pane)"
        }

        public static func stageTab(_ stage: String) -> String {
            "koe.live-minutes.stage-tab.\(stage)"
        }

        public static func segmentRow(_ segmentId: String) -> String {
            "koe.live-minutes.segment.\(segmentId)"
        }
    }

    public enum Capture {
        public static let activeBar = "active-capture-bar"
        public static let activeBarLiveMinutesButton = "koe.capture.active-bar.live-minutes"
        public static let activeBarMarkButton = "koe.capture.active-bar.mark"
        public static let activeBarMoreMenu = "koe.capture.active-bar.more"
        public static let liveCaptionBar = "live-caption-bar"
        public static let liveCaptionText = "live-caption-text"
        public static let liveCaptionOpenRecordButton = "koe.capture.live-caption.open-record"
        public static let settingsContainer = "koe.capture.settings"
        public static let autoPriorityButton = "koe.capture.source.auto"
        public static let beanSourceCard = "koe.capture.source.bean"
        public static let djiSourceCard = "koe.capture.source.dji"
        public static let systemDefaultSourceCard = "koe.capture.source.system-default"
        public static let systemAudioToggle = "koe.capture.system-audio-toggle"
        public static let djiDisclosure = "koe.capture.dji-disclosure"
        public static let offlineFilesCountBadge = "koe.capture.offline-files-count"
        public static let offlineFilesRefreshButton = "koe.capture.offline-files.refresh"
        public static let offlineFilesDownloadAllButton = "koe.capture.offline-files.download-all"
        public static let connectBeanButton = "koe.capture.connect-bean"
        public static let revealAudioFolderButton = "koe.capture.reveal-audio-folder"

        public static func activeBarAction(_ action: String) -> String {
            "koe.capture.active-bar.action.\(action)"
        }

        public static func macInputCard(_ sourceKey: String) -> String {
            "koe.capture.source.input.\(KoeAccessibilityID.token(sourceKey))"
        }

        public static func offlineFileRow(_ fileId: UInt32) -> String {
            "koe.capture.offline-file.\(fileId)"
        }

        public static func offlineFileAction(_ fileId: UInt32) -> String {
            "koe.capture.offline-file-action.\(fileId)"
        }
    }

    public enum Records {
        public static let page = "koe.records.page"
        public static let importButton = "koe.records.import"
        public static let trashButton = "koe.records.trash"
        public static let manageButton = "koe.records.manage"
        public static let searchField = "koe.records.search-field"
        public static let searchClearButton = "koe.records.search-clear"
        public static let projectFilterMenu = "koe.records.project-filter"
        public static let sortOrderMenu = "koe.records.sort-order"
        public static let summaryMeta = "koe.records.summary-meta"
        public static let openWorkspaceButton = "koe.records.open-workspace"
        public static let loadOlderButton = "koe.records.load-older"
        public static let selectionStrip = "koe.records.selection-strip"
        public static let selectAllButton = "koe.records.select-all"
        public static let clearSelectionButton = "koe.records.clear-selection"
        public static let batchBar = "koe.records.batch-bar"
        public static let batchAssignProjectButton = "koe.records.batch-assign-project"
        public static let batchArchiveButton = "koe.records.batch-archive"
        public static let batchExportButton = "koe.records.batch-export"
        public static let batchTrashButton = "koe.records.batch-trash"
        public static let projectPickerPopover = "koe.records.project-picker"
        public static let projectPickerField = "koe.records.project-picker.field"
        public static let projectPickerSubmitButton = "koe.records.project-picker.submit"
        public static let projectPickerClearButton = "koe.records.project-picker.clear"

        public static func filterPill(_ category: String) -> String {
            "koe.records.filter.\(category)"
        }

        public static func row(_ id: String) -> String {
            "koe.records.row.\(id)"
        }

        public static func rowSelectCheckbox(_ id: String) -> String {
            "koe.records.row-select.\(id)"
        }

        public static func rowRenameField(_ id: String) -> String {
            "koe.records.row-rename-field.\(id)"
        }

        public static func rowRenameSaveButton(_ id: String) -> String {
            "koe.records.row-rename-save.\(id)"
        }

        public static func rowRenameCancelButton(_ id: String) -> String {
            "koe.records.row-rename-cancel.\(id)"
        }

        public static func rowActionRename(_ id: String) -> String {
            "koe.records.row-action-rename.\(id)"
        }

        public static func rowActionProject(_ id: String) -> String {
            "koe.records.row-action-project.\(id)"
        }

        public static func rowActionArchive(_ id: String) -> String {
            "koe.records.row-action-archive.\(id)"
        }

        public static func rowActionTrash(_ id: String) -> String {
            "koe.records.row-action-trash.\(id)"
        }

        public static func searchHitRow(_ id: String) -> String {
            "koe.records.search-hit.\(id)"
        }

        public static func searchHitSelectCheckbox(_ id: String) -> String {
            "koe.records.search-hit-select.\(id)"
        }

        public static func projectPickerOption(_ name: String) -> String {
            "koe.records.project-picker.option.\(KoeAccessibilityID.token(name))"
        }
    }

    public enum RecordDetail {
        public static let reviewWritingButton = "koe.record-detail.review-writing"
        public static let processPendingButton = "koe.record-detail.process-pending"
        public static let nextPendingButton = "koe.record-detail.next-pending"
        public static let nextStepsButton = "koe.record-detail.next-steps"
        public static let chapterButton = "koe.record-detail.chapter"
        public static let citationButton = "koe.record-detail.citation"
        public static let page = "koe.record-detail.page"
        public static let highlightBar = "record-detail-highlight-bar"
        public static let titleField = "koe.record-detail.title-field"
        public static let titleSaveButton = "koe.record-detail.title-save"
        public static let titleCancelButton = "koe.record-detail.title-cancel"
        public static let renameButton = "koe.record-detail.rename"
        public static let promoteToMeetingButton = "koe.record-detail.promote-meeting"
        public static let archiveToggleButton = "koe.record-detail.archive-toggle"
        public static let trashButton = "koe.record-detail.trash"
        public static let djiBackupMenu = "koe.record-detail.dji-backup-menu"
        public static let playTx1Button = "koe.record-detail.play-tx1"
        public static let playTx2Button = "koe.record-detail.play-tx2"
        public static let summarizeButton = "koe.record-detail.summarize"
        public static let inspector = "koe.record-detail.inspector"

        public static func highlightChip(_ segmentId: String) -> String {
            "record-detail-highlight-chip-\(segmentId)"
        }

        public static func tab(_ key: String) -> String {
            "koe.record-detail.tab.\(key)"
        }

        public static func inspectorTaskAcceptButton(_ itemId: String) -> String {
            "koe.record-detail.inspector-task-accept.\(itemId)"
        }

        public static func inspectorTaskDismissButton(_ itemId: String) -> String {
            "koe.record-detail.inspector-task-dismiss.\(itemId)"
        }

        public static func inspectorTaskCompleteButton(_ itemId: String) -> String {
            "koe.record-detail.inspector-task-complete.\(itemId)"
        }

        public static func inspectorMemoryActionButton(_ itemId: String) -> String {
            "koe.record-detail.inspector-memory-action.\(itemId)"
        }
    }

    public enum Transcript {
        public static let container = "koe.transcript.container"
        public static let staleBanner = "koe.transcript.stale-banner"
        public static let resummarizeButton = "koe.transcript.resummarize"
        public static let transcribeEmptyButton = "koe.transcript.transcribe-empty"
        public static let retranscribeButton = "koe.transcript.retranscribe"
        public static let batchSpeakerField = "koe.transcript.batch-speaker-field"
        public static let batchSpeakerSaveButton = "koe.transcript.batch-speaker-save"
        public static let batchSpeakerCancelButton = "koe.transcript.batch-speaker-cancel"

        public static func speakerChip(_ name: String) -> String {
            "koe.transcript.speaker.\(KoeAccessibilityID.token(name))"
        }

        public static func mergeSpeakerButton(_ name: String) -> String {
            "koe.transcript.merge-speaker.\(KoeAccessibilityID.token(name))"
        }

        public static func segmentCard(_ segmentId: String) -> String {
            "koe.transcript.segment.\(segmentId)"
        }

        public static func segmentTimestampButton(_ segmentId: String) -> String {
            "koe.transcript.segment-time.\(segmentId)"
        }

        public static func segmentSpeakerButton(_ segmentId: String) -> String {
            "koe.transcript.segment-speaker.\(segmentId)"
        }

        public static func segmentMenu(_ segmentId: String) -> String {
            "koe.transcript.segment-menu.\(segmentId)"
        }

        public static func segmentEditButton(_ segmentId: String) -> String {
            "koe.transcript.segment-edit.\(segmentId)"
        }

        public static func segmentAnnotateSpeakerButton(_ segmentId: String) -> String {
            "koe.transcript.segment-annotate-speaker.\(segmentId)"
        }

        public static func segmentTextField(_ segmentId: String) -> String {
            "koe.transcript.segment-text-field.\(segmentId)"
        }

        public static func segmentTextSaveButton(_ segmentId: String) -> String {
            "koe.transcript.segment-text-save.\(segmentId)"
        }

        public static func segmentTextCancelButton(_ segmentId: String) -> String {
            "koe.transcript.segment-text-cancel.\(segmentId)"
        }

        public static func segmentRestoreOriginalButton(_ segmentId: String) -> String {
            "koe.transcript.segment-restore.\(segmentId)"
        }

        public static func segmentSpeakerField(_ segmentId: String) -> String {
            "koe.transcript.segment-speaker-field.\(segmentId)"
        }

        public static func segmentSpeakerSaveButton(_ segmentId: String) -> String {
            "koe.transcript.segment-speaker-save.\(segmentId)"
        }

        public static func segmentSpeakerClearButton(_ segmentId: String) -> String {
            "koe.transcript.segment-speaker-clear.\(segmentId)"
        }

        public static func segmentSpeakerCancelButton(_ segmentId: String) -> String {
            "koe.transcript.segment-speaker-cancel.\(segmentId)"
        }

        public static func segmentSpeakerQuickPick(_ segmentId: String, speaker: String) -> String {
            "koe.transcript.segment-speaker-pick.\(segmentId).\(KoeAccessibilityID.token(speaker))"
        }
    }

    public enum Player {
        public static let bar = "koe.player.bar"
        public static let playPauseButton = "koe.player.play-pause"
        public static let skipBackwardButton = "koe.player.skip-backward"
        public static let skipForwardButton = "koe.player.skip-forward"
        public static let speedButton = "koe.player.speed"
        public static let openRecordButton = "koe.player.open-record"
        public static let lanePicker = "koe.player.lane-picker"
        public static let seekSlider = "koe.player.seek-slider"
    }

    public enum Ask {
        public static let page = "koe.ask.page"
        public static let scopeAllButton = "koe.ask.scope.all"
        public static let scopeRecordPicker = "koe.ask.scope.picker"
        public static let inputField = "koe.ask.input-field"
        public static let sendButton = "koe.ask.send"
        public static let pendingIndicator = "koe.ask.pending"
        public static let sourcesPanel = "koe.ask.sources-panel"

        public static func scopeRecordButton(_ recordId: String) -> String {
            "koe.ask.scope.record.\(recordId)"
        }

        public static func message(_ messageId: String) -> String {
            "koe.ask.message.\(messageId)"
        }

        public static func copyMessageButton(_ messageId: String) -> String {
            "koe.ask.copy.\(token(messageId))"
        }
    }

    public enum Review {
        public static let page = "koe.review.page"
        public static let tabPicker = "koe.review.tab-picker"
        public static let taskFilterPicker = "koe.review.task-filter"
        public static let taskList = "koe.review.task-list"
        public static let memoryShowDismissedToggle = "koe.review.memory-show-dismissed"
        public static let memoryList = "koe.review.memory-list"
        public static let itemEditor = "koe.review.item-editor"
        public static let itemEditorTextField = "koe.review.item-editor.text"
        public static let itemEditorDueField = "koe.review.item-editor.due"
        public static let itemEditorCancelButton = "koe.review.item-editor.cancel"
        public static let itemEditorSaveButton = "koe.review.item-editor.save"

        public static func taskRow(_ itemId: String) -> String {
            "koe.review.task.\(itemId)"
        }

        public static func taskCompleteButton(_ itemId: String) -> String {
            "koe.review.task-complete.\(itemId)"
        }

        public static func taskAcceptButton(_ itemId: String) -> String {
            "koe.review.task-accept.\(itemId)"
        }

        public static func taskDismissButton(_ itemId: String) -> String {
            "koe.review.task-dismiss.\(itemId)"
        }

        public static func taskRestoreButton(_ itemId: String) -> String {
            "koe.review.task-restore.\(itemId)"
        }

        public static func taskEditButton(_ itemId: String) -> String {
            "koe.review.task-edit.\(itemId)"
        }

        public static func memoryRow(_ itemId: String) -> String {
            "koe.review.memory.\(itemId)"
        }

        public static func memoryAcceptButton(_ itemId: String) -> String {
            "koe.review.memory-accept.\(itemId)"
        }

        public static func memoryDismissButton(_ itemId: String) -> String {
            "koe.review.memory-dismiss.\(itemId)"
        }

        public static func memoryRestoreButton(_ itemId: String) -> String {
            "koe.review.memory-restore.\(itemId)"
        }

        public static func memoryMenu(_ itemId: String) -> String {
            "koe.review.memory-menu.\(itemId)"
        }

        public static func workspaceItemRow(_ itemId: String) -> String {
            "koe.review.workspace-item.\(itemId)"
        }

        public static func workspaceItemCompleteButton(_ itemId: String) -> String {
            "koe.review.workspace-item-complete.\(itemId)"
        }

        public static func workspaceItemAcceptButton(_ itemId: String) -> String {
            "koe.review.workspace-item-accept.\(itemId)"
        }

        public static func workspaceItemDismissButton(_ itemId: String) -> String {
            "koe.review.workspace-item-dismiss.\(itemId)"
        }
    }

    public enum Settings {
        public static let page = "koe.settings.page"
        public static let tabPicker = "koe.settings.tab-picker"
        public static let restoreDefaultButton = "koe.settings.restore-default"
        public static let saveModelsButton = "koe.settings.save-models"
        public static let exportDiagnosticsButton = "koe.settings.export-diagnostics"
        public static let retentionDaysPicker = "koe.settings.retention-days"
        public static let inboxIngestedBadge = "koe.settings.inbox-ingested-count"
        public static let inboxPendingBadge = "koe.settings.inbox-pending-count"
        public static let inboxAccessBadge = "koe.settings.inbox-access-status"
        public static let inboxSelectDirButton = "koe.settings.inbox-select-dir"
        public static let inboxPollNowButton = "koe.settings.inbox-poll-now"
        public static let inboxSyncToggle = "koe.settings.inbox-sync-toggle"
        public static let speechCard = "koe.settings.speech.card"
        public static let speechEnginePicker = "koe.settings.speech.engine-picker"
        public static let speechCloudUploadToggle = "koe.settings.speech.cloud-upload-toggle"
        public static let speechQwenProviderButton = "koe.settings.speech.provider-qwen"
        public static let speechDeepseekProviderButton = "koe.settings.speech.provider-deepseek"
        public static let speechDoubaoModelPicker = "koe.settings.speech.doubao-model"
        public static let speechDoubaoProviderButton = "koe.settings.speech.provider-doubao"
        public static let credentialsCard = "koe.settings.credentials.card"
        public static let credentialsRetryButton = "koe.settings.credentials.retry"
        public static let credentialsAdvancedDisclosure = "koe.settings.credentials.advanced-disclosure"
        public static let credentialsCustomChatEndpointField = "koe.settings.credentials.custom-chat-endpoint"
        public static let credentialsCustomAsrEndpointField = "koe.settings.credentials.custom-asr-endpoint"
        public static let credentialsQwenApiKeyField = "koe.settings.credentials.qwen-api-key"
        public static let credentialsQwenClearButton = "koe.settings.credentials.qwen-clear"
        public static let credentialsQwenWorkspaceField = "koe.settings.credentials.qwen-workspace-id"
        public static let credentialsDeepseekApiKeyField = "koe.settings.credentials.deepseek-api-key"
        public static let credentialsDoubaoApiKeyField = "koe.settings.credentials.doubao-api-key"
        public static let credentialsDeepseekClearButton = "koe.settings.credentials.deepseek-clear"
        public static let credentialsDoubaoClearButton = "koe.settings.credentials.doubao-clear"
        public static let textServiceCard = "koe.settings.text-service.card"
        public static let textServiceProviderPicker = "koe.settings.text-service.provider-picker"
        public static let textServiceCustomModelField = "koe.settings.text-service.custom-model"
        public static let textServiceCustomEndpointField = "koe.settings.text-service.custom-endpoint"
        public static let textServiceThinkingToggle = "koe.settings.text-service.thinking-toggle"
        public static let appUpdateCard = "koe.settings.app-update.card"
        public static let appUpdateCheckButton = "koe.settings.app-update.check"
        public static let appUpdateDownloadButton = "koe.settings.app-update.download"
        public static let appUpdateReleaseNotesButton = "koe.settings.app-update.release-notes"

        public static func presetChip(_ presetId: String) -> String {
            "koe.settings.preset.\(presetId)"
        }

        public static func speechQwenModelOption(_ modelId: String) -> String {
            "koe.settings.speech.qwen-model.\(modelId)"
        }

        public static func speechOfflineModelRow(_ modelId: String) -> String {
            "koe.settings.speech.offline-model.\(modelId)"
        }

        public static func speechOfflineModelAction(_ modelId: String) -> String {
            "koe.settings.speech.offline-model-action.\(modelId)"
        }

        public static func textServiceLlmOption(_ modelId: String) -> String {
            "koe.settings.text-service.llm-model.\(modelId)"
        }
    }

    public enum Trash {
        public static let page = "koe.trash.page"
        public static let emptyTrashButton = "koe.trash.empty"
        public static let confirmPurgeButton = "koe.trash.confirm-purge"
        public static let confirmEmptyTrashButton = "koe.trash.confirm-empty"

        public static func row(_ recordId: String) -> String {
            "koe.trash.row.\(recordId)"
        }

        public static func restoreButton(_ recordId: String) -> String {
            "koe.trash.restore.\(recordId)"
        }

        public static func purgeButton(_ recordId: String) -> String {
            "koe.trash.purge.\(recordId)"
        }
    }

    public enum Device {
        public static let beanConnectButton = "koe.device.bean.connect"
        public static let beanSelectButton = "koe.device.bean.select"
        public static let beanFilesButton = "koe.device.bean.files"
        public static let beanPopover = "koe.device.bean.popover"
        public static let beanMacUseToggle = "koe.device.bean.mac-use-toggle"
        public static let beanAutoConnectToggle = "koe.device.bean.auto-connect-toggle"
        public static let connectGuideSheet = "koe.device.connect-guide.sheet"
        public static let connectGuideLaterButton = "koe.device.connect-guide.later"
        public static let connectGuidePrimaryButton = "koe.device.connect-guide.primary"
        public static let onboardingSkipButton = "koe.device.onboarding.skip"
        public static let onboardingNextButton = "koe.device.onboarding.next"
    }

    public enum Dji {
        public static let sidebarStatusButton = "koe.dji.sidebar-status"
        public static let popover = "koe.dji.popover"
        public static let selectSourceButton = "koe.dji.select-source"
        public static let openCaptureButton = "koe.dji.open-capture"
        public static let txQuickNoteSyncToggle = "koe.dji.tx-quick-note-sync-toggle"
        public static let cleanConfirmSheet = "koe.dji.clean-confirm.sheet"
        public static let cleanConfirmCancelButton = "koe.dji.clean-confirm.cancel"
        public static let cleanConfirmNextButton = "koe.dji.clean-confirm.next"
        public static let cleanConfirmExecuteButton = "koe.dji.clean-confirm.execute"
        public static let settingsDisclosure = "koe.dji.settings.disclosure"
        public static let autoImportToggle = "koe.dji.settings.auto-import-toggle"
        public static let autoStereoToggle = "koe.dji.settings.auto-stereo-toggle"
        public static let moreReceiverDisclosure = "koe.dji.settings.more-receiver-disclosure"
        public static let channelModeResetMonoButton = "koe.dji.settings.channel-mode-reset-mono"
        public static let channelModePicker = "koe.dji.settings.channel-mode-picker"
        public static let safetyTrackToggle = "koe.dji.settings.safety-track-toggle"
        public static let primaryTxSlotPicker = "koe.dji.settings.primary-tx-slot-picker"
        public static let noiseCancellationPicker = "koe.dji.settings.noise-cancellation-picker"
        public static let micLedPrivacyToggle = "koe.dji.settings.mic-led-privacy-toggle"
        public static let txFloat32Toggle = "koe.dji.settings.tx-float32-toggle"
        public static let txAutoRecordModePicker = "koe.dji.settings.tx-auto-record-picker"
        public static let txLowBatteryAutoRecordToggle = "koe.dji.settings.tx-low-battery-toggle"

        public static func transmitterCard(_ slot: Int) -> String {
            "koe.dji.transmitter.\(slot + 1)"
        }

        public static func volumeRow(_ volumeId: String) -> String {
            "koe.dji.volume.\(volumeId)"
        }

        public static func volumeImportButton(_ volumeId: String) -> String {
            "koe.dji.volume-import.\(volumeId)"
        }

        public static func volumeCleanButton(_ volumeId: String) -> String {
            "koe.dji.volume-clean.\(volumeId)"
        }

        public static func txRemoteRecordButton(_ slot: Int) -> String {
            "koe.dji.settings.tx-remote-record.\(slot + 1)"
        }
    }

    public enum MenuBar {
        public static let statusButton = "koe.menubar.status"
    }

    public enum Common {
        public static let emptyState = "koe.common.empty-state"

        public static func sourceLink(recordId: String, segmentId: String) -> String {
            "koe.common.source-link.\(recordId).\(segmentId)"
        }
    }

    public static let allStaticIDs: [String] = [
        Sidebar.container,
        Sidebar.versionButton,
        Sidebar.beanDockButton,
        Sidebar.djiDockButton,
        Workspace.root,
        Workspace.toolbar,
        Workspace.backButton,
        Workspace.sectionTitle,
        Workspace.askRecordButton,
        Workspace.exportRecordButton,
        Workspace.errorBanner,
        Workspace.errorDismissButton,
        Workspace.noticeBanner,
        Workspace.undoTrashBar,
        Workspace.undoTrashRestoreButton,
        Workspace.undoTrashDismissButton,
        Today.page,
        Today.sourceStrip,
        Today.sourceTitleButton,
        Today.beanGuideButton,
        Today.djiGuideButton,
        Today.startQuickNoteButton,
        Today.startAllDayButton,
        Today.startMeetingButton,
        Today.timelineSection,
        Today.timelineLatestButton,
        Today.timelineViewRecordsButton,
        Today.pendingActionsSection,
        Today.viewAllTasksButton,
        QuickNote.page,
        QuickNote.captureToggleButton,
        QuickNote.filterAll,
        QuickNote.filterInbox,
        QuickNote.inspector,
        QuickNote.askButton,
        QuickNote.openDetailButton,
        QuickNote.existingProjectsMenu,
        QuickNote.projectField,
        QuickNote.assignProjectButton,
        QuickNote.moveToInboxButton,
        QuickNote.exportButton,
        QuickNote.exportIncludeAnalysisToggle,
        QuickNote.exportIncludeSourcesToggle,
        QuickNote.exportConfirmButton,
        QuickNote.summarizeButton,
        QuickNote.createTaskFromFirstSegmentButton,
        QuickNote.saveMemoryFromFirstSegmentButton,
        AllDay.page,
        AllDay.startButton,
        AllDay.pauseButton,
        AllDay.resumeButton,
        AllDay.endButton,
        AllDay.exportButton,
        AllDay.exportIncludeAnalysisToggle,
        AllDay.exportIncludeSourcesToggle,
        AllDay.exportConfirmButton,
        AllDay.timelineSection,
        AllDay.dailyRollupCard,
        AllDay.generateDailyRollupButton,
        LiveMinutes.page,
        LiveMinutes.startButton,
        LiveMinutes.markHighlightButton,
        LiveMinutes.summarizeButton,
        LiveMinutes.askButton,
        LiveMinutes.openDetailButton,
        LiveMinutes.exportButton,
        LiveMinutes.exportIncludeAnalysisToggle,
        LiveMinutes.exportIncludeSourcesToggle,
        LiveMinutes.exportConfirmButton,
        LiveMinutes.coverageSlot,
        LiveMinutes.coverageTranscriptCard,
        LiveMinutes.coverageMinutesCard,
        LiveMinutes.coverageConsolidationCard,
        LiveMinutes.openSettingsButton,
        Capture.activeBar,
        Capture.activeBarLiveMinutesButton,
        Capture.activeBarMarkButton,
        Capture.activeBarMoreMenu,
        Capture.liveCaptionBar,
        Capture.liveCaptionText,
        Capture.liveCaptionOpenRecordButton,
        Capture.settingsContainer,
        Capture.autoPriorityButton,
        Capture.beanSourceCard,
        Capture.djiSourceCard,
        Capture.systemDefaultSourceCard,
        Capture.systemAudioToggle,
        Capture.djiDisclosure,
        Capture.offlineFilesCountBadge,
        Capture.offlineFilesRefreshButton,
        Capture.offlineFilesDownloadAllButton,
        Capture.connectBeanButton,
        Capture.revealAudioFolderButton,
        Records.page,
        Records.importButton,
        Records.trashButton,
        Records.manageButton,
        Records.searchField,
        Records.searchClearButton,
        Records.projectFilterMenu,
        Records.sortOrderMenu,
        Records.summaryMeta,
        Records.openWorkspaceButton,
        Records.loadOlderButton,
        Records.selectionStrip,
        Records.selectAllButton,
        Records.clearSelectionButton,
        Records.batchBar,
        Records.batchAssignProjectButton,
        Records.batchArchiveButton,
        Records.batchExportButton,
        Records.batchTrashButton,
        Records.projectPickerPopover,
        Records.projectPickerField,
        Records.projectPickerSubmitButton,
        Records.projectPickerClearButton,
        RecordDetail.nextPendingButton,
        RecordDetail.processPendingButton,
        RecordDetail.reviewWritingButton,
        RecordDetail.nextStepsButton,
        RecordDetail.chapterButton,
        RecordDetail.citationButton,
        RecordDetail.page,
        RecordDetail.highlightBar,
        RecordDetail.titleField,
        RecordDetail.titleSaveButton,
        RecordDetail.titleCancelButton,
        RecordDetail.renameButton,
        RecordDetail.promoteToMeetingButton,
        RecordDetail.archiveToggleButton,
        RecordDetail.trashButton,
        RecordDetail.djiBackupMenu,
        RecordDetail.playTx1Button,
        RecordDetail.playTx2Button,
        RecordDetail.summarizeButton,
        RecordDetail.inspector,
        Transcript.container,
        Transcript.staleBanner,
        Transcript.resummarizeButton,
        Transcript.transcribeEmptyButton,
        Transcript.retranscribeButton,
        Transcript.batchSpeakerField,
        Transcript.batchSpeakerSaveButton,
        Transcript.batchSpeakerCancelButton,
        Player.bar,
        Player.playPauseButton,
        Player.skipBackwardButton,
        Player.skipForwardButton,
        Player.speedButton,
        Player.openRecordButton,
        Player.lanePicker,
        Player.seekSlider,
        Ask.page,
        Ask.scopeAllButton,
        Ask.scopeRecordPicker,
        Ask.inputField,
        Ask.sendButton,
        Ask.pendingIndicator,
        Ask.sourcesPanel,
        Review.page,
        Review.tabPicker,
        Review.taskFilterPicker,
        Review.taskList,
        Review.memoryShowDismissedToggle,
        Review.memoryList,
        Review.itemEditor,
        Review.itemEditorTextField,
        Review.itemEditorDueField,
        Review.itemEditorCancelButton,
        Review.itemEditorSaveButton,
        Settings.page,
        Settings.tabPicker,
        Settings.restoreDefaultButton,
        Settings.saveModelsButton,
        Settings.exportDiagnosticsButton,
        Settings.retentionDaysPicker,
        Settings.inboxIngestedBadge,
        Settings.inboxPendingBadge,
        Settings.inboxAccessBadge,
        Settings.inboxSelectDirButton,
        Settings.inboxPollNowButton,
        Settings.inboxSyncToggle,
        Settings.speechCard,
        Settings.speechEnginePicker,
        Settings.speechCloudUploadToggle,
        Settings.speechQwenProviderButton,
        Settings.speechDeepseekProviderButton,
        Settings.speechDoubaoProviderButton,
        Settings.speechDoubaoModelPicker,
        Settings.credentialsCard,
        Settings.credentialsRetryButton,
        Settings.credentialsAdvancedDisclosure,
        Settings.credentialsCustomChatEndpointField,
        Settings.credentialsCustomAsrEndpointField,
        Settings.credentialsQwenApiKeyField,
        Settings.credentialsQwenClearButton,
        Settings.credentialsQwenWorkspaceField,
        Settings.credentialsDeepseekApiKeyField,
        Settings.credentialsDoubaoApiKeyField,
        Settings.credentialsDeepseekClearButton,
        Settings.credentialsDoubaoClearButton,
        Settings.textServiceCard,
        Settings.textServiceProviderPicker,
        Settings.textServiceCustomModelField,
        Settings.textServiceCustomEndpointField,
        Settings.textServiceThinkingToggle,
        Settings.appUpdateCard,
        Settings.appUpdateCheckButton,
        Settings.appUpdateDownloadButton,
        Settings.appUpdateReleaseNotesButton,
        Trash.page,
        Trash.emptyTrashButton,
        Trash.confirmPurgeButton,
        Trash.confirmEmptyTrashButton,
        Device.beanConnectButton,
        Device.beanSelectButton,
        Device.beanFilesButton,
        Device.beanPopover,
        Device.beanMacUseToggle,
        Device.beanAutoConnectToggle,
        Device.connectGuideSheet,
        Device.connectGuideLaterButton,
        Device.connectGuidePrimaryButton,
        Device.onboardingSkipButton,
        Device.onboardingNextButton,
        Dji.sidebarStatusButton,
        Dji.popover,
        Dji.selectSourceButton,
        Dji.openCaptureButton,
        Dji.txQuickNoteSyncToggle,
        Dji.cleanConfirmSheet,
        Dji.cleanConfirmCancelButton,
        Dji.cleanConfirmNextButton,
        Dji.cleanConfirmExecuteButton,
        Dji.settingsDisclosure,
        Dji.autoImportToggle,
        Dji.autoStereoToggle,
        Dji.moreReceiverDisclosure,
        Dji.channelModeResetMonoButton,
        Dji.channelModePicker,
        Dji.safetyTrackToggle,
        Dji.primaryTxSlotPicker,
        Dji.noiseCancellationPicker,
        Dji.micLedPrivacyToggle,
        Dji.txFloat32Toggle,
        Dji.txAutoRecordModePicker,
        Dji.txLowBatteryAutoRecordToggle,
        MenuBar.statusButton,
        Common.emptyState,
    ]
}
