import CKoeHostApi
import Foundation
import Observation

@MainActor
public struct ViewRequestGeneration {
    public private(set) var latestRustGeneration: UInt64 = 0
    public init() {}
    public mutating func acceptRustGeneration(_ generation: UInt64) -> Bool {
        guard generation >= latestRustGeneration else { return false }
        latestRustGeneration = generation
        return true
    }
}

@MainActor
private struct HostSnapshotCore: Equatable {
    var version: UInt32 = HostSnapshot.empty.version
    var generation: UInt64 = HostSnapshot.empty.generation
    var section: String = HostSnapshot.empty.section
    var canGoBack: Bool = HostSnapshot.empty.canGoBack
    var selectedRecordId: String?
    var focusSegmentId: String?
    var undoTrash: UndoTrashSnapshot?
    var error: String?
    var notice: String?
    var lifecycle: LifecycleSnapshot?
    var microphone: MicrophoneSnapshot?
    var reviewCounts: ReviewCountsSnapshot?
    var hasWorkspaces: Bool = false
    var hasExplicitRecordWindow: Bool = false

    init() {}

    init(from snapshot: HostSnapshot) {
        version = snapshot.version
        generation = snapshot.generation
        section = snapshot.section
        canGoBack = snapshot.canGoBack
        selectedRecordId = snapshot.selectedRecordId
        focusSegmentId = snapshot.focusSegmentId
        undoTrash = snapshot.undoTrash
        error = snapshot.error
        notice = snapshot.notice
        lifecycle = snapshot.lifecycle
        microphone = snapshot.microphone
        reviewCounts = snapshot.reviewCounts
        hasWorkspaces = snapshot.workspaces != nil
        hasExplicitRecordWindow = snapshot.recordWindow != nil
    }
}

@MainActor
@Observable
public final class HostSessionStore {
    static let encoder = JSONEncoder()
    private static let decoder = JSONDecoder()

    @ObservationIgnored private var pendingBackupReleases: [() -> Void] = []
    @ObservationIgnored private var _core = HostSnapshotCore()
    @ObservationIgnored private var _pendingOffscreenSnapshot: HostSnapshot?
    @ObservationIgnored public var snapshot: HostSnapshot {
        if let pending = _pendingOffscreenSnapshot {
            return pending
        }
        return buildCurrentSnapshot()
    }
    @ObservationIgnored var currentSnapshotGeneration: UInt64 { _pendingOffscreenSnapshot?.generation ?? _core.generation }
    @ObservationIgnored var runtimeDevice: DeviceSnapshot { _pendingOffscreenSnapshot?.device ?? _device }
    @ObservationIgnored var playbackRequest: PlaybackSnapshot { _pendingOffscreenSnapshot?.playback ?? _playback }
    @ObservationIgnored var microphone: MicrophoneSnapshot? { _pendingOffscreenSnapshot?.microphone ?? _core.microphone }
    @ObservationIgnored public var hasActiveMicrophone: Bool { (_pendingOffscreenSnapshot?.microphone ?? _core.microphone) != nil }
    @ObservationIgnored var runtimeError: String? { _pendingOffscreenSnapshot?.error ?? _core.error }
    @ObservationIgnored public var lifecycle: LifecycleSnapshot? { _pendingOffscreenSnapshot?.lifecycle ?? _core.lifecycle }
    @ObservationIgnored public internal(set) var nativeError: String? {
        didSet {
            guard nativeError != oldValue else { return }
            syncNavigationErrorSlice()
        }
    }
    @ObservationIgnored public private(set) var isUISlicesActive: Bool = true
    @ObservationIgnored var hasDeferredSliceReconcile: Bool = false
    @ObservationIgnored internal private(set) var lastProjectedNowSec: UInt64 = 0
    @ObservationIgnored public private(set) var handle: UInt64 = 0
    @ObservationIgnored public let workspacePath: String
    @ObservationIgnored public var onSnapshotChanged: ((HostSnapshot) -> Void)?
    @ObservationIgnored public var onTraceRecorded: (() -> Void)?
    @ObservationIgnored public var onRuntimeStateMutated: (() -> Void)?
    @ObservationIgnored public var onBeforeDestroySession: ((UInt64) -> Void)?
    @ObservationIgnored public var bridgeActions = HostBridgeActions()
    @ObservationIgnored private var requestGate = ViewRequestGeneration()
    @ObservationIgnored private let credentials: HostCredentials?
    @ObservationIgnored public let diagnostics: HostDiagnosticLog
    @ObservationIgnored private var traceBuffer: HostTraceRingBuffer
    @ObservationIgnored private let verificationTrace: Bool
    @ObservationIgnored private var resumeLiveOnCommand = false
    enum DeferredAsyncPayload {
        case command(HostCommand)
        case event(HostAdapterEvent)
    }

    @ObservationIgnored let decodeQueue = HostSnapshotDecodeQueue()
    @ObservationIgnored var inFlightRefreshMinGeneration: UInt64 = 0
    @ObservationIgnored var isShutDown = false
    @ObservationIgnored var isOpeningSession = false
    @ObservationIgnored var pendingDeferredCommands: [(payload: DeferredAsyncPayload, nowEpochSec: UInt64)] = []
    @ObservationIgnored var pendingOpenCallbacks: [@MainActor @Sendable (Bool) -> Void] = []

    public internal(set) var platform: HostPlatformSnapshot = .macosDefault
    public internal(set) var navigation: NavigationChromeSlice = .empty
    public internal(set) var sidebar: SidebarSlice = .empty
    public internal(set) var today: TodaySlice = .empty
    public internal(set) var quickNoteWorkspace: QuickNoteWorkspaceSnapshot = .empty
    public internal(set) var allDayWorkspace: AllDayWorkspaceSnapshot = .empty
    public internal(set) var liveMinutesWorkspace: LiveMinutesWorkspaceSnapshot = .empty
    public internal(set) var liveMinutesCoverage: MeetingCoverageSnapshot?
    public internal(set) var recordDetail: RecordDetailSlice = .empty
    public internal(set) var recordsSlice: RecordsSlice = .empty
    public internal(set) var tasks: [TaskSnapshot] = []
    public internal(set) var memories: [MemorySnapshot] = []
    public internal(set) var trashRecords: [TrashRecordSnapshot] = []
    public var askDraft = ""
    public internal(set) var ask: AskSnapshot = HostSnapshot.empty.ask
    public internal(set) var captureStudio: CaptureStudioSlice = .empty
    public internal(set) var djiSlice: DjiSnapshot = .empty
    public internal(set) var device: DeviceSnapshot = .empty
    public internal(set) var settings: SettingsSlice = .empty
    public internal(set) var playback: PlaybackSnapshot = HostSnapshot.empty.playback
    public internal(set) var activeCapture: ActiveCaptureSnapshot?
    public internal(set) var activeCaptureMode: CaptureMode?
    public internal(set) var activeCaptureActions: [CaptureAction] = []
    public internal(set) var liveCaption: LiveCaptionSnapshot?
    public private(set) var updatePopoverRequestCount: UInt64 = 0

    public init(
        workspacePath: String? = nil,
        credentials: HostCredentials? = nil,
        verificationTrace: Bool = false,
        diagnostics: HostDiagnosticLog = .shared,
        deferInitialOpen: Bool = false
    ) {
        self.verificationTrace = verificationTrace
        self.diagnostics = diagnostics
        traceBuffer = HostTraceRingBuffer(capacity: verificationTrace ? 2048 : 20)
        self.credentials = credentials
        let directory = workspacePath ?? Self.defaultWorkspacePath(isolated: credentials?.isolated == true)
        self.workspacePath = directory
        guard Self.apiVersion() == 2 else {
            diagnostics.error(
                category: "session", event: "abi_version_mismatch",
                detail: "expected=2 actual=\(Self.apiVersion())", errorCode: "abi_mismatch"
            )
            nativeError = "应用与数据引擎版本不一致，请重新构建应用。"
            return
        }
        guard !deferInitialOpen else { return }
        if let credentials {
            let context = Unmanaged.passUnretained(credentials as AnyObject).toOpaque()
            handle = directory.withCString {
                koe_host_session_create_with_credentials($0, hostCredentialCallback, context, credentials.isolated)
            }
        } else {
            handle = directory.withCString { koe_host_session_create($0) }
        }
        guard handle != 0 else {
            diagnostics.error(
                category: "session", event: "session_create_failed",
                detail: "isolated=\(credentials?.isolated == true)", errorCode: "session_open_failed"
            )
            nativeError = "无法打开工作区，请检查文件夹的访问权限。"
            return
        }
        refreshSnapshot()
    }

    deinit { decodeQueue.cancelAll(); if handle != 0 { _ = koe_host_session_destroy(handle) } }

    public static func apiVersion() -> UInt32 { koe_host_api_version() }

    public static func defaultWorkspacePath(isolated: Bool = false) -> String {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSTemporaryDirectory())
        return base.appendingPathComponent(isolated ? "KoeWorkspaceDevelopment" : "KoeWorkspace", isDirectory: true).path
    }

    /// External file grants and staged copies must outlive the settings view during preflight.
    public func releaseAfterLibraryBackup(_ release: @escaping () -> Void) {
        guard snapshot.libraryBackup?.busy == true, !isShutDown else { return release() }
        pendingBackupReleases.append(release)
    }

    private func releaseBackupFiles() {
        guard !pendingBackupReleases.isEmpty else { return }
        let releases = pendingBackupReleases
        pendingBackupReleases.removeAll()
        for release in releases { release() }
    }

    public func shutdown() {
        defer { releaseBackupFiles() }
        isShutDown = true
        isOpeningSession = false
        pendingDeferredCommands.removeAll()
        let callbacks = pendingOpenCallbacks
        pendingOpenCallbacks.removeAll()
        decodeQueue.cancelAll()
        inFlightRefreshMinGeneration = 0
        for callback in callbacks {
            callback(false)
        }
        guard handle != 0 else { return }
        onBeforeDestroySession?(handle)
        _ = koe_host_session_destroy(handle)
        handle = 0
    }

    func installOpenedSessionHandle(_ openedHandle: UInt64) {
        handle = openedHandle
    }

    var sessionCredentials: HostCredentials? { credentials }

    public func setUISlicesActive(_ active: Bool) {
        guard isUISlicesActive != active else { return }
        isUISlicesActive = active
        if active, hasDeferredSliceReconcile {
            hasDeferredSliceReconcile = false
            if let pending = _pendingOffscreenSnapshot {
                _pendingOffscreenSnapshot = nil
                let retired = captureRetiredState()
                applySnapshotToSlices(pending)
                releaseRetiredIfNonEmpty(retired)
            } else {
                reconcileSlices()
            }
        }
    }

    public func reclaimMemoryOffMain() {
        decodeQueue.reclaimMemoryPressureOffMain()
    }

    public func reportNativeError(_ message: String) {
        if nativeError != message { nativeError = message }
    }

    public func clearError() {
        if nativeError != nil { nativeError = nil }
        send(.clearError)
    }

    public var recentTraceEntries: [HostTraceEntry] { traceBuffer.entries }

    public func recentDiagnostics() -> [HostDiagnosticEntry] { diagnostics.recentEntries() }

    public func exportTraceJSON() -> String { traceBuffer.exportJSON(diagnostics: diagnostics) }

    public func requestUpdatePopoverPresentation() {
        updatePopoverRequestCount &+= 1
    }

    public func send(_ command: HostCommand, nowEpochSec: UInt64 = 0) {
        _ = sendReturningError(command, nowEpochSec: nowEpochSec)
    }

    public func sendReturningError(_ command: HostCommand, nowEpochSec: UInt64 = 0) -> String? {
        encodeAndDispatch(command, traceKind: "command", commandType: command.commandType, nowEpochSec: nowEpochSec)
    }

    public func send(_ event: HostAdapterEvent, nowEpochSec: UInt64 = 0) {
        _ = encodeAndDispatch(event, traceKind: "event", commandType: event.eventType, nowEpochSec: nowEpochSec)
    }

    private func encodeAndDispatch<T: Encodable>(_ value: T, traceKind: String, commandType: String, nowEpochSec: UInt64) -> String? {
        guard handle != 0 else { return "工作区未打开。" }
        do {
            let data = try Self.encoder.encode(value)
            return dispatchEncodedJSON(data, traceKind: traceKind, commandType: commandType, nowEpochSec: nowEpochSec)
        } catch {
            let entry = diagnostics.error(
                category: "session", event: "encode_\(traceKind)_failed",
                detailPrefix: "\(traceKind)=\(commandType) ", error: error
            )
            let message = "无法发送这次操作，请重试。"
            nativeError = message
            recordTrace(kind: traceKind, name: commandType, errorDetail: entry.detail)
            return message
        }
    }

    func prepareDispatch(traceKind: String, commandType: String) {
        if resumeLiveOnCommand && traceKind == "command" {
            requestGate = ViewRequestGeneration()
            resumeLiveOnCommand = false
        }
        let preservesNativeError = commandType == "sync_audio_inputs"
            || commandType == "sync_app_metadata"
            || commandType.hasPrefix("local_asr_")
        if !preservesNativeError, nativeError != nil {
            nativeError = nil
        }
    }

    @discardableResult
    private func dispatchEncodedJSON(_ data: Data, traceKind: String, commandType: String, nowEpochSec: UInt64) -> String? {
        var traceErrorDetail: String?
        defer { recordTrace(kind: traceKind, name: commandType, errorDetail: traceErrorDetail) }
        prepareDispatch(traceKind: traceKind, commandType: commandType)
        func dispatchFailure(_ event: String, _ detail: String, _ errorCode: String) -> String? {
            traceErrorDetail = diagnostics.error(
                category: "session", event: event, detail: "\(traceKind)=\(commandType) \(detail)", errorCode: errorCode
            ).detail
            nativeError = "操作未能完成，请重试。工作区数据仍然保留。"
            return nativeError
        }
        guard let command = String(bytes: data, encoding: .utf8) else {
            return dispatchFailure("command_utf8_failed", "invalid UTF-8 payload", "utf8_decode_failed")
        }
        let effectiveNow = nowEpochSec > 0 ? nowEpochSec : UInt64(Date().timeIntervalSince1970)
        guard let response = command.withCString({ koe_host_session_dispatch_json(handle, $0, effectiveNow) }) else {
            return dispatchFailure("dispatch_null_response", "bridge returned null", "ffi_dispatch_null")
        }
        defer { koe_host_string_free(response) }
        let outcome = decodeAndApplySnapshot(try Self.decodeSnapshot(response), projectedNowSec: effectiveNow)
        traceErrorDetail = outcome.errorDetail
        onRuntimeStateMutated?()
        return outcome.error
    }

    public func refreshSnapshot(nowEpochSec: UInt64 = 0) {
        guard handle != 0 else { return }
        var traceErrorDetail: String?
        defer { recordTrace(kind: "snapshot", name: "snapshot", errorDetail: traceErrorDetail) }
        let effectiveNow = nowEpochSec > 0 ? nowEpochSec : UInt64(Date().timeIntervalSince1970)
        guard let pointer = koe_host_session_snapshot_json(handle, effectiveNow) else {
            traceErrorDetail = diagnostics.error(
                category: "session", event: "snapshot_null_response",
                detail: "bridge returned null snapshot", errorCode: "ffi_snapshot_null"
            ).detail
            nativeError = "无法读取工作区状态。"
            return
        }
        defer { koe_host_string_free(pointer) }
        let outcome = decodeAndApplySnapshot(try Self.decodeSnapshot(pointer), projectedNowSec: effectiveNow)
        traceErrorDetail = outcome.errorDetail
    }

    public func refreshSnapshotIfNeeded(minGeneration: UInt64, nowEpochSec: UInt64 = 0) {
        if minGeneration > currentSnapshotGeneration {
            refreshSnapshot(nowEpochSec: nowEpochSec)
        }
    }

    public func ingestMicrophonePCM(
        recordId: String, sessionId: String, lane: String, sequence: UInt64,
        epoch: UInt64, capturedStartNs: UInt64?, samples: [Int16], nowEpochSec: UInt64 = 0
    ) -> PcmIngestReceipt {
        guard handle != 0 else { return PcmIngestReceipt(generation: 0, nextSequence: 0, status: .rejected) }
        if nativeError != nil { nativeError = nil }
        let raw = recordId.withCString { recordPtr in
            sessionId.withCString { sessionPtr in
                lane.withCString { lanePtr in
                    samples.withUnsafeBufferPointer { buf in
                        koe_host_session_ingest_pcm(
                            handle, recordPtr, sessionPtr, lanePtr, sequence, epoch,
                            capturedStartNs ?? 0, capturedStartNs != nil, buf.baseAddress, buf.count,
                            lastProjectedNowSec, nowEpochSec
                        )
                    }
                }
            }
        }
        let status = PcmIngestStatus(rawValue: raw.status) ?? .rejected
        let level = Double(raw.level_milli) / 1000.0
        if status == .accepted, !raw.needs_full_snapshot,
           raw.prev_generation == currentSnapshotGeneration, requestGate.acceptRustGeneration(raw.generation) {
            if raw.now_epoch_sec > 0 { lastProjectedNowSec = raw.now_epoch_sec }
            if isUISlicesActive {
                let nextMic = _core.microphone?.updatingProgress(
                    lane: lane, nextSequence: raw.next_sequence,
                    durationMs: raw.duration_ms, level: level, sampleCount: samples.count
                )
                let nextActiveCapture = _activeCapture?.updatingProgress(
                    durationMs: raw.duration_ms, level: level
                )
                _core.generation = raw.generation
                _core.microphone = nextMic
                if _activeCapture != nextActiveCapture { activeCapture = nextActiveCapture }
                let nextActions = nextActiveCapture?.actions ?? []
                if _activeCaptureActions != nextActions { activeCaptureActions = nextActions }
                if _core.hasWorkspaces,
                   nextActiveCapture?.mode == .meeting,
                   _liveMinutesWorkspace.isActive,
                   let activeRecordId = _liveMinutesWorkspace.activeRecordId,
                   activeRecordId == _liveMinutesWorkspace.selectedRecordId,
                   activeRecordId == nextMic?.recordId,
                   let coverage = _liveMinutesCoverage {
                    let nextCoverage = coverage.updatingAudioDuration(raw.duration_ms, segments: _liveMinutesWorkspace.segments)
                    if nextCoverage != coverage {
                        liveMinutesCoverage = nextCoverage
                    }
                }
                if let onSnapshotChanged {
                    onSnapshotChanged(buildCurrentSnapshot())
                }
            } else {
                let base = _pendingOffscreenSnapshot ?? buildCurrentSnapshot()
                let next = base.updatingMicrophoneProgress(
                    generation: raw.generation, lane: lane, nextSequence: raw.next_sequence,
                    durationMs: raw.duration_ms, level: level, sampleCount: samples.count
                )
                _pendingOffscreenSnapshot = next
                hasDeferredSliceReconcile = true
                onSnapshotChanged?(next)
            }
        }
        onRuntimeStateMutated?()
        return PcmIngestReceipt(
            generation: raw.generation, prevGeneration: raw.prev_generation,
            nextSequence: raw.next_sequence, durationMs: raw.duration_ms,
            nowEpochSec: raw.now_epoch_sec, level: level,
            status: status, needsFullSnapshot: raw.needs_full_snapshot
        )
    }

    public func reportPlaybackProgress(
        recordId: String, requestId: UInt64, positionMs: UInt64, isPlaying: Bool, nowEpochSec: UInt64 = 0
    ) {
        guard handle != 0 else { return }
        defer { onRuntimeStateMutated?() }
        let receipt = recordId.withCString { recordPtr in
            koe_host_session_report_playback_progress(
                handle, recordPtr, requestId, positionMs, isPlaying, lastProjectedNowSec, nowEpochSec
            )
        }
        if receipt.needs_full_snapshot {
            refreshSnapshot(nowEpochSec: nowEpochSec)
            return
        }
        guard receipt.applied else {
            refreshSnapshotIfNeeded(minGeneration: receipt.generation, nowEpochSec: nowEpochSec)
            return
        }
        guard receipt.prev_generation == currentSnapshotGeneration,
              requestGate.acceptRustGeneration(receipt.generation) else {
            refreshSnapshot(nowEpochSec: nowEpochSec)
            return
        }
        lastProjectedNowSec = receipt.now_epoch_sec
        if isUISlicesActive {
            _core.generation = receipt.generation
            let nextPlayback = _playback.updatingProgress(positionMs: receipt.position_ms, isPlaying: receipt.is_playing)
            if _playback != nextPlayback { playback = nextPlayback }
            if let onSnapshotChanged {
                onSnapshotChanged(buildCurrentSnapshot())
            }
        } else {
            let base = _pendingOffscreenSnapshot ?? buildCurrentSnapshot()
            let nextSnapshot = base.updatingPlayback(
                generation: receipt.generation,
                positionMs: receipt.position_ms,
                isPlaying: receipt.is_playing
            )
            _pendingOffscreenSnapshot = nextSnapshot
            hasDeferredSliceReconcile = true
            onSnapshotChanged?(nextSnapshot)
        }
    }

    public func ingestBleChunk(_ data: Data, nowEpochSec: UInt64 = 0) {
        guard handle != 0 else { return }
        let generation = data.withUnsafeBytes { buffer in
            koe_host_session_ingest_ble(handle, buffer.bindMemory(to: UInt8.self).baseAddress, data.count, nowEpochSec)
        }
        if generation > currentSnapshotGeneration { refreshSnapshot(nowEpochSec: nowEpochSec) }
        onRuntimeStateMutated?()
    }

    public func ingestDjiUsbPacket(_ data: Data, nowEpochSec: UInt64 = 0) {
        guard handle != 0 else { return }
        let generation = data.withUnsafeBytes { buffer in
            koe_host_session_ingest_dji_usb(handle, buffer.bindMemory(to: UInt8.self).baseAddress, data.count, nowEpochSec)
        }
        if generation > currentSnapshotGeneration { refreshSnapshot(nowEpochSec: nowEpochSec) }
        onRuntimeStateMutated?()
    }

    func flushPendingDjiOutbound() {
        let pending = (_pendingOffscreenSnapshot?.dji ?? _djiSlice).pendingOutbound
        if !pending.isEmpty {
            bridgeActions.flushDjiOutbound(pending)
        }
    }

    public func pollTimers(elapsedMs: UInt64, nowEpochSec: UInt64 = 0) {
        guard handle != 0 else { return }
        let generation = koe_host_session_poll_timers(handle, elapsedMs, nowEpochSec)
        if generation > currentSnapshotGeneration {
            refreshSnapshot(nowEpochSec: nowEpochSec)
        } else {
            flushPendingDjiOutbound()
        }
        onRuntimeStateMutated?()
    }

    public func drainOutboundBleFrames() -> [Data] {
        guard handle != 0 else { return [] }
        let owned = koe_host_session_drain_ble_tx(handle)
        defer { koe_host_bytes_free(owned) }
        guard let ptr = owned.ptr, owned.len > 0 else { return [] }
        let raw = Data(bytes: ptr, count: owned.len)
        var frames: [Data] = []
        var offset = 0
        while offset + 4 <= raw.count {
            let length = Int(
                UInt32(raw[offset])
                    | (UInt32(raw[offset + 1]) << 8)
                    | (UInt32(raw[offset + 2]) << 16)
                    | (UInt32(raw[offset + 3]) << 24)
            )
            offset += 4
            guard offset + length <= raw.count else {
                diagnostics.error(category: "ble", event: "drain_tx_framing_invalid", detail: "offset=\(offset) length=\(length) total=\(raw.count)", errorCode: "ble_tx_framing")
                nativeError = "无法读取设备发送队列。"
                return []
            }
            frames.append(raw.subdata(in: offset..<(offset + length)))
            offset += length
        }
        if offset != raw.count {
            diagnostics.error(category: "ble", event: "drain_tx_trailing_bytes", detail: "offset=\(offset) total=\(raw.count)", errorCode: "ble_tx_framing")
            nativeError = "无法读取设备发送队列。"
            return []
        }
        return frames
    }

    public func drainLocalASREffectsData() -> Data {
        guard handle != 0 else { return Data() }
        let owned = koe_host_session_drain_local_asr(handle)
        defer { koe_host_bytes_free(owned) }
        guard let ptr = owned.ptr, owned.len > 0 else { return Data() }
        return Data(bytes: ptr, count: owned.len)
    }

#if DEBUG
    @discardableResult
    public func loadDebugSnapshotFixtureJSON(_ json: String, resumeLiveOnCommand: Bool = false) -> Bool {
        decodeQueue.cancelAll()
        inFlightRefreshMinGeneration = 0
        let outcome = decodeAndApplySnapshot(
            try Self.decoder.decode(HostSnapshot.self, from: Data(json.utf8)),
            isFixture: true, resumeLiveOnCommand: resumeLiveOnCommand
        )
        recordTrace(kind: "fixture", name: "fixture", errorDetail: outcome.errorDetail)
        return outcome.accepted
    }
#endif

    @discardableResult
    func applySnapshotJSON(_ json: String, projectedNowSec: UInt64 = 0) -> String? {
        decodeAndApplySnapshot(try Self.decoder.decode(HostSnapshot.self, from: Data(json.utf8)), projectedNowSec: projectedNowSec).error
    }

    // The caller keeps the C buffer alive until this synchronous decode returns.
    static func decodeSnapshot(_ response: UnsafeMutablePointer<CChar>) throws -> HostSnapshot {
        try autoreleasepool {
            let data = Data(bytesNoCopy: UnsafeMutableRawPointer(response), count: strlen(response), deallocator: .none)
            return try decoder.decode(HostSnapshot.self, from: data)
        }
    }

    func decodeAndApplySnapshot(
        _ decode: @autoclosure () throws -> HostSnapshot,
        projectedNowSec: UInt64 = 0,
        isFixture: Bool = false,
        resumeLiveOnCommand: Bool = false
    ) -> (accepted: Bool, error: String?, errorDetail: String?) {
        do {
            let decoded = try decode()
            guard decoded.version == 2 else {
                let entry = diagnostics.error(
                    category: "session", event: isFixture ? "fixture_version_mismatch" : "snapshot_version_mismatch",
                    detail: "expected=2 actual=\(decoded.version)", errorCode: "snapshot_version_mismatch"
                )
                nativeError = "数据引擎返回了不兼容的版本。"
                return (false, nativeError, entry.detail)
            }
            if isFixture {
                if nativeError != nil { nativeError = nil }
                requestGate = ViewRequestGeneration()
                _ = requestGate.acceptRustGeneration(decoded.generation)
                self.resumeLiveOnCommand = resumeLiveOnCommand
            } else {
                guard requestGate.acceptRustGeneration(decoded.generation) else { return (false, decoded.error, nil) }
                if projectedNowSec > 0 { lastProjectedNowSec = projectedNowSec }
            }
            if isUISlicesActive {
                if !matchesCurrentState(decoded) {
                    let retired = captureRetiredState()
                    applySnapshotToSlices(decoded)
                    onSnapshotChanged?(decoded)
                    releaseRetiredIfNonEmpty(retired)
                }
            } else {
                let current = _pendingOffscreenSnapshot ?? buildCurrentSnapshot()
                if decoded != current {
                    let previousPending = _pendingOffscreenSnapshot
                    _pendingOffscreenSnapshot = decoded
                    hasDeferredSliceReconcile = true
                    onSnapshotChanged?(decoded)
                    if let previousPending, hasHeavyCollections(previousPending) {
                        decodeQueue.releaseOffMain(previousPending)
                    }
                }
            }
            if decoded.libraryBackup?.busy != true { releaseBackupFiles() }
            if !isFixture, !decoded.dji.pendingOutbound.isEmpty {
                bridgeActions.flushDjiOutbound(decoded.dji.pendingOutbound)
            }
            return (true, decoded.error, nil)
        } catch {
            let entry = diagnostics.error(
                category: "session", event: isFixture ? "decode_fixture_failed" : "decode_snapshot_failed", error: error
            )
            nativeError = "无法读取数据引擎的回应，请重新打开应用。"
            return (false, nativeError, entry.detail)
        }
    }

    func recordTrace(kind: String, name: String, errorDetail: String? = nil) {
        let error = runtimeError
        if verificationTrace && kind == "snapshot" && nativeError == nil && error == nil { return }
        let timestampEpochMs = UInt64(max(0, Date().timeIntervalSince1970 * 1000))
        traceBuffer.append(
            HostTraceEntry(
                kind: kind,
                name: name,
                generation: currentSnapshotGeneration,
                section: _pendingOffscreenSnapshot?.section ?? _core.section,
                hasError: (nativeError ?? error) != nil,
                timestampEpochMs: timestampEpochMs,
                errorDetail: errorDetail.map(HostDiagnosticLog.redact)
            )
        )
        onTraceRecorded?()
    }

    func syncNavigationErrorSlice() {
        if isUISlicesActive {
            let nextNav = NavigationChromeSlice(snapshot: buildCurrentSnapshot(), nativeError: nativeError)
            if _navigation != nextNav { navigation = nextNav }
        } else {
            hasDeferredSliceReconcile = true
        }
    }

    public func reconcileMenuSlicesIfNeeded() {
        guard hasDeferredSliceReconcile else { return }
        let source = _pendingOffscreenSnapshot ?? buildCurrentSnapshot()
        if _platform != source.platform { platform = source.platform }
        let nextNavigation = NavigationChromeSlice(snapshot: source, nativeError: nativeError)
        if _navigation != nextNavigation { navigation = nextNavigation }
        let nextToday = TodaySlice(snapshot: source)
        if _today != nextToday { today = nextToday }
        if _device != source.device { device = source.device }
        if _djiSlice != source.dji { djiSlice = source.dji }
        if _activeCapture != source.activeCapture { activeCapture = source.activeCapture }
        let nextSettings = SettingsSlice(snapshot: source)
        if _settings != nextSettings { settings = nextSettings }
    }

    func reconcileSlices() {
        hasDeferredSliceReconcile = false
        applySnapshotToSlices(buildCurrentSnapshot())
    }

    private func buildCurrentSnapshot() -> HostSnapshot {
        let workspaces: ModeWorkspacesSnapshot? = _core.hasWorkspaces
            ? ModeWorkspacesSnapshot(
                picker: _today.picker ?? .empty,
                quickNote: _quickNoteWorkspace,
                allDay: _allDayWorkspace,
                liveMinutes: _liveMinutesWorkspace.withCoverage(_liveMinutesCoverage)
            )
            : nil
        return HostSnapshot(
            platform: _platform,
            speech: _settings.speech,
            appUpdate: _settings.appUpdate,
            liveCaption: _liveCaption,
            microphone: _core.microphone,
            capture: _captureStudio.studio,
            dji: _djiSlice,
            inboxSync: _settings.inboxSync,
            libraryBackup: _settings.libraryBackup,
            lifecycle: _core.lifecycle,
            activeCapture: _activeCapture,
            workspaces: workspaces,
            reviewCounts: _core.reviewCounts,
            recordWindow: _core.hasExplicitRecordWindow ? _recordsSlice.window : nil,
            recordSearch: _recordsSlice.search,
            pendingQueue: _today.pendingQueue,
            resumeListening: _today.resumeListening,
            version: _core.version,
            generation: _core.generation,
            section: _core.section,
            canGoBack: _core.canGoBack,
            selectedRecordId: _core.selectedRecordId,
            focusSegmentId: _core.focusSegmentId,
            records: _recordsSlice.records,
            trashRecords: _trashRecords,
            undoTrash: _core.undoTrash,
            detail: _recordDetail.detail,
            tasks: _tasks,
            memories: _memories,
            ask: _ask,
            device: _device,
            provider: _settings.provider,
            playback: _playback,
            error: _core.error,
            notice: _core.notice
        )
    }

    private func matchesCurrentState(_ decoded: HostSnapshot) -> Bool {
        let nextCore = HostSnapshotCore(from: decoded)
        guard _core == nextCore else { return false }
        guard _platform == decoded.platform,
              _device == decoded.device,
              _djiSlice == decoded.dji,
              _playback == decoded.playback,
              _activeCapture == decoded.activeCapture,
              _liveCaption == decoded.liveCaption,
              _captureStudio.studio == decoded.capture,
              _settings.speech == decoded.speech,
              _settings.provider == decoded.provider,
              _settings.appUpdate == decoded.appUpdate,
              _settings.inboxSync == decoded.inboxSync,
              _settings.libraryBackup == decoded.libraryBackup,
              _recordsSlice.records == decoded.records,
              _recordsSlice.search == decoded.recordSearch,
              _today.pendingQueue == decoded.pendingQueue,
              _today.resumeListening == decoded.resumeListening,
              _tasks == decoded.tasks,
              _memories == decoded.memories,
              _trashRecords == decoded.trashRecords,
              _ask == decoded.ask,
              _recordDetail.detail == decoded.detail else {
            return false
        }
        if let decodedWindow = decoded.recordWindow {
            guard _recordsSlice.window == decodedWindow else { return false }
        }
        if let ws = decoded.workspaces {
            guard _today.picker == ws.picker,
                  _quickNoteWorkspace == ws.quickNote,
                  _allDayWorkspace == ws.allDay,
                  _liveMinutesCoverage == ws.liveMinutes.coverage,
                  _liveMinutesWorkspace == ws.liveMinutes.withoutCoverage() else {
                return false
            }
        }
        return true
    }

    private func applySnapshotToSlices(_ source: HostSnapshot) {
        _core = HostSnapshotCore(from: source)
        if _platform != source.platform { platform = source.platform }
        let nextNavigation = NavigationChromeSlice(snapshot: source, nativeError: nativeError)
        if _navigation != nextNavigation { navigation = nextNavigation }
        let nextSidebar = SidebarSlice(snapshot: source)
        if _sidebar != nextSidebar { sidebar = nextSidebar }
        let nextToday = TodaySlice(snapshot: source)
        if _today != nextToday { today = nextToday }
        let nextQuickNote = source.workspaces?.quickNote ?? .empty
        if _quickNoteWorkspace != nextQuickNote { quickNoteWorkspace = nextQuickNote }
        let nextAllDay = source.workspaces?.allDay ?? .empty
        if _allDayWorkspace != nextAllDay { allDayWorkspace = nextAllDay }
        let resolvedLive = source.workspaces?.liveMinutes ?? .empty
        let strippedLive = resolvedLive.withoutCoverage()
        if _liveMinutesWorkspace != strippedLive { liveMinutesWorkspace = strippedLive }
        if _liveMinutesCoverage != resolvedLive.coverage { liveMinutesCoverage = resolvedLive.coverage }
        let nextDetail = RecordDetailSlice(snapshot: source)
        if _recordDetail != nextDetail { recordDetail = nextDetail }
        let nextRecords = RecordsSlice(snapshot: source)
        if _recordsSlice != nextRecords { recordsSlice = nextRecords }
        if _tasks != source.tasks { tasks = source.tasks }
        if _memories != source.memories { memories = source.memories }
        if _trashRecords != source.trashRecords { trashRecords = source.trashRecords }
        if _ask != source.ask { ask = source.ask }
        let nextCaptureStudio = CaptureStudioSlice(snapshot: source)
        if _captureStudio != nextCaptureStudio { captureStudio = nextCaptureStudio }
        if _device != source.device { device = source.device }
        if _djiSlice != source.dji { djiSlice = source.dji }
        let nextSettings = SettingsSlice(snapshot: source)
        if _settings != nextSettings { settings = nextSettings }
        if _playback != source.playback { playback = source.playback }
        if _activeCapture != source.activeCapture { activeCapture = source.activeCapture }
        let nextMode = source.activeCapture?.mode
        if _activeCaptureMode != nextMode { activeCaptureMode = nextMode }
        let nextActions = source.activeCapture?.actions ?? []
        if _activeCaptureActions != nextActions { activeCaptureActions = nextActions }
        if _liveCaption != source.liveCaption { liveCaption = source.liveCaption }
    }

    private func captureRetiredState() -> (
        records: [RecordSnapshot],
        detail: RecordDetailSnapshot?,
        tasks: [TaskSnapshot],
        memories: [MemorySnapshot],
        trashRecords: [TrashRecordSnapshot],
        quickNote: QuickNoteWorkspaceSnapshot,
        allDay: AllDayWorkspaceSnapshot,
        liveMinutes: LiveMinutesWorkspaceSnapshot,
        ask: AskSnapshot
    ) {
        (
            _recordsSlice.records,
            _recordDetail.detail,
            _tasks,
            _memories,
            _trashRecords,
            _quickNoteWorkspace,
            _allDayWorkspace,
            _liveMinutesWorkspace,
            _ask
        )
    }

    private func releaseRetiredIfNonEmpty(
        _ retired: (
            records: [RecordSnapshot],
            detail: RecordDetailSnapshot?,
            tasks: [TaskSnapshot],
            memories: [MemorySnapshot],
            trashRecords: [TrashRecordSnapshot],
            quickNote: QuickNoteWorkspaceSnapshot,
            allDay: AllDayWorkspaceSnapshot,
            liveMinutes: LiveMinutesWorkspaceSnapshot,
            ask: AskSnapshot
        )
    ) {
        guard !retired.records.isEmpty
            || retired.detail != nil
            || !retired.tasks.isEmpty
            || !retired.memories.isEmpty
            || !retired.trashRecords.isEmpty
            || !retired.quickNote.cards.isEmpty
            || !retired.allDay.spans.isEmpty
            || !retired.liveMinutes.segments.isEmpty
            || !retired.ask.messages.isEmpty else {
            return
        }
        decodeQueue.releaseValuesOffMain(retired)
    }

    private func hasHeavyCollections(_ snapshot: HostSnapshot) -> Bool {
        !snapshot.records.isEmpty
            || snapshot.detail != nil
            || !snapshot.tasks.isEmpty
            || !snapshot.memories.isEmpty
            || snapshot.workspaces != nil
    }
}
