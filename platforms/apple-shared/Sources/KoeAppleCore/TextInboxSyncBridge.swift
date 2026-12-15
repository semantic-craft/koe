import Darwin
import Dispatch
import Foundation
import os

public struct InboxSyncSnapshot: Codable, Equatable, Sendable {
    public let localAudioRetentionDays: UInt32
    public let enabled: Bool
    public let inboxDir: String?
    public let pendingTransitCount: UInt64
    public let ingestedCount: UInt64
    public let exportedCount: UInt64
    public let outboxPendingFiles: [String]
    public let lastSyncedAtEpochSec: UInt64?
    public let lastError: String?

    private enum CodingKeys: String, CodingKey {
        case localAudioRetentionDays
        case enabled
        case inboxDir
        case pendingTransitCount
        case ingestedCount
        case exportedCount
        case outboxPendingFiles
        case lastSyncedAtEpochSec
        case lastError
    }

    public init(
        localAudioRetentionDays: UInt32 = 30,
        enabled: Bool = false,
        inboxDir: String? = nil,
        pendingTransitCount: UInt64 = 0,
        ingestedCount: UInt64 = 0,
        exportedCount: UInt64 = 0,
        outboxPendingFiles: [String] = [],
        lastSyncedAtEpochSec: UInt64? = nil,
        lastError: String? = nil
    ) {
        self.localAudioRetentionDays = localAudioRetentionDays
        self.enabled = enabled
        self.inboxDir = inboxDir
        self.pendingTransitCount = pendingTransitCount
        self.ingestedCount = ingestedCount
        self.exportedCount = exportedCount
        self.outboxPendingFiles = outboxPendingFiles
        self.lastSyncedAtEpochSec = lastSyncedAtEpochSec
        self.lastError = lastError
    }

    public static let empty = InboxSyncSnapshot()
}

extension InboxSyncSnapshot {
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        localAudioRetentionDays = try c.decodeIfPresent(UInt32.self, forKey: .localAudioRetentionDays) ?? 30
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        inboxDir = try c.decodeIfPresent(String.self, forKey: .inboxDir)
        pendingTransitCount = try c.decodeIfPresent(UInt64.self, forKey: .pendingTransitCount) ?? 0
        ingestedCount = try c.decodeIfPresent(UInt64.self, forKey: .ingestedCount) ?? 0
        exportedCount = try c.decodeIfPresent(UInt64.self, forKey: .exportedCount) ?? 0
        outboxPendingFiles = try c.decodeIfPresent([String].self, forKey: .outboxPendingFiles) ?? []
        lastSyncedAtEpochSec = try c.decodeIfPresent(UInt64.self, forKey: .lastSyncedAtEpochSec)
        lastError = try c.decodeIfPresent(String.self, forKey: .lastError)
    }
}

private enum OutboxExportFailure: LocalizedError {
    case invalidSourcePath(String)
    case symbolicLinkRejected(String)
    case notRegularFile(String)
    case notDirectory(String)
    case fileTooLarge(String)

    var errorDescription: String? {
        switch self {
        case let .invalidSourcePath(path):
            "无效的收件箱待导出路径：\(path)"
        case let .symbolicLinkRejected(path):
            "拒绝访问符号链接路径：\(path)"
        case let .notRegularFile(path):
            "待导出对象不是普通文件：\(path)"
        case let .notDirectory(path):
            "同步目标路径不是常规文件夹：\(path)"
        case let .fileTooLarge(path):
            "待导出资料包超出 16 MiB 上限：\(path)"
        }
    }
}

private final class InboxDirectoryFilePresenter: NSObject, NSFilePresenter, @unchecked Sendable {
    let presentedItemURL: URL?
    let presentedItemOperationQueue: OperationQueue
    private let onEvent: @Sendable () -> Void

    init(directoryURL: URL, onEvent: @escaping @Sendable () -> Void) {
        self.presentedItemURL = directoryURL
        let queue = OperationQueue()
        queue.name = "com.semanticcraft.koe.inbox-presenter"
        queue.maxConcurrentOperationCount = 1
        queue.qualityOfService = .utility
        self.presentedItemOperationQueue = queue
        self.onEvent = onEvent
        super.init()
    }

    func presentedItemDidChange() {
        onEvent()
    }

    func presentedSubitemDidAppear(at url: URL) {
        onEvent()
    }

    func presentedSubitemDidChange(at url: URL) {
        onEvent()
    }
}

@MainActor
private final class BackgroundTaskGuard<TaskID: Equatable> {
    private let invalidTaskID: TaskID
    private let endTask: @MainActor (TaskID) -> Void
    private var taskID: TaskID
    private var ended = false
    private var expiredDuringBegin = false
    private var assignedIDSet = false
    private var onExpireAction: (@MainActor @Sendable () -> Void)?

    init(invalidTaskID: TaskID, endTask: @escaping @MainActor (TaskID) -> Void) {
        self.invalidTaskID = invalidTaskID
        self.endTask = endTask
        self.taskID = invalidTaskID
    }

    func begin(
        name: String,
        beginTask: @MainActor (String, @escaping @MainActor @Sendable () -> Void) -> TaskID,
        onExpire: @escaping @MainActor @Sendable () -> Void
    ) {
        onExpireAction = onExpire
        let assigned = beginTask(name) { [weak self] in
            guard let self else { return }
            if self.assignedIDSet {
                self.onExpireAction?()
                self.finish()
            } else {
                self.expiredDuringBegin = true
            }
        }
        taskID = assigned
        assignedIDSet = true
        if expiredDuringBegin {
            onExpire()
            finish()
        }
    }

    func finish() {
        onExpireAction = nil
        guard !ended else { return }
        ended = true
        if taskID != invalidTaskID {
            let current = taskID
            taskID = invalidTaskID
            endTask(current)
        }
    }
}

@MainActor
public final class TextInboxSyncBridge {
    public typealias UbiquitousItemScanner = @Sendable (URL) -> [URL]
    public typealias UbiquitousDownloadStatusReader = @Sendable (URL) -> URLUbiquitousItemDownloadingStatus?
    public typealias UbiquitousDownloadTrigger = @Sendable (URL) throws -> Void

    private struct UncheckedSendableDefaults: @unchecked Sendable {
        let value: UserDefaults
    }

    private struct OutboxCandidateResult: Sendable {
        let trimmedSourcePath: String
        let fileName: String
        let observedSize: UInt64
        let observedMtime: Date?
        let errorMessage: String?
    }

    private struct OutboxBatchOutcome: Sendable {
        let destPath: String
        let migratedPath: String?
        let requestedPath: String?
        let directoryError: String?
        let itemResults: [OutboxCandidateResult]
    }

    private final class WatchedDirectoryHandle: @unchecked Sendable {
        let bindingToken: UUID
        let directoryURL: URL
        let canonicalPath: String
        let storeID: ObjectIdentifier
        let source: any DispatchSourceFileSystemObject
        let presenter: InboxDirectoryFilePresenter?
        private let invalidated = OSAllocatedUnfairLock<Bool>(initialState: false)

        init(
            bindingToken: UUID,
            directoryURL: URL,
            canonicalPath: String,
            storeID: ObjectIdentifier,
            source: any DispatchSourceFileSystemObject,
            presenter: InboxDirectoryFilePresenter?
        ) {
            self.bindingToken = bindingToken
            self.directoryURL = directoryURL
            self.canonicalPath = canonicalPath
            self.storeID = storeID
            self.source = source
            self.presenter = presenter
        }

        func invalidate() {
            let shouldInvalidate = invalidated.withLock { done -> Bool in
                if done { return false }
                done = true
                return true
            }
            guard shouldInvalidate else { return }
            if let presenter {
                NSFileCoordinator.removeFilePresenter(presenter)
            }
            source.cancel()
        }
    }

    private struct PendingPollKey: Equatable {
        let canonicalPath: String
        let pendingTransitCount: UInt64
        let ingestedCount: UInt64
        let lastSyncedAtEpochSec: UInt64?
        let lastError: String?
    }

    private struct SettledOutboxExport {
        let destPath: String
        let size: UInt64
        let modifiedAt: Date?
        let succeeded: Bool
        let atUptime: TimeInterval
    }

    nonisolated private static let maxTransitPackBytes = 16 * 1024 * 1024
    nonisolated private static let permissionDeniedErrorText = "同步目录缺少读写授权，请在设置中重新选择同步目录"

    private let watcherBox = OSAllocatedUnfairLock<WatchedDirectoryHandle?>(uncheckedState: nil)
    private let activeLeaseBox = OSAllocatedUnfairLock<ResolvedInboxFolderLease?>(uncheckedState: nil)
    private let retryBackoffSeconds: TimeInterval
    private let hydrationCooldownSeconds: TimeInterval
    private let uptimeProvider: () -> TimeInterval
    private let defaults: UserDefaults
    private let ubiquitousItemScanner: UbiquitousItemScanner
    private let ubiquitousStatusReader: UbiquitousDownloadStatusReader
    private let downloadTrigger: UbiquitousDownloadTrigger
    private var settledOutboxByPath: [String: SettledOutboxExport] = [:]
    private var hydrationCooldownByPath: [String: TimeInterval] = [:]
    private var isFlushingOutbox = false
    private var isPollingInbox = false
    private var lastWatchedSnapshot: (storeID: ObjectIdentifier, snapshot: InboxSyncSnapshot, bookmarkGen: UInt64)?
    private var lastAutoPolledPendingKey: PendingPollKey?
    private var lastObservedIngestedByStore: (storeID: ObjectIdentifier, count: UInt64)?
    private var lastMigratedSourcePath: String?
    private var presenterDebounceTask: Task<Void, Never>?
    private var activeBackgroundFlushToken: UUID?
    private var inFlightBackgroundFlushTask: Task<Void, Never>?
    private var pendingBackgroundFlush: (ignoreBackoff: Bool, destinationDirectoryOverride: URL?)?

    public init(
        retryBackoffSeconds: TimeInterval = 30,
        hydrationCooldownSeconds: TimeInterval = 15,
        uptimeProvider: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
        defaults: UserDefaults = .standard,
        ubiquitousItemScanner: @escaping UbiquitousItemScanner = { TextInboxSyncBridge.defaultUbiquitousItemScanner(in: $0) },
        ubiquitousStatusReader: @escaping UbiquitousDownloadStatusReader = { TextInboxSyncBridge.defaultUbiquitousStatusReader(for: $0) },
        downloadTrigger: @escaping UbiquitousDownloadTrigger = { try FileManager.default.startDownloadingUbiquitousItem(at: $0) }
    ) {
        self.retryBackoffSeconds = retryBackoffSeconds
        self.hydrationCooldownSeconds = hydrationCooldownSeconds
        self.uptimeProvider = uptimeProvider
        self.defaults = defaults
        self.ubiquitousItemScanner = ubiquitousItemScanner
        self.ubiquitousStatusReader = ubiquitousStatusReader
        self.downloadTrigger = downloadTrigger
    }

    deinit {
        Self.cancelWatchedDirectory(in: watcherBox)
        Self.releaseActiveLease(in: activeLeaseBox)
    }

    public static func persistSecurityScopedBookmark(
        for url: URL,
        defaults: UserDefaults = .standard
    ) -> String {
        switch InboxBookmarkStore.persistBookmark(for: url, defaults: defaults) {
        case let .success(path):
            return path
        case .failure:
            return url.standardizedFileURL.path
        }
    }

    public static func persistSecurityScopedBookmarkResult(
        for url: URL,
        defaults: UserDefaults = .standard
    ) -> Result<String, InboxBookmarkError> {
        InboxBookmarkStore.persistBookmark(for: url, defaults: defaults)
    }

    @discardableResult
    public static func applyPickedInboxFolder(
        _ result: Result<[URL], Error>,
        store: HostSessionStore,
        defaults: UserDefaults = .standard
    ) -> Bool {
        switch result {
        case let .success(urls):
            guard let selected = urls.first else { return false }
            let accessed = selected.startAccessingSecurityScopedResource()
            defer { if accessed { selected.stopAccessingSecurityScopedResource() } }
            switch persistSecurityScopedBookmarkResult(for: selected, defaults: defaults) {
            case let .success(persistedPath):
                store.send(.configureInboxSync(enabled: true, inboxDir: persistedPath))
                store.bridgeActions.flushInboxOutbox()
                return true
            case let .failure(error):
                store.reportNativeError(error.localizedDescription)
                return false
            }
        case let .failure(error):
            let nsError = error as NSError
            if !(nsError.domain == NSCocoaErrorDomain && nsError.code == NSUserCancelledError) {
                store.reportNativeError(error.localizedDescription)
            }
            return false
        }
    }

    public static func defaultInboxDirectoryURL(
        workspacePath: String? = nil,
        ubiquityContainerProvider: () -> URL? = { FileManager.default.url(forUbiquityContainerIdentifier: nil) }
    ) -> URL {
        if let container = ubiquityContainerProvider() {
            return container.appendingPathComponent("Documents/KoeInbox", isDirectory: true)
        }
        let baseWorkspace = workspacePath ?? HostSessionStore.defaultWorkspacePath()
        return URL(fileURLWithPath: baseWorkspace, isDirectory: true)
            .appendingPathComponent("KoeInbox", isDirectory: true)
    }

    public func clearSettledOutboxState() {
        settledOutboxByPath.removeAll()
    }

    public func flushPendingOutboxSynchronously<TaskID: Equatable>(
        snapshot: InboxSyncSnapshot,
        store: HostSessionStore,
        invalidTaskID: TaskID,
        beginBackgroundTask: @MainActor (String, @escaping @MainActor @Sendable () -> Void) -> TaskID,
        endBackgroundTask: @escaping @MainActor (TaskID) -> Void,
        destinationDirectoryOverride: URL? = nil,
        ignoreBackoff: Bool = false
    ) {
        guard snapshot.enabled, !snapshot.outboxPendingFiles.isEmpty, !isFlushingOutbox else {
            if !snapshot.enabled || snapshot.outboxPendingFiles.isEmpty {
                settledOutboxByPath.removeAll()
            }
            return
        }
        isFlushingOutbox = true
        defer { isFlushingOutbox = false }

        let cancelled = OSAllocatedUnfairLock(initialState: false)
        let bgGuard = BackgroundTaskGuard(invalidTaskID: invalidTaskID, endTask: endBackgroundTask)
        bgGuard.begin(name: "KoeTextInboxSync", beginTask: beginBackgroundTask) {
            cancelled.withLock { $0 = true }
        }
        defer { bgGuard.finish() }

        var currentSnapshot = snapshot
        for passIndex in 0..<4 {
            guard !cancelled.withLock({ $0 }) else { break }
            let pendingSet = Set(currentSnapshot.outboxPendingFiles)
            settledOutboxByPath = settledOutboxByPath.filter { pendingSet.contains($0.key) }
            guard currentSnapshot.enabled, !currentSnapshot.outboxPendingFiles.isEmpty else {
                break
            }

            let targetInfo = resolveOutboxTargetInfo(
                snapshot: currentSnapshot,
                workspacePath: store.workspacePath,
                destinationDirectoryOverride: destinationDirectoryOverride
            )
            let candidates = filterOutboxCandidates(
                pendingFiles: currentSnapshot.outboxPendingFiles,
                destPath: targetInfo.expectedDestPath,
                ignoreBackoff: ignoreBackoff && passIndex == 0
            )
            guard !candidates.isEmpty else {
                break
            }

            let outcome = Self.runOutboxExportPass(
                candidates: candidates,
                rawDestinationPath: targetInfo.rawPath,
                fallbackDestinationURL: targetInfo.fallbackURL,
                destinationDirectoryOverride: destinationDirectoryOverride,
                defaults: defaults
            )
            let madeProgress = applyOutboxBatchOutcome(outcome, rawPendingInputs: candidates, store: store)
            if !madeProgress {
                break
            }
            currentSnapshot = store.snapshot.inboxSync
        }
    }

    public func flushPendingOutboxInBackground<TaskID: Equatable>(
        snapshot: InboxSyncSnapshot,
        store: HostSessionStore,
        invalidTaskID: TaskID,
        beginBackgroundTask: @escaping @MainActor (String, @escaping @MainActor @Sendable () -> Void) -> TaskID,
        endBackgroundTask: @escaping @MainActor (TaskID) -> Void,
        destinationDirectoryOverride: URL? = nil,
        ignoreBackoff: Bool = false
    ) {
        guard snapshot.enabled, !snapshot.outboxPendingFiles.isEmpty else {
            settledOutboxByPath.removeAll()
            return
        }
        if isFlushingOutbox {
            if ignoreBackoff {
                let prev = pendingBackgroundFlush
                pendingBackgroundFlush = (
                    ignoreBackoff: true,
                    destinationDirectoryOverride: destinationDirectoryOverride ?? prev?.destinationDirectoryOverride
                )
            } else if pendingBackgroundFlush == nil {
                pendingBackgroundFlush = (
                    ignoreBackoff: false,
                    destinationDirectoryOverride: destinationDirectoryOverride
                )
            }
            return
        }

        let pendingSet = Set(snapshot.outboxPendingFiles)
        settledOutboxByPath = settledOutboxByPath.filter { pendingSet.contains($0.key) }
        let targetInfo = resolveOutboxTargetInfo(
            snapshot: snapshot,
            workspacePath: store.workspacePath,
            destinationDirectoryOverride: destinationDirectoryOverride
        )
        let candidates = filterOutboxCandidates(
            pendingFiles: snapshot.outboxPendingFiles,
            destPath: targetInfo.expectedDestPath,
            ignoreBackoff: ignoreBackoff
        )
        guard !candidates.isEmpty else {
            return
        }

        isFlushingOutbox = true
        let flushToken = UUID()
        activeBackgroundFlushToken = flushToken
        let cancelled = OSAllocatedUnfairLock(initialState: false)
        let bgGuard = BackgroundTaskGuard(invalidTaskID: invalidTaskID, endTask: endBackgroundTask)
        let sendableDefaults = UncheckedSendableDefaults(value: defaults)
        let workerTask = Task.detached(priority: .utility) { () -> OutboxBatchOutcome? in
            guard !cancelled.withLock({ $0 }), !Task.isCancelled else {
                return nil
            }
            return Self.runOutboxExportPass(
                candidates: candidates,
                rawDestinationPath: targetInfo.rawPath,
                fallbackDestinationURL: targetInfo.fallbackURL,
                destinationDirectoryOverride: destinationDirectoryOverride,
                defaults: sendableDefaults.value
            )
        }
        bgGuard.begin(name: "KoeTextInboxSync", beginTask: beginBackgroundTask) { [weak self] in
            cancelled.withLock { $0 = true }
            workerTask.cancel()
            guard let self, self.activeBackgroundFlushToken == flushToken else { return }
            self.inFlightBackgroundFlushTask?.cancel()
        }

        let task = Task { @MainActor [weak self, weak store] in
            defer { bgGuard.finish() }
            let outcome = await withTaskCancellationHandler {
                await workerTask.value
            } onCancel: {
                workerTask.cancel()
            }

            guard let self, self.activeBackgroundFlushToken == flushToken else { return }

            guard let outcome, let store, !cancelled.withLock({ $0 }), !Task.isCancelled else {
                self.activeBackgroundFlushToken = nil
                self.inFlightBackgroundFlushTask = nil
                self.isFlushingOutbox = false
                self.pendingBackgroundFlush = nil
                return
            }

            let madeProgress = self.applyOutboxBatchOutcome(
                outcome,
                rawPendingInputs: candidates,
                store: store
            )
            self.activeBackgroundFlushToken = nil
            self.inFlightBackgroundFlushTask = nil
            self.isFlushingOutbox = false
            let queued = self.pendingBackgroundFlush
            self.pendingBackgroundFlush = nil

            let nextSnapshot = store.snapshot.inboxSync
            if let queued {
                self.flushPendingOutboxInBackground(
                    snapshot: nextSnapshot,
                    store: store,
                    invalidTaskID: invalidTaskID,
                    beginBackgroundTask: beginBackgroundTask,
                    endBackgroundTask: endBackgroundTask,
                    destinationDirectoryOverride: queued.destinationDirectoryOverride,
                    ignoreBackoff: queued.ignoreBackoff
                )
            } else if madeProgress, nextSnapshot.enabled, !nextSnapshot.outboxPendingFiles.isEmpty {
                self.flushPendingOutboxInBackground(
                    snapshot: nextSnapshot,
                    store: store,
                    invalidTaskID: invalidTaskID,
                    beginBackgroundTask: beginBackgroundTask,
                    endBackgroundTask: endBackgroundTask,
                    destinationDirectoryOverride: destinationDirectoryOverride,
                    ignoreBackoff: false
                )
            }
        }
        inFlightBackgroundFlushTask = task
    }

    public func syncDirectoryWatcher(
        snapshot: InboxSyncSnapshot,
        store: HostSessionStore,
        forcePoll: Bool = false
    ) {
        let storeID = ObjectIdentifier(store)
        let bookmarkGen = InboxBookmarkStore.currentBookmarkGeneration
        if !forcePoll,
           let last = lastWatchedSnapshot,
           last.storeID == storeID,
           last.snapshot == snapshot,
           last.bookmarkGen == bookmarkGen {
            return
        }

        guard snapshot.enabled,
              let rawDir = snapshot.inboxDir?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawDir.isEmpty else {
            stop()
            lastWatchedSnapshot = (storeID: storeID, snapshot: snapshot, bookmarkGen: bookmarkGen)
            return
        }

        let fm = FileManager.default
        let rawStdURL = URL(fileURLWithPath: rawDir, isDirectory: true).standardizedFileURL
        let activeLease = acquireOrReuseActiveLease(forPath: rawStdURL.path)
        let effectiveURL = activeLease?.url.standardizedFileURL ?? rawStdURL

        do {
            try Self.ensureWritableDirectory(at: effectiveURL, fileManager: fm)
        } catch {
            stop()
            lastWatchedSnapshot = (storeID: storeID, snapshot: snapshot, bookmarkGen: InboxBookmarkStore.currentBookmarkGeneration)
            return
        }

        lastWatchedSnapshot = (storeID: storeID, snapshot: snapshot, bookmarkGen: InboxBookmarkStore.currentBookmarkGeneration)
        let canonicalPath = effectiveURL.resolvingSymlinksInPath().path
        if lastObservedIngestedByStore?.storeID != storeID {
            lastObservedIngestedByStore = (storeID: storeID, count: snapshot.ingestedCount)
        } else {
            reconcileIngestedMarker(currentCount: snapshot.ingestedCount, store: store)
        }
        let activeHandle = watcherBox.withLockUnchecked { $0 }
        let isNewlyBound = activeHandle?.canonicalPath != canonicalPath || activeHandle?.storeID != storeID

        if isNewlyBound {
            presenterDebounceTask?.cancel()
            presenterDebounceTask = nil
            let fd = Darwin.open(effectiveURL.path, O_EVTONLY | O_NOFOLLOW)
            guard fd >= 0 else {
                stop()
                lastWatchedSnapshot = (storeID: storeID, snapshot: snapshot, bookmarkGen: InboxBookmarkStore.currentBookmarkGeneration)
                return
            }
            let source = DispatchSource.makeFileSystemObjectSource(
                fileDescriptor: fd,
                eventMask: [.write, .extend, .rename, .delete],
                queue: .main
            )
            let bindingToken = UUID()
            let presenter = InboxDirectoryFilePresenter(directoryURL: effectiveURL) { [weak self, weak store] in
                Task { @MainActor [weak self, weak store] in
                    guard let self, let store else { return }
                    self.schedulePresenterEvent(bindingToken: bindingToken, store: store)
                }
            }
            let handle = WatchedDirectoryHandle(
                bindingToken: bindingToken,
                directoryURL: effectiveURL,
                canonicalPath: canonicalPath,
                storeID: storeID,
                source: source,
                presenter: presenter
            )
            source.setEventHandler { [weak self, weak store, weak handle] in
                MainActor.assumeIsolated {
                    guard let self, let store, let handle else { return }
                    let current = self.watcherBox.withLockUnchecked { $0 }
                    guard current === handle else { return }
                    let events = handle.source.data
                    self.lastAutoPolledPendingKey = nil
                    if events.contains(.delete) || events.contains(.rename) {
                        Self.cancelWatchedDirectory(in: self.watcherBox)
                        self.lastWatchedSnapshot = nil
                        self.syncDirectoryWatcher(
                            snapshot: store.settings.inboxSync,
                            store: store,
                            forcePoll: true
                        )
                        return
                    }
                    self.hydrateUbiquitousPacksIfNeeded(in: handle.directoryURL)
                    self.dispatchPollIfIdle(store: store)
                }
            }
            source.setCancelHandler {
                _ = Darwin.close(fd)
            }
            let previous = watcherBox.withLockUnchecked { current -> WatchedDirectoryHandle? in
                let old = current
                current = handle
                return old
            }
            previous?.invalidate()
            NSFileCoordinator.addFilePresenter(presenter)
            source.resume()
            lastAutoPolledPendingKey = nil
        }

        if let activeLease, activeLease.pathMigrated {
            syncMigratedInboxDirIfNeeded(
                from: rawStdURL.path,
                to: activeLease.standardizedPath,
                store: store
            )
        } else {
            lastMigratedSourcePath = nil
        }

        if isNewlyBound || forcePoll {
            hydrateUbiquitousPacksIfNeeded(in: effectiveURL)
            dispatchPollIfIdle(store: store)
        } else if snapshot.pendingTransitCount > 0 {
            let key = PendingPollKey(
                canonicalPath: canonicalPath,
                pendingTransitCount: snapshot.pendingTransitCount,
                ingestedCount: snapshot.ingestedCount,
                lastSyncedAtEpochSec: snapshot.lastSyncedAtEpochSec,
                lastError: snapshot.lastError
            )
            if lastAutoPolledPendingKey != key {
                lastAutoPolledPendingKey = key
                hydrateUbiquitousPacksIfNeeded(in: effectiveURL)
                dispatchPollIfIdle(store: store)
            }
        } else {
            lastAutoPolledPendingKey = nil
        }
    }

    public func stop() {
        presenterDebounceTask?.cancel()
        presenterDebounceTask = nil
        activeBackgroundFlushToken = nil
        inFlightBackgroundFlushTask?.cancel()
        inFlightBackgroundFlushTask = nil
        pendingBackgroundFlush = nil
        isFlushingOutbox = false
        lastWatchedSnapshot = nil
        lastAutoPolledPendingKey = nil
        lastObservedIngestedByStore = nil
        lastMigratedSourcePath = nil
        hydrationCooldownByPath.removeAll()
        Self.cancelWatchedDirectory(in: watcherBox)
        Self.releaseActiveLease(in: activeLeaseBox)
    }

    public func hydrateUbiquitousPacksIfNeeded(in directoryURL: URL) {
        let now = uptimeProvider()
        if hydrationCooldownByPath.count > 256 {
            hydrationCooldownByPath = hydrationCooldownByPath.filter {
                (now - $0.value) < hydrationCooldownSeconds
            }
        }

        for itemURL in ubiquitousItemScanner(directoryURL) {
            let name = itemURL.lastPathComponent
            let isPlaceholder = Self.isPendingICloudPlaceholderName(name)
            let isPack = !isPlaceholder && Self.isValidKoepackEntryName(name)
            guard isPlaceholder || isPack else { continue }

            var st = stat()
            if Darwin.lstat(itemURL.path, &st) == 0 {
                let fileType = st.st_mode & S_IFMT
                if fileType == S_IFLNK || fileType != S_IFREG {
                    continue
                }
            }

            let needsDownload = isPlaceholder || (ubiquitousStatusReader(itemURL) == .notDownloaded)
            guard needsDownload else { continue }

            let cooldownKey = itemURL.standardizedFileURL.path
            if let lastTriggered = hydrationCooldownByPath[cooldownKey],
               (now - lastTriggered) < hydrationCooldownSeconds {
                continue
            }
            hydrationCooldownByPath[cooldownKey] = now
            try? downloadTrigger(itemURL)
        }
    }

    nonisolated public static func defaultUbiquitousItemScanner(in directoryURL: URL) -> [URL] {
        (try? FileManager.default.contentsOfDirectory(
            at: directoryURL,
            includingPropertiesForKeys: [
                .isSymbolicLinkKey,
                .isRegularFileKey,
                .ubiquitousItemDownloadingStatusKey,
            ],
            options: [.skipsSubdirectoryDescendants]
        )) ?? []
    }

    nonisolated public static func defaultUbiquitousStatusReader(for itemURL: URL) -> URLUbiquitousItemDownloadingStatus? {
        try? itemURL.resourceValues(forKeys: [.ubiquitousItemDownloadingStatusKey]).ubiquitousItemDownloadingStatus
    }

    static func isValidKoepackEntryName(_ name: String) -> Bool {
        !name.isEmpty
            && !name.hasPrefix(".")
            && !name.hasSuffix(".icloud")
            && name.hasSuffix(".koepack")
            && !name.contains("/")
            && !name.contains("\\")
    }

    static func isPendingICloudPlaceholderName(_ name: String) -> Bool {
        guard name.hasPrefix("."), name.hasSuffix(".icloud") else {
            return false
        }
        let inner = String(name.dropFirst().dropLast(".icloud".count))
        return isValidKoepackEntryName(inner)
    }

    private func schedulePresenterEvent(bindingToken: UUID, store: HostSessionStore) {
        guard let current = watcherBox.withLockUnchecked({ $0 }),
              current.bindingToken == bindingToken,
              current.storeID == ObjectIdentifier(store) else {
            return
        }
        presenterDebounceTask?.cancel()
        presenterDebounceTask = Task { @MainActor [weak self, weak store] in
            try? await Task.sleep(for: .milliseconds(100))
            guard !Task.isCancelled, let self, let store else { return }
            guard let active = self.watcherBox.withLockUnchecked({ $0 }),
                  active.bindingToken == bindingToken,
                  active.storeID == ObjectIdentifier(store) else {
                return
            }
            self.presenterDebounceTask = nil
            self.lastAutoPolledPendingKey = nil
            self.hydrateUbiquitousPacksIfNeeded(in: active.directoryURL)
            self.dispatchPollIfIdle(store: store)
        }
    }

    private func resolveOutboxTargetInfo(
        snapshot: InboxSyncSnapshot,
        workspacePath: String,
        destinationDirectoryOverride: URL?
    ) -> (rawPath: String?, fallbackURL: URL, expectedDestPath: String) {
        if let destinationDirectoryOverride {
            let stdPath = destinationDirectoryOverride.standardizedFileURL.path
            return (nil, destinationDirectoryOverride.standardizedFileURL, stdPath)
        }
        if let trimmed = snapshot.inboxDir?.trimmingCharacters(in: .whitespacesAndNewlines),
           !trimmed.isEmpty {
            let stdURL = URL(fileURLWithPath: trimmed, isDirectory: true).standardizedFileURL
            return (trimmed, stdURL, stdURL.path)
        }
        let fallbackURL = Self.defaultInboxDirectoryURL(workspacePath: workspacePath).standardizedFileURL
        return (fallbackURL.path, fallbackURL, fallbackURL.path)
    }

    private func filterOutboxCandidates(
        pendingFiles: [String],
        destPath: String,
        ignoreBackoff: Bool
    ) -> [String] {
        let nowUptime = uptimeProvider()
        return pendingFiles.filter { rawPath in
            let trimmed = rawPath.trimmingCharacters(in: .whitespacesAndNewlines)
            guard let settled = settledOutboxByPath[trimmed] else { return true }
            if let statInfo = Self.statSizeAndMtime(atPath: trimmed) {
                if statInfo.size != settled.size || statInfo.modifiedAt != settled.modifiedAt {
                    return true
                }
            }
            if settled.succeeded {
                return false
            }
            if settled.destPath != destPath {
                return true
            }
            if ignoreBackoff {
                return true
            }
            return (nowUptime - settled.atUptime) >= retryBackoffSeconds
        }
    }

    private func applyOutboxBatchOutcome(
        _ outcome: OutboxBatchOutcome,
        rawPendingInputs: [String],
        store: HostSessionStore
    ) -> Bool {
        if let migratedPath = outcome.migratedPath, let requestedPath = outcome.requestedPath {
            syncMigratedInboxDirIfNeeded(from: requestedPath, to: migratedPath, store: store)
        }

        if let directoryError = outcome.directoryError {
            let failUptime = uptimeProvider()
            for srcPath in rawPendingInputs {
                let trimmed = srcPath.trimmingCharacters(in: .whitespacesAndNewlines)
                let statInfo = Self.statSizeAndMtime(atPath: trimmed)
                settledOutboxByPath[trimmed] = SettledOutboxExport(
                    destPath: outcome.destPath,
                    size: statInfo?.size ?? 0,
                    modifiedAt: statInfo?.modifiedAt,
                    succeeded: false,
                    atUptime: failUptime
                )
                let rawName = (trimmed as NSString).lastPathComponent
                let ackName = rawName.isEmpty ? srcPath : rawName
                _ = store.sendReturningError(.ackInboxOutboxExport(fileName: ackName, error: directoryError))
            }
            return false
        }

        var madeProgress = false
        for item in outcome.itemResults {
            if let errorMessage = item.errorMessage {
                settledOutboxByPath[item.trimmedSourcePath] = SettledOutboxExport(
                    destPath: outcome.destPath,
                    size: item.observedSize,
                    modifiedAt: item.observedMtime,
                    succeeded: false,
                    atUptime: uptimeProvider()
                )
                _ = store.sendReturningError(.ackInboxOutboxExport(fileName: item.fileName, error: errorMessage))
                continue
            }

            let ackError = store.sendReturningError(.ackInboxOutboxExport(fileName: item.fileName, error: nil))
            let stillPending = store.snapshot.inboxSync.outboxPendingFiles.contains {
                $0.trimmingCharacters(in: .whitespacesAndNewlines) == item.trimmedSourcePath
            }
            let ackVerified = (ackError == nil) && !stillPending
            settledOutboxByPath[item.trimmedSourcePath] = SettledOutboxExport(
                destPath: outcome.destPath,
                size: item.observedSize,
                modifiedAt: item.observedMtime,
                succeeded: ackVerified,
                atUptime: uptimeProvider()
            )
            if ackVerified {
                madeProgress = true
            }
        }
        return madeProgress
    }

    private func syncMigratedInboxDirIfNeeded(
        from requestedPath: String,
        to migratedPath: String,
        store: HostSessionStore
    ) {
        guard lastMigratedSourcePath != requestedPath,
              store.snapshot.inboxSync.inboxDir != migratedPath else {
            return
        }
        lastMigratedSourcePath = requestedPath
        store.send(.configureInboxSync(enabled: true, inboxDir: migratedPath))
    }

    nonisolated private static func runOutboxExportPass(
        candidates: [String],
        rawDestinationPath: String?,
        fallbackDestinationURL: URL,
        destinationDirectoryOverride: URL?,
        defaults: UserDefaults
    ) -> OutboxBatchOutcome {
        let lease: ResolvedInboxFolderLease?
        let destURL: URL
        if let destinationDirectoryOverride {
            lease = nil
            destURL = destinationDirectoryOverride.standardizedFileURL
        } else if let rawDestinationPath {
            lease = InboxBookmarkStore.acquireLease(forPath: rawDestinationPath, defaults: defaults)
            destURL = (lease?.url ?? fallbackDestinationURL).standardizedFileURL
        } else {
            lease = nil
            destURL = fallbackDestinationURL.standardizedFileURL
        }
        defer { lease?.release() }

        let migratedPath = lease?.pathMigrated == true ? lease?.standardizedPath : nil
        do {
            try ensureWritableDirectory(at: destURL, fileManager: .default)
        } catch {
            return OutboxBatchOutcome(
                destPath: destURL.path,
                migratedPath: migratedPath,
                requestedPath: rawDestinationPath,
                directoryError: formatOutboxExportError(error),
                itemResults: []
            )
        }

        var results: [OutboxCandidateResult] = []
        results.reserveCapacity(candidates.count)
        for srcPath in candidates {
            let trimmedSrc = srcPath.trimmingCharacters(in: .whitespacesAndNewlines)
            let fileName = (trimmedSrc as NSString).lastPathComponent
            guard !trimmedSrc.isEmpty,
                  !fileName.isEmpty,
                  fileName != ".",
                  fileName != "..",
                  !fileName.contains("/"),
                  !fileName.contains("\0") else {
                results.append(OutboxCandidateResult(
                    trimmedSourcePath: trimmedSrc,
                    fileName: fileName.isEmpty ? srcPath : fileName,
                    observedSize: 0,
                    observedMtime: nil,
                    errorMessage: OutboxExportFailure.invalidSourcePath(srcPath).localizedDescription
                ))
                continue
            }

            var observedSize: UInt64 = 0
            var observedMtime: Date?
            do {
                let sourceFile = try readBoundedRegularFileNoFollow(atPath: trimmedSrc, maxBytes: maxTransitPackBytes)
                observedSize = sourceFile.size
                observedMtime = sourceFile.modifiedAt

                let targetURL = destURL.appendingPathComponent(fileName, isDirectory: false)
                if let symlinkPath = InboxBookmarkStore.symlinkComponentPath(for: targetURL) {
                    throw OutboxExportFailure.symbolicLinkRejected(symlinkPath)
                }

                var coordError: NSError?
                var writeError: Error?
                NSFileCoordinator(filePresenter: nil).coordinate(
                    writingItemAt: targetURL,
                    options: .forReplacing,
                    error: &coordError
                ) { coordinatedURL in
                    do {
                        if let symlinkPath = InboxBookmarkStore.symlinkComponentPath(for: coordinatedURL) {
                            throw OutboxExportFailure.symbolicLinkRejected(symlinkPath)
                        }
                        try sourceFile.data.write(to: coordinatedURL, options: [.atomic])
                        syncFile(atPath: coordinatedURL.path)
                    } catch {
                        writeError = error
                    }
                }
                if let error = coordError ?? writeError {
                    throw error
                }
                syncDirectory(atPath: destURL.path)
                results.append(OutboxCandidateResult(
                    trimmedSourcePath: trimmedSrc,
                    fileName: fileName,
                    observedSize: observedSize,
                    observedMtime: observedMtime,
                    errorMessage: nil
                ))
            } catch {
                results.append(OutboxCandidateResult(
                    trimmedSourcePath: trimmedSrc,
                    fileName: fileName,
                    observedSize: observedSize,
                    observedMtime: observedMtime,
                    errorMessage: formatOutboxExportError(error)
                ))
            }
        }

        return OutboxBatchOutcome(
            destPath: destURL.path,
            migratedPath: migratedPath,
            requestedPath: rawDestinationPath,
            directoryError: nil,
            itemResults: results
        )
    }

    nonisolated private static func readBoundedRegularFileNoFollow(
        atPath path: String,
        maxBytes: Int
    ) throws -> (data: Data, size: UInt64, modifiedAt: Date?) {
        let fd = Darwin.open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
        if fd < 0 {
            let code = errno
            if code == ELOOP {
                throw OutboxExportFailure.symbolicLinkRejected(path)
            }
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(code))
        }
        defer { _ = Darwin.close(fd) }

        var st = stat()
        guard Darwin.fstat(fd, &st) == 0 else {
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
        }
        let fileType = st.st_mode & S_IFMT
        if fileType == S_IFLNK {
            throw OutboxExportFailure.symbolicLinkRejected(path)
        }
        guard fileType == S_IFREG else {
            throw OutboxExportFailure.notRegularFile(path)
        }
        let rawSize = st.st_size
        guard rawSize >= 0, rawSize <= Int64(maxBytes) else {
            throw OutboxExportFailure.fileTooLarge(path)
        }

        var data = Data()
        data.reserveCapacity(Int(rawSize))
        var buffer = [UInt8](repeating: 0, count: 64 * 1024)
        while true {
            let count = buffer.withUnsafeMutableBytes { rawBuf -> Int in
                guard let base = rawBuf.baseAddress else { return -1 }
                return Darwin.read(fd, base, rawBuf.count)
            }
            if count > 0 {
                if data.count + count > maxBytes {
                    throw OutboxExportFailure.fileTooLarge(path)
                }
                data.append(buffer, count: count)
            } else if count == 0 {
                break
            } else if errno == EINTR {
                continue
            } else {
                throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
            }
        }

        let mtime = Date(
            timeIntervalSince1970: TimeInterval(st.st_mtimespec.tv_sec)
                + TimeInterval(st.st_mtimespec.tv_nsec) / 1_000_000_000.0
        )
        return (data, UInt64(data.count), mtime)
    }

    nonisolated private static func statSizeAndMtime(
        atPath path: String
    ) -> (size: UInt64, modifiedAt: Date?)? {
        var st = stat()
        guard Darwin.lstat(path, &st) == 0,
              (st.st_mode & S_IFMT) == S_IFREG,
              st.st_size >= 0 else {
            return nil
        }
        let mtime = Date(
            timeIntervalSince1970: TimeInterval(st.st_mtimespec.tv_sec)
                + TimeInterval(st.st_mtimespec.tv_nsec) / 1_000_000_000.0
        )
        return (UInt64(st.st_size), mtime)
    }

    private func acquireOrReuseActiveLease(forPath standardizedPath: String) -> ResolvedInboxFolderLease? {
        let canonicalRequested = URL(fileURLWithPath: standardizedPath, isDirectory: true)
            .resolvingSymlinksInPath()
            .standardizedFileURL
            .path

        if let existing = activeLeaseBox.withLockUnchecked({ $0 }) {
            let existingCanonical = existing.url.resolvingSymlinksInPath().standardizedFileURL.path
            if existing.standardizedPath == standardizedPath || existingCanonical == canonicalRequested {
                var st = stat()
                if InboxBookmarkStore.symlinkComponentPath(for: existing.url) == nil,
                   Darwin.lstat(existing.standardizedPath, &st) == 0,
                   (st.st_mode & S_IFMT) == S_IFDIR,
                   Darwin.access(existing.standardizedPath, R_OK | W_OK) == 0 {
                    return existing
                }
            }
        }

        guard let next = InboxBookmarkStore.acquireLease(forPath: standardizedPath, defaults: defaults) else {
            Self.releaseActiveLease(in: activeLeaseBox)
            return nil
        }

        let previous = activeLeaseBox.withLockUnchecked { slot -> ResolvedInboxFolderLease? in
            let old = slot
            slot = next
            return old
        }
        previous?.release()
        return next
    }

    nonisolated private static func ensureWritableDirectory(
        at stdDestURL: URL,
        fileManager: FileManager
    ) throws {
        if let symlinkPath = InboxBookmarkStore.symlinkComponentPath(for: stdDestURL) {
            throw OutboxExportFailure.symbolicLinkRejected(symlinkPath)
        }

        var st = stat()
        if Darwin.lstat(stdDestURL.path, &st) == 0 {
            let fileType = st.st_mode & S_IFMT
            if fileType == S_IFLNK {
                throw OutboxExportFailure.symbolicLinkRejected(stdDestURL.path)
            }
            guard fileType == S_IFDIR else {
                throw OutboxExportFailure.notDirectory(stdDestURL.path)
            }
            guard Darwin.access(stdDestURL.path, R_OK | W_OK) == 0 else {
                throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
            }
            return
        }

        let statErr = errno
        if statErr == EACCES || statErr == EPERM {
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(statErr))
        }

        try fileManager.createDirectory(at: stdDestURL, withIntermediateDirectories: true)
        if let symlinkPath = InboxBookmarkStore.symlinkComponentPath(for: stdDestURL) {
            throw OutboxExportFailure.symbolicLinkRejected(symlinkPath)
        }
        guard Darwin.lstat(stdDestURL.path, &st) == 0 else {
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
        }
        guard (st.st_mode & S_IFMT) == S_IFDIR else {
            throw OutboxExportFailure.notDirectory(stdDestURL.path)
        }
        guard Darwin.access(stdDestURL.path, R_OK | W_OK) == 0 else {
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
        }
    }

    nonisolated private static func formatOutboxExportError(_ error: Error) -> String {
        if InboxBookmarkStore.isPermissionDeniedError(error) {
            return permissionDeniedErrorText
        }
        return error.localizedDescription
    }

    nonisolated private static func syncFile(atPath path: String) {
        let fd = Darwin.open(path, O_RDONLY | O_NOFOLLOW)
        guard fd >= 0 else { return }
        defer { _ = Darwin.close(fd) }
        if Darwin.fcntl(fd, F_FULLFSYNC) != 0 {
            _ = Darwin.fsync(fd)
        }
    }

    nonisolated private static func syncDirectory(atPath path: String) {
        let fd = Darwin.open(path, O_RDONLY | O_NOFOLLOW)
        guard fd >= 0 else { return }
        defer { _ = Darwin.close(fd) }
        _ = Darwin.fsync(fd)
    }

    nonisolated private static func releaseActiveLease(
        in box: OSAllocatedUnfairLock<ResolvedInboxFolderLease?>
    ) {
        let previous = box.withLockUnchecked { slot -> ResolvedInboxFolderLease? in
            let old = slot
            slot = nil
            return old
        }
        previous?.release()
    }

    private func dispatchPollIfIdle(store: HostSessionStore) {
        guard !isPollingInbox else { return }
        isPollingInbox = true
        defer { isPollingInbox = false }
        let storeID = ObjectIdentifier(store)
        if lastObservedIngestedByStore?.storeID != storeID {
            lastObservedIngestedByStore = (storeID: storeID, count: store.snapshot.inboxSync.ingestedCount)
        }
        store.send(.pollInboxSync)
        let updated = store.snapshot.inboxSync
        reconcileIngestedMarker(currentCount: updated.ingestedCount, store: store)
        if updated.pendingTransitCount > 0,
           let currentPath = watcherBox.withLockUnchecked({ $0?.canonicalPath }) {
            lastAutoPolledPendingKey = PendingPollKey(
                canonicalPath: currentPath,
                pendingTransitCount: updated.pendingTransitCount,
                ingestedCount: updated.ingestedCount,
                lastSyncedAtEpochSec: updated.lastSyncedAtEpochSec,
                lastError: updated.lastError
            )
        } else {
            lastAutoPolledPendingKey = nil
        }
    }

    private func reconcileIngestedMarker(currentCount: UInt64, store: HostSessionStore) {
        let storeID = ObjectIdentifier(store)
        guard let previous = lastObservedIngestedByStore, previous.storeID == storeID else {
            lastObservedIngestedByStore = (storeID: storeID, count: currentCount)
            return
        }
        if currentCount > previous.count {
            let delta = currentCount - previous.count
            lastObservedIngestedByStore = (storeID: storeID, count: currentCount)
            store.diagnostics.recordAcceptanceMarker(
                .inboxPackIngested,
                category: "inbox",
                detail: "count=\(delta) total=\(currentCount)",
                workspacePath: store.workspacePath
            )
        } else if currentCount < previous.count {
            lastObservedIngestedByStore = (storeID: storeID, count: currentCount)
        }
    }

    nonisolated private static func cancelWatchedDirectory(
        in box: OSAllocatedUnfairLock<WatchedDirectoryHandle?>
    ) {
        let previous = box.withLockUnchecked { current -> WatchedDirectoryHandle? in
            let old = current
            current = nil
            return old
        }
        previous?.invalidate()
    }
}
