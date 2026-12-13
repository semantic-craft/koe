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
    case atomicRenameFailed(Int32)

    var errorDescription: String? {
        switch self {
        case let .invalidSourcePath(path):
            "无效的收件箱待导出路径：\(path)"
        case let .symbolicLinkRejected(path):
            "拒绝访问符号链接路径：\(path)"
        case let .notRegularFile(path):
            "待导出对象不是普通文件：\(path)"
        case let .atomicRenameFailed(code):
            "原子替换收件箱文件失败（errno=\(code)）"
        }
    }
}

@MainActor
public final class TextInboxSyncBridge {
    private final class WatchedDirectoryHandle {
        let canonicalPath: String
        let storeID: ObjectIdentifier
        let source: any DispatchSourceFileSystemObject

        init(canonicalPath: String, storeID: ObjectIdentifier, source: any DispatchSourceFileSystemObject) {
            self.canonicalPath = canonicalPath
            self.storeID = storeID
            self.source = source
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

    private let watcherBox = OSAllocatedUnfairLock<WatchedDirectoryHandle?>(uncheckedState: nil)
    private let securityScopedURLBox = OSAllocatedUnfairLock<URL?>(uncheckedState: nil)
    private let retryBackoffSeconds: TimeInterval
    private let uptimeProvider: () -> TimeInterval
    private var settledOutboxByPath: [String: SettledOutboxExport] = [:]
    private var isFlushingOutbox = false
    private var isPollingInbox = false
    private var lastAutoPolledPendingKey: PendingPollKey?
    private var lastObservedIngestedByStore: (storeID: ObjectIdentifier, count: UInt64)?

    public init(
        retryBackoffSeconds: TimeInterval = 30,
        uptimeProvider: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    ) {
        self.retryBackoffSeconds = retryBackoffSeconds
        self.uptimeProvider = uptimeProvider
    }

    deinit {
        Self.cancelWatchedDirectory(in: watcherBox)
        Self.releaseSecurityScopedURL(in: securityScopedURLBox)
    }

    #if os(macOS)
    private static func bookmarkDefaultsKey(for standardizedPath: String) -> String {
        "koe.inboxSync.securityBookmark.\(standardizedPath)"
    }

    public static func persistSecurityScopedBookmark(
        for url: URL,
        defaults: UserDefaults = .standard
    ) -> String {
        let standardized = url.standardizedFileURL
        if let data = try? standardized.bookmarkData(
            options: [.withSecurityScope],
            includingResourceValuesForKeys: nil,
            relativeTo: nil
        ) {
            defaults.set(data, forKey: bookmarkDefaultsKey(for: standardized.path))
        }
        return standardized.path
    }

    private func activateSecurityScopedBookmarkIfNeeded(
        forPath standardizedPath: String,
        defaults: UserDefaults = .standard
    ) {
        let current = securityScopedURLBox.withLockUnchecked { $0 }
        if current?.standardizedFileURL.path == standardizedPath {
            return
        }
        guard let data = defaults.data(forKey: Self.bookmarkDefaultsKey(for: standardizedPath)) else {
            Self.releaseSecurityScopedURL(in: securityScopedURLBox)
            return
        }
        var stale = false
        guard let resolved = try? URL(
            resolvingBookmarkData: data,
            options: [.withSecurityScope],
            relativeTo: nil,
            bookmarkDataIsStale: &stale
        ) else {
            return
        }
        guard resolved.startAccessingSecurityScopedResource() else {
            return
        }
        if stale {
            _ = Self.persistSecurityScopedBookmark(for: resolved, defaults: defaults)
        }
        let previous = securityScopedURLBox.withLockUnchecked { slot -> URL? in
            let old = slot
            slot = resolved
            return old
        }
        previous?.stopAccessingSecurityScopedResource()
    }
    #endif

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
        destinationDirectoryOverride: URL? = nil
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
        for _ in 0..<4 {
            let pendingSet = Set(currentSnapshot.outboxPendingFiles)
            settledOutboxByPath = settledOutboxByPath.filter { pendingSet.contains($0.key) }
            guard currentSnapshot.enabled, !currentSnapshot.outboxPendingFiles.isEmpty else {
                break
            }

            let trimmedInboxDir = currentSnapshot.inboxDir?.trimmingCharacters(in: .whitespacesAndNewlines)
            let destDir: URL
            if let destinationDirectoryOverride {
                destDir = destinationDirectoryOverride
            } else if let trimmedInboxDir, !trimmedInboxDir.isEmpty {
                destDir = URL(fileURLWithPath: trimmedInboxDir, isDirectory: true)
            } else {
                destDir = Self.defaultInboxDirectoryURL(workspacePath: store.workspacePath)
            }

            let stdDestURL = destDir.standardizedFileURL
            let nowUptime = uptimeProvider()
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
                return (nowUptime - settled.atUptime) >= retryBackoffSeconds
            }
            guard !candidates.isEmpty else {
                break
            }

            do {
                if let existingAttrs = try? fm.attributesOfItem(atPath: stdDestURL.path),
                   (existingAttrs[.type] as? FileAttributeType) == .typeSymbolicLink {
                    throw OutboxExportFailure.symbolicLinkRejected(stdDestURL.path)
                }
                try fm.createDirectory(at: stdDestURL, withIntermediateDirectories: true)
                let createdAttrs = try fm.attributesOfItem(atPath: stdDestURL.path)
                if (createdAttrs[.type] as? FileAttributeType) == .typeSymbolicLink {
                    throw OutboxExportFailure.symbolicLinkRejected(stdDestURL.path)
                }
            } catch {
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
                    store.send(.ackInboxOutboxExport(fileName: ackName, error: error.localizedDescription))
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

                let stagingURL = stdDestURL.appendingPathComponent(
                    ".koepack-staging-\(UUID().uuidString).tmp",
                    isDirectory: false
                )
                defer { try? fm.removeItem(at: stagingURL) }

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
                    try data.write(to: stagingURL, options: .withoutOverwriting)
                    Self.syncFile(atPath: stagingURL.path)

                    let targetURL = stdDestURL.appendingPathComponent(fileName, isDirectory: false)
                    if let targetAttrs = try? fm.attributesOfItem(atPath: targetURL.path),
                       (targetAttrs[.type] as? FileAttributeType) == .typeSymbolicLink {
                        throw OutboxExportFailure.symbolicLinkRejected(targetURL.path)
                    }
                    if Darwin.rename(stagingURL.path, targetURL.path) != 0 {
                        throw OutboxExportFailure.atomicRenameFailed(errno)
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
                    store.send(.ackInboxOutboxExport(fileName: fileName, error: error.localizedDescription))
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
        let stdURL = URL(fileURLWithPath: rawDir, isDirectory: true).standardizedFileURL
        #if os(macOS)
        activateSecurityScopedBookmarkIfNeeded(forPath: stdURL.path)
        #endif
        if let attrs = try? fm.attributesOfItem(atPath: stdURL.path) {
            guard (attrs[.type] as? FileAttributeType) == .typeDirectory else {
                stop()
                return
            }
        } else {
            do {
                try fm.createDirectory(at: stdURL, withIntermediateDirectories: true)
                let attrs = try fm.attributesOfItem(atPath: stdURL.path)
                guard (attrs[.type] as? FileAttributeType) == .typeDirectory else {
                    stop()
                    return
                }
            } catch {
                stop()
                return
            }
        }

        let canonicalPath = stdURL.resolvingSymlinksInPath().path
        let storeID = ObjectIdentifier(store)
        if lastObservedIngestedByStore?.storeID != storeID {
            lastObservedIngestedByStore = (storeID: storeID, count: snapshot.ingestedCount)
        } else {
            reconcileIngestedMarker(currentCount: snapshot.ingestedCount, store: store)
        }
        let activeHandle = watcherBox.withLockUnchecked { $0 }
        let isNewlyBound = activeHandle?.canonicalPath != canonicalPath || activeHandle?.storeID != storeID

        if isNewlyBound {
            let fd = Darwin.open(stdURL.path, O_EVTONLY | O_NOFOLLOW)
            guard fd >= 0 else {
                stop()
                return
            }
            let source = DispatchSource.makeFileSystemObjectSource(
                fileDescriptor: fd,
                eventMask: [.write, .extend, .rename, .delete],
                queue: .main
            )
            let handle = WatchedDirectoryHandle(canonicalPath: canonicalPath, storeID: storeID, source: source)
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
            previous?.source.cancel()
            source.resume()
            lastAutoPolledPendingKey = nil
        }

        if isNewlyBound || forcePoll {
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
        Self.cancelWatchedDirectory(in: watcherBox)
        Self.releaseSecurityScopedURL(in: securityScopedURLBox)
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

    nonisolated private static func releaseSecurityScopedURL(
        in box: OSAllocatedUnfairLock<URL?>
    ) {
        let previous = box.withLockUnchecked { slot -> URL? in
            let old = slot
            slot = nil
            return old
        }
        previous?.stopAccessingSecurityScopedResource()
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
        previous?.source.cancel()
    }
}
