import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI
#if canImport(AppKit)
import AppKit
import ApplicationServices
import SwiftUI
#endif

@Suite("Native product contract")
struct KoeMacUITests {
    @Test("An older snapshot cannot replace the current state")
    @MainActor
    func rejectsStaleSnapshot() {
        var gate = ViewRequestGeneration()
        let acceptedFirst = gate.acceptRustGeneration(4)
        let acceptedStale = gate.acceptRustGeneration(3)
        let acceptedNext = gate.acceptRustGeneration(5)
        #expect(acceptedFirst)
        #expect(!acceptedStale)
        #expect(acceptedNext)
    }

    @Test("Invalid payload exposes an error without replacing the last usable snapshot")
    @MainActor
    func invalidSnapshotIsVisible() {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown(); try? FileManager.default.removeItem(at: directory) }
        let before = store.snapshot
        store.applySnapshotJSON("{invalid}")
        #expect(store.nativeError != nil)
        #expect(store.snapshot == before)
    }

    @Test("Connect guide and product WebP assets")
    @MainActor
    func connectGuideAndProductAssets() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        store.send(.deviceOpenGuide)
        #expect(store.snapshot.device.guide?.mode == "connect_guide")
        #expect(store.snapshot.device.guide?.highlightTarget == "case_button")
        store.send(.deviceCloseGuide)
        #expect(store.snapshot.device.guide == nil)

        for asset in ["guide_connect_case", "guide_connect_device", "guide_record", "guide_mark", "guide_wear", "guide_sync"] {
            #expect(ProductAssetImage.resolveImageURL(named: asset) != nil)
        }
    }

    @Test("SummarySectionItem.keyed avoids collisions when an item already ends with a #N suffix")
    func summarySectionItemKeyedAvoidsCollisions() {
        let x1 = SummarySnapshot(title: "t", text: "x", sources: [])
        let x2 = SummarySnapshot(title: "t", text: "x", sources: [])
        let xHash2 = SummarySnapshot(title: "t", text: "x#2", sources: [])
        let items = SummarySectionItem.keyed([x1, x2, xHash2])
        #expect(items.count == 3)
        #expect(Set(items.map(\.id)).count == 3)
        #expect(items.map(\.section) == [x1, x2, xHash2])

        let reversed = SummarySectionItem.keyed([xHash2, x1, x2])
        #expect(reversed.count == 3)
        #expect(Set(reversed.map(\.id)).count == 3)
        #expect(reversed.map(\.section) == [xHash2, x1, x2])
    }
}

#if canImport(AppKit)
struct MacAXSnapshotNode: Sendable {
    let role: String
    let enabled: Bool?
    let identifier: String
    let value: String?
    let description: String?
}

@MainActor
enum MacAXTestSupport {
    private static var didFinishLaunching = false

    static func ensureAppLaunched() {
        let app = NSApplication.shared
        if !didFinishLaunching {
            app.setActivationPolicy(.accessory)
            app.finishLaunching()
            didFinishLaunching = true
        }
    }

    static func makeOffscreenWindow<V: View>(rootView: V) -> (NSWindow, NSHostingView<V>) {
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

    static func tearDownWindow(_ window: NSWindow) {
        window.orderOut(nil)
        window.contentView = nil
        window.close()
    }

    static func snapshotWindows(pid: pid_t) -> (error: AXError, nodes: [MacAXSnapshotNode]) {
        let appElement = AXUIElementCreateApplication(pid)
        var rawWindows: AnyObject?
        let err = AXUIElementCopyAttributeValue(appElement, kAXWindowsAttribute as CFString, &rawWindows)
        guard err == .success, let windows = rawWindows as? [AXUIElement] else {
            return (err, [])
        }
        var nodes: [MacAXSnapshotNode] = []
        for window in windows {
            collect(window, into: &nodes)
        }
        return (.success, nodes)
    }

    static func isSelfAXApiDisabled() -> Bool {
        snapshotWindows(pid: getpid()).error == .apiDisabled
    }

    static func pressElement(pid: pid_t, identifier: String) -> Bool {
        var pressed = false
        let mainRunLoop = CFRunLoopGetMain()
        // AppKit's AX press handler calls CFRunLoopStop(main); isolate it in a nested mode.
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

    static func waitForAXNode(
        host: NSView,
        identifier: String,
        expectedValue: String? = nil
    ) async throws -> MacAXSnapshotNode {
        let pid = getpid()
        let deadline = ContinuousClock.now + .seconds(4)
        var lastMatch: MacAXSnapshotNode?
        var lastError: AXError = .success
        var lastIDs: [String] = []
        while ContinuousClock.now < deadline {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            let (error, nodes) = snapshotWindows(pid: pid)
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
            throw MacAXContractError(
                "AX element \(identifier) had value \(lastMatch.value ?? "nil"), expected \(expectedValue)"
            )
        }
        throw MacAXContractError(
            "Missing AX element \(identifier) (axError=\(lastError.rawValue), found=\(lastIDs.prefix(15)))"
        )
    }

    private static func findElement(_ element: AXUIElement, identifier: String) -> AXUIElement? {
        var idObj: AnyObject?
        _ = AXUIElementCopyAttributeValue(element, kAXIdentifierAttribute as CFString, &idObj)
        if (idObj as? String) == identifier { return element }
        var childrenObj: AnyObject?
        _ = AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &childrenObj)
        for child in (childrenObj as? [AXUIElement]) ?? [] {
            if let hit = findElement(child, identifier: identifier) { return hit }
        }
        return nil
    }

    private static func collect(_ element: AXUIElement, into out: inout [MacAXSnapshotNode]) {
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
        if !identifier.isEmpty {
            var enabledObj: AnyObject?
            if role == kAXButtonRole {
                _ = AXUIElementCopyAttributeValue(element, kAXEnabledAttribute as CFString, &enabledObj)
            }
            out.append(MacAXSnapshotNode(
                role: role,
                enabled: enabledObj as? Bool,
                identifier: identifier,
                value: value,
                description: descObj as? String
            ))
        }
        for child in (childrenObj as? [AXUIElement]) ?? [] {
            collect(child, into: &out)
        }
    }
}

private struct MacAXContractError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

@Suite("KoeMacUI AX regression contracts", .serialized)
struct KoeMacUIAXRegressionTests {
    @Test("Both device guides open from Today before any hardware is connected")
    @MainActor
    func todayDeviceGuides() async throws {
        MacAXTestSupport.ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        for (button, action) in [
            (KoeAccessibilityID.Today.beanGuideButton, KoeAccessibilityID.Device.beanConnectButton),
            (KoeAccessibilityID.Today.djiGuideButton, KoeAccessibilityID.Dji.openCaptureButton),
        ] {
            let (window, host) = MacAXTestSupport.makeOffscreenWindow(rootView: TodayView(store: store))
            defer { MacAXTestSupport.tearDownWindow(window) }
            if MacAXTestSupport.isSelfAXApiDisabled() { return }
            _ = try await MacAXTestSupport.waitForAXNode(host: host, identifier: button)
            try #require(MacAXTestSupport.pressElement(pid: getpid(), identifier: button))
            _ = try await MacAXTestSupport.waitForAXNode(host: host, identifier: action)
            #expect(store.activeCapture == nil)
            #expect(store.device.guide == nil)
        }
    }

    @Test("A busy offline pull leaves other recordings available for priority retrieval")
    @MainActor
    func offlinePriorityRetrieval() async throws {
        MacAXTestSupport.ensureAppLaunched()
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
        let (window, host) = MacAXTestSupport.makeOffscreenWindow(rootView: CaptureView(store: store))
        defer { MacAXTestSupport.tearDownWindow(window) }
        if MacAXTestSupport.isSelfAXApiDisabled() {
            host.layoutSubtreeIfNeeded()
            return
        }
        let action = KoeAccessibilityID.Capture.offlineFileAction
        let pending = try await MacAXTestSupport.waitForAXNode(host: host, identifier: action(2))
        #expect(pending.enabled == true)
        let downloading = try await MacAXTestSupport.waitForAXNode(host: host, identifier: action(1))
        #expect(downloading.enabled == false)
        let queued = try await MacAXTestSupport.waitForAXNode(host: host, identifier: action(3))
        #expect(queued.value == "queued")
        #expect(queued.enabled == false)
        store.device.transferPhase = "reconnecting"
        let reconnecting = try await MacAXTestSupport.waitForAXNode(host: host, identifier: action(2))
        #expect(reconnecting.enabled == true)

        let recovery = """
        {"state":"正在重新连接","connected":false,"busy":true,"transferPhase":"reconnecting",
         "files":[{"id":4,"title":"会议","durationMs":60000,"queued":true}]}
        """
        store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(recovery.utf8))
        let waiting = try await MacAXTestSupport.waitForAXNode(host: host, identifier: action(4))
        #expect(waiting.value == "queued")
        let (_, nodes) = MacAXTestSupport.snapshotWindows(pid: getpid())
        #expect(!nodes.contains { $0.identifier == KoeAccessibilityID.Capture.connectBeanButton })
    }
}
#endif
