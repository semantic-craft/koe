import Foundation
@testable import KoeAppleCore
import Testing

// Keep disk-heavy imports from competing with the paginated import's polling deadline.
@Suite(.serialized)
struct DjiHostIntegrationTests {
    private let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    private var stage: URL { root.appendingPathComponent("stage") }
    private let fm = FileManager.default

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

@MainActor
extension DjiHostIntegrationTests {
    @Test(arguments: [false, true])
    func readOnlyRoundTrip(damaged: Bool) async throws {
        let defaults = try #require(UserDefaults(suiteName: root.lastPathComponent))
        let orphan = stage.appendingPathComponent("batch-orphan")
        try fm.createDirectory(at: orphan, withIntermediateDirectories: true)
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        let importer = DjiStagedVolumeImporter(store: store, stagingRoot: stage, defaults: defaults)
        var sources: [URL: Data] = [:]
        defer {
            store.shutdown()
            defaults.removePersistentDomain(forName: root.lastPathComponent)
            for file in sources.keys {
                try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: file.deletingLastPathComponent().path)
            }
            try? fm.removeItem(at: root)
        }
        #expect(!fm.fileExists(atPath: orphan.path))
        var sawWithdrawal = false
        var terminal: [DjiVolumeSnapshot] = []
        store.onSnapshotChanged = { snapshot in
            let volumes = snapshot.dji.volumes
            if !volumes.isEmpty, volumes.allSatisfy({ !$0.importing }) { terminal = volumes }
            if volumes.isEmpty, !terminal.isEmpty, !sawWithdrawal {
                sawWithdrawal = true
                #expect(importer.busy)
                #expect(terminal.allSatisfy { fm.fileExists(atPath: $0.mountPath) })
            }
            importer.onSnapshotChanged(snapshot)
        }
        for index in 1...(damaged ? 1 : 2) {
            let volume = root.appendingPathComponent("tx\(index)")
            try fm.createDirectory(at: volume, withIntermediateDirectories: true)
            let file = volume.appendingPathComponent("TX0\(index)_MIC001_20261217_100000_orig.wav")
            let data = damaged ? Data("bad".utf8) : voice(track: index)
            try data.write(to: file)
            sources[file] = data
            try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: volume.path)
            try await importer.remember(volume)
        }
        try await refresh(importer, store)
        #expect(sawWithdrawal)
        #expect(terminal.count == sources.count)
        #expect(terminal.allSatisfy { $0.stagedReadOnly && $0.cleanConfirmToken == nil })
        #expect(store.snapshot.dji.volumes.isEmpty)
        for (file, data) in sources {
            #expect(try Data(contentsOf: file) == data)
            #expect(try fm.contentsOfDirectory(atPath: file.deletingLastPathComponent().path) == [file.lastPathComponent])
        }
        if damaged {
            #expect(terminal.first?.lastFailedCount == 1)
            #expect(importer.message.contains("失败 1 个"))
        } else {
            try #require(store.records.count == 1)
            store.send(.selectRecord(recordId: store.records[0].id))
            #expect(Set(store.snapshot.playback.lanes.map(\.id)).isSuperset(of: ["dji_tx1", "dji_tx2"]))
        }
    }

    private func refresh(_ importer: DjiStagedVolumeImporter, _ store: HostSessionStore) async throws {
        await importer.refresh()
        let deadline = ContinuousClock.now + .seconds(30)
        while importer.busy, ContinuousClock.now < deadline {
            store.pollTimers(elapsedMs: 0)
            try await Task.sleep(for: .milliseconds(10))
        }
        #expect(!importer.busy)
        #expect(try fm.contentsOfDirectory(atPath: stage.path).isEmpty)
    }

    @Test(arguments: [false, true])
    func partialImportAndRepeatRefreshReportOnlyNewFiles(disconnected: Bool) async throws {
        let defaults = try #require(UserDefaults(suiteName: root.lastPathComponent))
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer {
            store.onSnapshotChanged = nil
            store.shutdown()
            defaults.removePersistentDomain(forName: root.lastPathComponent)
            try? fm.removeItem(at: root)
        }
        let importer = DjiStagedVolumeImporter(store: store, stagingRoot: stage, defaults: defaults)
        store.onSnapshotChanged = { importer.onSnapshotChanged($0) }
        let first = root.appendingPathComponent("TX1")
        let second = root.appendingPathComponent("TX2")
        for folder in [first, second] { try fm.createDirectory(at: folder, withIntermediateDirectories: true) }
        let good = first.appendingPathComponent("DJI_20261217_100000.wav")
        try voice(track: 1).write(to: good)
        try await importer.remember(first)
        await #expect(throws: DjiStageError.empty) { try await importer.remember(second) }
        #expect(importer.rememberedCount == 1)
        let other = second.appendingPathComponent("DJI_20261217_110000.wav")
        try Data([1]).write(to: other)
        try await importer.remember(second)
        try fm.removeItem(at: disconnected ? second : other)
        try await refresh(importer, store)
        #expect(importer.message.contains("已导入 1 个"))
        #expect(importer.message.contains("另有 1 卷未连接或不可读"))
        #expect(importer.rememberedCount == 2)
        try await refresh(importer, store)
        #expect(importer.message.contains("已导入 0 个，跳过 1 个"))
        #expect(store.records.count == 1)
    }

    @Test func zeroByteFilesAreCountedSeparatelyFromRustFailures() async throws {
        let defaults = try #require(UserDefaults(suiteName: root.lastPathComponent))
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer {
            store.onSnapshotChanged = nil
            store.shutdown()
            defaults.removePersistentDomain(forName: root.lastPathComponent)
            try? fm.removeItem(at: root)
        }
        let importer = DjiStagedVolumeImporter(store: store, stagingRoot: stage, defaults: defaults)
        store.onSnapshotChanged = { importer.onSnapshotChanged($0) }
        let volume = root.appendingPathComponent("TX1")
        try fm.createDirectory(at: volume, withIntermediateDirectories: true)
        let good = volume.appendingPathComponent("DJI_20261217_100000.wav")
        let empty = volume.appendingPathComponent("DJI_20261217_090000.wav")
        let damaged = volume.appendingPathComponent("DJI_20261217_110000.wav")
        try voice(track: 1).write(to: good)
        try Data().write(to: empty)
        try Data("bad".utf8).write(to: damaged)
        try await importer.remember(volume)
        try await refresh(importer, store)
        #expect(store.records.count == 1)
        #expect(importer.message.contains("已导入 1 个，失败 2 个"))
        #expect(try Data(contentsOf: empty).isEmpty)
        try fm.removeItem(at: good)
        try fm.removeItem(at: damaged)
        try await refresh(importer, store)
        #expect(importer.message.contains("失败 1 个"))
        #expect(store.snapshot.dji.volumes.isEmpty)
    }

    @Test func swappedBookmarkPathsPreserveBothVolumesAndUnresolvedEntries() async throws {
        let defaults = try #require(UserDefaults(suiteName: root.lastPathComponent))
        defer {
            defaults.removePersistentDomain(forName: root.lastPathComponent)
            try? fm.removeItem(at: root)
        }
        let bookmarks = DjiReadOnlyBookmarkStore(defaults: defaults)
        for name in ["a", "b"] {
            let folder = root.appendingPathComponent(name)
            try fm.createDirectory(at: folder, withIntermediateDirectories: true)
            try Data([1]).write(to: folder.appendingPathComponent("DJI_20261217_100000.wav"))
            try await bookmarks.remember(folder)
        }
        let saved = bookmarks.entries
        let keys = saved.keys.sorted()
        try #require(keys.count == 2)
        var swapped = saved
        swapped[keys[0]] = saved[keys[1]]
        swapped[keys[1]] = saved[keys[0]]
        swapped["offline"] = Data([1])
        let batch = try DjiStage.create(root: stage, bookmarks: swapped)
        #expect(batch.unavailableVolumeCount == 1)
        #expect(batch.bookmarks == saved.merging(["offline": Data([1])]) { current, _ in current })
    }

    @Test nonisolated func rejectsInvalidSources() throws {
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        for name in ["DJI_20260230_120000.wav", "memo.wav", "DJI_20260228_240000.wav"] {
            try Data([1]).write(to: root.appendingPathComponent(name))
        }
        #expect(try DjiStage.scan(root).isEmpty)
        let link = root.appendingPathComponent("DJI_20260228_120000.wav")
        try fm.createSymbolicLink(at: link, withDestinationURL: root.appendingPathComponent("memo.wav"))
        #expect(throws: (any Error).self) { try DjiStage.scan(root) }
    }

    @Test func rejectedPublicationLeavesBatchUntilNextLaunch() async throws {
        let defaults = try #require(UserDefaults(suiteName: root.lastPathComponent))
        defer {
            defaults.removePersistentDomain(forName: root.lastPathComponent)
            try? fm.removeItem(at: root)
        }
        let volume = root.appendingPathComponent("card")
        try fm.createDirectory(at: volume, withIntermediateDirectories: true)
        let file = volume.appendingPathComponent("DJI_20240229120000_0001.WAV")
        try Data([1]).write(to: file)
        let modified = Date(timeIntervalSince1970: 1_700_000_000)
        try fm.setAttributes([.modificationDate: modified], ofItemAtPath: file.path)
        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        let importer = DjiStagedVolumeImporter(store: store, stagingRoot: stage, defaults: defaults)
        try await importer.remember(volume)
        try await importer.remember(volume.appendingPathComponent("."))
        #expect(importer.rememberedCount == 1)
        store.shutdown()
        await importer.refresh()
        #expect(!importer.busy)
        let batch = try #require(fm.contentsOfDirectory(at: stage, includingPropertiesForKeys: nil).first)
        let copy = batch.appendingPathComponent("vol-0").appendingPathComponent(file.lastPathComponent)
        #expect(try copy.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate == modified)
        let restarted = DjiStagedVolumeImporter(store: store, stagingRoot: stage, defaults: defaults)
        #expect(!fm.fileExists(atPath: batch.path))
        #expect(restarted.rememberedCount == 1)
        restarted.clear()
        #expect(restarted.rememberedCount == 0)
    }

    private func voice(track: Int) -> Data {
        var wav = Data("RIFF".utf8)
        func append(_ value: UInt32) {
            withUnsafeBytes(of: value.littleEndian) { wav.append(contentsOf: $0) }
        }
        let samples: UInt32 = 80_000
        append(36 + samples * 3)
        wav.append(Data("WAVEfmt ".utf8))
        [16, 65537, 16000, 48000, 24 << 16 | 3].forEach { append(UInt32($0)) }
        wav.append(Data("data".utf8))
        append(samples * 3)
        var seed: UInt32 = 123
        for _ in 0..<samples {
            seed = seed &* 1664525 &+ 1013904223
            let value = Int32(bitPattern: seed) >> (8 + track)
            withUnsafeBytes(of: value.littleEndian) { wav.append(contentsOf: $0.prefix(3)) }
        }
        return wav
    }
}
