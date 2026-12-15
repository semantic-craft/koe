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
public final class TextInboxSyncBridge {
    public typealias UbiquitousItemScanner = @Sendable (URL) -> [URL]
    public typealias UbiquitousDownloadStatusReader = @Sendable (URL) -> URLUbiquitousItemDownloadingStatus?
    public typealias UbiquitousDownloadTrigger = @Sendable (URL) throws -> Void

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

    private static let permissionDeniedErrorText = "同步目录缺少读写授权，请在设置中重新选择同步目录"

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
    private var lastAutoPolledPendingKey: PendingPollKey?
    private var lastObservedIngestedByStore: (storeID: ObjectIdentifier, count: UInt64)?
    private var lastMigratedSourcePath: String?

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

    public func flushPendingOutboxSynchronously<TaskID: Equatable>(
        snapshot: InboxSyncSnapshot,
        store: HostSessionStore,
        invalidTaskID: TaskID,
        beginBackgroundTask: @MainActor (String, @escaping @MainActor @Sendable () -> Void) -> TaskID,
        endBackgroundTask: @MainActor (TaskID) -> Void,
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

        let taskID = beginBackgroundTask("KoeTextInboxSync") {}
        defer {
            if taskID != invalidTaskID {
                endBackgroundTask(taskID)
            }
        }

        let fm = FileManager.default
        var currentSnapshot = snapshot
        for passIndex in 0..<4 {
            let pendingSet = Set(currentSnapshot.outboxPendingFiles)
            settledOutboxByPath = settledOutboxByPath.filter { pendingSet.contains($0.key) }
            guard currentSnapshot.enabled, !currentSnapshot.outboxPendingFiles.isEmpty else {
                break
            }

            let trimmedInboxDir = currentSnapshot.inboxDir?.trimmingCharacters(in: .whitespacesAndNewlines)
            let lease: ResolvedInboxFolderLease?
            let destDir: URL
            if let destinationDirectoryOverride {
                lease = nil
                destDir = destinationDirectoryOverride
            } else if let trimmedInboxDir, !trimmedInboxDir.isEmpty {
                lease = InboxBookmarkStore.acquireLease(forPath: trimmedInboxDir, defaults: defaults)
                destDir = lease?.url ?? URL(fileURLWithPath: trimmedInboxDir, isDirectory: true)
            } else {
                let fallbackURL = Self.defaultInboxDirectoryURL(workspacePath: store.workspacePath)
                lease = InboxBookmarkStore.acquireLease(forPath: fallbackURL.path, defaults: defaults)
                destDir = lease?.url ?? fallbackURL
            }
            defer { lease?.release() }

            let stdDestURL = destDir.standardizedFileURL
            let nowUptime = uptimeProvider()
            let shouldBypassBackoff = ignoreBackoff && passIndex == 0
            let candidates = currentSnapshot.outboxPendingFiles.filter { rawPath in
                let trimmed = rawPath.trimmingCharacters(in: .whitespacesAndNewlines)
                guard let settled = settledOutboxByPath[trimmed] else { return true }
                guard settled.destPath == stdDestURL.path else { return true }
                if let attrs = try? fm.attributesOfItem(atPath: trimmed) {
                    let size = (attrs[.size] as? NSNumber)?.uint64Value ?? 0
                    let mtime = attrs[.modificationDate] as? Date
                    if size != settled.size || mtime != settled.modifiedAt {
                        return true
                    }
                }
                if settled.succeeded {
                    return false
                }
                if shouldBypassBackoff {
                    return true
                }
                return (nowUptime - settled.atUptime) >= retryBackoffSeconds
            }
            guard !candidates.isEmpty else {
                break
            }

            do {
                try Self.ensureWritableDirectory(at: stdDestURL, fileManager: fm)
            } catch {
                let message = Self.formatOutboxExportError(error)
                let failUptime = uptimeProvider()
                for srcPath in candidates {
                    let trimmed = srcPath.trimmingCharacters(in: .whitespacesAndNewlines)
                    let attrs = try? fm.attributesOfItem(atPath: trimmed)
                    settledOutboxByPath[trimmed] = SettledOutboxExport(
                        destPath: stdDestURL.path,
                        size: (attrs?[.size] as? NSNumber)?.uint64Value ?? 0,
                        modifiedAt: attrs?[.modificationDate] as? Date,
                        succeeded: false,
                        atUptime: failUptime
                    )
                    let rawName = (trimmed as NSString).lastPathComponent
                    let ackName = rawName.isEmpty ? srcPath : rawName
                    store.send(.ackInboxOutboxExport(fileName: ackName, error: message))
                }
                break
            }

            var madeProgress = false
            for srcPath in candidates {
                let trimmedSrc = srcPath.trimmingCharacters(in: .whitespacesAndNewlines)
                let fileName = (trimmedSrc as NSString).lastPathComponent
                guard !trimmedSrc.isEmpty,
                      !fileName.isEmpty,
                      fileName != ".",
                      fileName != "..",
                      !fileName.contains("/"),
                      !fileName.contains("\0") else {
                    settledOutboxByPath[trimmedSrc] = SettledOutboxExport(
                        destPath: stdDestURL.path,
                        size: 0,
                        modifiedAt: nil,
                        succeeded: false,
                        atUptime: uptimeProvider()
                    )
                    store.send(.ackInboxOutboxExport(
                        fileName: fileName.isEmpty ? srcPath : fileName,
                        error: OutboxExportFailure.invalidSourcePath(srcPath).localizedDescription
                    ))
                    continue
                }

                var observedSize: UInt64 = 0
                var observedMtime: Date?
                do {
                    let srcAttrs = try fm.attributesOfItem(atPath: trimmedSrc)
                    observedSize = (srcAttrs[.size] as? NSNumber)?.uint64Value ?? 0
                    observedMtime = srcAttrs[.modificationDate] as? Date
                    let srcType = srcAttrs[.type] as? FileAttributeType
                    if srcType == .typeSymbolicLink {
                        throw OutboxExportFailure.symbolicLinkRejected(trimmedSrc)
                    }
                    guard srcType == .typeRegular else {
                        throw OutboxExportFailure.notRegularFile(trimmedSrc)
                    }

                    let data = try Data(contentsOf: URL(fileURLWithPath: trimmedSrc, isDirectory: false))
                    let targetURL = stdDestURL.appendingPathComponent(fileName, isDirectory: false)
                    if let targetAttrs = try? fm.attributesOfItem(atPath: targetURL.path),
                       (targetAttrs[.type] as? FileAttributeType) == .typeSymbolicLink {
                        throw OutboxExportFailure.symbolicLinkRejected(targetURL.path)
                    }

                    var coordError: NSError?
                    var writeError: Error?
                    NSFileCoordinator(filePresenter: nil).coordinate(
                        writingItemAt: targetURL,
                        options: .forReplacing,
                        error: &coordError
                    ) { coordinatedURL in
                        do {
                            if let coordinatedAttrs = try? fm.attributesOfItem(atPath: coordinatedURL.path),
                               (coordinatedAttrs[.type] as? FileAttributeType) == .typeSymbolicLink {
                                throw OutboxExportFailure.symbolicLinkRejected(coordinatedURL.path)
                            }
                            try data.write(to: coordinatedURL, options: [.atomic])
                            Self.syncFile(atPath: coordinatedURL.path)
                        } catch {
                            writeError = error
                        }
                    }
                    if let error = coordError ?? writeError {
                        throw error
                    }

                    Self.syncDirectory(atPath: stdDestURL.path)
                    settledOutboxByPath[trimmedSrc] = SettledOutboxExport(
                        destPath: stdDestURL.path,
                        size: observedSize,
                        modifiedAt: observedMtime,
                        succeeded: true,
                        atUptime: uptimeProvider()
                    )
                    store.send(.ackInboxOutboxExport(fileName: fileName, error: nil))
                    madeProgress = true
                } catch {
                    settledOutboxByPath[trimmedSrc] = SettledOutboxExport(
                        destPath: stdDestURL.path,
                        size: observedSize,
                        modifiedAt: observedMtime,
                        succeeded: false,
                        atUptime: uptimeProvider()
                    )
                    store.send(.ackInboxOutboxExport(
                        fileName: fileName,
                        error: Self.formatOutboxExportError(error)
                    ))
                }
            }
            if !madeProgress {
                break
            }
            currentSnapshot = store.snapshot.inboxSync
        }
    }

    public func syncDirectoryWatcher(
        snapshot: InboxSyncSnapshot,
        store: HostSessionStore,
        forcePoll: Bool = false
    ) {
        guard snapshot.enabled,
              let rawDir = snapshot.inboxDir?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawDir.isEmpty else {
            stop()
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
            return
        }

        let canonicalPath = effectiveURL.resolvingSymlinksInPath().path
        let storeID = ObjectIdentifier(store)
        if lastObservedIngestedByStore?.storeID != storeID {
            lastObservedIngestedByStore = (storeID: storeID, count: snapshot.ingestedCount)
        } else {
            reconcileIngestedMarker(currentCount: snapshot.ingestedCount, store: store)
        }
        let activeHandle = watcherBox.withLockUnchecked { $0 }
        let isNewlyBound = activeHandle?.canonicalPath != canonicalPath || activeHandle?.storeID != storeID

        if isNewlyBound {
            let fd = Darwin.open(effectiveURL.path, O_EVTONLY | O_NOFOLLOW)
            guard fd >= 0 else {
                stop()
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
                    guard let current = self.watcherBox.withLockUnchecked({ $0 }),
                          current.bindingToken == bindingToken,
                          current.storeID == ObjectIdentifier(store) else {
                        return
                    }
                    self.lastAutoPolledPendingKey = nil
                    self.hydrateUbiquitousPacksIfNeeded(in: current.directoryURL)
                    self.dispatchPollIfIdle(store: store)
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
            if lastMigratedSourcePath != rawStdURL.path,
               store.snapshot.inboxSync.inboxDir != activeLease.standardizedPath {
                lastMigratedSourcePath = rawStdURL.path
                store.send(.configureInboxSync(enabled: true, inboxDir: activeLease.standardizedPath))
            }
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
                dispatchPollIfIdle(store: store)
            }
        } else {
            lastAutoPolledPendingKey = nil
        }
    }

    public func stop() {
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

    private func acquireOrReuseActiveLease(forPath standardizedPath: String) -> ResolvedInboxFolderLease? {
        let canonicalRequested = URL(fileURLWithPath: standardizedPath, isDirectory: true)
            .resolvingSymlinksInPath()
            .standardizedFileURL
            .path

        if let existing = activeLeaseBox.withLockUnchecked({ $0 }) {
            let existingCanonical = existing.url.resolvingSymlinksInPath().standardizedFileURL.path
            if existing.standardizedPath == standardizedPath || existingCanonical == canonicalRequested {
                var st = stat()
                if Darwin.lstat(existing.standardizedPath, &st) == 0,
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

    private static func ensureWritableDirectory(at stdDestURL: URL, fileManager: FileManager) throws {
        if let existingAttrs = try? fileManager.attributesOfItem(atPath: stdDestURL.path) {
            let type = existingAttrs[.type] as? FileAttributeType
            if type == .typeSymbolicLink {
                throw OutboxExportFailure.symbolicLinkRejected(stdDestURL.path)
            }
            guard type == .typeDirectory else {
                throw OutboxExportFailure.notDirectory(stdDestURL.path)
            }
            return
        }
        try fileManager.createDirectory(at: stdDestURL, withIntermediateDirectories: true)
        let createdAttrs = try fileManager.attributesOfItem(atPath: stdDestURL.path)
        let createdType = createdAttrs[.type] as? FileAttributeType
        if createdType == .typeSymbolicLink {
            throw OutboxExportFailure.symbolicLinkRejected(stdDestURL.path)
        }
        guard createdType == .typeDirectory else {
            throw OutboxExportFailure.notDirectory(stdDestURL.path)
        }
    }

    private static func formatOutboxExportError(_ error: Error) -> String {
        if InboxBookmarkStore.isPermissionDeniedError(error) {
            return permissionDeniedErrorText
        }
        return error.localizedDescription
    }

    private static func syncFile(atPath path: String) {
        let fd = Darwin.open(path, O_RDONLY | O_NOFOLLOW)
        guard fd >= 0 else { return }
        defer { _ = Darwin.close(fd) }
        if Darwin.fcntl(fd, F_FULLFSYNC) != 0 {
            _ = Darwin.fsync(fd)
        }
    }

    private static func syncDirectory(atPath path: String) {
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
