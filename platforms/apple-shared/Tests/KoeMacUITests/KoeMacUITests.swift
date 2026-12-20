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

    @Test("Separate notes keep their text and source identity through review and reopen")
    @MainActor
    func recordReviewAndPersistence() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        #expect(store.handle != 0)
        #expect(store.snapshot.records.isEmpty)
        store.send(.createNote(title: "Architecture", text: "The engine owns recording state."))
        let first = try #require(store.snapshot.detail)
        let segment = try #require(first.segments.first)
        store.send(.createTask(recordId: first.id, segmentId: segment.id))
        let task = try #require(store.snapshot.tasks.first)
        store.send(.reviewItem(itemId: task.id, decision: .accept))
        store.send(.completeTask(itemId: task.id, completed: true))
        store.send(.createNote(title: "Notebook", text: "The notebook is on the shelf."))
        let second = try #require(store.snapshot.detail)
        #expect(second.id != first.id)
        store.send(.selectRecord(recordId: first.id))
        #expect(store.snapshot.detail?.segments == first.segments)
        store.send(.ask(question: "recording state", scope: "record", recordId: first.id))
        let answer = try #require(store.snapshot.ask.messages.last)
        #expect(answer.mode == "retrieval")
        #expect(!answer.sources.isEmpty)
        #expect(answer.sources.allSatisfy { $0.recordId == first.id })
        let source = try #require(answer.sources.first)
        store.send(.openSource(recordId: source.recordId, segmentId: source.segmentId))
        #expect(store.snapshot.focusSegmentId == segment.id)
        store.shutdown()
        let restored = HostSessionStore(workspacePath: directory.path)
        defer { restored.shutdown() }
        #expect(restored.snapshot.records.count == 2)
        #expect(restored.snapshot.tasks.first(where: { $0.id == task.id })?.completed == true)
        restored.send(.selectRecord(recordId: second.id))
        #expect(restored.snapshot.detail?.segments == second.segments)
        #expect(restored.snapshot.error == nil)
        #expect(restored.nativeError == nil)
    }

    @Test("Connect guide, backward-compatible device snapshot, and product WebP assets")
    @MainActor
    func connectGuideAndProductAssets() throws {
        let legacyJSON = """
        {
          "version": 2,
          "generation": 10,
          "section": "today",
          "canGoBack": false,
          "selectedRecordId": null,
          "focusSegmentId": null,
          "records": [],
          "detail": null,
          "tasks": [],
          "memories": [],
          "ask": { "scope": "all", "recordId": null, "phase": "idle", "messages": [] },
          "device": { "state": "未连接", "connected": false, "busy": false, "files": [], "progress": 0.0 },
          "provider": { "configured": false, "model": "qwen-plus" },
          "playback": { "recordId": null, "positionMs": 0, "isPlaying": false },
          "error": null,
          "notice": null
        }
        """
        let decoded = try JSONDecoder().decode(HostSnapshot.self, from: Data(legacyJSON.utf8))
        #expect(decoded.device.phase == "disconnected")
        #expect(decoded.device.deviceName == "Soundcore Work")
        #expect(decoded.device.guide == nil)
        #expect(decoded.device.transferPhase == "idle")
        #expect(decoded.device.liveDurationMs == 0)
        #expect(decoded.device.liveBytes == 0)
        #expect(decoded.device.liveRecordId == nil)
        #expect(decoded.playback.requestId == 0)
        #expect(decoded.playback.lanes.isEmpty)
        #expect(decoded.playback.asset == nil)

        let liveJSON = """
        {
          "version": 2,
          "generation": 11,
          "section": "today",
          "canGoBack": false,
          "selectedRecordId": null,
          "focusSegmentId": null,
          "records": [
            {
              "id": "rec-live-1",
              "title": "实时录音",
              "createdAtEpochSec": 1700000000,
              "durationMs": 15000,
              "source": "录音豆",
              "status": "转写中",
              "segmentCount": 1,
              "preview": "正在讨论实时转写进度"
            }
          ],
          "detail": null,
          "tasks": [],
          "memories": [],
          "ask": { "scope": "all", "recordId": null, "phase": "idle", "messages": [] },
          "device": {
            "state": "正在录音",
            "connected": true,
            "busy": true,
            "recording": true,
            "transferPhase": "streaming_realtime",
            "liveDurationMs": 15000,
            "liveBytes": 4800,
            "liveRecordId": "rec-live-1",
            "files": [{ "id": 7, "title": "录音 7", "durationMs": 62000 }],
            "progress": 0.0
          },
          "provider": { "configured": true, "model": "qwen-plus" },
          "playback": { "recordId": null, "positionMs": 0, "isPlaying": false },
          "error": null,
          "notice": null
        }
        """
        let liveDecoded = try JSONDecoder().decode(HostSnapshot.self, from: Data(liveJSON.utf8))
        #expect(liveDecoded.device.transferPhase == "streaming_realtime")
        #expect(liveDecoded.device.liveDurationMs == 15000)
        #expect(liveDecoded.device.liveBytes == 4800)
        #expect(liveDecoded.device.liveRecordId == "rec-live-1")
        #expect(liveDecoded.device.files.first?.fileId == 7)
        let liveRecord = try #require(liveDecoded.records.first(where: { $0.id == liveDecoded.device.liveRecordId }))
        #expect(liveRecord.preview == "正在讨论实时转写进度")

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

    @Test("Capture studio snapshots and activity across navigation")
    @MainActor
    func captureStudioAndActivity() throws {
        let legacyMicJSON = """
        {
          "version": 2, "generation": 1, "section": "today", "canGoBack": false,
          "selectedRecordId": null, "focusSegmentId": null, "records": [],
          "detail": null, "tasks": [], "memories": [],
          "ask": { "scope": "all", "recordId": null, "phase": "idle", "messages": [] },
          "microphone": {
            "recordId": "m-1", "sessionId": "s-1", "lane": "microphone", "inputId": "",
            "phase": "recording", "nextSequence": 1, "durationMs": 5000,
            "error": null, "interruption": null, "epoch": 0, "clockNs": 1000,
            "lanes": { "microphone": { "nextSequence": 1, "sampleRate": 16000, "started": true, "stopped": false, "error": null, "interruption": null } }
          },
          "device": { "state": "未连接", "connected": false, "busy": false, "files": [], "progress": 0.0 },
          "provider": { "configured": false, "model": "qwen-plus" },
          "playback": { "recordId": null, "positionMs": 0, "isPlaying": false },
          "error": null, "notice": null
        }
        """
        let legacyDecoded = try JSONDecoder().decode(HostSnapshot.self, from: Data(legacyMicJSON.utf8))
        #expect(legacyDecoded.capture == .empty)
        #expect(legacyDecoded.microphone?.level == 0.0)
        #expect(legacyDecoded.microphone?.inputLabel == "Mac 麦克风")
        #expect(legacyDecoded.microphone?.inputBadge == "系统默认")
        #expect(legacyDecoded.microphone?.phase == "recording")

        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        #expect(store.snapshot.workspaces?.picker.cards.count == 3)
        #expect(store.snapshot.workspaces?.picker.cards.allSatisfy { $0.canToggleSession } == true)

        store.reportNativeError("麦克风权限未开启")
        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "macbook-mic", name: "MacBook Pro 麦克风", transport: "built_in", isDefault: true),
            HostAudioInputDescriptor(id: "airpods-pro", name: "AirPods Pro", transport: "bluetooth", isDefault: false)
        ]))
        #expect(store.nativeError == "麦克风权限未开启")
        store.clearError()
        #expect(store.nativeError == nil)
        #expect(store.snapshot.capture.selectedSource == "input:airpods-pro")
        #expect(store.snapshot.capture.selectedBadge == "Mac 蓝牙")
        #expect(store.snapshot.workspaces?.picker.sourceLabel == "AirPods Pro")

        store.send(.selectCaptureSource(source: "bean"))
        #expect(store.snapshot.capture.selectedSource == "bean")
        #expect(store.snapshot.capture.canStart == false)
        #expect(store.snapshot.workspaces?.picker.cards.allSatisfy { !$0.canToggleSession } == true)

        store.send(.navigate(section: "capture"))
        #expect(store.snapshot.section == "capture")
        store.send(.selectCaptureSource(source: "input:airpods-pro"))
        store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
        let mic = try #require(store.snapshot.microphone)
        store.send(.microphonePrepared(recordId: mic.recordId, sessionId: mic.sessionId, epoch: 0, clockNs: 1_000_000_000))
        #expect(mic.inputLabel == "AirPods Pro")
        #expect(mic.inputBadge == "Mac 蓝牙")
        #expect(mic.phase == "starting")
        #expect(store.snapshot.activeCapture?.phase == "starting")
        store.send(.navigate(section: "notes"))
        #expect(store.snapshot.section == "notes")
        #expect(store.snapshot.microphone?.sessionId == mic.sessionId)
        store.send(.microphoneStarted(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone", sampleRate: 16000))
        let ingest = store.ingestMicrophonePCM(
            recordId: mic.recordId,
            sessionId: mic.sessionId,
            lane: "microphone",
            sequence: 0,
            epoch: 0,
            capturedStartNs: 1_000_000_000,
            samples: [Int16](repeating: 4096, count: 320)
        )
        #expect(ingest.status == .accepted)
        store.refreshSnapshot()
        #expect((store.snapshot.microphone?.level ?? 0) > 0.4)
        #expect(store.snapshot.activeCapture?.actions.contains(.pause) == true)
        store.send(.captureAction(action: .cancel))
        #expect(store.snapshot.microphone?.level == 0.0)
        #expect(store.snapshot.microphone?.phase == "cancelling")
        #expect(store.snapshot.activeCapture?.phase == "cancelling")
        store.send(.microphoneStopped(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone", sequence: 1, epoch: 0))
        #expect(store.snapshot.microphone == nil)
    }

    @Test("System audio toggle is local-only by default, locked while recording and adds a meeting lane")
    @MainActor
    func systemAudioToggle() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown(); try? FileManager.default.removeItem(at: directory) }
        #expect(!store.snapshot.capture.includeSystemAudio && store.snapshot.capture.canIncludeSystemAudio)
        store.send(.setCaptureSystemAudio(enabled: true))
        store.startCapture(.meeting, stayOnPage: true)
        let mic = try #require(store.snapshot.microphone)
        #expect(mic.lanes.keys.sorted() == ["microphone", "system"])
        store.send(.setCaptureSystemAudio(enabled: false))
        #expect(store.snapshot.error != nil && store.snapshot.capture.includeSystemAudio)
        store.performCaptureAction(.cancel)
        ["microphone", "system"].forEach { store.send(.microphoneStopped(recordId: mic.recordId, sessionId: mic.sessionId, lane: $0, sequence: 0)) }
        store.send(.selectCaptureSource(source: "bean"))
        #expect(store.snapshot.microphone == nil && !store.snapshot.capture.canIncludeSystemAudio)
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
