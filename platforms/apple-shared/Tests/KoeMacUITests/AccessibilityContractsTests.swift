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
    let identifier: String
    let value: String?
}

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

    private static func collect(_ element: AXUIElement, into out: inout [AXSnapshotNode]) {
        var roleObj: AnyObject?
        var idObj: AnyObject?
        var valueObj: AnyObject?
        var childrenObj: AnyObject?
        _ = AXUIElementCopyAttributeValue(element, kAXRoleAttribute as CFString, &roleObj)
        _ = AXUIElementCopyAttributeValue(element, kAXIdentifierAttribute as CFString, &idObj)
        _ = AXUIElementCopyAttributeValue(element, kAXValueAttribute as CFString, &valueObj)
        _ = AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &childrenObj)

        let role = (roleObj as? String) ?? ""
        let identifier = (idObj as? String) ?? ""
        let value = valueObj.flatMap { raw -> String? in
            if let text = raw as? String { return text }
            if let num = raw as? NSNumber { return num.stringValue }
            return nil
        }
        if !identifier.isEmpty {
            out.append(AXSnapshotNode(role: role, identifier: identifier, value: value))
        }
        if let children = childrenObj as? [AXUIElement] {
            for child in children {
                collect(child, into: &out)
            }
        }
    }
}

@Suite("KoeMacUI accessibility identifier registry and AX tree contracts")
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
    }

    @Test("Dynamic accessibility ID builders produce deterministic expected identifiers")
    func dynamicIDBuildersAreDeterministic() {
        for section in HostSection.allCases {
            #expect(KoeAccessibilityID.Sidebar.navItem(section.rawValue) == "koe.sidebar.nav.\(section.rawValue)")
            #expect(KoeAccessibilityID.Sidebar.navBadge(section.rawValue) == "koe.sidebar.nav-badge.\(section.rawValue)")
        }

        #expect(KoeAccessibilityID.Records.row("rec-42") == "koe.records.row.rec-42")
        #expect(KoeAccessibilityID.Records.filterPill("meeting") == "koe.records.filter.meeting")
        #expect(KoeAccessibilityID.RecordDetail.highlightChip("S12") == "record-detail-highlight-chip-S12")
        #expect(KoeAccessibilityID.RecordDetail.tab("transcript") == "koe.record-detail.tab.transcript")
        #expect(KoeAccessibilityID.Transcript.segmentCard("S1") == "koe.transcript.segment.S1")
        #expect(KoeAccessibilityID.QuickNote.filterProject("产品 规划") == "koe.quick-note.filter.project.产品-规划")
        #expect(KoeAccessibilityID.QuickNote.filterProject("   ") == "koe.quick-note.filter.project.unnamed")
        #expect(KoeAccessibilityID.Ask.scopeRecordButton("rec-9") == "koe.ask.scope.record.rec-9")
        #expect(KoeAccessibilityID.Review.taskCompleteButton("task-1") == "koe.review.task-complete.task-1")
        #expect(KoeAccessibilityID.Capture.offlineFileRow(7) == "koe.capture.offline-file.7")
        #expect(KoeAccessibilityID.Capture.offlineFileAction(7) == "koe.capture.offline-file-action.7")
        #expect(KoeAccessibilityID.Dji.transmitterCard(0) == "koe.dji.transmitter.1")
        #expect(KoeAccessibilityID.Dji.txRemoteRecordButton(1) == "koe.dji.settings.tx-remote-record.2")
        #expect(KoeAccessibilityID.Common.sourceLink(recordId: "r1", segmentId: "s2") == "koe.common.source-link.r1.s2")
    }

    @Test("Critical KoeAccessibilityID identifiers and semantic values mount in the macOS AX tree across sections")
    @MainActor
    func criticalIdentifiersMountInMacOSAccessibilityTree() async throws {
        let app = NSApplication.shared
        if !Self.didFinishLaunching {
            app.setActivationPolicy(.accessory)
            app.finishLaunching()
            Self.didFinishLaunching = true
        }

        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let size = NSSize(width: 1_120, height: 760)
        let host = NSHostingView(rootView: KoeWorkspaceRootView(store: store))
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
        defer {
            window.orderOut(nil)
            window.contentView = nil
            window.close()
        }

        let (probeErr, _) = await Task.detached(priority: .userInitiated) {
            SelfProcessAXReader.snapshotWindows(pid: getpid())
        }.value
        if probeErr == .apiDisabled {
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
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Workspace.root)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Workspace.backButton)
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
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Settings.tabPicker)
        let sysAudioToggle = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.Capture.systemAudioToggle)
        #expect(sysAudioToggle.value == "enabled" || sysAudioToggle.value == "disabled")

        store.send(.navigate(section: "live_minutes"))
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.LiveMinutes.page)
        _ = try await waitForAXNode(host: host, identifier: KoeAccessibilityID.LiveMinutes.startButton)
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
            let (error, nodes) = await Task.detached(priority: .userInitiated) {
                SelfProcessAXReader.snapshotWindows(pid: pid)
            }.value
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
