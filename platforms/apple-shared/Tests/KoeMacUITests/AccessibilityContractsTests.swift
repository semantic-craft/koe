#if canImport(AppKit)
import AppKit
import ApplicationServices
import Foundation
import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

private struct AXSnapshotNode: Sendable {
    let role: String
    let enabled: Bool?
    let identifier: String
    let value: String?
    let description: String?
}

@MainActor
private enum SelfProcessAXReader {
    static func snapshotWindows(pid: pid_t) -> (error: AXError, nodes: [AXSnapshotNode]) {
        let appElement = AXUIElementCreateApplication(pid)
        var rawWindows: AnyObject?
        let err = AXUIElementCopyAttributeValue(appElement, kAXWindowsAttribute as CFString, &rawWindows)
        guard err == .success, let windows = rawWindows as? [AXUIElement] else {
            return (err, [])
        }
        var nodes: [AXSnapshotNode] = []
        for window in windows {
            collect(window, into: &nodes)
        }
        return (.success, nodes)
    }

    static func pressElement(pid: pid_t, identifier: String) -> Bool {
        var pressed = false
        let mainRunLoop = CFRunLoopGetMain()
        // AppKit's AX press handler calls CFRunLoopStop(main); isolate it in a nested mode so Swift Testing does not exit(0) early.
        CFRunLoopPerformBlock(mainRunLoop, CFRunLoopMode.defaultMode.rawValue) {
            let appElement = AXUIElementCreateApplication(pid)
            var rawWindows: AnyObject?
            let err = AXUIElementCopyAttributeValue(appElement, kAXWindowsAttribute as CFString, &rawWindows)
            if err == .success, let windows = rawWindows as? [AXUIElement] {
                for window in windows {
                    if let hit = findElement(window, identifier: identifier) {
                        pressed = AXUIElementPerformAction(hit, kAXPressAction as CFString) == .success
                        break
                    }
                }
            }
            CFRunLoopStop(mainRunLoop)
        }
        CFRunLoopWakeUp(mainRunLoop)
        _ = CFRunLoopRunInMode(.defaultMode, 1.0, false)
        return pressed
    }

    private static func findElement(_ element: AXUIElement, identifier: String) -> AXUIElement? {
        var idObj: AnyObject?
        _ = AXUIElementCopyAttributeValue(element, kAXIdentifierAttribute as CFString, &idObj)
        if (idObj as? String) == identifier {
            return element
        }
        var childrenObj: AnyObject?
        _ = AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &childrenObj)
        if let children = childrenObj as? [AXUIElement] {
            for child in children {
                if let hit = findElement(child, identifier: identifier) {
                    return hit
                }
            }
        }
        return nil
    }

    private static func collect(_ element: AXUIElement, into out: inout [AXSnapshotNode]) {
        var roleObj: AnyObject?
        var idObj: AnyObject?
        var valueObj: AnyObject?
        var descObj: AnyObject?
        var childrenObj: AnyObject?
        _ = AXUIElementCopyAttributeValue(element, kAXRoleAttribute as CFString, &roleObj)
        _ = AXUIElementCopyAttributeValue(element, kAXIdentifierAttribute as CFString, &idObj)
        _ = AXUIElementCopyAttributeValue(element, kAXValueAttribute as CFString, &valueObj)
        _ = AXUIElementCopyAttributeValue(element, kAXDescriptionAttribute as CFString, &descObj)
        _ = AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &childrenObj)

        let role = (roleObj as? String) ?? ""
        let identifier = (idObj as? String) ?? ""
        let value = valueObj.flatMap { raw -> String? in
            if let text = raw as? String { return text }
            if let num = raw as? NSNumber { return num.stringValue }
            return nil
        }
        let description = descObj as? String
        if !identifier.isEmpty {
            var enabledObj: AnyObject?
            if role == kAXButtonRole {
                _ = AXUIElementCopyAttributeValue(element, kAXEnabledAttribute as CFString, &enabledObj)
            }
            out.append(AXSnapshotNode(role: role, enabled: enabledObj as? Bool, identifier: identifier, value: value, description: description))
        }
        if let children = childrenObj as? [AXUIElement] {
            for child in children {
                collect(child, into: &out)
            }
        }
    }
}

@Suite("KoeMacUI accessibility identifier registry and AX tree contracts", .serialized)
struct AccessibilityContractsTests {
    @MainActor
    private static var didFinishLaunching = false

    private static let legacyStaticIDs: Set<String> = [
        "active-capture-bar",
        "live-caption-bar",
        "live-caption-text",
        "live-minutes-page",
        "record-detail-highlight-bar",
    ]

    @Test("Static accessibility IDs are unique, non-empty, well-formed, and preserve legacy strings verbatim")
    func staticIDsAreUniqueWellFormedAndPreserveLegacyStrings() {
        let allIDs = KoeAccessibilityID.allStaticIDs
        #expect(!allIDs.isEmpty)

        var seen = Set<String>()
        var duplicates: [String] = []
        for id in allIDs {
            if !seen.insert(id).inserted {
                duplicates.append(id)
            }
        }
        #expect(duplicates.isEmpty, "Duplicate static accessibility IDs: \(duplicates)")

        let allowedPattern = "^[a-z0-9]+(\\.[a-z0-9-]+)+$"
        for id in allIDs {
            let trimmed = id.trimmingCharacters(in: .whitespacesAndNewlines)
            #expect(!trimmed.isEmpty)
            #expect(trimmed == id, "Whitespace found in accessibility ID: \(id)")
            if !Self.legacyStaticIDs.contains(id) {
                #expect(id.hasPrefix("koe."), "New accessibility ID must use 'koe.' prefix: \(id)")
                #expect(id.range(of: allowedPattern, options: .regularExpression) != nil, "Invalid kebab/dot format: \(id)")
            }
        }

        #expect(KoeAccessibilityID.Capture.activeBar == "active-capture-bar")
        #expect(KoeAccessibilityID.Capture.liveCaptionBar == "live-caption-bar")
        #expect(KoeAccessibilityID.Capture.liveCaptionText == "live-caption-text")
        #expect(KoeAccessibilityID.LiveMinutes.page == "live-minutes-page")
        #expect(KoeAccessibilityID.RecordDetail.highlightBar == "record-detail-highlight-bar")
        #expect(KoeAccessibilityID.Workspace.root == "koe.workspace.root")
        #expect(KoeAccessibilityID.Workspace.backButton == "koe.workspace.back")
        #expect(KoeAccessibilityID.Workspace.errorBanner == "koe.workspace.error-banner")
        #expect(KoeAccessibilityID.Records.searchField == "koe.records.search-field")
        #expect(KoeAccessibilityID.MenuBar.statusButton == "koe.menubar.status")
        #expect(KoeAccessibilityID.Settings.inboxAccessBadge == "koe.settings.inbox-access-status")
    }

    @Test("Dynamic accessibility ID builders are deterministic and collision-free")
    func dynamicIDBuildersAreDeterministicAndCollisionFree() {
        for section in HostSection.allCases {
            #expect(KoeAccessibilityID.Sidebar.navItem(section.rawValue) == "koe.sidebar.nav.\(section.rawValue)")
        }

        #expect(KoeAccessibilityID.Records.row("rec-42") == "koe.records.row.rec-42")
        #expect(KoeAccessibilityID.Records.filterPill("meeting") == "koe.records.filter.meeting")
        #expect(KoeAccessibilityID.RecordDetail.highlightChip("S12") == "record-detail-highlight-chip-S12")
        #expect(KoeAccessibilityID.RecordDetail.tab("transcript") == "koe.record-detail.tab.transcript")
        #expect(KoeAccessibilityID.Transcript.segmentCard("S1") == "koe.transcript.segment.S1")
        #expect(KoeAccessibilityID.Ask.scopeRecordButton("rec-9") == "koe.ask.scope.record.rec-9")
        #expect(KoeAccessibilityID.Review.taskCompleteButton("task-1") == "koe.review.task-complete.task-1")
        #expect(KoeAccessibilityID.Capture.offlineFileRow(7) == "koe.capture.offline-file.7")
        #expect(KoeAccessibilityID.Capture.offlineFileAction(7) == "koe.capture.offline-file-action.7")
        #expect(KoeAccessibilityID.Dji.transmitterCard(0) == "koe.dji.transmitter.1")
        #expect(KoeAccessibilityID.Dji.txRemoteRecordButton(1) == "koe.dji.settings.tx-remote-record.2")
        #expect(KoeAccessibilityID.Common.sourceLink(recordId: "r1", segmentId: "s2") == "koe.common.source-link.r1.s2")

        let spaceProject = KoeAccessibilityID.QuickNote.filterProject("Product Alpha")
        let dashProject = KoeAccessibilityID.QuickNote.filterProject("Product-Alpha")
        let emptyProject = KoeAccessibilityID.QuickNote.filterProject("")
        let blankProject = KoeAccessibilityID.QuickNote.filterProject("   ")
        let unnamedProject = KoeAccessibilityID.QuickNote.filterProject("unnamed")
        let percentProject = KoeAccessibilityID.QuickNote.filterProject("%empty")
        let cjkSpace = KoeAccessibilityID.QuickNote.filterProject("产品 规划")
        let cjkDash = KoeAccessibilityID.QuickNote.filterProject("产品-规划")
        let distinctTokens = [
            spaceProject,
            dashProject,
            emptyProject,
            blankProject,
            unnamedProject,
            percentProject,
            cjkSpace,
            cjkDash,
        ]
        #expect(Set(distinctTokens).count == distinctTokens.count)
    }

    @Test("Critical KoeAccessibilityID identifiers and semantic values mount in the macOS AX tree across sections")
    @MainActor
    func criticalIdentifiersMountInMacOSAccessibilityTree() async throws {
        ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let (window, host) = makeOffscreenWindow(rootView: KoeWorkspaceRootView(store: store))
        defer { tearDownWindow(window) }

        if isSelfAXApiDisabled() {
            for section in ["today", "records", "ask", "settings", "live_minutes"] {
                store.send(.navigate(section: section))
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
            }
            return
        }

        let todayNav = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Sidebar.navItem("today"))
        #expect(todayNav.value == "selected")
        let recordsNav = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Sidebar.navItem("records"))
        #expect(recordsNav.value == "unselected")
        #expect(recordsNav.description?.contains("0") == true)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Workspace.root)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Workspace.backButton)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Today.beanGuideButton)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Today.djiGuideButton)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Today.sourceTitleButton,
                                    expectedValue: store.today.captureSelectedLabel)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Today.startQuickNoteButton)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Today.startMeetingButton)

        store.send(.navigate(section: "records"))
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Records.searchField)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Records.importButton)
        let recordsNavSelected = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Sidebar.navItem("records"),
            expectedValue: "selected"
        )
        #expect(recordsNavSelected.value == "selected")

        store.send(.navigate(section: "ask"))
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Ask.inputField)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Ask.sendButton)
        let askScopeAll = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Ask.scopeAllButton)
        #expect(askScopeAll.value == "selected")

        store.send(.navigate(section: "settings"))
        let settingsTabs = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Settings.tabPicker)
        #expect(settingsTabs.value == "hardware")
        let inboxAccess = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Settings.inboxAccessBadge
        )
        #expect(inboxAccess.value == "unconfigured")
        let sysAudioBefore = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Capture.systemAudioToggle)
        let initialEnabled = sysAudioBefore.value == "enabled"
        #expect(sysAudioBefore.value == "enabled" || sysAudioBefore.value == "disabled")
        store.send(.setCaptureSystemAudio(enabled: !initialEnabled))
        let sysAudioAfter = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Capture.systemAudioToggle,
            expectedValue: initialEnabled ? "disabled" : "enabled"
        )
        #expect(sysAudioAfter.value == (initialEnabled ? "disabled" : "enabled"))

        store.send(.navigate(section: "live_minutes"))
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.LiveMinutes.page)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.LiveMinutes.startButton)
    }

    @Test("Expanded DisclosureGroup preserves distinct child AX identifiers without overwriting them")
    @MainActor
    func expandedDisclosureGroupsPreserveChildIdentifiers() async throws {
        ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let (window, host) = makeOffscreenWindow(
            rootView: SettingsDoctorView(store: store, initialTab: .models)
        )
        defer { tearDownWindow(window) }

        if isSelfAXApiDisabled() {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            return
        }

        let disclosure = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Settings.credentialsAdvancedDisclosure,
            expectedValue: "0"
        )
        #expect(disclosure.role == kAXDisclosureTriangleRole as String)

        let pressed = SelfProcessAXReader.pressElement(
            pid: getpid(),
            identifier: KoeAccessibilityID.Settings.credentialsAdvancedDisclosure
        )
        #expect(pressed)

        _ = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Settings.credentialsAdvancedDisclosure,
            expectedValue: "1"
        )
        let chatField = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Settings.credentialsCustomChatEndpointField
        )
        let asrField = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Settings.credentialsCustomAsrEndpointField
        )
        #expect(chatField.role == kAXTextFieldRole as String)
        #expect(asrField.role == kAXTextFieldRole as String)
    }

    @Test("Both device guides open from Today before any hardware is connected")
    @MainActor
    func todayDeviceGuides() async throws {
        ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        for (button, action) in [
            (KoeAccessibilityID.Today.beanGuideButton, KoeAccessibilityID.Device.beanConnectButton),
            (KoeAccessibilityID.Today.djiGuideButton, KoeAccessibilityID.Dji.openCaptureButton)
        ] {
            let (window, host) = makeOffscreenWindow(rootView: TodayView(store: store))
            defer { tearDownWindow(window) }
            if isSelfAXApiDisabled() { return }
            _ = try await waitForAXNode(host: host, identifier: button)
            try #require(SelfProcessAXReader.pressElement(pid: getpid(), identifier: button))
            _ = try await waitForAXNode(host: host, identifier: action)
            #expect(store.activeCapture == nil)
            #expect(store.device.guide == nil)
        }
    }

    @Test("Nested DJI DisclosureGroups expose single AXDisclosureTriangle IDs and keep child identifiers")
    @MainActor
    func nestedDjiDisclosureGroupsPreserveChildIdentifiers() async throws {
        ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let (window, host) = makeOffscreenWindow(
            rootView: SettingsDoctorView(store: store, initialTab: .hardware)
        )
        defer { tearDownWindow(window) }

        if isSelfAXApiDisabled() {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            return
        }

        let djiDisclosure = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Capture.djiDisclosure,
            expectedValue: "0"
        )
        #expect(djiDisclosure.role == kAXDisclosureTriangleRole as String)
        #expect(SelfProcessAXReader.pressElement(pid: getpid(), identifier: KoeAccessibilityID.Capture.djiDisclosure))
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Capture.djiDisclosure, expectedValue: "1")
        let djiCard = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Capture.djiSourceCard)
        #expect(djiCard.role == kAXButtonRole as String)

        let settingsDisclosure = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Dji.settingsDisclosure,
            expectedValue: "0"
        )
        #expect(settingsDisclosure.role == kAXDisclosureTriangleRole as String)
        #expect(SelfProcessAXReader.pressElement(pid: getpid(), identifier: KoeAccessibilityID.Dji.settingsDisclosure))
        let autoImport = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Dji.autoImportToggle)
        #expect(autoImport.role == kAXCheckBoxRole as String)

        let moreDisclosure = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Dji.moreReceiverDisclosure,
            expectedValue: "0"
        )
        #expect(moreDisclosure.role == kAXDisclosureTriangleRole as String)
        #expect(SelfProcessAXReader.pressElement(pid: getpid(), identifier: KoeAccessibilityID.Dji.moreReceiverDisclosure))
        let channelPicker = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Dji.channelModePicker)
        let safetyTrack = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Dji.safetyTrackToggle)
        #expect(channelPicker.role == kAXRadioGroupRole as String)
        #expect(safetyTrack.role == kAXCheckBoxRole as String)
    }

    @Test("RecordDetail highlight jump bar and PlayerBar play-pause preserve AX hierarchy and leaf values")
    @MainActor
    func highlightJumpBarAndPlayerBarMountDistinctAXNodesAndValues() async throws {
        ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let (recordId, segmentId) = try populatePlayableRecordWithHighlight(in: store)
        store.send(.selectRecord(recordId: recordId))

        let (window, host) = makeOffscreenWindow(
            rootView: VStack(spacing: 0) {
                RecordDetailView(store: store)
                PlayerBarView(store: store)
            }
        )
        defer { tearDownWindow(window) }

        if isSelfAXApiDisabled() {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            return
        }

        let bar = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.RecordDetail.highlightBar)
        #expect(bar.identifier == "record-detail-highlight-bar")
        let chip = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.RecordDetail.highlightChip(segmentId))
        #expect(chip.role == kAXButtonRole as String)
        #expect(chip.identifier == "record-detail-highlight-chip-\(segmentId)")

        let playPaused = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Player.playPauseButton,
            expectedValue: "paused"
        )
        #expect(playPaused.value == "paused")

        store.send(.playback(isPlaying: true))
        let playRunning = try await waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Player.playPauseButton,
            expectedValue: "playing"
        )
        #expect(playRunning.value == "playing")
    }

    @Test("RetentionAndInboxSyncSettingsCard avoids silent sandbox binding on toggle ON and enables sync on folder selection")
    @MainActor
    func macSettingsInboxSyncFolderPickerAndHonestStatusContract() async throws {
        let suiteName = "com.semanticcraft.koe.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let root = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("koe-mac-settings-inbox-\(UUID().uuidString)", isDirectory: true)
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let iCloudMockDir = root
            .appendingPathComponent("Mobile Documents/com~apple~CloudDocs/KoeInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: workspaceDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: iCloudMockDir, withIntermediateDirectories: true)
        defer {
            _ = Darwin.chmod(iCloudMockDir.path, 0o755)
            try? FileManager.default.removeItem(at: root)
        }

        let store = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated)
        )
        defer { store.shutdown() }

        let card = RetentionAndInboxSyncSettingsCard(store: store, bookmarkDefaults: defaults)
        #expect(!store.settings.inboxSync.enabled)
        #expect(store.settings.inboxSync.inboxDir == nil)
        #expect(card.currentAccessState == .unconfigured)

        let openedWhenUnconfigured = card.setInboxSyncEnabled(true, accessState: card.currentAccessState)
        #expect(openedWhenUnconfigured)
        #expect(!store.settings.inboxSync.enabled)
        #expect(store.settings.inboxSync.inboxDir == nil)

        card.handleInboxFolderImport(.success([iCloudMockDir]))
        #expect(store.settings.inboxSync.enabled)
        #expect(store.settings.inboxSync.inboxDir == iCloudMockDir.path)
        if case let .ready(path, kind, securityScoped) = card.currentAccessState {
            #expect(path == iCloudMockDir.path)
            #expect(kind == .iCloudDrive(displayName: "KoeInbox"))
            #expect(securityScoped)
        } else {
            Issue.record("Expected ready iCloudDrive state after folder selection")
        }

        _ = card.setInboxSyncEnabled(false)
        #expect(!store.settings.inboxSync.enabled)
        let openedWhenReady = card.setInboxSyncEnabled(true)
        #expect(!openedWhenReady)
        #expect(store.settings.inboxSync.enabled)

        if geteuid() != 0 {
            _ = card.setInboxSyncEnabled(false)
            #expect(Darwin.chmod(iCloudMockDir.path, 0o555) == 0)
            let openedWhenDenied = card.setInboxSyncEnabled(true)
            #expect(openedWhenDenied)
            #expect(!store.settings.inboxSync.enabled)
            #expect(Darwin.chmod(iCloudMockDir.path, 0o755) == 0)
        }

        let symlinkDir = root.appendingPathComponent("symlink-inbox", isDirectory: false)
        try FileManager.default.createSymbolicLink(at: symlinkDir, withDestinationURL: iCloudMockDir)
        card.handleInboxFolderImport(.success([symlinkDir]))
        #expect(store.nativeError != nil)
        store.clearError()

        ensureAppLaunched()
        var evaluateCount = 0
        var evaluatedPaths: [String?] = []
        var evaluatedStates: [InboxFolderAccessState] = []
        let externalDir = root.appendingPathComponent("ExternalInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: externalDir, withIntermediateDirectories: true)
        let cachedCard = RetentionAndInboxSyncSettingsCard(
            store: store,
            bookmarkDefaults: defaults,
            accessEvaluator: { path, ws, userDefaults in
                evaluateCount += 1
                evaluatedPaths.append(path)
                let state = InboxBookmarkStore.evaluateAccess(configuredPath: path, workspacePath: ws, defaults: userDefaults)
                evaluatedStates.append(state)
                return state
            }
        )
        let (window, _) = makeOffscreenWindow(rootView: cachedCard)
        defer { tearDownWindow(window) }
        try await Task.sleep(for: .milliseconds(80))
        let countAfterAppear = evaluateCount
        #expect(countAfterAppear == 1)
        #expect(evaluatedPaths.last == iCloudMockDir.path)

        store.send(.createNote(title: "无关渲染", text: "不应触发 body 重新探针。", stayOnPage: true))
        store.send(.navigate(section: "library"))
        try await Task.sleep(for: .milliseconds(80))
        #expect(evaluateCount == countAfterAppear)

        store.send(.configureInboxSync(enabled: true, inboxDir: externalDir.path))
        try await Task.sleep(for: .milliseconds(80))
        #expect(evaluateCount == countAfterAppear + 1)
        #expect(evaluatedPaths.last == externalDir.path)
        if case let .ready(path, kind, _) = evaluatedStates.last {
            #expect(path == externalDir.path)
            #expect(kind == .externalFolder(displayName: "ExternalInbox"))
        } else {
            Issue.record("Expected ready externalFolder state after external path change")
        }

        try FileManager.default.removeItem(at: externalDir)
        let countBeforeManualScan = evaluateCount
        cachedCard.triggerManualInboxPoll()
        try await Task.sleep(for: .milliseconds(80))
        #expect(evaluateCount == countBeforeManualScan + 1)
        #expect(evaluatedStates.last?.accessibilityValue == "unavailable")
    }

    @Test("A busy offline pull leaves other recordings available for priority retrieval")
    @MainActor
    func offlinePriorityRetrieval() async throws {
        ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        let json = """
        {"state":"已连接","connected":true,"busy":true,"transferPhase":"pulling_offline","progress":0.25,
         "files":[{"id":1,"title":"历史录音","durationMs":3600000,"downloading":true},
                  {"id":2,"title":"新录音","durationMs":30000},
                  {"id":3,"title":"会议","durationMs":60000,"queued":true}]}
        """
        store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(json.utf8))
        let (window, host) = makeOffscreenWindow(rootView: CaptureView(store: store))
        defer { tearDownWindow(window) }
        if isSelfAXApiDisabled() {
            host.layoutSubtreeIfNeeded()
            return
        }
        let action = KoeAccessibilityID.Capture.offlineFileAction
        let pending = try await waitForAXNode(host: host, identifier: action(2))
        #expect(pending.enabled == true)
        let downloading = try await waitForAXNode(host: host, identifier: action(1))
        #expect(downloading.enabled == false)
        let queued = try await waitForAXNode(host: host, identifier: action(3))
        #expect(queued.value == "queued")
        #expect(queued.enabled == false)
        store.device.transferPhase = "reconnecting"
        let reconnecting = try await waitForAXNode(host: host, identifier: action(2))
        #expect(reconnecting.enabled == true)

        let recovery = """
        {"state":"正在重新连接","connected":false,"busy":true,"transferPhase":"reconnecting",
         "files":[{"id":4,"title":"会议","durationMs":60000,"queued":true}]}
        """
        store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(recovery.utf8))
        let waiting = try await waitForAXNode(host: host, identifier: action(4))
        #expect(waiting.value == "queued")
        let (_, nodes) = SelfProcessAXReader.snapshotWindows(pid: getpid())
        #expect(!nodes.contains { $0.identifier == KoeAccessibilityID.Capture.connectBeanButton })
    }

    @MainActor
    private func ensureAppLaunched() {
        let app = NSApplication.shared
        if !Self.didFinishLaunching {
            app.setActivationPolicy(.accessory)
            app.finishLaunching()
            Self.didFinishLaunching = true
        }
    }

    @MainActor
    private func makeOffscreenWindow<V: View>(rootView: V) -> (NSWindow, NSHostingView<V>) {
        let size = NSSize(width: 1_120, height: 760)
        let host = NSHostingView(rootView: rootView)
        host.sizingOptions = []
        let window = NSWindow(
            contentRect: NSRect(x: -16_000, y: -16_000, width: size.width, height: size.height),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.alphaValue = 0.01
        window.collectionBehavior = [.ignoresCycle, .transient]
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.frame = NSRect(origin: .zero, size: size)
        window.orderFront(nil)
        return (window, host)
    }

    @MainActor
    private func tearDownWindow(_ window: NSWindow) {
        window.orderOut(nil)
        window.contentView = nil
        window.close()
    }

    @MainActor
    private func isSelfAXApiDisabled() -> Bool {
        let (probeErr, _) = SelfProcessAXReader.snapshotWindows(pid: getpid())
        return probeErr == .apiDisabled
    }

    @MainActor
    private func populatePlayableRecordWithHighlight(in store: HostSessionStore) throws -> (String, String) {
        let nowSec: UInt64 = 1_800_300_000
        store.send(.localAsrReadiness(state: "ready", message: "就绪"), nowEpochSec: nowSec)
        store.send(.configureSpeech(engine: "apple_speech", modelId: nil), nowEpochSec: nowSec)
        store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true), nowEpochSec: nowSec)
        let mic = try #require(store.snapshot.microphone)
        store.send(
            .microphonePrepared(recordId: mic.recordId, sessionId: mic.sessionId, epoch: mic.epoch, clockNs: 1_000_000_000),
            nowEpochSec: nowSec
        )
        store.send(
            .microphoneStarted(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone", sampleRate: 16_000),
            nowEpochSec: nowSec
        )

        var detectedOperationId: UInt64?
        let samples = [Int16](repeating: 400, count: 8_000)
        for chunk in 0..<4 {
            let seq = UInt64(chunk)
            _ = store.ingestMicrophonePCM(
                recordId: mic.recordId,
                sessionId: mic.sessionId,
                lane: "microphone",
                sequence: seq,
                epoch: mic.epoch,
                capturedStartNs: 1_000_000_000 + seq * 500_000_000,
                samples: samples,
                nowEpochSec: nowSec
            )
            let rawEffects = store.drainLocalASREffectsData()
            if detectedOperationId == nil, !rawEffects.isEmpty {
                let effects = try LocalSpeechEffect.decodeBinary(rawEffects)
                detectedOperationId = effects.compactMap { effect -> UInt64? in
                    if case let .start(opId, _) = effect { return opId }
                    return nil
                }.first
            }
        }
        let opId = try #require(detectedOperationId)
        store.send(
            .localAsrResult(operationId: opId, text: "确认无障碍高亮跳转芯片保持可见", startMs: 0, endMs: 1_500, isFinal: true),
            nowEpochSec: nowSec
        )
        store.pollTimers(elapsedMs: 50, nowEpochSec: nowSec)
        store.send(.captureAction(action: .end), nowEpochSec: nowSec + 1)
        store.send(
            .microphoneStopped(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone", sequence: 4, epoch: mic.epoch),
            nowEpochSec: nowSec + 1
        )
        _ = store.drainLocalASREffectsData()
        store.send(.localAsrFinished(operationId: opId), nowEpochSec: nowSec + 2)
        store.pollTimers(elapsedMs: 250, nowEpochSec: nowSec + 2)
        store.send(.selectRecord(recordId: mic.recordId), nowEpochSec: nowSec + 2)

        let detail = try #require(store.snapshot.detail)
        let firstSegment = try #require(detail.segments.first)
        store.send(.addHighlight(recordId: detail.id, segmentId: firstSegment.id), nowEpochSec: nowSec + 2)
        return (detail.id, firstSegment.id)
    }

    @MainActor
    private func waitForAXNode(
        host: NSView,
        identifier: String,
        expectedValue: String? = nil
    ) async throws -> AXSnapshotNode {
        let pid = getpid()
        let deadline = ContinuousClock.now + .seconds(4)
        var lastMatch: AXSnapshotNode?
        var lastError: AXError = .success
        var lastIDs: [String] = []
        while ContinuousClock.now < deadline {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            let (error, nodes) = SelfProcessAXReader.snapshotWindows(pid: pid)
            lastError = error
            lastIDs = nodes.map(\.identifier)
            if let hit = nodes.first(where: { $0.identifier == identifier }) {
                lastMatch = hit
                if expectedValue == nil || hit.value == expectedValue {
                    return hit
                }
            }
            try await Task.sleep(for: .milliseconds(30))
        }
        if let lastMatch, let expectedValue {
            throw AccessibilityContractError(
                "AX element \(identifier) had value \(lastMatch.value ?? "nil"), expected \(expectedValue)"
            )
        }
        throw AccessibilityContractError(
            "Missing AX element \(identifier) (axError=\(lastError.rawValue), found=\(lastIDs.prefix(15)))"
        )
    }
}

private struct AccessibilityContractError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}
#endif
