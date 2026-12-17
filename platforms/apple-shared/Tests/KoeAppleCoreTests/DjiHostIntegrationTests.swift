import Foundation
@testable import KoeAppleCore
import Testing

struct DjiHostIntegrationTests {
    @Test func interfaceIsolation() {
        for product in [UInt16(0x4015), 0x4115, 0x4011, 0x4016] {
            for vendor in [UInt16(0x2CA3), 0x1234] {
                for interface in UInt8(0)...5 {
                    #expect(DjiUsbMatching.matches(vendorID: vendor, productID: product, interfaceNumber: interface)
                        == (vendor == 0x2CA3 && [0x4015, 0x4115].contains(product) && interface == 4))
                }
            }
        }
    }

    @Test func usbInterfaceLifecycleRetainsPluginUntilCloseInStrictOrder() {
        var events: [String] = []
        var lifecycle = DjiUsbInterfaceLifecycle()
        lifecycle.activate(
            onClose: { events.append("close") },
            onRelease: { events.append("release") },
            onDestroyPlugin: { events.append("destroyPlugin") }
        )
        #expect(lifecycle.isActive)
        #expect(events.isEmpty)
        lifecycle.close()
        #expect(!lifecycle.isActive)
        #expect(events == ["close", "release", "destroyPlugin"])
        lifecycle.close()
        #expect(events == ["close", "release", "destroyPlugin"])
    }

    @Test func scanBoundedWithoutFollowingLinks() throws {
        let root = URL(fileURLWithPath: "/tmp/koe-dji-scan-\(UUID())")
        let fm = FileManager.default
        defer { try? fm.removeItem(at: root) }
        let volume = root.appendingPathComponent("volume")
        let outside = root.appendingPathComponent("outside")
        for directory in [volume.appendingPathComponent("a/b/c"), outside] {
            try fm.createDirectory(at: directory, withIntermediateDirectories: true)
        }
        for relative in ["z.WAV", "a/one.wav", "a/b/two.WaV", "a/b/c/three.wav", "ignore.txt"] {
            try Data().write(to: volume.appendingPathComponent(relative))
        }
        try Data().write(to: outside.appendingPathComponent("escape.wav"))
        try fm.createSymbolicLink(at: volume.appendingPathComponent("link.wav"), withDestinationURL: outside.appendingPathComponent("escape.wav"))
        try fm.createSymbolicLink(at: volume.appendingPathComponent("linked"), withDestinationURL: outside)
        #expect(DjiVolumeScanner.scanRelativeWavPaths(mountURL: volume) == ["a/b/two.WaV", "a/one.wav", "z.WAV"])
        #expect(DjiVolumeScanner.scanRelativeWavPaths(mountURL: volume, maxDepth: 1) == ["z.WAV"])
        #expect(DjiVolumeScanner.scanRelativeWavPaths(mountURL: volume, maxFiles: 1).count == 1)
        #expect(DjiVolumeScanner.scanRelativeWavPaths(mountURL: volume.appendingPathComponent("linked")).isEmpty)
    }

    @Test @MainActor func rustRoundTrip() async throws {
        let root = URL(fileURLWithPath: "/tmp/koe-dji-\(UUID().uuidString.prefix(8))")
        let volume = root.appendingPathComponent("case")
        try FileManager.default.createDirectory(at: volume, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer { store.shutdown() }
        var sent: [DjiOutboundPacket] = []
        store.bridgeActions = HostBridgeActions(flushDjiOutbound: { sent = $0 })
        store.djiUsbConnected(productID: 0x4015)
        #expect(store.djiSlice.connected)
        // Same validated frame fixtures as crates/koe-runtime/tests/suites/dji/dji_runtime.rs.
        store.djiUsbPacket(hex: "5536043d5a02b4ec005b0303260003000000002080310c0000000000000000000000000000000000030000000000000012000000d290")
        #expect(!store.djiSlice.audioReady)
        store.pollTimers(elapsedMs: 250)
        let outbound = try #require(sent.last)
        #expect(store.djiSlice.pendingOutbound.contains(outbound))
        sent.removeAll()
        store.pollTimers(elapsedMs: 0)
        #expect(sent.contains(outbound))
        store.djiOutboundAck(upToSeq: outbound.seq)
        #expect(store.djiSlice.pendingOutbound.isEmpty)
        store.djiUsbPacket(hex: "555604675a020100005b0303260003000000002080310c0000000000000000000000000000000000030000000000000012000000020100000000000400000000000000000000000000000000000000000000000040aa")
        #expect(store.djiSlice.audioReady)
        #expect(store.djiSlice.transmitters.contains { $0.connected })
        let name = "DJI_01_20261120_103000.wav"
        let wav = pcmFixture()
        let file = volume.appendingPathComponent(name)
        try wav.write(to: file)
        store.configureDji(DjiConfigPatch(autoImport: false))
        store.djiVolumesChanged([HostDjiVolumeDescriptor(volumeId: "case", label: "DJI", mountPath: volume.path,
                                                        isRemovable: true, relativeWavPaths: [name])])
        #expect(store.djiSlice.volumes.first?.wavCount == 1)
        #expect(store.djiSlice.volumes.first?.canRemember == true)
        store.importDjiVolume(volumeID: "case")
        #expect(store.records.isEmpty)
        try await waitForImport(store)
        #expect(store.djiSlice.volumes.first?.lastImportedCount == 1)
        #expect(store.records.count == 1)
        store.importDjiVolume(volumeID: "case")
        try await waitForImport(store)
        #expect(store.djiSlice.volumes.first?.lastSkippedCount == 1)
        #expect(store.records.count == 1)
        #expect(try Data(contentsOf: file) == wav)
        store.djiAction(.rememberVolume, volumeID: "case")
        #expect(store.djiSlice.volumes.first?.remembered == true)
        store.djiVolumesChanged([HostDjiVolumeDescriptor(volumeId: "transient:mount-test", label: "DJI", mountPath: volume.path,
                                                        isRemovable: true, relativeWavPaths: [name])])
        #expect(store.djiSlice.volumes.first?.canRemember == false)
        store.djiUsbDisconnected()
        #expect(!store.djiSlice.connected)
    }

    @Test @MainActor func binaryUsbIngestElidesUnchangedSnapshotsAndAppliesStateChanges() throws {
        let root = URL(fileURLWithPath: "/tmp/koe-dji-bin-\(UUID().uuidString.prefix(8))")
        defer { try? FileManager.default.removeItem(at: root) }
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer { store.shutdown() }
        var sent: [DjiOutboundPacket] = []
        store.bridgeActions = HostBridgeActions(flushDjiOutbound: { sent = $0 })
        let now: UInt64 = 1_800_000_000

        store.send(.djiUsbConnected(productId: 0x4015), nowEpochSec: now)
        #expect(store.djiSlice.connected)

        let rxBytes = hexData("5536043d5a02b4ec005b0303260003000000002080310c0000000000000000000000000000000000030000000000000012000000d290")
        let txOnlineBytes = hexData("555604675a020100005b0303260003000000002080310c0000000000000000000000000000000000030000000000000012000000020100000000000400000000000000000000000000000000000000000000000040aa")

        let genBeforeRx = store.snapshot.generation
        let snapshotsBeforeRx = store.recentTraceEntries.filter { $0.kind == "snapshot" }.count
        store.ingestDjiUsbPacket(rxBytes, nowEpochSec: now)
        #expect(store.snapshot.generation == genBeforeRx + 1)
        #expect(store.recentTraceEntries.filter { $0.kind == "snapshot" }.count == snapshotsBeforeRx + 1)
        #expect(!store.djiSlice.audioReady)
        let outbound = try #require(sent.last)
        #expect(store.djiSlice.pendingOutbound.contains(outbound))
        store.send(.djiOutboundAck(upToSeq: outbound.seq), nowEpochSec: now)
        #expect(store.djiSlice.pendingOutbound.isEmpty)

        let steadyGen = store.snapshot.generation
        let snapshotsBeforeSteady = store.recentTraceEntries.filter { $0.kind == "snapshot" }.count
        for _ in 0..<5 {
            store.ingestDjiUsbPacket(rxBytes, nowEpochSec: now)
        }
        store.ingestDjiUsbPacket(Data(), nowEpochSec: now)
        store.ingestDjiUsbPacket(Data(repeating: 0, count: 1025), nowEpochSec: now)
        #expect(store.snapshot.generation == steadyGen)
        #expect(store.recentTraceEntries.filter { $0.kind == "snapshot" }.count == snapshotsBeforeSteady)

        store.ingestDjiUsbPacket(txOnlineBytes, nowEpochSec: now)
        #expect(store.snapshot.generation == steadyGen + 1)
        #expect(store.recentTraceEntries.filter { $0.kind == "snapshot" }.count == snapshotsBeforeSteady + 1)
        #expect(store.djiSlice.audioReady)
        #expect(store.djiSlice.transmitters.contains { $0.connected })

        let postTxGen = store.snapshot.generation
        let snapshotsAfterTx = store.recentTraceEntries.filter { $0.kind == "snapshot" }.count
        store.ingestDjiUsbPacket(txOnlineBytes, nowEpochSec: now)
        #expect(store.snapshot.generation == postTxGen)
        #expect(store.recentTraceEntries.filter { $0.kind == "snapshot" }.count == snapshotsAfterTx)
    }

    private func hexData(_ hex: String) -> Data {
        let chars = Array(hex.utf8)
        var bytes: [UInt8] = []
        bytes.reserveCapacity(chars.count / 2)
        for index in stride(from: 0, to: chars.count, by: 2) {
            let pair = String(bytes: chars[index...index + 1], encoding: .utf8)!
            bytes.append(UInt8(pair, radix: 16)!)
        }
        return Data(bytes)
    }
    @Test @MainActor func discoversAndImportsRecordingsPastFirstVolumeBatch() async throws {
        let root = URL(fileURLWithPath: "/tmp/koe-dji-pages-\(UUID().uuidString.prefix(8))")
        let volume = root.appendingPathComponent("case")
        try FileManager.default.createDirectory(at: volume, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let old = pcmFixture()
        for index in 0..<512 {
            try old.write(to: volume.appendingPathComponent(String(format: "%04d.wav", index)))
        }
        var newest = old
        newest[newest.count - 2] = 4
        let newestName = "DJI_01_20261203_120000.wav"
        try newest.write(to: volume.appendingPathComponent(newestName))

        let paths = DjiVolumeScanner.scanRelativeWavPaths(mountURL: volume)
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer { store.shutdown() }
        store.djiVolumesChanged([HostDjiVolumeDescriptor(volumeId: "case", label: "USB", mountPath: volume.path,
                                                        isRemovable: true, relativeWavPaths: paths)])
        #expect(store.djiSlice.volumes.first?.wavCount == 513)
        store.importDjiVolume(volumeID: "case")
        try await waitForImport(store)
        #expect(store.djiSlice.volumes.first?.lastFailedCount == 0)
        #expect(store.records.count == 2)
        #expect(store.records.contains { $0.title == "DJI_01_20261203_120000" })
    }

    @Test @MainActor func manualImportScansForWavsAddedAfterMount() async throws {
        let root = URL(fileURLWithPath: "/tmp/koe-dji-manual-\(UUID().uuidString.prefix(8))")
        let mount = root.appendingPathComponent("case")
        try FileManager.default.createDirectory(at: mount, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer { store.shutdown() }
        let mounted = [DjiMountedVolume(stableID: "case", transientID: "transient:a", label: "DJI", mountURL: mount)]
        try pcmFixture().write(to: mount.appendingPathComponent("before.wav"))
        store.djiVolumesChanged(DjiVolumeScanner.scanMountedVolumes(mounted))
        #expect(store.djiSlice.volumes.first?.wavCount == 1)
        var later = pcmFixture()
        later[later.count - 2] = 15
        try later.write(to: mount.appendingPathComponent("after.wav"))
        store.bridgeActions.rescanDjiVolumes = { [weak store] complete in
            Task { @MainActor in
                store?.djiVolumesChanged(DjiVolumeScanner.scanMountedVolumes(mounted))
                complete()
            }
        }
        store.importDjiVolume(volumeID: "case")
        let deadline = ContinuousClock.now + .seconds(5)
        while store.djiSlice.volumes.first?.importing != true, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(5))
        }
        try #require(store.djiSlice.volumes.first?.importing == true)
        try await waitForImport(store)
        #expect(store.djiSlice.volumes.first?.wavCount == 2)
        #expect(Set(store.records.map(\.title)) == ["before", "after"])
    }

    @Test @MainActor func duplicateVolumeUUIDsIsolateBothMountsAndPreserveOtherCases() async throws {
        let root = URL(fileURLWithPath: "/tmp/koe-dji-distinct-\(UUID().uuidString.prefix(8))")
        defer { try? FileManager.default.removeItem(at: root) }
        let candidates = try ["a", "b", "c"].map { label in
            let mount = root.appendingPathComponent(label)
            try FileManager.default.createDirectory(at: mount, withIntermediateDirectories: true)
            try pcmFixture().write(to: mount.appendingPathComponent(label + ".wav"))
            return DjiMountedVolume(stableID: label == "c" ? "unique" : "duplicate",
                                    transientID: "transient:" + label, label: "DJI", mountURL: mount)
        }
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer { store.shutdown() }
        store.djiVolumesChanged(DjiVolumeScanner.scanMountedVolumes(candidates))
        #expect(Set(store.djiSlice.volumes.map(\.volumeId)) == ["transient:a", "transient:b", "unique"])
        #expect(store.djiSlice.volumes.filter { !$0.canRemember }.count == 2)
        store.importDjiVolume(volumeID: "unique")
        let deadline = ContinuousClock.now + .seconds(5)
        while store.records.isEmpty, ContinuousClock.now < deadline {
            store.pollTimers(elapsedMs: 0)
            try await Task.sleep(for: .milliseconds(5))
        }
        #expect(store.records.map(\.title) == ["c"])
    }

    @Test @MainActor func djiVolumesChangedPreservesStagedReadOnlyAcrossPagination() async throws {
        let root = URL(fileURLWithPath: "/tmp/koe-dji-ro-\(UUID().uuidString.prefix(8))")
        defer { try? FileManager.default.removeItem(at: root) }
        let volume = root.appendingPathComponent("staged")
        try FileManager.default.createDirectory(at: volume, withIntermediateDirectories: true)
        let name = "TX01_MIC001_20261217_100000_orig.wav"
        try pcmFixture().write(to: volume.appendingPathComponent(name))
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer { store.shutdown() }
        store.configureDji(DjiConfigPatch(autoImport: false))
        store.djiVolumesChanged([HostDjiVolumeDescriptor(
            volumeId: "staged:case", label: "DJI TX1", mountPath: volume.path,
            isRemovable: true, relativeWavPaths: [name], stagedReadOnly: true
        )])
        #expect(store.djiSlice.volumes.first?.stagedReadOnly == true)
        store.importDjiVolume(volumeID: "staged:case")
        try await waitForImport(store)
        #expect(store.records.count == 1)
        #expect(store.djiSlice.volumes.first?.stagedReadOnly == true)
        #expect(store.djiSlice.volumes.first?.cleanConfirmToken == nil)
    }

    private func pcmFixture() -> Data {
        return Data([82, 73, 70, 70, 40, 0, 0, 0, 87, 65, 86, 69, 102, 109, 116, 32,
                        16, 0, 0, 0, 1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0,
                        100, 97, 116, 97, 4, 0, 0, 0, 1, 0, 2, 0])
    }

    @MainActor private func waitForImport(_ store: HostSessionStore) async throws {
        let deadline = ContinuousClock.now + .seconds(10)
        while store.djiSlice.volumes.first?.importing == true, ContinuousClock.now < deadline {
            store.pollTimers(elapsedMs: 0)
            try await Task.sleep(for: .milliseconds(5))
        }
        try #require(store.djiSlice.volumes.first?.importing == false)
    }

}
