import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI
#if canImport(AppKit)
import AppKit
import ApplicationServices
import SwiftUI
#endif

#if canImport(AppKit)
@Suite("Extreme optimization UI & 920pt layout regressions", .serialized)
struct ExtremeOptUIRegressionTests {
    private static func axFrame(of element: AXUIElement) -> CGRect? {
        var posVal: AnyObject?
        var sizeVal: AnyObject?
        guard AXUIElementCopyAttributeValue(element, kAXPositionAttribute as CFString, &posVal) == .success,
              AXUIElementCopyAttributeValue(element, kAXSizeAttribute as CFString, &sizeVal) == .success,
              let posAX = posVal,
              let sizeAX = sizeVal else {
            return nil
        }
        var point = CGPoint.zero
        var size = CGSize.zero
        guard AXValueGetValue(posAX as! AXValue, .cgPoint, &point),
              AXValueGetValue(sizeAX as! AXValue, .cgSize, &size) else {
            return nil
        }
        return CGRect(origin: point, size: size)
    }

    private static func axTexts(in element: AXUIElement) -> [String] {
        var texts: [String] = []
        for attr in [kAXTitleAttribute, kAXValueAttribute, kAXDescriptionAttribute] {
            var val: AnyObject?
            if AXUIElementCopyAttributeValue(element, attr as CFString, &val) == .success,
               let text = val as? String,
               !text.isEmpty {
                texts.append(text)
            }
        }
        var childrenObj: AnyObject?
        if AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &childrenObj) == .success,
           let children = childrenObj as? [AXUIElement] {
            for child in children {
                texts.append(contentsOf: axTexts(in: child))
            }
        }
        return texts
    }

    private static func findAXElement(pid: pid_t, identifier: String) -> AXUIElement? {
        let appElement = AXUIElementCreateApplication(pid)
        var rawWindows: AnyObject?
        guard AXUIElementCopyAttributeValue(appElement, kAXWindowsAttribute as CFString, &rawWindows) == .success,
              let windows = rawWindows as? [AXUIElement] else {
            return nil
        }
        for window in windows {
            if let hit = findAXElement(in: window, identifier: identifier) {
                return hit
            }
        }
        return nil
    }

    private static func findAXElement(in element: AXUIElement, identifier: String) -> AXUIElement? {
        var idObj: AnyObject?
        _ = AXUIElementCopyAttributeValue(element, kAXIdentifierAttribute as CFString, &idObj)
        if (idObj as? String) == identifier {
            return element
        }
        var childrenObj: AnyObject?
        _ = AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &childrenObj)
        for child in (childrenObj as? [AXUIElement]) ?? [] {
            if let hit = findAXElement(in: child, identifier: identifier) {
                return hit
            }
        }
        return nil
    }

    @Test("KoeWorkspaceRootView renders Records filter pills without clipping at 920pt min width and displays Sidebar activeTaskCount")
    @MainActor
    func recordsFilterPillsAndSidebarBadgeAtMinimumWidth() async throws {
        MacAXTestSupport.ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-ui-920-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let fixtureRecords = [
            RecordSnapshot(
                id: "rec-meeting", title: "周会纪要", createdAtEpochSec: 1_800_000_100,
                durationMs: 120_000, source: "麦克风", status: "已完成", segmentCount: 1,
                preview: "会议发言", archived: false, canTrash: true,
                isTranscribing: false, runId: nil, ordinal: nil, mode: "meeting", project: "项目A"
            ),
            RecordSnapshot(
                id: "rec-quick", title: "闪记灵感", createdAtEpochSec: 1_800_000_080,
                durationMs: 15_000, source: "麦克风", status: "已完成", segmentCount: 1,
                preview: "闪记内容", archived: false, canTrash: true,
                isTranscribing: false, runId: nil, ordinal: nil, mode: "quick_note", project: nil
            ),
            RecordSnapshot(
                id: "rec-allday", title: "全天记录", createdAtEpochSec: 1_800_000_060,
                durationMs: 60_000, source: "录音豆", status: "已完成", segmentCount: 1,
                preview: "全天内容", archived: true, canTrash: false,
                isTranscribing: false, runId: "run-1", ordinal: 1, mode: "all_day", project: nil
            ),
        ]
        var fixture = HostSnapshot(
            version: 2,
            generation: 99,
            section: "records",
            canGoBack: false,
            selectedRecordId: nil,
            focusSegmentId: nil,
            records: fixtureRecords,
            trashRecords: [],
            undoTrash: nil,
            detail: nil,
            tasks: [
                TaskSnapshot(id: "t1", text: "确认发布", state: "accepted", completed: false, due: nil, sources: []),
                TaskSnapshot(id: "t2", text: "整理纪要", state: "accepted", completed: false, due: nil, sources: []),
                TaskSnapshot(id: "t3", text: "已完成项", state: "accepted", completed: true, due: nil, sources: []),
            ],
            memories: [],
            ask: HostSnapshot.empty.ask,
            device: .empty,
            provider: .empty,
            playback: HostSnapshot.empty.playback,
            error: nil,
            notice: nil
        )
        fixture.reviewCounts = ReviewCountsSnapshot(
            proposedTaskCount: 0,
            proposedMemoryCount: 0,
            proposedActionCount: 0,
            activeMemoryCount: 0
        )
        let encoded = try JSONEncoder().encode(fixture)
        let json = try #require(String(data: encoded, encoding: .utf8))
        #expect(store.loadDebugSnapshotFixtureJSON(json, resumeLiveOnCommand: false))
        #expect(store.sidebar.proposedTaskCount == 0)
        #expect(store.sidebar.activeTaskCount == 2)

        let minSize = NSSize(width: 920, height: 680)
        let host = NSHostingView(rootView: KoeWorkspaceRootView(store: store))
        host.sizingOptions = []
        let window = NSWindow(
            contentRect: NSRect(x: -16_000, y: -16_000, width: minSize.width, height: minSize.height),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.alphaValue = 0.01
        window.collectionBehavior = [.ignoresCycle, .transient]
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.frame = NSRect(origin: .zero, size: minSize)
        window.orderFront(nil)
        defer { MacAXTestSupport.tearDownWindow(window) }

        host.layoutSubtreeIfNeeded()
        host.displayIfNeeded()
        if MacAXTestSupport.isSelfAXApiDisabled() {
            return
        }

        let pid = getpid()
        _ = try await MacAXTestSupport.waitForAXNode(host: host, identifier: KoeAccessibilityID.Workspace.root)
        _ = try await MacAXTestSupport.waitForAXNode(host: host, identifier: KoeAccessibilityID.Sidebar.container)
        _ = try await MacAXTestSupport.waitForAXNode(host: host, identifier: KoeAccessibilityID.Sidebar.versionButton)
        _ = try await MacAXTestSupport.waitForAXNode(
            host: host,
            identifier: KoeAccessibilityID.Sidebar.navItem("tasks")
        )
        let tasksElement = try #require(
            Self.findAXElement(pid: pid, identifier: KoeAccessibilityID.Sidebar.navItem("tasks"))
        )
        let taskNavTexts = Self.axTexts(in: tasksElement)
        #expect(
            taskNavTexts.contains(where: { $0.contains("2") }),
            "Expected activeTaskCount badge '2' in tasks nav AX texts, got \(taskNavTexts)"
        )

        let pillCategories: [RecordFilterCategory] = [.all, .meeting, .quickNote, .allDay, .inbox, .archived]
        let windowFrame = window.frame
        for category in pillCategories {
            let id = KoeAccessibilityID.Records.filterPill(category.rawValue)
            _ = try await MacAXTestSupport.waitForAXNode(host: host, identifier: id)
            if let axElement = Self.findAXElement(pid: pid, identifier: id),
               let pillFrame = Self.axFrame(of: axElement) {
                #expect(pillFrame.width > 20, "Filter pill \(category.rawValue) collapsed to width \(pillFrame.width)")
                #expect(pillFrame.height >= 20, "Filter pill \(category.rawValue) collapsed to height \(pillFrame.height)")
                #expect(pillFrame.maxX <= windowFrame.maxX + 1, "Filter pill \(category.rawValue) clipped past 920pt window edge")
            }
        }
    }
}
#endif
