import KoeAppleCore
import SwiftUI
import ViewInspector
import XCTest
@testable import KoeiOSApp

@MainActor
final class IOSChromeInteractionTests: XCTestCase {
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

    func testMiniPlayerFollowsVisibleRouteAndPlayableAsset() throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-rich-snapshot", withExtension: "json"))
        let playback = try JSONDecoder().decode(HostSnapshot.self, from: Data(contentsOf: url)).playback
        let id = try XCTUnwrap(playback.recordId)
        XCTAssertEqual(IOSMiniPlayerBar.miniPlayerRecordID(playback, visibleRoute: nil), id)
        XCTAssertEqual(IOSMiniPlayerBar.miniPlayerRecordID(playback, visibleRoute: .workspace(.quickNote)), id)
        XCTAssertEqual(IOSMiniPlayerBar.miniPlayerRecordID(playback, visibleRoute: .record("other")), id)
        XCTAssertNil(IOSMiniPlayerBar.miniPlayerRecordID(playback, visibleRoute: .record(id)))
        XCTAssertNil(IOSMiniPlayerBar.miniPlayerRecordID(HostSnapshot.empty.playback, visibleRoute: nil))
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

    func testConfirmingSingleRemovalPreservesOtherTrashUntilEmptyConfirmed() throws {
        try withStore { store in
            var ids: [String] = []
            for title in ["一", "二"] {
                store.send(.createNote(title: title, text: title))
                let id = try XCTUnwrap(store.recordDetail.detail?.id)
                store.send(.trashRecord(recordId: id))
                ids.append(id)
            }
            let removal = IOSTrashRemoval.record(ids[0])
            XCTAssertEqual(Set(store.trashRecords.map(\.id)), Set(ids))
            removal.confirm(in: store)
            XCTAssertEqual(store.trashRecords.map(\.id), [ids[1]])
            IOSTrashRemoval.all.confirm(in: store)
            XCTAssertTrue(store.trashRecords.isEmpty)
        }
    }

    func testSettingsRetentionAndInboxSyncDispatchesLiveIntents() throws {
        let directory = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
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

        let host = UIHostingController(rootView: IOSSettingsView(store: store))
        let fitted = host.sizeThatFits(in: CGSize(width: 393, height: 1200))
        XCTAssertGreaterThan(fitted.height, 300)

        store.send(.createNote(title: "现场随心录", text: "手机端纯文字投递 Mac 收件箱验证。", stayOnPage: true))
        XCTAssertEqual(store.settings.inboxSync.exportedCount, 1)
        let exportedPacks = (try? FileManager.default.contentsOfDirectory(atPath: inboxDir))?.filter { $0.hasSuffix(".koepack") } ?? []
        XCTAssertEqual(exportedPacks.count, 1)
    }

    func testUnconfiguredSettingsStaysHonestAndFolderSelectionEnablesCoordinatedExport() throws {
        let suiteName = "com.semanticcraft.koe.ios.tests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-ios-settings-inbox-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let mockICloudDir = root
            .appendingPathComponent("Mobile Documents/com~apple~CloudDocs/KoeInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: workspaceDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: mockICloudDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let session = IOSLaunchSession(
            bridgeActions: HostBridgeActions(),
            arguments: ["Koe", "-koe-workspace", workspaceDir.path],
            environment: [:],
            allowsCoreBluetooth: false
        )
        defer { session.shutdown() }
        let store = session.store

        let unconfiguredView = IOSSettingsView(store: store, bookmarkDefaults: defaults)
        let unconfiguredInspected = try unconfiguredView.inspect()
        XCTAssertThrowsError(try unconfiguredInspected.find(text: "iCloud Drive · KoeInbox"))
        XCTAssertNoThrow(try unconfiguredInspected.find(button: "选择同步目录"))
        XCTAssertThrowsError(try unconfiguredInspected.find(button: "立即同步"))

        unconfiguredView.setInboxSyncEnabled(true)
        XCTAssertFalse(store.settings.inboxSync.enabled)
        XCTAssertNil(store.settings.inboxSync.inboxDir)

        let symlinkDir = root.appendingPathComponent("bad-link", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: symlinkDir, withDestinationURL: mockICloudDir)
        unconfiguredView.handleInboxFolderImport(.success([symlinkDir]))
        XCTAssertNotNil(store.nativeError)
        XCTAssertFalse(store.settings.inboxSync.enabled)
        store.clearError()

        unconfiguredView.handleInboxFolderImport(.success([mockICloudDir]))
        XCTAssertTrue(store.settings.inboxSync.enabled)
        XCTAssertEqual(store.settings.inboxSync.inboxDir, mockICloudDir.path)

        let configuredInspected = try IOSSettingsView(store: store, bookmarkDefaults: defaults).inspect()
        XCTAssertNoThrow(try configuredInspected.find(text: "iCloud Drive · KoeInbox"))
        try configuredInspected.find(button: "立即同步").tap()
        XCTAssertTrue(store.recentTraceEntries.contains { $0.name == "poll_inbox_sync" })

        store.send(.createNote(title: "iCloud 同步测试", text: "由文件夹选择器授权后写入。", stayOnPage: true))
        XCTAssertEqual(store.settings.inboxSync.exportedCount, 1)
        let entries = try FileManager.default.contentsOfDirectory(atPath: mockICloudDir.path)
        XCTAssertEqual(entries.filter { $0.hasSuffix(".koepack") }.count, 1)
        XCTAssertFalse(entries.contains { $0.hasSuffix(".tmp") })
    }

    func testHostCoordinatorRetriesBackedOffOutboxExportOnForegroundReturn() throws {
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
            XCTAssertEqual(store.settings.inboxSync.exportedCount, 0)
            XCTAssertFalse(store.settings.inboxSync.outboxPendingFiles.isEmpty)
            XCTAssertEqual(store.settings.inboxSync.lastError, "同步目录缺少读写授权，请在设置中重新选择同步目录")

            XCTAssertEqual(Darwin.chmod(blockedInboxDir.path, 0o755), 0)
            session.coordinator.setScenePhase(.active)

            XCTAssertEqual(store.settings.inboxSync.exportedCount, 1)
            XCTAssertTrue(store.settings.inboxSync.outboxPendingFiles.isEmpty)
            XCTAssertNil(store.settings.inboxSync.lastError)
            let exported = try FileManager.default.contentsOfDirectory(atPath: blockedInboxDir.path)
            XCTAssertEqual(exported.filter { $0.hasSuffix(".koepack") }.count, 1)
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
