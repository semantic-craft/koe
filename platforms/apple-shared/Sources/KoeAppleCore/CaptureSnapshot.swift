import Foundation

public struct AudioInputSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let sourceKey: String
    public let name: String
    public let transport: String
    public let badge: String
    public let isDefault: Bool
    public let isDji: Bool

    private enum CodingKeys: String, CodingKey {
        case id, sourceKey, name, transport, badge, isDefault, isDji
    }

    public init(
        id: String,
        sourceKey: String? = nil,
        name: String,
        transport: String = "external",
        badge: String = "音频输入",
        isDefault: Bool = false,
        isDji: Bool = false
    ) {
        self.id = id
        self.sourceKey = sourceKey ?? "input:\(id)"
        self.name = name
        self.transport = transport
        self.badge = badge
        self.isDefault = isDefault
        self.isDji = isDji
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let decodedId = try c.decode(String.self, forKey: .id)
        id = decodedId
        sourceKey = try c.decodeIfPresent(String.self, forKey: .sourceKey) ?? "input:\(decodedId)"
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? decodedId
        transport = try c.decodeIfPresent(String.self, forKey: .transport) ?? "external"
        badge = try c.decodeIfPresent(String.self, forKey: .badge) ?? "音频输入"
        isDefault = try c.decodeIfPresent(Bool.self, forKey: .isDefault) ?? false
        isDji = try c.decodeIfPresent(Bool.self, forKey: .isDji) ?? false
    }
}

public struct AudioStorageSnapshot: Codable, Equatable, Sendable {
    public let path: String
    public let totalBytes: UInt64
    public let fileCount: UInt64

    public init(path: String, totalBytes: UInt64, fileCount: UInt64) {
        self.path = path
        self.totalBytes = totalBytes
        self.fileCount = fileCount
    }
}

public struct CaptureStudioSnapshot: Codable, Equatable, Sendable {
    public let selectedSource: String
    public let selectedInputId: String
    public let selectedLabel: String
    public let selectedBadge: String
    public let selectionMode: String
    public let activeSource: String?
    public let canStart: Bool
    public let inputs: [AudioInputSnapshot]
    public var includeSystemAudio: Bool = false
    public var canIncludeSystemAudio: Bool = false
    public var audioStorage: AudioStorageSnapshot?

    private enum CodingKeys: String, CodingKey {
        case selectedSource, selectedInputId, selectedLabel, selectedBadge
        case selectionMode, activeSource, canStart, inputs, includeSystemAudio, canIncludeSystemAudio
        case audioStorage
    }

    public static let empty = CaptureStudioSnapshot(
        selectedSource: "system_default",
        selectedInputId: "",
        selectedLabel: "系统默认麦克风",
        selectedBadge: "系统默认",
        selectionMode: "auto",
        activeSource: nil,
        canStart: true,
        inputs: []
    )

    public init(
        selectedSource: String,
        selectedInputId: String,
        selectedLabel: String,
        selectedBadge: String,
        selectionMode: String,
        activeSource: String?,
        canStart: Bool,
        inputs: [AudioInputSnapshot]
    ) {
        self.selectedSource = selectedSource
        self.selectedInputId = selectedInputId
        self.selectedLabel = selectedLabel
        self.selectedBadge = selectedBadge
        self.selectionMode = selectionMode
        self.activeSource = activeSource
        self.canStart = canStart
        self.inputs = inputs
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        selectedSource = try c.decodeIfPresent(String.self, forKey: .selectedSource) ?? "system_default"
        selectedInputId = try c.decodeIfPresent(String.self, forKey: .selectedInputId) ?? ""
        selectedLabel = try c.decodeIfPresent(String.self, forKey: .selectedLabel) ?? "系统默认麦克风"
        selectedBadge = try c.decodeIfPresent(String.self, forKey: .selectedBadge) ?? "系统默认"
        selectionMode = try c.decodeIfPresent(String.self, forKey: .selectionMode) ?? "auto"
        activeSource = try c.decodeIfPresent(String.self, forKey: .activeSource)
        canStart = try c.decodeIfPresent(Bool.self, forKey: .canStart) ?? true
        inputs = try c.decodeIfPresent([AudioInputSnapshot].self, forKey: .inputs) ?? []
        includeSystemAudio = try c.decodeIfPresent(Bool.self, forKey: .includeSystemAudio) ?? false
        canIncludeSystemAudio = try c.decodeIfPresent(Bool.self, forKey: .canIncludeSystemAudio) ?? false
        audioStorage = try c.decodeIfPresent(AudioStorageSnapshot.self, forKey: .audioStorage)
    }
}

public enum CaptureMode: String, Codable, Sendable {
    case quickNote = "quick_note"
    case allDay = "all_day"
    case meeting

    public var section: HostSection {
        switch self {
        case .quickNote: .notes
        case .allDay: .allDay
        case .meeting: .liveMinutes
        }
    }

    public var title: String {
        switch self {
        case .quickNote: "随心闪记"
        case .allDay: "全天听记"
        case .meeting: "实时纪要"
        }
    }

    public var icon: String {
        section.icon
    }
}

public enum CaptureAction: String, Codable, Sendable {
    case pause
    case resume
    case end
    case retrySave = "retry_save"
    case retryStop = "retry_stop"
    case cancel
}

public struct ActiveCaptureSnapshot: Codable, Equatable, Sendable {
    public let mode: CaptureMode
    public let phase: String
    public let sourceLabel: String
    public let durationMs: UInt64
    public let actions: [CaptureAction]
    public let error: String?
    public let level: Double?
}

extension CaptureLaneSnapshot {
    func updatingProgress(nextSequence: UInt64, durationMs: UInt64) -> CaptureLaneSnapshot {
        CaptureLaneSnapshot(
            nextSequence: nextSequence,
            sampleRate: sampleRate,
            durationMs: durationMs,
            started: started,
            stopped: stopped,
            error: error,
            interruption: interruption
        )
    }
}

extension MicrophoneSnapshot {
    func updatingProgress(
        lane: String,
        nextSequence: UInt64,
        durationMs: UInt64,
        level: Double,
        sampleCount: Int
    ) -> MicrophoneSnapshot {
        var updatedLanes = lanes
        if let existingLane = updatedLanes[lane] {
            let sessionDelta = durationMs > self.durationMs ? (durationMs - self.durationMs) : 0
            let laneDelta: UInt64
            if lanes.count == 1 {
                laneDelta = sessionDelta
            } else if sampleCount > 0, let rate = existingLane.sampleRate, rate > 0 {
                laneDelta = UInt64(sampleCount) * 1_000 / UInt64(rate)
            } else {
                laneDelta = 0
            }
            updatedLanes[lane] = existingLane.updatingProgress(
                nextSequence: nextSequence,
                durationMs: existingLane.durationMs + laneDelta
            )
        }
        return MicrophoneSnapshot(
            recordId: recordId,
            sessionId: sessionId,
            lane: self.lane,
            inputId: inputId,
            inputLabel: inputLabel,
            inputBadge: inputBadge,
            phase: phase,
            nextSequence: lane == self.lane ? nextSequence : self.nextSequence,
            durationMs: durationMs,
            level: level,
            error: error,
            interruption: interruption,
            epoch: epoch,
            clockNs: clockNs,
            includeSystem: includeSystem,
            stereoSplit: stereoSplit,
            lanes: updatedLanes
        )
    }
}

extension ActiveCaptureSnapshot {
    func updatingProgress(durationMs: UInt64, level: Double) -> ActiveCaptureSnapshot {
        ActiveCaptureSnapshot(
            mode: mode,
            phase: phase,
            sourceLabel: sourceLabel,
            durationMs: durationMs,
            actions: actions,
            error: error,
            level: level
        )
    }
}

extension MeetingCoverageSnapshot {
    func updatingAudioDuration(
        _ durationMs: UInt64,
        segments: [SegmentSnapshot]
    ) -> MeetingCoverageSnapshot {
        let nextAudioDurationMs = max(audioDurationMs, durationMs)
        let maxEndMs = segments.reduce(UInt64(0)) { max($0, $1.endMs) }
        let nextTranscribedMs: UInt64
        let nextTranscriptPercent: Int
        if nextAudioDurationMs > 0 {
            if !segments.isEmpty && maxEndMs == 0 {
                nextTranscribedMs = nextAudioDurationMs
                nextTranscriptPercent = 100
            } else {
                let covered = min(maxEndMs, nextAudioDurationMs)
                let (product, overflow) = covered.multipliedReportingOverflow(by: 100)
                let pct = overflow ? 100 : min(100, Int(product / nextAudioDurationMs))
                nextTranscribedMs = covered
                nextTranscriptPercent = pct
            }
        } else if segments.isEmpty {
            nextTranscribedMs = 0
            nextTranscriptPercent = 0
        } else {
            nextTranscribedMs = 0
            nextTranscriptPercent = 100
        }
        return MeetingCoverageSnapshot(
            audioDurationMs: nextAudioDurationMs,
            transcribedDurationMs: nextTranscribedMs,
            transcriptPercent: nextTranscriptPercent,
            totalSegments: totalSegments,
            groundedSegments: groundedSegments,
            minutesPercent: minutesPercent,
            consolidationStage: consolidationStage,
            consolidationLabel: consolidationLabel
        )
    }
}

extension LiveMinutesWorkspaceSnapshot {
    func updatingCoverage(_ coverage: MeetingCoverageSnapshot?) -> LiveMinutesWorkspaceSnapshot {
        LiveMinutesWorkspaceSnapshot(
            isActive: isActive,
            canStart: canStart,
            phase: phase,
            configured: configured,
            sourceLabel: sourceLabel,
            activeRecordId: activeRecordId,
            selectedRecordId: selectedRecordId,
            selectedTitle: selectedTitle,
            minutesStale: minutesStale,
            canSummarize: canSummarize,
            error: error,
            coverage: coverage,
            segments: segments,
            drafts: drafts,
            liveSections: liveSections,
            finalSections: finalSections,
            actionItems: actionItems,
            pastMeetings: pastMeetings
        )
    }
}

extension HostSnapshot {
    public func updatingMicrophoneProgress(
        generation: UInt64,
        lane: String,
        nextSequence: UInt64,
        durationMs: UInt64,
        level: Double,
        sampleCount: Int
    ) -> HostSnapshot {
        let nextMicrophone = microphone?.updatingProgress(
            lane: lane,
            nextSequence: nextSequence,
            durationMs: durationMs,
            level: level,
            sampleCount: sampleCount
        )
        let nextActiveCapture = activeCapture?.updatingProgress(
            durationMs: durationMs,
            level: level
        )
        let nextWorkspaces: ModeWorkspacesSnapshot?
        if let ws = workspaces,
           nextActiveCapture?.mode == .meeting,
           ws.liveMinutes.isActive,
           let activeRecordId = ws.liveMinutes.activeRecordId,
           activeRecordId == ws.liveMinutes.selectedRecordId,
           activeRecordId == nextMicrophone?.recordId,
           let coverage = ws.liveMinutes.coverage {
            let nextCoverage = coverage.updatingAudioDuration(durationMs, segments: ws.liveMinutes.segments)
            if nextCoverage != coverage {
                nextWorkspaces = ModeWorkspacesSnapshot(
                    picker: ws.picker,
                    quickNote: ws.quickNote,
                    allDay: ws.allDay,
                    liveMinutes: ws.liveMinutes.updatingCoverage(nextCoverage)
                )
            } else {
                nextWorkspaces = ws
            }
        } else {
            nextWorkspaces = workspaces
        }
        return HostSnapshot(
            platform: platform,
            speech: speech,
            appUpdate: appUpdate,
            liveCaption: liveCaption,
            microphone: nextMicrophone,
            capture: capture,
            dji: dji,
            inboxSync: inboxSync,
            libraryBackup: libraryBackup,
            lifecycle: lifecycle,
            activeCapture: nextActiveCapture,
            workspaces: nextWorkspaces,
            reviewCounts: reviewCounts,
            recordWindow: recordWindow,
            recordSearch: recordSearch,
            pendingQueue: pendingQueue,
            resumeListening: resumeListening,
            version: version,
            generation: generation,
            section: section,
            canGoBack: canGoBack,
            selectedRecordId: selectedRecordId,
            focusSegmentId: focusSegmentId,
            records: records,
            trashRecords: trashRecords,
            undoTrash: undoTrash,
            detail: detail,
            tasks: tasks,
            memories: memories,
            ask: ask,
            device: device,
            provider: provider,
            playback: playback,
            error: error,
            notice: notice
        )
    }
}

extension HostSessionStore {
    public func startCapture(_ mode: CaptureMode, stayOnPage: Bool = false) {
        send(.startCaptureMode(mode: mode, stayOnPage: stayOnPage))
        bridgeActions.flushBleOutbound()
    }

    public func performCaptureAction(_ action: CaptureAction) {
        if action == .resume && (snapshot.microphone != nil || snapshot.capture.activeSource != "bean") {
            bridgeActions.resumeMicrophone()
        } else {
            send(.captureAction(action: action))
            bridgeActions.flushBleOutbound()
        }
    }
}
