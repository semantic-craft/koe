import Foundation

public enum PcmIngestStatus: UInt32, Equatable, Sendable {
    case accepted = 0
    case staleSession = 1
    case rejected = 2
}

public struct PcmIngestReceipt: Equatable, Sendable {
    public let generation: UInt64
    public let prevGeneration: UInt64
    public let nextSequence: UInt64
    public let durationMs: UInt64
    public let nowEpochSec: UInt64
    public let level: Double
    public let status: PcmIngestStatus
    public let needsFullSnapshot: Bool

    public init(
        generation: UInt64,
        prevGeneration: UInt64 = 0,
        nextSequence: UInt64,
        durationMs: UInt64 = 0,
        nowEpochSec: UInt64 = 0,
        level: Double = 0.0,
        status: PcmIngestStatus,
        needsFullSnapshot: Bool = true
    ) {
        self.generation = generation
        self.prevGeneration = prevGeneration
        self.nextSequence = nextSequence
        self.durationMs = durationMs
        self.nowEpochSec = nowEpochSec
        self.level = level
        self.status = status
        self.needsFullSnapshot = needsFullSnapshot
    }
}

public struct NavigationChromeSlice: Equatable, Sendable {
    public let section: String
    public let canGoBack: Bool
    public let selectedRecordId: String?
    public let detailId: String?
    public let detailTitle: String?
    public let detailDurationMs: UInt64
    public let hasPlayableDetailAsset: Bool
    private let playbackAssetRecordId: String?

    public func miniPlayerRecordId(visibleRecordId: String?) -> String? {
        guard let id = playbackAssetRecordId, id != visibleRecordId else { return nil }
        if hasPlayableDetailAsset, visibleRecordId == detailId { return nil }
        return id
    }

    public let hasConnectGuide: Bool
    public let savingRecordId: String?
    public let trashCount: Int
    public let undoTrash: UndoTrashSnapshot?
    public let effectiveError: String?
    public let notice: String?

    public static let empty = NavigationChromeSlice(snapshot: .empty, nativeError: nil)

    public init(snapshot: HostSnapshot, nativeError: String?) {
        section = snapshot.section
        canGoBack = snapshot.canGoBack
        selectedRecordId = snapshot.selectedRecordId
        detailId = snapshot.detail?.id
        detailTitle = snapshot.detail?.title
        let playback = snapshot.playback
        playbackAssetRecordId = playback.asset == nil ? nil : playback.recordId
        hasPlayableDetailAsset = Self.hasDetailAsset(snapshot)
        // Playback positions and seeks always use the current file's clock.
        if hasPlayableDetailAsset, let asset = playback.asset, asset.durationNs > 0 {
            detailDurationMs = UInt64(asset.durationNs / 1_000_000)
        } else {
            detailDurationMs = snapshot.detail?.durationMs ?? 0
        }
        hasConnectGuide = snapshot.device.guide != nil
        savingRecordId = snapshot.microphone?.phase == "saving" || snapshot.activeCapture?.phase == "saving"
            ? snapshot.microphone?.recordId : nil
        trashCount = snapshot.trashRecords.count
        undoTrash = snapshot.undoTrash
        effectiveError = nativeError ?? snapshot.error
        notice = snapshot.notice
    }

    private static func hasDetailAsset(_ snapshot: HostSnapshot) -> Bool {
        guard let detail = snapshot.detail, let id = snapshot.playback.recordId,
              snapshot.playback.canRequestPlayback else { return false }
        if id == detail.id { return true }
        // Only the focused, versioned source can bind another file to this detail.
        guard detail.inputVersion != nil, let focus = snapshot.focusSegmentId,
              let segment = detail.segments.first(where: { $0.id == focus }),
              segment.recordId == id, segment.segmentId?.isEmpty == false else { return false }
        return segment.canReplay && segment.startMs < segment.endMs
    }
}

public struct SidebarSlice: Equatable, Sendable {
    public let section: String
    public let recordCount: Int
    public let proposedTaskCount: Int
    public let activeTaskCount: Int
    public let memoryCount: Int
    public let activeModeIds: Set<String>
    public let appVersion: String
    public let appBuild: String
    public let hasAvailableUpdate: Bool
    public let beanControlOwner: String
    public let beanControlState: String
    public let deviceName: String
    public let deviceConnected: Bool
    public let devicePhase: String
    public let deviceState: String
    public let batteryPercent: Int?
    public let boxBatteryPercent: Int?
    public let beanPendingFileCount: Int
    public let showBeanDock: Bool
    public let showDjiDock: Bool

    public static let empty = SidebarSlice(snapshot: .empty)

    public init(snapshot: HostSnapshot) {
        section = snapshot.section
        recordCount = snapshot.recordWindow?.totalLiveCount ?? snapshot.records.count
        proposedTaskCount = snapshot.reviewCounts?.proposedTaskCount
            ?? snapshot.tasks.reduce(0) { $0 + ($1.state == "proposed" ? 1 : 0) }
        activeTaskCount = snapshot.tasks.reduce(0) {
            $0 + ((!$1.completed && $1.state != "dismissed") ? 1 : 0)
        }
        memoryCount = snapshot.reviewCounts?.activeMemoryCount
            ?? snapshot.memories.reduce(0) { $0 + ($1.state != "dismissed" ? 1 : 0) }
        activeModeIds = Set(
            (snapshot.workspaces?.picker.cards ?? [])
                .filter(\.isSessionActive)
                .map(\.id)
        )
        appVersion = snapshot.appUpdate.currentVersion
        appBuild = snapshot.appUpdate.currentBuild
        hasAvailableUpdate = snapshot.appUpdate.isUpdateAvailable
        let owner = snapshot.workspaces?.picker.beanControlOwner ?? "mac"
        beanControlOwner = owner
        beanControlState = snapshot.workspaces?.picker.beanControlState
            ?? (owner == "phone" ? "released" : "this_device")
        deviceName = snapshot.device.deviceName
        deviceConnected = snapshot.device.connected
        devicePhase = snapshot.device.phase
        deviceState = snapshot.device.state
        batteryPercent = snapshot.device.batteryPercent
        boxBatteryPercent = snapshot.device.boxBatteryPercent
        beanPendingFileCount = snapshot.device.files.filter { !$0.synced }.count
        showBeanDock = true
        showDjiDock = snapshot.dji.connected || !snapshot.dji.volumes.isEmpty
    }
}

public struct TodaySlice: Equatable, Sendable {
    public let picker: ModePickerSnapshot?
    public let beanControlState: String
    public let recordCount: Int
    public let proposedActionCount: Int
    public let pendingQueue: PendingQueueSnapshot
    public let resumeListening: ResumeListeningSnapshot?
    public var hasRecordingActions: Bool { !pendingQueue.items.isEmpty || resumeListening != nil }
    public let deviceName: String
    public let deviceConnected: Bool
    public let deviceState: String
    public let batteryPercent: Int?
    public let boxBatteryPercent: Int?
    public let captureSelectedSource: String
    public let captureSelectedBadge: String
    public let captureSelectedLabel: String

    public static let empty = TodaySlice(snapshot: .empty)

    public init(snapshot: HostSnapshot) {
        picker = snapshot.workspaces?.picker
        let owner = snapshot.workspaces?.picker.beanControlOwner ?? "mac"
        beanControlState = snapshot.workspaces?.picker.beanControlState
            ?? (owner == "phone" ? "released" : "this_device")
        recordCount = snapshot.recordWindow?.totalLiveCount ?? snapshot.records.count
        pendingQueue = snapshot.pendingQueue
        resumeListening = snapshot.resumeListening
        proposedActionCount = snapshot.reviewCounts?.proposedActionCount
            ?? (snapshot.tasks.reduce(0) { $0 + ($1.state == "proposed" ? 1 : 0) }
                + snapshot.memories.reduce(0) { $0 + ($1.state == "proposed" ? 1 : 0) })
        deviceName = snapshot.device.deviceName
        deviceConnected = snapshot.device.connected
        deviceState = snapshot.device.state
        batteryPercent = snapshot.device.batteryPercent
        boxBatteryPercent = snapshot.device.boxBatteryPercent
        captureSelectedSource = snapshot.capture.selectedSource
        captureSelectedBadge = snapshot.capture.selectedBadge
        captureSelectedLabel = snapshot.capture.selectedLabel
    }
}

public struct RecordsSlice: Equatable, Sendable {
    public let records: [RecordSnapshot]
    public let window: RecordWindowSnapshot
    public let search: RecordSearchSnapshot

    public static let empty = RecordsSlice(snapshot: .empty)

    public init(records: [RecordSnapshot], window: RecordWindowSnapshot, search: RecordSearchSnapshot) {
        self.records = records
        self.window = window
        self.search = search
    }

    public init(snapshot: HostSnapshot) {
        records = snapshot.records
        window = snapshot.recordWindow ?? RecordWindowSnapshot.fallback(for: snapshot.records)
        search = snapshot.recordSearch
    }
}

public struct RecordDetailSlice: Equatable, Sendable {
    public let detail: RecordDetailSnapshot?
    public let focusSegmentId: String?
    public let recordTasks: [TaskSnapshot]
    public let recordMemories: [MemorySnapshot]
    public let pendingRecording: PendingRecordingSnapshot?
    public let nextPending: HostCommand?

    public static let empty = RecordDetailSlice(snapshot: .empty)

    public init(snapshot: HostSnapshot) {
        detail = snapshot.detail
        focusSegmentId = snapshot.focusSegmentId
        let queue = snapshot.pendingQueue
        if let currentId = queue.currentId, currentId == snapshot.detail?.id {
            pendingRecording = queue.items.first { $0.recordId == currentId }
            nextPending = queue.nextId == nil ? nil : .nextPending(recordId: currentId)
        } else {
            pendingRecording = nil
            nextPending = nil
        }
        if let detail, !snapshot.tasks.isEmpty || !snapshot.memories.isEmpty {
            // Whole-note segments retain the physical record IDs used by citations.
            var recordIds = Set(detail.segments.lazy.compactMap(\.recordId))
            recordIds.insert(detail.id)
            recordTasks = snapshot.tasks.filter {
                $0.state != "dismissed" && $0.sources.contains { recordIds.contains($0.recordId) }
            }
            recordMemories = snapshot.memories.filter {
                $0.state != "dismissed" && $0.sources.contains { recordIds.contains($0.recordId) }
            }
        } else {
            recordTasks = []
            recordMemories = []
        }
    }
}

public struct CaptureStudioSlice: Equatable, Sendable {
    public let studio: CaptureStudioSnapshot
    public let isRecordingLocked: Bool

    public static let empty = CaptureStudioSlice(snapshot: .empty)

    public init(snapshot: HostSnapshot) {
        studio = snapshot.capture
        isRecordingLocked = snapshot.activeCapture != nil
    }
}

public struct SettingsSlice: Equatable, Sendable {
    public let speech: SpeechSnapshot
    public let provider: ProviderSnapshot
    public let appUpdate: AppUpdateSnapshot
    public let inboxSync: InboxSyncSnapshot
    public let libraryBackup: LibraryBackupSnapshot?

    public static let empty = SettingsSlice(snapshot: .empty)

    public init(snapshot: HostSnapshot) {
        speech = snapshot.speech
        provider = snapshot.provider
        appUpdate = snapshot.appUpdate
        inboxSync = snapshot.inboxSync
        libraryBackup = snapshot.libraryBackup
    }
}

extension LiveMinutesWorkspaceSnapshot {
    public func withoutCoverage() -> LiveMinutesWorkspaceSnapshot {
        guard coverage != nil else { return self }
        return LiveMinutesWorkspaceSnapshot(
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
            coverage: nil,
            segments: segments,
            drafts: drafts,
            liveSections: liveSections,
            finalSections: finalSections,
            actionItems: actionItems,
            pastMeetings: pastMeetings
        )
    }

    public func withCoverage(_ nextCoverage: MeetingCoverageSnapshot?) -> LiveMinutesWorkspaceSnapshot {
        guard coverage != nextCoverage else { return self }
        return LiveMinutesWorkspaceSnapshot(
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
            coverage: nextCoverage,
            segments: segments,
            drafts: drafts,
            liveSections: liveSections,
            finalSections: finalSections,
            actionItems: actionItems,
            pastMeetings: pastMeetings
        )
    }
}

extension HostSessionStore {
    public internal(set) var records: [RecordSnapshot] {
        get { recordsSlice.records }
        set {
            recordsSlice = RecordsSlice(
                records: newValue,
                window: recordsSlice.window,
                search: recordsSlice.search
            )
        }
    }

    public var recordWindow: RecordWindowSnapshot { recordsSlice.window }
    public var recordSearch: RecordSearchSnapshot { recordsSlice.search }

    public func setRecordWindow(_ windowDays: UInt32?, nowEpochSec: UInt64 = 0) {
        send(.setRecordWindow(windowDays: windowDays), nowEpochSec: nowEpochSec)
    }

    public func loadOlderRecords(nowEpochSec: UInt64 = 0) {
        let currentWindow = snapshot.recordWindow
        guard currentWindow?.windowDays != nil || currentWindow?.hasMore == true else { return }
        setRecordWindow(RecordWindowSnapshot.nextWindowDays(after: currentWindow?.windowDays), nowEpochSec: nowEpochSec)
    }

    public func searchRecords(_ query: String, limit: UInt32? = 40, nowEpochSec: UInt64 = 0) {
        send(.searchRecords(query: query, limit: limit), nowEpochSec: nowEpochSec)
    }

    public func configureDji(_ patch: DjiConfigPatch) {
        send(.configureDji(patch))
    }

    public func djiAction(
        _ action: DjiActionKind,
        slot: Int? = nil,
        active: Bool? = nil,
        volumeID: String? = nil,
        expectedCount: Int? = nil,
        confirmToken: String? = nil
    ) {
        send(.djiAction(
            action: action,
            slot: slot,
            active: active,
            volumeId: volumeID,
            expectedCount: expectedCount,
            confirmToken: confirmToken
        ))
    }

    public func importDjiVolume(volumeID: String) {
        bridgeActions.rescanDjiVolumes { [weak self] in
            self?.send(.djiAction(action: .importVolume, volumeId: volumeID))
        }
    }

    public func cleanVerifiedDjiVolume(volumeID: String, expectedCount: Int? = nil, confirmToken: String) {
        send(.djiAction(
            action: .cleanVerifiedVolume,
            volumeId: volumeID,
            expectedCount: expectedCount,
            confirmToken: confirmToken
        ))
        bridgeActions.rescanDjiVolumes {}
    }
    public func promoteRecordToMeeting(recordID: String) { send(.promoteRecordToMeeting(recordId: recordID)) }
    public func djiUsbConnected(productID: UInt16) { send(.djiUsbConnected(productId: productID)) }
    public func djiUsbDisconnected() { send(.djiUsbDisconnected) }
    public func djiUsbPacket(hex: String) { send(.djiUsbPacket(hex: hex)) }
    public func djiOutboundAck(upToSeq: UInt64) { send(.djiOutboundAck(upToSeq: upToSeq)) }
    public func djiVolumesChanged(_ volumes: [HostDjiVolumeDescriptor]) {
        guard !volumes.isEmpty else {
            send(.djiVolumesChanged(volumes: []))
            return
        }
        let pageSize = 256
        var pageIndex = 0
        for (volumeIndex, volume) in volumes.enumerated() {
            let paths = volume.relativeWavPaths
            for start in stride(from: 0, to: max(1, paths.count), by: pageSize) {
                let end = min(start + pageSize, paths.count)
                let page = HostDjiVolumeDescriptor(
                    volumeId: volume.volumeId, label: volume.label, mountPath: volume.mountPath,
                    isRemovable: volume.isRemovable, relativeWavPaths: Array(paths[start..<end]),
                    stagedReadOnly: volume.stagedReadOnly
                )
                let last = volumeIndex == volumes.count - 1 && end == paths.count
                send(.djiVolumesChanged(volumes: [page], batch: DjiVolumeBatch(index: pageIndex, last: last)))
                pageIndex += 1
            }
        }
    }
}
