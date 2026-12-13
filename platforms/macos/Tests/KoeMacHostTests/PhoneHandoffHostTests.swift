import AppKit
@testable import KoeAppleCore
import KoeMacUI
import Testing
@testable import Koe

extension SerializedMacHostSuites {
@Suite("Phone handoff status menu and BLE release guard", .serialized)
struct PhoneHandoffHostTests {
    private func rxFrame(group: UInt8, command: UInt8, payload: [UInt8]) -> Data {
        var bytes: [UInt8] = [0x09, 0xFF, 0x00, 0x00, 0x01, group, command]
        let total = UInt16(bytes.count + 2 + payload.count + 1)
        bytes += [UInt8(total & 0xFF), UInt8(total >> 8)]
        bytes += payload
        bytes.append(UInt8(bytes.reduce(0) { $0 + Int($1) } & 0xFF))
        return Data(bytes)
    }

    @Test("Status menu reflects Mac vs phone BLE ownership toggle, guide reclaim, and recording guard")
    @MainActor
    func statusMenuReflectsPhoneHandoffToggle() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let delegate = KoeAppDelegate()
        delegate.store = store
        defer { delegate.store = nil }

        let macMenu = delegate.buildStatusMenu()
        #expect(macMenu.item(withTitle: "手动导入…")?.keyEquivalent == "o")
        let routes = macMenu.items.filter { $0.representedObject is String }
        #expect(routes.map(\.title) == ["今天", "记录", "行动与记忆", "问 AI", "设置"])
        for (route, title) in [("capture", "设置"), ("memory", "行动与记忆"), ("notes", "记录")] {
            store.send(.navigate(section: route))
            delegate.menuNeedsUpdate(macMenu)
            #expect(macMenu.item(withTitle: title)?.state == .on)
        }
        #expect(macMenu.items.first?.title == "本机音源")
        #expect(macMenu.item(withTitle: "开始会议（自动带系统音频）") != nil)
        #expect(macMenu.item(withTitle: "记一条闪记") != nil)
        #expect(macMenu.item(withTitle: "开启全天听记") != nil)
        let initialBeanSubmenu = try #require(macMenu.item(withTitle: "录音豆")?.submenu)
        #expect(initialBeanSubmenu.item(withTitle: "查找录音豆")?.isEnabled == true)
        store.djiUsbConnected(productID: 16405)
        delegate.menuNeedsUpdate(macMenu)
        #expect(macMenu.items.first?.title.contains("DJI") == true)

        store.send(.deviceRelease)
        delegate.menuNeedsUpdate(macMenu)
        #expect(macMenu.items.first?.title.contains("DJI") == true)
        let reconnect = try #require(macMenu.item(withTitle: "录音豆")?.submenu?.item(withTitle: "连回 Mac 录音豆"))
        #expect(reconnect.isEnabled)
        delegate.prepareManualScan()
        #expect(store.device.autoConnect)
        #expect(store.device.guide?.mode == "connect_guide")

        store.send(.deviceEvent(event: "scanning", connectionId: "c-handoff"))
        store.ingestBleChunk(rxFrame(group: 0x18, command: 0x81, payload: [0x93, 0x03, 0, 0]), nowEpochSec: 1_800_000_000)
        delegate.menuNeedsUpdate(macMenu)
        #expect(store.today.picker?.canReleaseToPhone == false)
        let release = try #require(macMenu.item(withTitle: "录音豆")?.submenu?.item(withTitle: "切回手机（释放控制权）"))
        #expect(!release.isEnabled)

        delegate.bluetoothBridge.isScanRequested = true
        store.send(.deviceRelease)
        #expect(store.device.autoConnect == true)
        #expect(delegate.bluetoothBridge.isScanRequested == true)
        #expect(store.navigation.effectiveError != nil)
    }

    @Test("Offscreen status menu starts system audio, marks the active meeting, and ends it")
    @MainActor
    func offscreenMeetingMenuActions() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = HostSessionStore(workspacePath: root.path)
        let capture = NativeCapture(source: FakeMicrophone(), systemSource: FakeSystemAudio())
        let delegate = KoeAppDelegate(
            playback: NativePlayback(),
            capture: capture,
            defaultInputsProvider: { [MicrophoneInput(id: "built-in", name: "Mac", transport: "built_in", isDefault: true)] }
        )
        delegate.store = store
        defer { delegate.store = nil; store.shutdown() }
        store.setUISlicesActive(false)
        let menu = delegate.buildStatusMenu()
        func click(_ title: String) throws {
            delegate.menuNeedsUpdate(menu)
            let item = try #require(menu.item(withTitle: title))
            let action = try #require(item.action)
            #expect(NSApplication.shared.sendAction(action, to: item.target, from: item))
        }
        try click("开始会议（自动带系统音频）")
        let ticket = try #require(store.snapshot.microphone)
        store.send(.microphonePrepared(recordId: ticket.recordId, sessionId: ticket.sessionId, epoch: 0, clockNs: 1_000_000_000))
        for lane in ["microphone", "system"] {
            store.send(.microphoneStarted(recordId: ticket.recordId, sessionId: ticket.sessionId, lane: lane, sampleRate: 16_000))
        }
        let receipt = store.ingestMicrophonePCM(
            recordId: ticket.recordId, sessionId: ticket.sessionId, lane: "microphone",
            sequence: 0, epoch: 0, capturedStartNs: 1_000_000_000,
            samples: Array(repeating: 180, count: 320)
        )
        #expect(receipt.status == .accepted)
        try click("标记重点")
        #expect(store.snapshot.notice == "已标记重点")
        try click("结束当前录音")
        #expect(store.snapshot.microphone?.phase == "stopping" || store.snapshot.microphone == nil)
    }

    @Test("Rejected deviceRelease when autoConnect is false and bean recording is active preserves error and keeps BLE bridge active")
    @MainActor
    func rejectedReleaseWithAutoConnectFalsePreservesErrorAndBleBridge() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let delegate = KoeAppDelegate()
        delegate.store = store
        defer { delegate.store = nil }
        delegate.bluetoothBridge.activateHost(allowsCoreBluetooth: false)

        store.send(.setBleAutoConnect(enabled: false))
        #expect(store.device.autoConnect == false)

        delegate.bluetoothBridge.startScanningIfPoweredOn(initiatedByUser: true)
        store.ingestBleChunk(rxFrame(group: 0x18, command: 0x81, payload: [0x93, 0x03, 0, 0]), nowEpochSec: 1_800_000_000)
        #expect(store.device.recording == true)
        #expect(delegate.bluetoothBridge.isScanRequested == true)

        store.send(.deviceRelease)
        #expect(store.navigation.effectiveError != nil)
        #expect(store.device.autoConnect == false)
        #expect(store.device.recording == true)
        #expect(delegate.bluetoothBridge.isScanRequested == true)
    }

    @Test("BLE scan request enables autoConnect and starts scanning without opening connect guide")
    @MainActor
    func bleScanRequestDoesNotOpenConnectGuide() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let delegate = KoeAppDelegate()
        delegate.store = store
        defer { delegate.store = nil }
        delegate.bluetoothBridge.activateHost(allowsCoreBluetooth: false)

        store.send(.deviceRelease)
        #expect(store.device.autoConnect == false)
        #expect(store.device.guide == nil)

        delegate.handleBleScanRequest()
        #expect(store.device.autoConnect == true)
        #expect(store.device.guide == nil)
        #expect(delegate.bluetoothBridge.isScanRequested == true)
    }

    @Test("BLE scan request while offscreen reconciles deferred device slice before checking autoConnect")
    @MainActor
    func handleBleScanRequestWhileOffscreen() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let delegate = KoeAppDelegate()
        delegate.store = store
        defer { delegate.store = nil }
        delegate.bluetoothBridge.activateHost(allowsCoreBluetooth: false)

        store.setUISlicesActive(false)
        store.send(.deviceRelease)
        #expect(store.snapshot.device.autoConnect == false)

        delegate.handleBleScanRequest()
        #expect(store.snapshot.device.autoConnect == true)
        #expect(delegate.bluetoothBridge.isScanRequested == true)
        store.setUISlicesActive(true)
        #expect(store.device.autoConnect == true)
    }

    @Test("Hardware Bean button recording start updates Dayring menu bar icon to recording without stealing window focus")
    @MainActor
    func hardwareBeanRecordingStartDoesNotStealWindowFocus() throws {
        _ = NSApplication.shared
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        defer { NSStatusBar.system.removeStatusItem(statusItem) }
        let delegate = KoeAppDelegate()
        delegate.statusItem = statusItem
        delegate.store = store
        defer { delegate.store = nil }

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 640, height: 480),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        KoeWindowPresenter.rememberWindow(window)
        window.close()
        store.setUISlicesActive(false)
        #expect(!window.isVisible)
        #expect(!store.isUISlicesActive)
        #expect(delegate.renderedStatusIconState == .idle)

        store.send(.deviceEvent(event: "scanning", connectionId: "c-silent-focus"))
        store.ingestBleChunk(rxFrame(group: 0x18, command: 0x81, payload: [0x93, 0x03, 0, 0]), nowEpochSec: 1_800_000_000)
        #expect(store.snapshot.device.recording == true)
        #expect(delegate.renderedStatusIconState == .recording)
        #expect(!window.isVisible)
        #expect(!store.isUISlicesActive)

        var liveDevice = store.snapshot.device
        liveDevice.liveRecordId = "rec-bean-hardware-live"
        var liveSnap = store.snapshot
        var dict = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(liveSnap)) as? [String: Any])
        var devDict = try #require(dict["device"] as? [String: Any])
        devDict["liveRecordId"] = "rec-bean-hardware-live"
        devDict["recording"] = true
        dict["device"] = devDict
        liveSnap = try JSONDecoder().decode(HostSnapshot.self, from: JSONSerialization.data(withJSONObject: dict))
        store.onSnapshotChanged?(liveSnap)
        #expect(!window.isVisible)
        #expect(!store.isUISlicesActive)
        #expect(delegate.renderedStatusIconState == .recording)
    }
}
}
