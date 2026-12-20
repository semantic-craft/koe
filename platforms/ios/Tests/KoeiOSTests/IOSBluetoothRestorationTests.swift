import CoreBluetooth
import CryptoKit
@testable import KoeAppleCore
import os
import UIKit
import XCTest
@testable import KoeiOSApp

private final class TestBluetoothDefaultsStore: BluetoothDefaultsStore {
    private let values = OSAllocatedUnfairLock<[String: String]>(initialState: [:])

    init(initial: [String: String] = [:]) {
        values.withLock { $0 = initial }
    }

    func string(forKey defaultName: String) -> String? { values.withLock { $0[defaultName] } }
    func set(_ value: String, forKey defaultName: String) { values.withLock { $0[defaultName] = value } }
    func removeObject(forKey defaultName: String) { values.withLock { _ = $0.removeValue(forKey: defaultName) } }
}

@MainActor
final class IOSBluetoothRestorationTests: XCTestCase {
    private func withBridge(_ body: (BluetoothBridge, TestCentral, HostSessionStore) throws -> Void) throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = HostSessionStore(workspacePath: root.path, credentials: NativeCredentialsiOS(forceIsolated: true))
        let bridge = BluetoothBridge(store: store, defaultsStore: TestBluetoothDefaultsStore())
        let central = TestCentral()
        bridge.makeIOSCentral = { _, options in central.options.append(options); return central }
        store.onSnapshotChanged = { bridge.syncWithRuntimeDevice($0.device) }
        bridge.activateHost()
        defer { store.onSnapshotChanged = nil; bridge.shutdown(); store.shutdown() }
        try body(bridge, central, store)
    }

    func testOnlyMatchingLaunchIdentifierCreatesOneRestorableCentral() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let delegate = IOSAppDelegate()
        let injectedBridge = BluetoothBridge(defaultsStore: TestBluetoothDefaultsStore())
        let session = IOSLaunchSession(bridgeActions: HostBridgeActions(), arguments: ["Koe", "-koe-workspace", root.path],
                                       environment: [:], source: TestMicrophone(), allowsCoreBluetooth: false,
                                       bluetoothBridge: injectedBridge)
        defer { session.shutdown() }
        delegate.session = session
        let bridge = session.coordinator.bluetoothBridge
        let central = TestCentral()
        bridge.makeIOSCentral = { _, options in central.options.append(options); return central }
        func launch(_ identifiers: [String]?) {
            let options = identifiers.map { [UIApplication.LaunchOptionsKey.bluetoothCentrals: $0] }
            XCTAssertTrue(delegate.application(.shared, didFinishLaunchingWithOptions: options))
        }
        let ids = ["other", "com.semanticcraft.koe.ios.central"]
        launch(ids)
        XCTAssertNil(bridge.central, "Radio disabled for this host")
        bridge.activateHost()
        launch(nil)
        launch(["unrelated"])
        XCTAssertNil(bridge.central)
        launch(ids)
        launch(ids)
        XCTAssertTrue(bridge.central === central)
        XCTAssertEqual(central.options.compactMap { $0[CBCentralManagerOptionRestoreIdentifierKey] as? String },
                       ["com.semanticcraft.koe.ios.central"])
    }

    func testLaunchRestorationWithSavedPeripheralRestoresOnceWithoutSpuriousScan() throws {
        let key = BluetoothBridge.savedPeripheralKey
        let defaultsStore = TestBluetoothDefaultsStore(initial: [key: UUID().uuidString])

        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }

        let central = TestCentral()
        let bridge = BluetoothBridge(defaultsStore: defaultsStore)
        bridge.makeIOSCentral = { _, options in
            central.options.append(options)
            return central
        }

        let delegate = IOSAppDelegate()
        delegate.makeSession = { restoreIdentifiers in
            IOSLaunchSession(
                bridgeActions: HostBridgeActions(),
                arguments: ["Koe", "-koe-workspace", root.path],
                environment: [:],
                source: TestMicrophone(),
                allowsCoreBluetooth: true,
                bluetoothBridge: bridge,
                restoreIdentifiers: restoreIdentifiers
            )
        }
        defer { delegate.session.shutdown() }

        XCTAssertTrue(delegate.application(.shared, didFinishLaunchingWithOptions: [
            .bluetoothCentrals: [BluetoothBridge.iosRestoreIdentifier]
        ]))
        XCTAssertTrue(bridge.central === central)
        XCTAssertEqual(central.options.count, 1)
        XCTAssertEqual(
            central.options.compactMap { $0[CBCentralManagerOptionRestoreIdentifierKey] as? String },
            [BluetoothBridge.iosRestoreIdentifier]
        )
        XCTAssertEqual(bridge.scanStartCount, 0)
        XCTAssertFalse(bridge.isScanRequested)
        XCTAssertTrue(central.scans.isEmpty)
        XCTAssertEqual(delegate.session.store.snapshot.device.phase, "disconnected")

        let peer = TestPeer(notifying: true)
        bridge.stageRestoration(peripherals: [peer], scanServices: [])
        bridge.centralStateDidChange(.poweredOn)
        XCTAssertTrue(bridge.peripheral === peer)
        XCTAssertTrue(bridge.reportedReady)
        XCTAssertEqual(bridge.scanStartCount, 0)
        XCTAssertTrue(central.scans.isEmpty)
    }

    func testRestorationWithDisconnectedPeerFallsBackToKnownReconnect() throws {
        let key = BluetoothBridge.savedPeripheralKey
        let savedPeer = TestPeer(notifying: false)
        savedPeer.state = .disconnected
        let defaultsStore = TestBluetoothDefaultsStore(initial: [key: savedPeer.identifier.uuidString])

        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }

        let central = TestCentral()
        central.known = [savedPeer]
        let bridge = BluetoothBridge(defaultsStore: defaultsStore)
        bridge.makeIOSCentral = { _, options in
            central.options.append(options)
            return central
        }

        let delegate = IOSAppDelegate()
        delegate.makeSession = { restoreIdentifiers in
            IOSLaunchSession(
                bridgeActions: HostBridgeActions(),
                arguments: ["Koe", "-koe-workspace", root.path],
                environment: [:],
                source: TestMicrophone(),
                allowsCoreBluetooth: true,
                bluetoothBridge: bridge,
                restoreIdentifiers: restoreIdentifiers
            )
        }
        defer { delegate.session.shutdown() }

        XCTAssertTrue(delegate.application(.shared, didFinishLaunchingWithOptions: [
            .bluetoothCentrals: [BluetoothBridge.iosRestoreIdentifier]
        ]))
        XCTAssertEqual(bridge.scanStartCount, 0)
        XCTAssertTrue(central.scans.isEmpty)

        bridge.stageRestoration(peripherals: [savedPeer], scanServices: [])
        bridge.centralStateDidChange(.poweredOn)
        XCTAssertEqual(bridge.scanStartCount, 1)
        XCTAssertTrue(bridge.isScanRequested)
        XCTAssertEqual(central.connections, [savedPeer.identifier])
        XCTAssertEqual(central.scans.count, 1)
        XCTAssertEqual(delegate.session.store.snapshot.device.phase, "scanning")
    }

    func testPoweredOnAdoptsCachedChannelsAndWritesRustHandshake() throws {
        try withBridge { bridge, central, _ in
            let peer = TestPeer(notifying: true)
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            bridge.stageRestoration(peripherals: [peer], scanServices: [BluetoothBridge.d3200ServiceUUID])
            XCTAssertTrue(peer.delegate === bridge)
            XCTAssertFalse(bridge.reportedReady)
            XCTAssertTrue(peer.writes.isEmpty)
            XCTAssertNil(bridge.peripheral)
            bridge.centralStateDidChange(.poweredOn)
            XCTAssertTrue(bridge.peripheral === peer)
            XCTAssertTrue(bridge.reportedReady)
            XCTAssertTrue(peer.writes.contains { $0.count > 6 && $0[5] == 0x2E && $0[6] == 1 })
            XCTAssertFalse(peer.discovered || peer.subscribed)
            XCTAssertTrue(central.scans.isEmpty && central.connections.isEmpty)
        }
    }

    func testIncompleteChannelsDiscoverAndUnsubscribedChannelsSubscribe() throws {
        for missing in ["service", "write", "notify", "subscription"] {
            try withBridge { bridge, _, _ in
                let peer = TestPeer(notifying: false, missing: missing)
                bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
                bridge.stageRestoration(peripherals: [peer], scanServices: [])
                XCTAssertFalse(peer.discovered || peer.subscribed)
                bridge.centralStateDidChange(.poweredOn)
                XCTAssertFalse(bridge.reportedReady)
                XCTAssertEqual(peer.discovered, missing != "subscription")
                XCTAssertEqual(peer.subscribed, missing == "subscription")
            }
        }
    }

    func testReleasedDeviceCancelsAllRestoredWorkOnlyAfterPowerOn() throws {
        try withBridge { bridge, central, store in
            store.send(.setBleAutoConnect(enabled: false))
            let peers = [TestPeer(notifying: true), TestPeer(notifying: false)]
            peers[1].state = .connecting
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            central.isScanning = true
            bridge.stageRestoration(peripherals: peers, scanServices: [CBUUID(string: "F5DA")])
            XCTAssertTrue(central.cancelled.isEmpty)
            bridge.centralStateDidChange(.poweredOn)
            bridge.centralStateDidChange(.poweredOn)
            XCTAssertEqual(central.cancelled, peers.map(\.identifier))
            XCTAssertFalse(bridge.reportedReady || bridge.isScanRequested || central.isScanning)
            XCTAssertTrue(central.connections.isEmpty && central.scans.isEmpty)
        }
    }

    func testRestoredScanDoesNotDuplicatePendingConnection() throws {
        try withBridge { bridge, central, _ in
            let peer = TestPeer(notifying: false)
            peer.state = .connecting
            central.available = [peer]
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            bridge.stageRestoration(peripherals: [peer], scanServices: [CBUUID(string: "F5DA")])
            bridge.centralStateDidChange(.poweredOn)
            bridge.centralStateDidChange(.poweredOn)
            XCTAssertTrue(bridge.reconnectingPeripheral === peer)
            XCTAssertTrue(central.connections.isEmpty && central.scans.isEmpty)
            peer.state = .connected
            bridge.didConnect(peer, on: central)
            XCTAssertTrue(bridge.peripheral === peer && peer.discovered)
            XCTAssertNil(bridge.reconnectingPeripheral)
        }
    }

    func testScanOnlyRestorationLeavesOwnedConnectionAlone() throws {
        try withBridge { bridge, central, store in
            let peer = TestPeer(notifying: true)
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            bridge.stageRestoration(peripherals: [peer], scanServices: [])
            bridge.centralStateDidChange(.poweredOn)
            let phase = store.runtimeDevice.phase
            bridge.stageRestoration(peripherals: [], scanServices: [CBUUID(string: "F5DA")])
            bridge.centralStateDidChange(.poweredOn)
            XCTAssertFalse(bridge.isScanRequested)
            XCTAssertEqual(store.runtimeDevice.phase, phase)
            XCTAssertTrue(central.connections.isEmpty && central.scans.isEmpty)
        }
    }

    func testKnownPeerRemainsBoundedAfterTwoSilentAttempts() throws {
        try withBridge { bridge, central, _ in
            let peer = TestPeer(notifying: true)
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            bridge.stageRestoration(peripherals: [peer], scanServices: [])
            bridge.centralStateDidChange(.poweredOn)
            bridge.disconnect()
            central.known = [peer]
            var tick: (@MainActor @Sendable () -> Void)?
            bridge.scheduleReconnectTimer = { _, action in
                tick = action
                return { tick = nil }
            }
            bridge.requestScan()
            for attempt in 1...2 {
                XCTAssertEqual(central.connections.count, attempt)
                try XCTUnwrap(tick)()
                XCTAssertNil(bridge.reconnectingPeripheral)
                try XCTUnwrap(tick)()
            }
            XCTAssertEqual(central.connections.count, 3)
        }
    }

    func testBusyTransferRetriesKnownPeerThenUsesBoundedBackgroundScan() throws {
        try withBridge { bridge, central, _ in
            let peer = TestPeer(notifying: true)
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            bridge.stageRestoration(peripherals: [peer], scanServices: [])
            bridge.centralStateDidChange(.poweredOn)
            central.known = [peer]
            bridge.setSceneInBackground(true)
            var tick: (@MainActor @Sendable () -> Void)?
            bridge.scheduleReconnectTimer = { _, action in
                tick = action
                return { tick = nil }
            }
            let json = #"{"state":"已连接","connected":true,"busy":true,"transferPhase":"reconnecting","transferErrorCode":4}"#
            let device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(json.utf8))
            bridge.syncWithRuntimeDevice(device)
            try XCTUnwrap(tick)()
            XCTAssertEqual(central.connections, [peer.identifier])
            try XCTUnwrap(tick)()
            XCTAssertNil(bridge.reconnectingPeripheral)
            try XCTUnwrap(tick)()
            XCTAssertEqual(central.scans.last?.services, BluetoothBridge.backgroundScanServiceUUIDs)
            XCTAssertFalse(bridge.matchesReconnectTarget(TestPeer(notifying: true)))
            bridge.disconnect()
            XCTAssertNil(tick)
            XCTAssertFalse(central.isScanning)
        }
    }

    func testFailedRestoredConnectionReturnsToBackgroundDiscovery() throws {
        try withBridge { bridge, central, _ in
            let peer = TestPeer(notifying: false)
            peer.state = .connecting
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            central.isScanning = true
            bridge.stageRestoration(peripherals: [peer], scanServices: [CBUUID(string: "F5DA")])
            bridge.setSceneInBackground(true)
            XCTAssertTrue(central.scans.isEmpty)
            bridge.centralStateDidChange(.poweredOn)
            bridge.didFailToConnect(peer, on: central, error: nil)
            XCTAssertNil(bridge.reconnectingPeripheral)
            XCTAssertTrue(bridge.isScanRequested)
            XCTAssertEqual(central.scans.last?.services, [BluetoothBridge.d3200ServiceUUID, CBUUID(string: "F5DA")])
            XCTAssertTrue(central.connections.isEmpty)
        }
    }

    func testRestoredScanFollowsSceneAndDoesNotReconnectOnRescan() throws {
        try withBridge { bridge, central, _ in
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            bridge.stageRestoration(peripherals: [], scanServices: [CBUUID(string: "F5DA")])
            XCTAssertTrue(central.scans.isEmpty)
            bridge.centralStateDidChange(.poweredOn)
            XCTAssertTrue(bridge.isScanRequested)
            XCTAssertNil(try XCTUnwrap(central.scans.first).services)
            XCTAssertEqual(central.scans.first?.options?[CBCentralManagerScanOptionAllowDuplicatesKey] as? Bool, true)
            central.available = [TestPeer(notifying: true)]
            bridge.setSceneInBackground(true)
            bridge.setSceneInBackground(true)
            let background = try XCTUnwrap(central.scans.last)
            XCTAssertEqual(background.services, [BluetoothBridge.d3200ServiceUUID, CBUUID(string: "F5DA")])
            XCTAssertNil(background.options)
            bridge.setSceneInBackground(false)
            XCTAssertEqual(central.scans.count, 3)
            XCTAssertNil(central.scans.last?.services)
            XCTAssertEqual(central.scans.last?.options?[CBCentralManagerScanOptionAllowDuplicatesKey] as? Bool, true)
            XCTAssertTrue(central.connections.isEmpty)
        }
    }

    func testUnexpectedDisconnectDuringReconnectingTransferSchedulesIOSReconnect() throws {
        try withBridge { bridge, central, store in
            let peer = TestPeer(notifying: true)
            bridge.restoreCentralIfNeeded(restoreIdentifiers: [BluetoothBridge.iosRestoreIdentifier])
            bridge.stageRestoration(peripherals: [peer], scanServices: [])
            bridge.centralStateDidChange(.poweredOn)
            central.known = [peer]

            // Complete real ECDH handshake + telemetry + 2-file catalog so Rust enters active manual pull + queued item.
            let exchange = try XCTUnwrap(peer.writes.first { $0.count >= 75 && $0[5] == 0x2E && $0[6] == 1 })
            let hostKey = try P256.KeyAgreement.PublicKey(x963Representation: exchange[9..<74])
            let bean = P256.KeyAgreement.PrivateKey()
            let secret = try bean.sharedSecretFromKeyAgreement(with: hostKey)
            let reply = bean.publicKey.x963Representation + secret.withUnsafeBytes { Data($0) }
            func rx(_ group: UInt8, _ command: UInt8, _ payload: [UInt8]) -> Data {
                var bytes: [UInt8] = [9, 0xFF, 0, 0, 1, group, command, UInt8(payload.count + 10), 0]
                bytes.append(contentsOf: payload)
                bytes.append(bytes.reduce(0, &+))
                return Data(bytes)
            }
            var telemetry = [UInt8](repeating: 0, count: 40)
            telemetry[1] = 8
            store.ingestBleChunk(rx(0x01, 0x01, telemetry))
            store.ingestBleChunk(rx(0x2E, 0x01, Array(reply)))
            XCTAssertTrue(store.snapshot.device.connected)

            let fileA: UInt32 = 1_790_000_010
            let fileB: UInt32 = 1_790_000_011
            var catalog: [UInt8] = [2, 0]
            for fid in [fileA, fileB] {
                let endId = fid + 10
                let durationMs: UInt32 = 10_000
                withUnsafeBytes(of: fid.littleEndian) { catalog.append(contentsOf: $0) }
                withUnsafeBytes(of: endId.littleEndian) { catalog.append(contentsOf: $0) }
                withUnsafeBytes(of: durationMs.littleEndian) { catalog.append(contentsOf: $0) }
            }
            store.ingestBleChunk(rx(0x1B, 0x0E, catalog))
            store.send(.deviceDownload(fileId: fileA))
            store.send(.deviceDownload(fileId: fileB))
            XCTAssertTrue(store.snapshot.device.files.contains { $0.id == fileB && $0.queued })

            var tick: (@MainActor @Sendable () -> Void)?
            bridge.scheduleReconnectTimer = { _, action in
                tick = action
                return { tick = nil }
            }
            bridge.didDisconnect(peer, on: central, error: nil)
            XCTAssertEqual(store.snapshot.device.transferPhase, "reconnecting")
            XCTAssertNotNil(tick)
            try XCTUnwrap(tick)()
            XCTAssertEqual(central.connections, [peer.identifier])
            bridge.disconnect()
        }
    }
}

@MainActor
private final class TestCentral: BleCentral {
    var options: [[String: Any]] = []
    var state = CBManagerState.poweredOn
    var isScanning = false
    weak var delegate: CBCentralManagerDelegate?
    var available: [any BlePeripheral] = []
    var known: [any BlePeripheral] = []
    var connections: [UUID] = []
    var cancelled: [UUID] = []
    var scans: [(services: [CBUUID]?, options: [String: Any]?)] = []
    func connectedPeripherals(withServices services: [CBUUID]) -> [any BlePeripheral] { available }
    func knownPeripherals(withIdentifiers ids: [UUID]) -> [any BlePeripheral] {
        known.filter { ids.contains($0.identifier) }
    }
    func connectPeer(_ peer: any BlePeripheral) { connections.append(peer.identifier) }
    func cancelPeer(_ peer: any BlePeripheral) { cancelled.append(peer.identifier) }
    func stopScan() { isScanning = false }
    func scanForPeripherals(withServices services: [CBUUID]?, options: [String: Any]?) {
        scans.append((services, options))
        isScanning = true
    }
}

@MainActor
private final class TestPeer: BlePeripheral {
    let identifier = UUID()
    var state = CBPeripheralState.connected
    let name: String? = "soundcore Work"
    weak var delegate: CBPeripheralDelegate?
    var services: [CBService]?
    let notifying: Bool
    var discovered = false
    var subscribed = false
    var writes: [Data] = []
    var canSendWriteWithoutResponse = true

    init(notifying: Bool, missing: String? = nil) {
        self.notifying = notifying
        let write = CBMutableCharacteristic(type: CBUUID(string: "7777"), properties: .write, value: nil, permissions: .writeable)
        let notify = CBMutableCharacteristic(type: CBUUID(string: "8888"), properties: .notify, value: nil, permissions: .readable)
        let service = CBMutableService(type: BluetoothBridge.d3200ServiceUUID, primary: true)
        service.characteristics = [missing == "write" ? nil : write, missing == "notify" ? nil : notify].compactMap { $0 }
        services = missing == "service" ? nil : [service]
    }

    func isNotifying(_ characteristic: CBCharacteristic) -> Bool { notifying }
    func discoverServices(_ uuids: [CBUUID]?) { discovered = true }
    func setNotifyValue(_ enabled: Bool, for characteristic: CBCharacteristic) { subscribed = enabled }
    func maximumWriteValueLength(for type: CBCharacteristicWriteType) -> Int { 512 }
    func writeValue(_ data: Data, for characteristic: CBCharacteristic, type: CBCharacteristicWriteType) { writes.append(data) }
}
