import Foundation
@testable import KoeAppleCore
import os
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
        #expect(defaults.data(forKey: pathKey) == nil)
        #expect(defaults.data(forKey: InboxBookmarkStore.bookmarkDefaultsKey(for: movedDir.standardizedFileURL.path)) != nil)

        let symlinkDir = root.appendingPathComponent("SymlinkInbox", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: symlinkDir, withDestinationURL: movedDir)
        let symlinkResult = InboxBookmarkStore.persistBookmark(for: symlinkDir, defaults: defaults)
        if case .success = symlinkResult {
            Issue.record("Symlink folder must be rejected by persistBookmark")
        }

        let symlinkParent = root.appendingPathComponent("SymlinkParent", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: symlinkParent, withDestinationURL: root)
        let childUnderSymlinkParent = symlinkParent.appendingPathComponent("KoeInboxMoved", isDirectory: true)
        if case .success = InboxBookmarkStore.persistBookmark(for: childUnderSymlinkParent, defaults: defaults) {
            Issue.record("Folder under symlink parent must be rejected before persisting bookmark")
        }
        #expect(defaults.data(forKey: InboxBookmarkStore.bookmarkDefaultsKey(for: childUnderSymlinkParent.standardizedFileURL.path)) == nil)

        let cloudRoot = root.appendingPathComponent("Mobile Documents/com~apple~CloudDocs", isDirectory: true)
        let workCloud = cloudRoot.appendingPathComponent("Work/KoeInbox", isDirectory: true)
        let personalCloud = cloudRoot.appendingPathComponent("Personal/KoeInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: workCloud, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: personalCloud, withIntermediateDirectories: true)

        _ = try InboxBookmarkStore.persistBookmark(for: workCloud, defaults: defaults).get()
        #expect(InboxBookmarkStore.acquireLease(forPath: personalCloud.path, defaults: defaults) == nil)

        let rootKind = InboxBookmarkStore.classifyFolder(at: cloudRoot, workspacePath: nil)
        #expect(rootKind == .iCloudDrive(displayName: "iCloud Drive"))
        #expect(rootKind.shortLabel == "iCloud Drive")
        #expect(rootKind.displayLabel == "iCloud Drive")

        let staleProbeDir = root.appendingPathComponent("StaleProbeDir", isDirectory: true)
        try FileManager.default.createDirectory(at: staleProbeDir, withIntermediateDirectories: true)
        _ = try InboxBookmarkStore.persistBookmark(for: staleProbeDir, defaults: defaults).get()
        let staleProbeKey = InboxBookmarkStore.bookmarkDefaultsKey(for: staleProbeDir.path)
        let beforeStaleBytes = try #require(defaults.data(forKey: staleProbeKey))
        try FileManager.default.removeItem(at: staleProbeDir)
        try FileManager.default.createDirectory(at: staleProbeDir, withIntermediateDirectories: true)
        let probedState = InboxBookmarkStore.evaluateAccess(
            configuredPath: staleProbeDir.path,
            workspacePath: nil,
            defaults: defaults
        )
        #expect(probedState.isReady)
        #expect(defaults.data(forKey: staleProbeKey) == beforeStaleBytes)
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

    @Test("flushPendingOutboxSynchronously acquires bookmark lease, coordinates atomic writes without .tmp residue, rejects symlink targets, and surfaces permission guidance")
    @MainActor
    func coordinatedOutboxExportWithBookmarkAndPermissionError() throws {
        let suiteName = "com.semanticcraft.koe.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-coord-export-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let outboxDir = root.appendingPathComponent("outbox", isDirectory: true)
        let inboxDir = root.appendingPathComponent("CloudInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: outboxDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        defer {
            _ = Darwin.chmod(inboxDir.path, 0o755)
            try? FileManager.default.removeItem(at: root)
        }

        let persistedInboxPath = try TextInboxSyncBridge.persistSecurityScopedBookmarkResult(
            for: inboxDir,
            defaults: defaults
        ).get()
        #expect(persistedInboxPath == inboxDir.standardizedFileURL.path)

        let store = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            verificationTrace: true
        )
        defer { store.shutdown() }

        let sourceURL = outboxDir.appendingPathComponent("note-1.koepack", isDirectory: false)
        let payload = Data("KOEPACK1\n2\n{\"title\":\"coordinated\"}".utf8)
        try payload.write(to: sourceURL)

        let outsideTarget = root.appendingPathComponent("outside.txt", isDirectory: false)
        try Data("untouched".utf8).write(to: outsideTarget)
        let symlinkTargetSource = outboxDir.appendingPathComponent("evil.koepack", isDirectory: false)
        try Data("evil".utf8).write(to: symlinkTargetSource)
        let existingTargetSymlink = inboxDir.appendingPathComponent("evil.koepack", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: existingTargetSymlink, withDestinationURL: outsideTarget)

        var nowUptime: TimeInterval = 100
        let bridge = TextInboxSyncBridge(
            retryBackoffSeconds: 30,
            uptimeProvider: { nowUptime },
            defaults: defaults
        )

        let snapshot = InboxSyncSnapshot(
            localAudioRetentionDays: 7,
            enabled: true,
            inboxDir: persistedInboxPath,
            outboxPendingFiles: [sourceURL.path, symlinkTargetSource.path]
        )

        bridge.flushPendingOutboxSynchronously(
            snapshot: snapshot,
            store: store,
            invalidTaskID: 0,
            beginBackgroundTask: { _, _ in 1 },
            endBackgroundTask: { _ in }
        )

        #expect(try Data(contentsOf: inboxDir.appendingPathComponent("note-1.koepack")) == payload)
        #expect(try Data(contentsOf: outsideTarget) == Data("untouched".utf8))
        let entries = try FileManager.default.contentsOfDirectory(atPath: inboxDir.path).sorted()
        #expect(entries == ["evil.koepack", "note-1.koepack"])
        #expect(!entries.contains(where: { $0.hasSuffix(".tmp") }))

        if geteuid() != 0 {
            let blockedSource = outboxDir.appendingPathComponent("note-2.koepack", isDirectory: false)
            let blockedPayload = Data("KOEPACK1\n2\n{\"title\":\"retry\"}".utf8)
            try blockedPayload.write(to: blockedSource)

            #expect(Darwin.chmod(inboxDir.path, 0o555) == 0)
            let deniedSnapshot = InboxSyncSnapshot(
                localAudioRetentionDays: 7,
                enabled: true,
                inboxDir: persistedInboxPath,
                outboxPendingFiles: [blockedSource.path]
            )
            bridge.flushPendingOutboxSynchronously(
                snapshot: deniedSnapshot,
                store: store,
                invalidTaskID: 0,
                beginBackgroundTask: { _, _ in 2 },
                endBackgroundTask: { _ in }
            )
            #expect(store.snapshot.inboxSync.lastError == "同步目录缺少读写授权，请在设置中重新选择同步目录")

            _ = Darwin.chmod(inboxDir.path, 0o755)
            nowUptime += 5
            bridge.flushPendingOutboxSynchronously(
                snapshot: deniedSnapshot,
                store: store,
                invalidTaskID: 0,
                beginBackgroundTask: { _, _ in 3 },
                endBackgroundTask: { _ in }
            )
            #expect(!FileManager.default.fileExists(atPath: inboxDir.appendingPathComponent("note-2.koepack").path))

            bridge.flushPendingOutboxSynchronously(
                snapshot: deniedSnapshot,
                store: store,
                invalidTaskID: 0,
                beginBackgroundTask: { _, _ in 4 },
                endBackgroundTask: { _ in },
                ignoreBackoff: true
            )
            #expect(try Data(contentsOf: inboxDir.appendingPathComponent("note-2.koepack")) == blockedPayload)
        }
    }

    @Test("syncDirectoryWatcher hydrates .koepack.icloud and .notDownloaded items with 15s cooldown, responds to coordinated writes, and migrates renamed paths")
    @MainActor
    func dualWatcherHydrationCooldownAndPathMigration() async throws {
        let suiteName = "com.semanticcraft.koe.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-hydrate-watch-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let inboxDir = root.appendingPathComponent("KoeInbox", isDirectory: true)
        let movedInboxDir = root.appendingPathComponent("KoeInboxRenamed", isDirectory: true)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let savedPath = try TextInboxSyncBridge.persistSecurityScopedBookmarkResult(
            for: inboxDir,
            defaults: defaults
        ).get()

        let stubURL = inboxDir.appendingPathComponent(".stub-1.koepack.icloud", isDirectory: false)
        let datalessURL = inboxDir.appendingPathComponent("dataless-2.koepack", isDirectory: false)
        let readyURL = inboxDir.appendingPathComponent("ready-3.koepack", isDirectory: false)
        let symlinkURL = inboxDir.appendingPathComponent("link-4.koepack", isDirectory: false)
        try Data("stub".utf8).write(to: stubURL)
        try Data().write(to: datalessURL)
        try Data("KOEPACK1\n2\n{}".utf8).write(to: readyURL)
        try FileManager.default.createSymbolicLink(at: symlinkURL, withDestinationURL: readyURL)

        var nowUptime: TimeInterval = 1_000
        let triggered = OSAllocatedUnfairLock<[String]>(initialState: [])
        let bridge = TextInboxSyncBridge(
            hydrationCooldownSeconds: 15,
            uptimeProvider: { nowUptime },
            defaults: defaults,
            ubiquitousStatusReader: { url in
                if url.lastPathComponent == "dataless-2.koepack" {
                    return .notDownloaded
                }
                if url.lastPathComponent == "ready-3.koepack" {
                    return .current
                }
                return nil
            },
            downloadTrigger: { url in
                triggered.withLock { $0.append(url.lastPathComponent) }
            }
        )
        defer { bridge.stop() }

        let store = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            verificationTrace: true
        )
        defer { store.shutdown() }

        store.send(.configureInboxSync(enabled: true, inboxDir: savedPath))
        bridge.syncDirectoryWatcher(snapshot: store.snapshot.inboxSync, store: store)

        let firstWave = triggered.withLock { items -> [String] in
            let copy = items
            items.removeAll()
            return copy.sorted()
        }
        #expect(firstWave == [".stub-1.koepack.icloud", "dataless-2.koepack"])

        nowUptime += 5
        bridge.syncDirectoryWatcher(snapshot: store.snapshot.inboxSync, store: store, forcePoll: true)
        #expect(triggered.withLock { $0 }.isEmpty)

        nowUptime += 11
        bridge.syncDirectoryWatcher(snapshot: store.snapshot.inboxSync, store: store, forcePoll: true)
        let secondWave = triggered.withLock { items -> [String] in
            let copy = items
            items.removeAll()
            return copy.sorted()
        }
        #expect(secondWave == [".stub-1.koepack.icloud", "dataless-2.koepack"])

        let initialPolls = store.recentTraceEntries.filter {
            $0.kind == "command" && $0.name == "poll_inbox_sync"
        }.count
        let coordinatedPack = inboxDir.appendingPathComponent("coordinated-5.koepack", isDirectory: false)
        var coordError: NSError?
        NSFileCoordinator(filePresenter: nil).coordinate(
            writingItemAt: coordinatedPack,
            options: .forReplacing,
            error: &coordError
        ) { url in
            try? Data("KOEPACK1\n2\n{}".utf8).write(to: url, options: [.atomic])
        }
        #expect(coordError == nil)

        let deadline = ContinuousClock.now + .seconds(2)
        while store.recentTraceEntries.filter({ $0.kind == "command" && $0.name == "poll_inbox_sync" }).count <= initialPolls,
              ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        #expect(store.recentTraceEntries.filter { $0.kind == "command" && $0.name == "poll_inbox_sync" }.count > initialPolls)

        bridge.stop()
        try FileManager.default.moveItem(at: inboxDir, to: movedInboxDir)
        bridge.syncDirectoryWatcher(snapshot: store.snapshot.inboxSync, store: store)
        #expect(store.snapshot.inboxSync.inboxDir == movedInboxDir.standardizedFileURL.path)
    }

    @Test("syncDirectoryWatcher rejects read-only 0555 folder and memoizes repeated unchanged pendingTransit snapshots without poll storms")
    @MainActor
    func readOnlyWatcherRejectionAndPendingPollMemoization() throws {
        let suiteName = "com.semanticcraft.koe.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-memoize-watch-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let inboxDir = root.appendingPathComponent("MemoInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        defer {
            _ = Darwin.chmod(inboxDir.path, 0o755)
            try? FileManager.default.removeItem(at: root)
        }

        let stubURL = inboxDir.appendingPathComponent(".stub-1.koepack.icloud", isDirectory: false)
        try Data("stub".utf8).write(to: stubURL)

        let store = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            verificationTrace: true
        )
        defer { store.shutdown() }

        let bridge = TextInboxSyncBridge(defaults: defaults)
        defer { bridge.stop() }

        store.send(.configureInboxSync(enabled: true, inboxDir: inboxDir.path))
        let unchangedSnapshot = store.snapshot.inboxSync
        #expect(unchangedSnapshot.pendingTransitCount == 1)

        bridge.syncDirectoryWatcher(snapshot: unchangedSnapshot, store: store)
        let pollsAfterFirst = store.recentTraceEntries.filter {
            $0.kind == "command" && $0.name == "poll_inbox_sync"
        }.count
        #expect(pollsAfterFirst == 1)

        for _ in 0..<10 {
            bridge.syncDirectoryWatcher(snapshot: unchangedSnapshot, store: store)
        }
        let pollsAfterRepeated = store.recentTraceEntries.filter {
            $0.kind == "command" && $0.name == "poll_inbox_sync"
        }.count
        #expect(pollsAfterRepeated == pollsAfterFirst)

        if geteuid() != 0 {
            bridge.stop()
            #expect(Darwin.chmod(inboxDir.path, 0o555) == 0)
            bridge.syncDirectoryWatcher(snapshot: unchangedSnapshot, store: store)
            let pollsAfterReadOnly = store.recentTraceEntries.filter {
                $0.kind == "command" && $0.name == "poll_inbox_sync"
            }.count
            #expect(pollsAfterReadOnly == pollsAfterRepeated)
        }
    }

    @Test("outbox export does not mark succeeded when ack fails, syncs migrated bookmark path, and ends background tasks idempotently on expiration")
    @MainActor
    func outboxAckFailureSafetyPathMigrationAndBackgroundTaskExpiration() async throws {
        let suiteName = "com.semanticcraft.koe.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-outbox-hardening-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let outboxDir = root.appendingPathComponent("outbox", isDirectory: true)
        let inboxDir = root.appendingPathComponent("CloudInbox", isDirectory: true)
        let movedInboxDir = root.appendingPathComponent("CloudInboxMoved", isDirectory: true)
        try FileManager.default.createDirectory(at: outboxDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let sourceURL = outboxDir.appendingPathComponent("ack-fail.koepack", isDirectory: false)
        try Data("KOEPACK1\n2\n{\"title\":\"ack\"}".utf8).write(to: sourceURL)

        let closedStore = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            verificationTrace: true
        )
        closedStore.shutdown()

        var fakeUptime: TimeInterval = 100
        let bridge = TextInboxSyncBridge(
            retryBackoffSeconds: 30,
            uptimeProvider: { fakeUptime },
            defaults: defaults
        )
        let ackFailSnapshot = InboxSyncSnapshot(
            localAudioRetentionDays: 7,
            enabled: true,
            inboxDir: inboxDir.path,
            outboxPendingFiles: [sourceURL.path]
        )

        var expireCallbacks: [@MainActor @Sendable () -> Void] = []
        var endedIDs: [Int] = []
        bridge.flushPendingOutboxSynchronously(
            snapshot: ackFailSnapshot,
            store: closedStore,
            invalidTaskID: 0,
            beginBackgroundTask: { _, expire in
                expireCallbacks.append(expire)
                return 77
            },
            endBackgroundTask: { endedIDs.append($0) }
        )
        #expect(endedIDs == [77])
        expireCallbacks.first?()
        #expect(endedIDs == [77])

        try FileManager.default.removeItem(at: inboxDir.appendingPathComponent("ack-fail.koepack"))

        let liveStore = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            verificationTrace: true
        )
        defer { liveStore.shutdown() }

        fakeUptime += 31
        bridge.flushPendingOutboxSynchronously(
            snapshot: ackFailSnapshot,
            store: liveStore,
            invalidTaskID: 0,
            beginBackgroundTask: { _, _ in 78 },
            endBackgroundTask: { endedIDs.append($0) }
        )
        #expect(FileManager.default.fileExists(atPath: inboxDir.appendingPathComponent("ack-fail.koepack").path))
        let retriedAcks = liveStore.recentTraceEntries.filter {
            $0.kind == "command" && $0.name == "ack_inbox_outbox_export"
        }
        #expect(retriedAcks.count == 1)
        try FileManager.default.removeItem(at: inboxDir.appendingPathComponent("ack-fail.koepack"))

        let savedPath = try TextInboxSyncBridge.persistSecurityScopedBookmarkResult(
            for: inboxDir,
            defaults: defaults
        ).get()
        try FileManager.default.moveItem(at: inboxDir, to: movedInboxDir)
        liveStore.send(.configureInboxSync(enabled: true, inboxDir: savedPath))

        let migratedSnapshot = InboxSyncSnapshot(
            localAudioRetentionDays: 7,
            enabled: true,
            inboxDir: savedPath,
            outboxPendingFiles: [sourceURL.path]
        )
        bridge.flushPendingOutboxInBackground(
            snapshot: migratedSnapshot,
            store: liveStore,
            invalidTaskID: 0,
            beginBackgroundTask: { _, _ in 88 },
            endBackgroundTask: { endedIDs.append($0) }
        )

        let deadline = ContinuousClock.now + .seconds(3)
        while !FileManager.default.fileExists(atPath: movedInboxDir.appendingPathComponent("ack-fail.koepack").path),
              ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        #expect(FileManager.default.fileExists(atPath: movedInboxDir.appendingPathComponent("ack-fail.koepack").path))
        #expect(liveStore.snapshot.inboxSync.inboxDir == movedInboxDir.standardizedFileURL.path)
        while !endedIDs.contains(88), ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        #expect(endedIDs.filter { $0 == 88 }.count == 1)
    }

    @Test("flushPendingOutboxInBackground coalesces re-entrant onSnapshotChanged across multi-file ack loop without racing Task.detached")
    @MainActor
    func outboxBackgroundFlushCoalescesReentrantSnapshotChangesAcrossMultipleFiles() async throws {
        let suiteName = "com.semanticcraft.koe.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-outbox-reentrant-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let inboxDir = root.appendingPathComponent("CloudInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: workspaceDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let store = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            verificationTrace: true
        )
        defer { store.shutdown() }

        store.send(
            .syncAppMetadata(
                version: "2.10.0",
                build: "26",
                platform: "ios",
                hostDisplayName: "iPhone",
                supportsSystemAudio: false,
                supportsSelfUpdate: false,
                nativeSpeechLabel: "Apple 本机"
            )
        )
        store.send(.configureInboxSync(enabled: true, inboxDir: inboxDir.path))
        store.send(.createNote(title: "重入竞态 A", text: "第一份纯文字笔记。", stayOnPage: true))
        store.send(.createNote(title: "重入竞态 B", text: "第二份纯文字笔记。", stayOnPage: true))

        let initialPending = store.snapshot.inboxSync.outboxPendingFiles
        #expect(initialPending.count == 2)

        let bridge = TextInboxSyncBridge(retryBackoffSeconds: 30, defaults: defaults)
        defer { bridge.stop() }

        var begunIDs: [Int] = []
        var endedIDs: [Int] = []
        store.onSnapshotChanged = { [weak store] snapshot in
            guard let store else { return }
            bridge.flushPendingOutboxInBackground(
                snapshot: snapshot.inboxSync,
                store: store,
                invalidTaskID: 0,
                beginBackgroundTask: { _, _ in
                    let nextID = begunIDs.count + 1
                    begunIDs.append(nextID)
                    return nextID
                },
                endBackgroundTask: { endedIDs.append($0) }
            )
        }

        bridge.flushPendingOutboxInBackground(
            snapshot: store.snapshot.inboxSync,
            store: store,
            invalidTaskID: 0,
            beginBackgroundTask: { _, _ in
                let nextID = begunIDs.count + 1
                begunIDs.append(nextID)
                return nextID
            },
            endBackgroundTask: { endedIDs.append($0) }
        )

        let deadline = ContinuousClock.now + .seconds(3)
        while (store.snapshot.inboxSync.exportedCount < 2 || !store.snapshot.inboxSync.outboxPendingFiles.isEmpty || endedIDs.count < begunIDs.count),
              ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        try await Task.sleep(for: .milliseconds(50))

        #expect(store.snapshot.inboxSync.exportedCount == 2)
        #expect(store.snapshot.inboxSync.outboxPendingFiles.isEmpty)
        #expect(store.snapshot.inboxSync.lastError == nil)
        #expect(begunIDs == [1])
        #expect(endedIDs == [1])
        let exported = try FileManager.default.contentsOfDirectory(atPath: inboxDir.path)
            .filter { $0.hasSuffix(".koepack") }
        #expect(exported.count == 2)
    }
}
