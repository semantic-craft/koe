import Foundation
import KoeAppleCore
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

    @Test @MainActor func rustRoundTrip() throws {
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
        // Same validated frame fixtures as crates/koe-runtime/tests/dji_runtime.rs.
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
        let wav = Data([82, 73, 70, 70, 40, 0, 0, 0, 87, 65, 86, 69, 102, 109, 116, 32,
                        16, 0, 0, 0, 1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0,
                        100, 97, 116, 97, 4, 0, 0, 0, 1, 0, 2, 0])
        let file = volume.appendingPathComponent(name)
        try wav.write(to: file)
        store.setDjiAutoImport(false)
        store.djiVolumesChanged([HostDjiVolumeDescriptor(volumeId: "case", label: "DJI", mountPath: volume.path,
                                                        isRemovable: true, relativeWavPaths: [name])])
        #expect(store.djiSlice.volumes.first?.wavCount == 1)
        #expect(store.djiSlice.volumes.first?.canRemember == true)
        store.importDjiVolume(volumeID: "case")
        #expect(store.djiSlice.volumes.first?.lastImportedCount == 1)
        #expect(store.records.count == 1)
        store.importDjiVolume(volumeID: "case")
        #expect(store.djiSlice.volumes.first?.lastSkippedCount == 1)
        #expect(store.records.count == 1)
        #expect(try Data(contentsOf: file) == wav)
        store.rememberDjiVolume(volumeID: "case")
        #expect(store.djiSlice.volumes.first?.remembered == true)
        store.djiVolumesChanged([HostDjiVolumeDescriptor(volumeId: "transient:mount-test", label: "DJI", mountPath: volume.path,
                                                        isRemovable: true, relativeWavPaths: [name])])
        #expect(store.djiSlice.volumes.first?.canRemember == false)
        store.djiUsbDisconnected()
        #expect(!store.djiSlice.connected)
    }
}
