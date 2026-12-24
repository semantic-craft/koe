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
            let scan = try XCTUnwrap(sheet.disconnectedScanButton)
            XCTAssertEqual(scan.title, "扫描录音豆")
            scan.action()
            XCTAssertEqual(store.snapshot.device.phase, "scanning")
            XCTAssertNil(store.snapshot.device.guide)

            store.send(.deviceRelease)
            XCTAssertNil(sheet.disconnectedScanButton)
            XCTAssertTrue(sheet.connectionHint.contains("用本机连接"))
            store.send(.deviceOpenGuide)
            let guide = try XCTUnwrap(store.snapshot.device.guide)
            XCTAssertEqual(guide.mode, "connect_guide")
            let connect = try XCTUnwrap(sheet.guidePrimaryButton(guide))
            XCTAssertEqual(connect.title, guide.primaryLabel)
            connect.action()
            XCTAssertEqual(store.snapshot.device.phase, "scanning")
            XCTAssertEqual(store.snapshot.device.guide?.mode, "connect_guide")

            try connectBean(to: store)
            XCTAssertNil(sheet.disconnectedScanButton)
            let onboarding = try XCTUnwrap(store.snapshot.device.guide)
            XCTAssertEqual(onboarding.mode, "onboarding")
            try XCTUnwrap(sheet.guidePrimaryButton(onboarding)).action()
            XCTAssertEqual(store.snapshot.device.guide?.step, onboarding.step + 1)
            XCTAssertTrue(store.snapshot.device.connected)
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
            let guide = try XCTUnwrap(store.snapshot.device.guide)
            let recovery = """
            {"state":"正在重新连接","statusDetail":"连接后将继续取回离线录音。","connected":false,
             "busy":true,"transferPhase":"reconnecting","files":[{"id":3,"title":"会议","durationMs":60000,"queued":true}]}
            """
            store.device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(recovery.utf8))
            let recovering = IOSDeviceSheetView(store: store)
            XCTAssertNil(recovering.disconnectedScanButton)
            XCTAssertNil(recovering.guidePrimaryButton(guide))
            XCTAssertTrue(try recovering.inspect().find(button: "连接引导").isDisabled())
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
