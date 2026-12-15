import Foundation
@testable import KoeAppleCore
import Testing

@Suite("TextInboxSyncBridge and InboxSyncSnapshot contract", .serialized)
struct TextInboxSyncBridgeTests {
    @Test("InboxSyncSnapshot decodes full 9-key wire payload, applies resilient defaults, and survives fast-path updates")
    func inboxSyncSnapshotDecodeDefaultsAndFastPathParity() throws {
        let fullJSON = """
        {
          "localAudioRetentionDays": 7,
          "enabled": true,
          "inboxDir": "/tmp/koe-inbox-test",
          "pendingTransitCount": 3,
          "ingestedCount": 12,
          "exportedCount": 5,
          "outboxPendingFiles": ["/tmp/out/a.koepack", "/tmp/out/b.koepack"],
          "lastSyncedAtEpochSec": 1763596842,
          "lastError": "transient io"
        }
        """
        let decoded = try JSONDecoder().decode(InboxSyncSnapshot.self, from: Data(fullJSON.utf8))
        #expect(decoded.localAudioRetentionDays == 7)
        #expect(decoded.enabled)
        #expect(decoded.inboxDir == "/tmp/koe-inbox-test")
        #expect(decoded.pendingTransitCount == 3)
        #expect(decoded.ingestedCount == 12)
        #expect(decoded.exportedCount == 5)
        #expect(decoded.outboxPendingFiles == ["/tmp/out/a.koepack", "/tmp/out/b.koepack"])
        #expect(decoded.lastSyncedAtEpochSec == 1_763_596_842)
        #expect(decoded.lastError == "transient io")

        let encoded = try JSONEncoder().encode(decoded)
        let roundTripped = try JSONDecoder().decode(InboxSyncSnapshot.self, from: encoded)
        #expect(roundTripped == decoded)

        let rawDict = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        #expect(Set(rawDict.keys) == [
            "localAudioRetentionDays",
            "enabled",
            "inboxDir",
            "pendingTransitCount",
            "ingestedCount",
            "exportedCount",
            "outboxPendingFiles",
            "lastSyncedAtEpochSec",
            "lastError",
        ])

        let resilient = try JSONDecoder().decode(InboxSyncSnapshot.self, from: Data("{}".utf8))
        #expect(resilient == .empty)
        #expect(resilient.localAudioRetentionDays == 30)
        #expect(!resilient.enabled)
        #expect(resilient.inboxDir == nil)
        #expect(resilient.pendingTransitCount == 0)
        #expect(resilient.ingestedCount == 0)
        #expect(resilient.exportedCount == 0)
        #expect(resilient.outboxPendingFiles.isEmpty)
        #expect(resilient.lastSyncedAtEpochSec == nil)
        #expect(resilient.lastError == nil)

        var baseSnapshot = HostSnapshot.empty
        baseSnapshot.inboxSync = decoded
        #expect(SettingsSlice(snapshot: baseSnapshot).inboxSync == decoded)

        let afterMicTick = baseSnapshot.updatingMicrophoneProgress(
            generation: 2,
            lane: "microphone",
            nextSequence: 1,
            durationMs: 250,
            level: 0.4,
            sampleCount: 4_000
        )
        #expect(afterMicTick.inboxSync == decoded)

        let afterPlaybackTick = baseSnapshot.updatingPlayback(
            generation: 3,
            positionMs: 1_200,
            isPlaying: true
        )
        #expect(afterPlaybackTick.inboxSync == decoded)
    }

    @Test("defaultInboxDirectoryURL prefers ubiquity Documents/KoeInbox and falls back to workspace KoeInbox")
    @MainActor
    func defaultInboxDirectoryResolution() {
        let ubiquityRoot = URL(fileURLWithPath: "/tmp/mock-icloud-container", isDirectory: true)
        let resolvedUbiquity = TextInboxSyncBridge.defaultInboxDirectoryURL(
            workspacePath: "/tmp/mock-workspace",
            ubiquityContainerProvider: { ubiquityRoot }
        )
        #expect(resolvedUbiquity.path == "/tmp/mock-icloud-container/Documents/KoeInbox")

        let resolvedFallback = TextInboxSyncBridge.defaultInboxDirectoryURL(
            workspacePath: "/tmp/mock-workspace",
            ubiquityContainerProvider: { nil }
        )
        #expect(resolvedFallback.path == "/tmp/mock-workspace/KoeInbox")
    }

    @Test("flushPendingOutboxSynchronously writes atomically inside background task window, rejects symlinks, and emits acks")
    @MainActor
    func flushPendingOutboxSynchronouslyContract() throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-outbox-sync-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let outboxDir = root.appendingPathComponent("outbox", isDirectory: true)
        let inboxDir = root.appendingPathComponent("inbox", isDirectory: true)
        try FileManager.default.createDirectory(at: outboxDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let store = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            verificationTrace: true
        )
        defer { store.shutdown() }

        let validSourceURL = outboxDir.appendingPathComponent("memo-01.koepack", isDirectory: false)
        let expectedPayload = Data("KOEPACK1\n2\n{}".utf8)
        try expectedPayload.write(to: validSourceURL)

        let existingTargetURL = inboxDir.appendingPathComponent("memo-01.koepack", isDirectory: false)
        try Data("stale".utf8).write(to: existingTargetURL)

        let secretTargetURL = root.appendingPathComponent("secret.txt", isDirectory: false)
        try Data("do-not-export".utf8).write(to: secretTargetURL)
        let symlinkSourceURL = outboxDir.appendingPathComponent("symlink.koepack", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: symlinkSourceURL, withDestinationURL: secretTargetURL)

        let snapshot = InboxSyncSnapshot(
            localAudioRetentionDays: 7,
            enabled: true,
            inboxDir: inboxDir.path,
            outboxPendingFiles: [validSourceURL.path, symlinkSourceURL.path]
        )

        var begunNames: [String] = []
        var endedIDs: [Int] = []
        var payloadPersistedBeforeEndTask = false

        let bridge = TextInboxSyncBridge()
        bridge.flushPendingOutboxSynchronously(
            snapshot: snapshot,
            store: store,
            invalidTaskID: 0,
            beginBackgroundTask: { name, _ in
                begunNames.append(name)
                return begunNames.count
            },
            endBackgroundTask: { taskID in
                payloadPersistedBeforeEndTask = (try? Data(contentsOf: existingTargetURL)) == expectedPayload
                endedIDs.append(taskID)
            }
        )

        #expect(begunNames == ["KoeTextInboxSync"])
        #expect(endedIDs == [1])
        #expect(payloadPersistedBeforeEndTask)
        #expect(try Data(contentsOf: existingTargetURL) == expectedPayload)
        #expect(!FileManager.default.fileExists(atPath: inboxDir.appendingPathComponent("symlink.koepack").path))

        let inboxEntries = try FileManager.default.contentsOfDirectory(atPath: inboxDir.path)
        #expect(inboxEntries == ["memo-01.koepack"])

        let ackTraces = store.recentTraceEntries.filter {
            $0.kind == "command" && $0.name == "ack_inbox_outbox_export"
        }
        #expect(ackTraces.count == 2)
    }

    @Test("syncDirectoryWatcher emits initial pollInboxSync, triggers on dropped .koepack file, and stops cleanly")
    @MainActor
    func directoryWatcherTriggersPollOnKoepackDrop() async throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-inbox-watch-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let inboxDir = root.appendingPathComponent("KoeInbox", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let store = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            verificationTrace: true
        )
        defer { store.shutdown() }

        let bridge = TextInboxSyncBridge()
        defer { bridge.stop() }

        let snapshot = InboxSyncSnapshot(
            localAudioRetentionDays: 30,
            enabled: true,
            inboxDir: inboxDir.path
        )
        bridge.syncDirectoryWatcher(snapshot: snapshot, store: store)
        #expect(FileManager.default.fileExists(atPath: inboxDir.path))

        let countPolls: () -> Int = {
            store.recentTraceEntries.filter { $0.kind == "command" && $0.name == "poll_inbox_sync" }.count
        }
        let initialPolls = countPolls()
        #expect(initialPolls == 1)

        let droppedURL = inboxDir.appendingPathComponent("transit-1.koepack", isDirectory: false)
        try Data("KOEPACK1\n2\n{}".utf8).write(to: droppedURL, options: .atomic)

        let deadline = ContinuousClock.now + .seconds(2)
        while countPolls() <= initialPolls, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        #expect(countPolls() > initialPolls)

        bridge.stop()
        try await Task.sleep(for: .milliseconds(50))
        let pollsAfterStop = countPolls()
        let postStopURL = inboxDir.appendingPathComponent("transit-2.koepack", isDirectory: false)
        try Data("KOEPACK1\n2\n{}".utf8).write(to: postStopURL, options: .atomic)
        try await Task.sleep(for: .milliseconds(120))
        #expect(countPolls() == pollsAfterStop)
    }

    @Test("InboxBookmarkStore persists, resolves, falls back to active record, refreshes stale bookmarks, and detects path migration")
    func bookmarkStoreLifecycleAndActiveFallback() throws {
        let suiteName = "com.semanticcraft.koe.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-bookmark-\(UUID().uuidString)", isDirectory: true)
        let inboxDir = root.appendingPathComponent("KoeInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let savedPath = try InboxBookmarkStore.persistBookmark(for: inboxDir, defaults: defaults).get()
        #expect(savedPath == inboxDir.standardizedFileURL.path)
        let pathKey = InboxBookmarkStore.bookmarkDefaultsKey(for: savedPath)
        let initialData = try #require(defaults.data(forKey: pathKey))

        let initialLease = try #require(InboxBookmarkStore.acquireLease(forPath: savedPath, defaults: defaults))
        #expect(initialLease.standardizedPath == savedPath)
        #expect(!initialLease.pathMigrated)
        #if os(macOS)
        #expect(initialLease.securityScoped)
        #endif
        initialLease.release()

        defaults.removeObject(forKey: pathKey)
        let activeFallbackLease = try #require(InboxBookmarkStore.acquireLease(forPath: savedPath, defaults: defaults))
        #expect(activeFallbackLease.standardizedPath == savedPath)
        activeFallbackLease.release()

        let unrelatedDir = root.appendingPathComponent("UnrelatedOther", isDirectory: true)
        try FileManager.default.createDirectory(at: unrelatedDir, withIntermediateDirectories: true)
        #expect(InboxBookmarkStore.acquireLease(forPath: unrelatedDir.path, defaults: defaults) == nil)

        try FileManager.default.removeItem(at: inboxDir)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        let staleLease = try #require(InboxBookmarkStore.acquireLease(forPath: savedPath, defaults: defaults))
        staleLease.release()
        let refreshedData = try #require(defaults.data(forKey: pathKey))
        #expect(refreshedData != initialData)

        let movedDir = root.appendingPathComponent("KoeInboxMoved", isDirectory: true)
        try FileManager.default.moveItem(at: inboxDir, to: movedDir)
        let migratedLease = try #require(InboxBookmarkStore.acquireLease(forPath: savedPath, defaults: defaults))
        #expect(migratedLease.pathMigrated)
        #expect(migratedLease.standardizedPath == movedDir.standardizedFileURL.path)
        migratedLease.release()

        let symlinkDir = root.appendingPathComponent("SymlinkInbox", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: symlinkDir, withDestinationURL: movedDir)
        let symlinkResult = InboxBookmarkStore.persistBookmark(for: symlinkDir, defaults: defaults)
        if case .success = symlinkResult {
            Issue.record("Symlink folder must be rejected by persistBookmark")
        }
    }

    @Test("InboxBookmarkStore classifies iCloud Drive, external, local sandbox, unconfigured, permissionRequired, and unavailable states accurately")
    func folderClassificationAndAccessEvaluation() throws {
        let suiteName = "com.semanticcraft.koe.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-access-eval-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let localFallbackDir = workspaceDir.appendingPathComponent("KoeInbox", isDirectory: true)
        let externalDir = root.appendingPathComponent("SharedSync", isDirectory: true)
        let mockICloudDir = root
            .appendingPathComponent("Mobile Documents/com~apple~CloudDocs/KoeInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: workspaceDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: externalDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: mockICloudDir, withIntermediateDirectories: true)
        defer {
            _ = Darwin.chmod(externalDir.path, 0o755)
            try? FileManager.default.removeItem(at: root)
        }

        #expect(InboxBookmarkStore.evaluateAccess(configuredPath: nil, workspacePath: workspaceDir.path, defaults: defaults) == .unconfigured)
        #expect(InboxBookmarkStore.evaluateAccess(configuredPath: "   ", workspacePath: workspaceDir.path, defaults: defaults) == .unconfigured)

        #expect(InboxBookmarkStore.classifyFolder(at: localFallbackDir, workspacePath: workspaceDir.path) == .localSandboxFallback)
        #expect(InboxBookmarkStore.classifyFolder(at: externalDir, workspacePath: workspaceDir.path) == .externalFolder(displayName: "SharedSync"))
        #expect(InboxBookmarkStore.classifyFolder(at: mockICloudDir, workspacePath: workspaceDir.path) == .iCloudDrive(displayName: "KoeInbox"))

        let localState = InboxBookmarkStore.evaluateAccess(
            configuredPath: localFallbackDir.path,
            workspacePath: workspaceDir.path,
            defaults: defaults
        )
        #expect(localState == .ready(path: localFallbackDir.path, kind: .localSandboxFallback, securityScoped: false))

        let icloudState = InboxBookmarkStore.evaluateAccess(
            configuredPath: mockICloudDir.path,
            workspacePath: workspaceDir.path,
            defaults: defaults
        )
        #expect(icloudState == .ready(path: mockICloudDir.path, kind: .iCloudDrive(displayName: "KoeInbox"), securityScoped: false))

        _ = try InboxBookmarkStore.persistBookmark(for: externalDir, defaults: defaults).get()
        let externalReady = InboxBookmarkStore.evaluateAccess(
            configuredPath: externalDir.path,
            workspacePath: workspaceDir.path,
            defaults: defaults
        )
        #if os(macOS)
        #expect(externalReady == .ready(path: externalDir.path, kind: .externalFolder(displayName: "SharedSync"), securityScoped: true))
        #endif

        if geteuid() != 0 {
            #expect(Darwin.chmod(externalDir.path, 0o000) == 0)
            let deniedState = InboxBookmarkStore.evaluateAccess(
                configuredPath: externalDir.path,
                workspacePath: workspaceDir.path,
                defaults: defaults
            )
            if case .permissionRequired(let deniedPath, let kind, _) = deniedState {
                #expect(deniedPath == externalDir.path)
                #expect(kind == .externalFolder(displayName: "SharedSync"))
            } else {
                Issue.record("Expected .permissionRequired for chmod 000 directory, got \(deniedState)")
            }
            _ = Darwin.chmod(externalDir.path, 0o755)
        }

        let symlinkPath = root.appendingPathComponent("link-inbox", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: symlinkPath, withDestinationURL: externalDir)
        if case .unavailable = InboxBookmarkStore.evaluateAccess(
            configuredPath: symlinkPath.path,
            workspacePath: workspaceDir.path,
            defaults: defaults
        ) {} else {
            Issue.record("Expected .unavailable for symlink inbox path")
        }

        let regularFile = root.appendingPathComponent("not-a-dir.txt", isDirectory: false)
        try Data("hello".utf8).write(to: regularFile)
        if case .unavailable = InboxBookmarkStore.evaluateAccess(
            configuredPath: regularFile.path,
            workspacePath: workspaceDir.path,
            defaults: defaults
        ) {} else {
            Issue.record("Expected .unavailable for regular file inbox path")
        }

        let missingParent = root.appendingPathComponent("missing-parent/KoeInbox", isDirectory: true)
        if case .unavailable = InboxBookmarkStore.evaluateAccess(
            configuredPath: missingParent.path,
            workspacePath: workspaceDir.path,
            defaults: defaults
        ) {} else {
            Issue.record("Expected .unavailable for missing parent path")
        }
    }
}
