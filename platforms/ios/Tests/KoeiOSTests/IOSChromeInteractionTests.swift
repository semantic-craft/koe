import KoeAppleCore
import SwiftUI
import ViewInspector
import XCTest
@testable import KoeiOSApp

@MainActor
final class IOSChromeInteractionTests: XCTestCase {
    func testPlaybackControlsAndWaveformFallback() throws {
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let preferences = PlaybackPreferences(defaults: defaults)
        try withStore { store in
            let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-rich-snapshot", withExtension: "json"))
            var json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
            var playback = try XCTUnwrap(json["playback"] as? [String: Any])
            var asset = try XCTUnwrap(playback["asset"] as? [String: Any])
            for peaks: [UInt8] in [[], [4, 160, 255, 6]] {
                asset["waveformPeaks"] = peaks
                playback["asset"] = asset
                json["playback"] = playback
                let data = try JSONSerialization.data(withJSONObject: json)
                let fixture = try XCTUnwrap(String(data: data, encoding: .utf8))
                XCTAssertTrue(store.loadDebugSnapshotFixtureJSON(fixture))
                let id = try XCTUnwrap(store.navigation.detailId)
                let view = IOSPlayerBarView(store: store, recordId: id, preferences: preferences)
                let bar = try view.inspect()
                XCTAssertNoThrow(try bar.find(viewWithAccessibilityIdentifier: "player-seek"))
                if peaks.isEmpty {
                    XCTAssertNoThrow(try bar.find(ViewType.Slider.self))
                } else {
                    XCTAssertNoThrow(try bar.find(WaveformScrubberView.self))
                    XCTAssertNoThrow(try bar.find(viewWithAccessibilityIdentifier: "player-skip-backward"))
                    XCTAssertNoThrow(try bar.find(viewWithAccessibilityIdentifier: "player-skip-forward"))
                    try bar.find(viewWithAccessibilityIdentifier: "player-speed-button").button().tap()
                    XCTAssertEqual(preferences.speed, .x125)
                }
            }
        }
    }

    func testDraggingKeepsPreviewLocalUntilRelease() {
        var draft: Double?
        var seeks: [UInt64] = []
        let scrubber = IOSPlaybackScrubber(draft: Binding(get: { draft }, set: { draft = $0 }),
                                           positionMs: 1000, seek: { seeks.append($0) })
        scrubber.editingChanged(true)
        scrubber.value.wrappedValue = 2500
        scrubber.value.wrappedValue = 3900
        XCTAssertEqual(scrubber.value.wrappedValue, 3900)
        XCTAssertEqual(seeks, [])
        scrubber.editingChanged(false)
        scrubber.editingChanged(false)
        XCTAssertEqual(seeks, [3900])
        XCTAssertNil(draft)
    }

    func testSourceFocusBelongsToThePushedRecord() throws {
        try withStore { store in
            store.send(.createNote(title: "原文", text: "第一段\n第二段"))
            let detail = try XCTUnwrap(store.recordDetail.detail)
            let segment = try XCTUnwrap(detail.segments.last)
            let view = IOSRecordDetailView(store: store, recordId: detail.id)
            XCTAssertNil(view.focusTarget)
            store.send(.openSource(recordId: detail.id, segmentId: segment.id))
            XCTAssertEqual(view.focusTarget, segment.id)
            XCTAssertNil(IOSRecordDetailView(store: store, recordId: "other").focusTarget)
        }
    }

    func testSettingsRetentionAndInboxSyncDispatchesLiveIntents() async throws {
        let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let directory = root.appendingPathComponent("workspace", isDirectory: true)
        let externalDir = root.appendingPathComponent("ExternalInbox", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: externalDir, withIntermediateDirectories: true)
        let session = IOSLaunchSession(
            bridgeActions: HostBridgeActions(),
            arguments: ["Koe", "-koe-workspace", directory.path],
            environment: [:],
            allowsCoreBluetooth: false
        )
        defer { session.shutdown() }
        let store = session.store

        XCTAssertEqual(store.platform.id, "ios")
        XCTAssertEqual(store.settings.inboxSync.localAudioRetentionDays, 7)
        XCTAssertFalse(store.settings.inboxSync.enabled)

        let inboxDir = directory.appendingPathComponent("KoeInbox", isDirectory: true).path
        store.send(.setLocalAudioRetentionDays(days: 14))
        store.send(.configureInboxSync(enabled: true, inboxDir: inboxDir))

        XCTAssertEqual(store.settings.inboxSync.localAudioRetentionDays, 14)
        XCTAssertTrue(store.settings.inboxSync.enabled)
        XCTAssertEqual(store.settings.inboxSync.inboxDir, inboxDir)

        var evaluateCount = 0
        var evaluatedSyncTime: UInt64?
        var evaluatedStates: [InboxFolderAccessState] = []
        let settingsView = IOSSettingsView(
            store: store,
            accessEvaluator: { path, ws, userDefaults in
                evaluateCount += 1
                evaluatedSyncTime = store.settings.inboxSync.lastSyncedAtEpochSec
                let state = InboxBookmarkStore.evaluateAccess(configuredPath: path, workspacePath: ws, defaults: userDefaults)
                evaluatedStates.append(state)
                return state
            }
        )
        let host = UIHostingController(rootView: settingsView)
        let windowScene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
        let keyWindow = windowScene?.windows.first(where: \.isKeyWindow)
        host.view.frame = CGRect(x: 0, y: 0, width: 393, height: 844)
        keyWindow?.addSubview(host.view)
        defer { host.view.removeFromSuperview() }
        host.view.layoutIfNeeded()
        try await Task.sleep(for: .milliseconds(80))
        let countAfterAppear = evaluateCount
        if keyWindow != nil {
            XCTAssertEqual(countAfterAppear, 1)
        }

        let fitted = host.sizeThatFits(in: CGSize(width: 393, height: 1200))
        XCTAssertGreaterThan(fitted.height, 300)

        store.send(.createNote(title: "现场随心录", text: "手机端纯文字投递 Mac 收件箱验证。", stayOnPage: true))
        try await waitUntil { store.settings.inboxSync.exportedCount == 1 }
        XCTAssertEqual(store.settings.inboxSync.exportedCount, 1)
        let exportedPacks = (try? FileManager.default.contentsOfDirectory(atPath: inboxDir))?.filter { $0.hasSuffix(".koepack") } ?? []
        XCTAssertEqual(exportedPacks.count, 1)

        // Export updates the access key before SwiftUI delivers onChange.
        // Count unrelated work only after the view has observed that export.
        if keyWindow != nil {
            let syncedAt = try XCTUnwrap(store.settings.inboxSync.lastSyncedAtEpochSec)
            try await waitUntil { evaluatedSyncTime == syncedAt }
            XCTAssertEqual(evaluatedSyncTime, syncedAt)
            XCTAssertEqual(evaluateCount, countAfterAppear + 1)
        }
        let countBeforeUnrelatedUpdates = evaluateCount
        store.send(.navigate(section: "library"))
        store.send(.setLocalAudioRetentionDays(days: 30))
        host.view.layoutIfNeeded()
        try await Task.sleep(for: .milliseconds(60))
        XCTAssertEqual(evaluateCount, countBeforeUnrelatedUpdates)

        store.send(.configureInboxSync(enabled: true, inboxDir: externalDir.path))
        host.view.layoutIfNeeded()
        try await Task.sleep(for: .milliseconds(80))
        if keyWindow != nil {
            XCTAssertEqual(evaluateCount, countBeforeUnrelatedUpdates + 1)
            XCTAssertEqual(evaluatedStates.last?.accessibilityValue, "ready:external")
        }

        try FileManager.default.removeItem(at: externalDir)
        let countBeforeManualSync = evaluateCount
        settingsView.triggerManualInboxSync()
        host.view.layoutIfNeeded()
        try await Task.sleep(for: .milliseconds(80))
        XCTAssertEqual(evaluateCount, countBeforeManualSync + 1)
        XCTAssertEqual(evaluatedStates.last?.accessibilityValue, "unavailable")
    }

    func testUnconfiguredSettingsStaysHonestAndFolderSelectionEnablesCoordinatedExport() async throws {
        let suiteName = "com.semanticcraft.koe.ios.tests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-ios-settings-inbox-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let cloudRootDir = root.appendingPathComponent("Mobile Documents/com~apple~CloudDocs", isDirectory: true)
        let notesICloudDir = cloudRootDir.appendingPathComponent("Notes", isDirectory: true)
        let mockICloudDir = cloudRootDir.appendingPathComponent("KoeInbox", isDirectory: true)
        let localSandboxInboxDir = workspaceDir.appendingPathComponent("KoeInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: notesICloudDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: mockICloudDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: localSandboxInboxDir, withIntermediateDirectories: true)
        defer {
            _ = Darwin.chmod(mockICloudDir.path, 0o755)
            try? FileManager.default.removeItem(at: root)
        }

        let session = IOSLaunchSession(
            bridgeActions: HostBridgeActions(),
            arguments: ["Koe", "-koe-workspace", workspaceDir.path],
            environment: [:],
            allowsCoreBluetooth: false,
            inboxBookmarkDefaults: defaults
        )
        defer { session.shutdown() }
        let store = session.store

        let unconfiguredView = IOSSettingsView(store: store, bookmarkDefaults: defaults)
        let inspectSettings = { try unconfiguredView.environment(session.fileActions).inspect() }
        let unconfiguredInspected = try inspectSettings()
        XCTAssertNoThrow(try unconfiguredInspected.find(IOSLibraryBackupView.self))
        XCTAssertThrowsError(try unconfiguredInspected.find(text: "iCloud Drive · KoeInbox"))
        XCTAssertNoThrow(try unconfiguredInspected.find(button: "选择同步目录"))
        XCTAssertThrowsError(try unconfiguredInspected.find(button: "立即同步"))
        XCTAssertNoThrow(try unconfiguredInspected.find(text: "未选择同步目录（建议在 iCloud Drive 选择或新建 KoeInbox）"))
        XCTAssertEqual(
            unconfiguredView.accessDetailTint(inboxSync: store.settings.inboxSync, accessState: .unconfigured),
            IOSColors.textSecondary
        )
        XCTAssertEqual(
            unconfiguredView.accessDetailTint(
                inboxSync: InboxSyncSnapshot(enabled: false, inboxDir: localSandboxInboxDir.path),
                accessState: .ready(path: localSandboxInboxDir.path, kind: .localSandboxFallback, securityScoped: false)
            ),
            IOSColors.textSecondary
        )
        XCTAssertEqual(
            unconfiguredView.accessDetailTint(
                inboxSync: InboxSyncSnapshot(enabled: true, inboxDir: localSandboxInboxDir.path),
                accessState: .ready(path: localSandboxInboxDir.path, kind: .localSandboxFallback, securityScoped: false)
            ),
            IOSColors.warning
        )
        XCTAssertEqual(
            unconfiguredView.accessDetailTint(
                inboxSync: InboxSyncSnapshot(enabled: true, inboxDir: mockICloudDir.path),
                accessState: .ready(path: mockICloudDir.path, kind: .iCloudDrive(displayName: "KoeInbox"), securityScoped: true)
            ),
            IOSColors.textSecondary
        )

        XCTAssertTrue(unconfiguredView.setInboxSyncEnabled(true))
        XCTAssertFalse(store.settings.inboxSync.enabled)
        XCTAssertNil(store.settings.inboxSync.inboxDir)

        XCTAssertFalse(unconfiguredView.handleInboxFolderImport(.failure(CocoaError(.userCancelled))))
        XCTAssertNil(store.nativeError)
        XCTAssertFalse(store.settings.inboxSync.enabled)

        let symlinkDir = root.appendingPathComponent("bad-link", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: symlinkDir, withDestinationURL: mockICloudDir)
        XCTAssertFalse(unconfiguredView.handleInboxFolderImport(.success([symlinkDir])))
        XCTAssertNotNil(store.nativeError)
        XCTAssertFalse(store.settings.inboxSync.enabled)
        store.clearError()

        XCTAssertTrue(unconfiguredView.handleInboxFolderImport(.success([notesICloudDir])))
        let notesInspected = try inspectSettings()
        XCTAssertNoThrow(try notesInspected.find(text: "iCloud Drive · Notes"))

        XCTAssertTrue(unconfiguredView.handleInboxFolderImport(.success([cloudRootDir])))
        let cloudRootInspected = try inspectSettings()
        XCTAssertNoThrow(try cloudRootInspected.find(text: "iCloud Drive"))
        XCTAssertThrowsError(try cloudRootInspected.find(text: "iCloud Drive · iCloud Drive"))

        XCTAssertTrue(unconfiguredView.handleInboxFolderImport(.success([localSandboxInboxDir])))
        let localInspected = try inspectSettings()
        XCTAssertNoThrow(try localInspected.find(text: "本机沙盒目录（未跨设备同步）"))

        XCTAssertTrue(unconfiguredView.handleInboxFolderImport(.success([mockICloudDir])))
        XCTAssertTrue(store.settings.inboxSync.enabled)
        XCTAssertEqual(store.settings.inboxSync.inboxDir, mockICloudDir.path)

        let configuredInspected = try inspectSettings()
        XCTAssertNoThrow(try configuredInspected.find(text: "iCloud Drive · KoeInbox"))
        try configuredInspected.find(button: "立即同步").tap()
        XCTAssertTrue(store.recentTraceEntries.contains { $0.name == "poll_inbox_sync" })

        XCTAssertFalse(unconfiguredView.setInboxSyncEnabled(false))
        XCTAssertFalse(store.settings.inboxSync.enabled)

        store.send(.createNote(title: "iCloud 同步测试", text: "由文件夹选择器授权后写入。", stayOnPage: true))
        XCTAssertEqual(store.settings.inboxSync.exportedCount, 0)
        XCTAssertTrue(store.settings.inboxSync.outboxPendingFiles.isEmpty)

        XCTAssertFalse(unconfiguredView.setInboxSyncEnabled(true))
        XCTAssertTrue(store.settings.inboxSync.enabled)
        try await waitUntil { store.settings.inboxSync.exportedCount == 1 }
        XCTAssertEqual(store.settings.inboxSync.exportedCount, 1)
        let entries = try FileManager.default.contentsOfDirectory(atPath: mockICloudDir.path)
        XCTAssertEqual(entries.filter { $0.hasSuffix(".koepack") }.count, 1)
        XCTAssertFalse(entries.contains { $0.hasSuffix(".tmp") })

        if geteuid() != 0 {
            XCTAssertFalse(unconfiguredView.setInboxSyncEnabled(false))
            XCTAssertEqual(Darwin.chmod(mockICloudDir.path, 0o555), 0)
            XCTAssertTrue(unconfiguredView.setInboxSyncEnabled(true))
            XCTAssertFalse(store.settings.inboxSync.enabled)
            XCTAssertEqual(Darwin.chmod(mockICloudDir.path, 0o755), 0)
        }
    }

    func testHostCoordinatorRetriesBackedOffOutboxExportOnForegroundReturn() async throws {
        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-ios-fg-retry-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let blockedInboxDir = root.appendingPathComponent("BlockedInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: workspaceDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: blockedInboxDir, withIntermediateDirectories: true)
        defer {
            _ = Darwin.chmod(blockedInboxDir.path, 0o755)
            try? FileManager.default.removeItem(at: root)
        }

        let session = IOSLaunchSession(
            bridgeActions: HostBridgeActions(),
            arguments: ["Koe", "-koe-workspace", workspaceDir.path],
            environment: [:],
            allowsCoreBluetooth: false
        )
        defer { session.shutdown() }
        let store = session.store

        store.send(.configureInboxSync(enabled: true, inboxDir: blockedInboxDir.path))
        if geteuid() != 0 {
            XCTAssertEqual(Darwin.chmod(blockedInboxDir.path, 0o555), 0)
            store.send(.createNote(title: "前台恢复重试", text: "权限恢复后切回前台自动补投递。", stayOnPage: true))
            try await waitUntil {
                store.settings.inboxSync.lastError == "同步目录缺少读写授权，请在设置中重新选择同步目录"
            }
            XCTAssertEqual(store.settings.inboxSync.exportedCount, 0)
            XCTAssertFalse(store.settings.inboxSync.outboxPendingFiles.isEmpty)
            XCTAssertEqual(store.settings.inboxSync.lastError, "同步目录缺少读写授权，请在设置中重新选择同步目录")

            XCTAssertEqual(Darwin.chmod(blockedInboxDir.path, 0o755), 0)
            session.coordinator.setScenePhase(.active)

            try await waitUntil { store.settings.inboxSync.exportedCount == 1 }
            XCTAssertEqual(store.settings.inboxSync.exportedCount, 1)
            XCTAssertTrue(store.settings.inboxSync.outboxPendingFiles.isEmpty)
            XCTAssertNil(store.settings.inboxSync.lastError)
            let exported = try FileManager.default.contentsOfDirectory(atPath: blockedInboxDir.path)
            XCTAssertEqual(exported.filter { $0.hasSuffix(".koepack") }.count, 1)
        }
    }

    private func waitUntil(
        timeout: Duration = .seconds(3),
        condition: @MainActor () -> Bool
    ) async throws {
        let deadline = ContinuousClock.now + timeout
        while !condition(), ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
    }

    private func withStore(_ body: (HostSessionStore) throws -> Void) throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path, credentials: NativeCredentialsiOS(forceIsolated: true))
        defer { store.shutdown() }
        try body(store)
    }
}
