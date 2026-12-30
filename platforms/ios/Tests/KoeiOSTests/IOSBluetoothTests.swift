import CoreBluetooth
import CryptoKit
@testable import KoeAppleCore
import ViewInspector
import XCTest
@testable import KoeiOSApp

@MainActor
final class IOSBluetoothTests: XCTestCase {
    private let pause = Data([0x08, 0xEE, 0, 0, 0, 0x18, 0x82, 0x0B, 0, 2, 0x9D])

    private func withHost(_ body: (HostSessionStore, IOSHostCoordinator) async throws -> Void) async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        addTeardownBlock { try FileManager.default.removeItem(at: root) }
        let session = IOSLaunchSession(bridgeActions: HostBridgeActions(), arguments: ["Koe", "-koe-workspace", root.path],
                                       environment: [:], source: TestMicrophone(), allowsCoreBluetooth: false)
        defer { session.shutdown() }
        try await body(session.store, session.coordinator)
    }

    func testFirstLaunchLeavesRadioDormantUntilScan() async throws {
        let key = BluetoothBridge.savedPeripheralKey
        let previous = UserDefaults.standard.string(forKey: key)
        defer { UserDefaults.standard.set(previous, forKey: key) }
        UserDefaults.standard.removeObject(forKey: key)
        try await withHost { store, host in
            XCTAssertEqual(store.snapshot.device.phase, "disconnected")
            XCTAssertFalse(host.bluetoothBridge.isScanRequested)
            store.bridgeActions.requestBleScan()
            XCTAssertEqual(store.snapshot.device.phase, "scanning")
        }
        UserDefaults.standard.set(UUID().uuidString, forKey: key)
        try await withHost { store, _ in
            XCTAssertEqual(store.snapshot.device.phase, "scanning")
        }
    }

    func testScanFromReleasedDeviceRestoresAutoConnectWithoutOpeningGuide() async throws {
        try await withHost { store, _ in
            store.send(.deviceRelease)
            XCTAssertFalse(store.snapshot.device.autoConnect)
            store.bridgeActions.requestBleScan()
            XCTAssertTrue(store.snapshot.device.autoConnect)
            XCTAssertEqual(store.snapshot.device.phase, "scanning")
            XCTAssertNil(store.snapshot.device.guide)
        }
    }

    func testUnavailableRadioEndsScanAndReportsErrorOnEveryRetry() async throws {
        let unavailable: [(CBManagerState, String)] = [(.poweredOff, "关闭"), (.unauthorized, "允许"), (.unsupported, "不支持"), (.resetting, "重置")]
        for (state, message) in unavailable {
            try await withHost { store, host in
                host.bluetoothBridge.startScanningIfPoweredOn() // Passive discovery for a known device.
                host.bluetoothBridge.centralStateDidChange(state)
                XCTAssertEqual(store.snapshot.device.phase, "disconnected")
                XCTAssertNil(store.nativeError)

                store.bridgeActions.requestBleScan()
                XCTAssertEqual(store.snapshot.device.phase, "disconnected", "retry with known state \(state)")
                XCTAssertTrue(store.nativeError?.contains(message) == true)
                host.bluetoothBridge.centralStateDidChange(.poweredOn)
                store.bridgeActions.requestBleScan()
                XCTAssertEqual(store.snapshot.device.phase, "scanning")
            }
        }
    }

    func testDeviceSheetScanEntryAndGuideUseLiveDeviceState() async throws {
        try await withHost { store, _ in
            let sheet = IOSDeviceSheetView(store: store)
            store.send(.deviceDisconnect)
            XCTAssertEqual(store.device.beanStatusLabel(released: false), "连接录音豆")
            try sheet.inspect().find(button: "连接录音豆").tap()
            XCTAssertEqual(store.snapshot.device.phase, "scanning")
            XCTAssertEqual(store.device.beanStatusLabel(released: false), "正在查找录音豆")
            XCTAssertEqual(store.snapshot.device.guide?.mode, "connect_guide")

            store.send(.deviceRelease)
            XCTAssertThrowsError(try sheet.inspect().find(button: "连接录音豆"))
            try sheet.inspect().find(button: "用本机连接").tap()
            XCTAssertEqual(store.snapshot.device.phase, "scanning")
            XCTAssertEqual(store.snapshot.device.guide?.mode, "connect_guide")

            try connectBean(to: store)
            XCTAssertThrowsError(try sheet.inspect().find(button: "连接录音豆"))
            let onboarding = try XCTUnwrap(store.snapshot.device.guide)
            XCTAssertEqual(onboarding.mode, "onboarding")
            try sheet.inspect().find(button: onboarding.primaryLabel).tap()
            XCTAssertEqual(store.snapshot.device.guide?.step, onboarding.step + 1)
            XCTAssertTrue(store.snapshot.device.connected)
        }
    }

    func testConnectionGuideHasOneActionAndShowsWhereToRelease() async throws {
        try await withHost { store, _ in
            store.send(.deviceDisconnect)
            let sheet = try IOSDeviceSheetView(store: store).inspect()
            XCTAssertNoThrow(try sheet.find(text: "把录音豆放入充电仓，靠近手机。"))
            XCTAssertNoThrow(try sheet.find(text: "找不到录音豆？短按充电仓下方的按钮。若已连到 Mac，请在 Koe 的「录音豆」菜单选「切回手机」。若连到了其他手机，请在那台手机上点「让出控制权」。"))
            XCTAssertThrowsError(try sheet.find(button: "连接引导"))
            try sheet.find(button: "连接录音豆").tap()
            let scanning = try IOSDeviceSheetView(store: store).inspect()
            XCTAssertTrue(try scanning.find(button: "正在查找录音豆").isDisabled())
        }
    }

    func testSuspendedDownloadCanReconnectAndAuthFailureIsNotSuccess() async throws {
        try await withHost { store, _ in
            let suspended = #"{"phase":"disconnected","state":"未连接","connected":false,"busy":true,"transferPhase":"suspended"}"#
            store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(suspended.utf8))
            let sheet = try IOSDeviceSheetView(store: store).inspect()
            XCTAssertFalse(try sheet.find(button: "重新连接").isDisabled())
            let linked = #"{"phase":"connected","state":"已连接","connected":false,"busy":false,"statusDetail":"请确认配对"}"#
            store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(linked.utf8))
            XCTAssertEqual(store.device.beanStatusLabel(released: false), "录音豆连接未完成")
            let waiting = try IOSDeviceSheetView(store: store).inspect()
            XCTAssertNoThrow(try waiting.find(text: "连接未完成"))
            XCTAssertNoThrow(try waiting.find(text: "请确认配对"))
            XCTAssertThrowsError(try waiting.find(button: "连接录音豆"))
        }
    }

    func testBeanHistoryOpensOnlyLocalRecordsAndAutoDownloadWorksWhileDisconnected() async throws {
        try await withHost { store, _ in
            let input = #"""
            {"state":"未连接","connected":false,"busy":false,"autoDownload":false,
             "catalogHistory":{"current":false,"lastCheckedEpochSec":1800000000,"knownCount":2,
              "notListedCount":1,"neverSavedCount":1,"entries":[
              {"id":45,"durationMs":90000,"lastSeenEpochSec":1799999999,"listed":false,"saved":false,
               "status":"上次未列出 · 未曾保存到本机"},
              {"id":17,"durationMs":10000,"lastSeenEpochSec":1800000000,"listed":true,"saved":true,
               "recordId":"rec-A","status":"已保存到本机"}]}}
            """#
            let device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(input.utf8))
            store.device = device
            let sheet = try IOSDeviceSheetView(store: store).inspect()
            XCTAssertNoThrow(try sheet.find(viewWithAccessibilityIdentifier: "device-bean-catalog-history"))
            var commands: [HostCommand] = []
            var opened: [String] = []
            let controls = BeanRecordingControls(device: device, send: { commands.append($0) }, openRecord: { opened.append($0) })
            let toggle = try controls.inspect().find(viewWithAccessibilityIdentifier: "device-bean-auto-download").toggle()
            XCTAssertFalse(try toggle.isOn())
            try toggle.tap()
            XCTAssertEqual(commands, [.setBeanAutoDownload(enabled: true)])
            let history = try XCTUnwrap(device.catalogHistory)
            let list = try BeanCatalogHistorySheet(history: history) { opened.append($0) }.inspect()
            XCTAssertNoThrow(try list.find(text: "上次未列出 · 未曾保存到本机"))
            XCTAssertNoThrow(try list.find(text: "未列出不代表录音已删除。"))
            XCTAssertThrowsError(try list.find(viewWithAccessibilityIdentifier: "device-bean-history-record-45"))
            XCTAssertThrowsError(try list.find(button: "取回"))
            try list.find(viewWithAccessibilityIdentifier: "device-bean-history-record-17").button().tap()
            XCTAssertEqual(opened, ["rec-A"])
        }
    }

    func testFirstDownloadShowsBatteryAndSubPercentProgressWithoutChangingServices() async throws {
        try await withHost { store, _ in
            let json = """
            {"phase":"connected","state":"已连接","connected":true,"batteryPercent":85,"busy":true,
             "transferPhase":"pulling_offline","progress":0.004,"files":[{"id":1,"title":"朗读","durationMs":3548000,"downloading":true}]}
            """
            store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(json.utf8))
            let original = store.settings.provider
            var opened = false
            let sheet = try IOSDeviceSheetView(store: store, onOpenSettings: { opened = true }).inspect()
            XCTAssertEqual(store.device.beanStatusLabel(released: false), "录音豆已连接 · 电量 85%")
            XCTAssertEqual(store.device.beanStatusLabel(released: true), "录音豆 已让出")
            XCTAssertNoThrow(try sheet.find(text: "不足 1%"))
            XCTAssertNoThrow(try IOSRecordsView(store: store, onSelectRecord: { _ in }).inspect().find(text: "不足 1%"))
            try sheet.find(button: "去设置").tap()
            XCTAssertTrue(opened)
            XCTAssertEqual(store.settings.provider, original)
        }
    }

    func testOfflinePriorityRetrievalDuringBusyPull() async throws {
        try await withHost { store, _ in
            let json = """
            {"state":"已连接","connected":true,"busy":true,"transferPhase":"pulling_offline","progress":0.25,
             "files":[{"id":1,"title":"历史录音","durationMs":3600000,"downloading":true},
                      {"id":2,"title":"新录音","durationMs":30000},
                      {"id":3,"title":"会议","durationMs":60000,"queued":true}]}
            """
            store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(json.utf8))
            let sheet = try IOSDeviceSheetView(store: store).inspect()
            XCTAssertNoThrow(try sheet.find(text: "正在取回录音 · " + TimeLabel.duration(3600000)))
            XCTAssertNoThrow(try sheet.find(text: "25%"))
            let pending = try sheet.find(button: "取回")
            XCTAssertFalse(pending.isDisabled())
            XCTAssertTrue(try sheet.find(button: "取回中").isDisabled())
            XCTAssertTrue(try sheet.find(button: "等待取回").isDisabled())
            XCTAssertTrue(try sheet.find(button: "全部取回").isDisabled())

            store.device.transferPhase = "reconnecting"
            let reconnecting = try IOSDeviceSheetView(store: store).inspect()
            XCTAssertFalse(try reconnecting.find(button: "取回").isDisabled())
            XCTAssertNoThrow(try reconnecting.find(viewWithAccessibilityIdentifier: "transfer-progress"))
            store.device.transferPhase = "pulling_offline"

            var flushedAfterDownload = false
            store.bridgeActions.flushBleOutbound = { [weak store] in
                flushedAfterDownload = store?.recentTraceEntries.last?.name == "device_download"
            }
            try pending.tap()
            XCTAssertTrue(flushedAfterDownload)
        }
    }

    func testOfflineRecoveryHidesBothScanActions() async throws {
        try await withHost { store, _ in
            store.send(.deviceOpenGuide)
            let recovery = """
            {"state":"正在重新连接","statusDetail":"连接后将继续取回离线录音。","connected":false,
             "busy":true,"transferPhase":"reconnecting","files":[{"id":3,"title":"会议","durationMs":60000,"queued":true}]}
            """
            store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(recovery.utf8))
            let recovering = IOSDeviceSheetView(store: store)
            XCTAssertThrowsError(try recovering.inspect().find(button: "连接录音豆"))
            XCTAssertThrowsError(try recovering.inspect().find(button: "连接引导"))
            XCTAssertThrowsError(try recovering.inspect().find(viewWithAccessibilityIdentifier: "device-guide-next"))
            XCTAssertNoThrow(try recovering.inspect().find(viewWithAccessibilityIdentifier: "transfer-progress"))
        }
    }

    func testD3200AdvertisementsAndPrimaryServiceChannels() throws {
        let fullService = CBUUID(string: "020CF5DA-0000-1000-8000-00805F9B34FB")
        let shortService = CBUUID(string: "F5DA")
        let otherService = CBUUID(string: "180F")
        let write = CBUUID(string: "7777"), notify = CBUUID(string: "8888")
        for service in [fullService, shortService] {
            let match = BleAdvertisementCandidate.match(peripheralName: nil, advertisementData: [CBAdvertisementDataServiceUUIDsKey: [service]])
            XCTAssertTrue(try XCTUnwrap(match).matchedByServiceUUID)
            XCTAssertTrue(BluetoothBridge.isD3200WriteCharacteristic(write, serviceUUID: service))
            XCTAssertTrue(BluetoothBridge.isD3200NotifyCharacteristic(notify, serviceUUID: service))
            XCTAssertFalse(BluetoothBridge.isD3200NotifyCharacteristic(write, serviceUUID: service))
            XCTAssertFalse(BluetoothBridge.isD3200WriteCharacteristic(notify, serviceUUID: service))
        }
        XCTAssertFalse(BluetoothBridge.isD3200NotifyCharacteristic(notify, serviceUUID: otherService))
        XCTAssertFalse(BluetoothBridge.isD3200WriteCharacteristic(write, serviceUUID: otherService))
        XCTAssertNil(BleAdvertisementCandidate.match(peripheralName: "speaker", advertisementData: [CBAdvertisementDataServiceUUIDsKey: [otherService]]))
        let manufacturer = Data([0x32, 0, 1, 2, 3, 4, 5, 6, 0, 0]) + Data("soundc".utf8)
        let match = try XCTUnwrap(BleAdvertisementCandidate.match(peripheralName: nil, advertisementData: [CBAdvertisementDataManufacturerDataKey: manufacturer]))
        XCTAssertTrue(match.matchedByManufacturerData)
        XCTAssertEqual(match.macAddress, "01:02:03:04:05:06")
    }

    func testReleaseAndDisablingAutoConnectSendLastProjectedStopBeforeCancel() async throws {
        for command in [HostCommand.deviceRelease, .setBleAutoConnect(enabled: false)] {
            try await withHost { store, host in
                let link = try recordingLink(store, host)
                store.send(command)
                XCTAssertTrue(store.snapshot.device.recording)
                XCTAssertTrue(store.snapshot.device.autoConnect)
                XCTAssertNotNil(store.snapshot.error)
                XCTAssertEqual(link.events, [])

                // Rust can handle multiple device events before the host reads its next generation.
                let publish = store.onSnapshotChanged
                store.onSnapshotChanged = nil
                let stopAt = UInt64(Date().timeIntervalSince1970)
                store.ingestBleChunk(rx(0x18, 0x82, [2]), nowEpochSec: stopAt)
                store.pollTimers(elapsedMs: 2_100, nowEpochSec: stopAt + 3)
                store.onSnapshotChanged = publish
                XCTAssertFalse(store.snapshot.device.recording)
                store.send(command)
                XCTAssertFalse(store.snapshot.device.autoConnect)
                XCTAssertEqual(link.events, [.write(pause, .withResponse)])
                host.bluetoothBridge.writeDidComplete(error: nil)
                XCTAssertEqual(link.events, [.write(pause, .withResponse), .cancel])
                XCTAssertEqual(host.bluetoothBridge.lastTeardownStopFrames, [pause])
                XCTAssertEqual(store.snapshot.device.phase, "disconnected")
            }
        }
    }

    func testAcknowledgedDeviceStopClearsProjectionBeforeRelease() async throws {
        try await withHost { store, host in
            let link = try recordingLink(store, host)
            let stopAt = UInt64(Date().timeIntervalSince1970)
            store.ingestBleChunk(rx(0x18, 0x82, [2]), nowEpochSec: stopAt)
            store.pollTimers(elapsedMs: 2_100, nowEpochSec: stopAt + 3)
            store.send(.deviceRelease)
            XCTAssertFalse(store.snapshot.device.autoConnect)
            XCTAssertFalse(link.events.contains(.write(pause, .withResponse)))
            XCTAssertEqual(link.events.last, .cancel)
        }
    }

    func testShutdownWaitsForOutstandingWriteAndThenStopAcknowledgement() async throws {
        try await withHost { store, host in
            let link = try recordingLink(store, host)
            store.send(.deviceRefresh)
            store.bridgeActions.flushBleOutbound()
            let first = try XCTUnwrap(link.events.first)
            XCTAssertNotEqual(first, .write(pause, .withResponse))
            host.shutdown()
            XCTAssertEqual(link.events, [first], "An outstanding regular write still owns the next ACK")
            host.bluetoothBridge.writeDidComplete(error: nil)
            try await waitForLinkEvent { link.events.contains(.write(self.pause, .withResponse)) }
            XCTAssertEqual(link.events, [first, .write(pause, .withResponse)])
            host.bluetoothBridge.writeDidComplete(error: nil)
            XCTAssertEqual(link.events, [first, .write(pause, .withResponse), .cancel])
            XCTAssertEqual(host.bluetoothBridge.lastTeardownStopFrames, [pause])
        }
    }

    func testRuntimeDisconnectWaitsForWithoutResponseCapacity() async throws {
        try await withHost { store, host in
            let link = try recordingLink(store, host)
            link.supportsWriteResponse = false
            link.supportsWriteWithoutResponse = true
            link.canSendWriteWithoutResponse = false
            store.send(.deviceDisconnect)
            XCTAssertEqual(link.events, [])
            store.bridgeActions.requestBleScan()
            XCTAssertEqual(store.snapshot.device.phase, "disconnected")
            link.canSendWriteWithoutResponse = true
            host.bluetoothBridge.pumpOutboundQueue()
            XCTAssertEqual(link.events, [.write(pause, .withoutResponse)])
            link.canSendWriteWithoutResponse = false
            try await waitForLinkEvent { link.events.last == .cancel && store.snapshot.device.phase == "scanning" }
            XCTAssertEqual(link.events, [.write(pause, .withoutResponse), .cancel])
            XCTAssertEqual(store.snapshot.device.phase, "scanning")
            XCTAssertEqual(host.bluetoothBridge.lastTeardownStopFrames, [pause])
        }
    }

    func testFailedStopAcknowledgementReleasesLinkAndReportsWriteError() async throws {
        try await withHost { store, host in
            let link = try recordingLink(store, host)
            store.send(.deviceDisconnect)
            XCTAssertEqual(link.events, [.write(pause, .withResponse)])
            host.bluetoothBridge.writeDidComplete(error: NSError(domain: "GATT", code: 1))
            XCTAssertEqual(link.events, [.write(pause, .withResponse), .cancel])
            XCTAssertTrue(store.nativeError?.contains("发送失败") == true)
            XCTAssertEqual(store.snapshot.device.phase, "disconnected")
        }
    }

    func testWakeupSchedulerArmsStreamingPollForOfflinePullAndStopsWhenSuspended() async throws {
        try await withHost { store, host in
            host.setScenePhase(.active)
            try connectBean(to: store)
            XCTAssertNotEqual(host.wakeupScheduler.armedDelayMs, 250)

            var catalog: [UInt8] = [1, 0]
            let durationMs: UInt32 = 10_000
            let endId = UInt32(Date().timeIntervalSince1970) - 1
            let fileId = endId - durationMs / 1_000
            withUnsafeBytes(of: fileId.littleEndian) { catalog.append(contentsOf: $0) }
            withUnsafeBytes(of: endId.littleEndian) { catalog.append(contentsOf: $0) }
            withUnsafeBytes(of: durationMs.littleEndian) { catalog.append(contentsOf: $0) }
            store.ingestBleChunk(rx(0x1B, 0x0E, catalog))

            XCTAssertEqual(store.snapshot.device.transferPhase, "pulling_offline")
            XCTAssertEqual(host.wakeupScheduler.armedDelayMs, 250)

            store.send(.deviceEvent(event: "disconnected", connectionId: "bean"))
            XCTAssertEqual(store.snapshot.device.transferPhase, "suspended")
            XCTAssertTrue(store.snapshot.device.busy)
            XCTAssertFalse(store.snapshot.device.isActivelyStreaming)
            XCTAssertNotEqual(host.wakeupScheduler.armedDelayMs, 250)
        }
    }

    private func waitForLinkEvent(_ observed: () -> Bool, file: StaticString = #filePath, line: UInt = #line) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while !observed(), ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        if !observed() { await Task.yield() }
        XCTAssertTrue(observed(), file: file, line: line)
    }

    private func recordingLink(_ store: HostSessionStore, _ host: IOSHostCoordinator) throws -> RecordingLink {
        try connectBean(to: store)
        host.bluetoothBridge.reportedReady = true
        store.ingestBleChunk(rx(0x18, 0x81, [0x93, 3, 0, 0]))
        XCTAssertTrue(store.snapshot.device.recording)
        XCTAssertEqual(store.snapshot.device.teardownStopFramesHex, ["08EE00000018820B00029D"])
        _ = store.drainOutboundBleFrames()
        let link = RecordingLink()
        host.bluetoothBridge.writeLink = link
        return link
    }

    private func connectBean(to store: HostSessionStore) throws {
        store.send(.deviceEvent(event: "connecting", connectionId: "bean", deviceName: "soundcore Work"))
        store.send(.deviceEvent(event: "ready", connectionId: "bean"))
        let exchange = try XCTUnwrap(store.drainOutboundBleFrames().first { $0.count >= 75 && $0[5] == 0x2E && $0[6] == 1 })
        let hostKey = try P256.KeyAgreement.PublicKey(x963Representation: exchange[9..<74])
        let bean = P256.KeyAgreement.PrivateKey()
        let secret = try bean.sharedSecretFromKeyAgreement(with: hostKey)
        let reply = bean.publicKey.x963Representation + secret.withUnsafeBytes { Data($0) }
        var telemetry = [UInt8](repeating: 0, count: 40)
        telemetry[1] = 8
        store.ingestBleChunk(rx(0x01, 0x01, telemetry))
        store.ingestBleChunk(rx(0x2E, 0x01, Array(reply)))
        XCTAssertTrue(store.snapshot.device.connected)
        _ = store.drainOutboundBleFrames()
    }

    private func rx(_ group: UInt8, _ command: UInt8, _ payload: [UInt8]) -> Data {
        var bytes: [UInt8] = [9, 0xFF, 0, 0, 1, group, command, UInt8(payload.count + 10), 0]
        bytes.append(contentsOf: payload)
        bytes.append(bytes.reduce(0, &+))
        return Data(bytes)
    }
}

@MainActor
private final class RecordingLink: BleWriteLink {
    enum Event: Equatable {
        case write(Data, CBCharacteristicWriteType)
        case cancel
    }
    var supportsWriteResponse = true
    var supportsWriteWithoutResponse = false
    var canSendWriteWithoutResponse = true
    var events: [Event] = []

    func maximumWriteValueLength(for type: CBCharacteristicWriteType) -> Int { 128 }
    func write(_ data: Data, type: CBCharacteristicWriteType) { events.append(.write(data, type)) }
    func cancel() { events.append(.cancel) }
}
