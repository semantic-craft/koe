import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("DJI-first Wave 2 TX button QuickNote, smart routing, backup lane, and safe cleanup")
struct DjiFirstWave2Tests {
    private static let rxFrameHex =
        "5536043d5a02b4ec005b0303260003000000002080310c0000000000000000000000000000000000030000000000000012000000d290"

    private static func makeTxPacketHex(charging: Bool, internalRecording: Bool) -> String {
        let rxBytes = stride(from: 0, to: rxFrameHex.count, by: 2).compactMap { offset -> UInt8? in
            let start = rxFrameHex.index(rxFrameHex.startIndex, offsetBy: offset)
            let end = rxFrameHex.index(start, offsetBy: 2)
            return UInt8(rxFrameHex[start..<end], radix: 16)
        }
        var payload = Array(rxBytes[11..<52])
        var slot = [UInt8](repeating: 0, count: 32)
        slot[0] = 2
        slot[1] = 1
        slot[7] = 4 | (charging ? 2 : 0)
        slot[9] = internalRecording ? 0x10 : 0x00
        payload.append(contentsOf: slot)

        let totalLen = UInt16(payload.count + 13)
        var frame: [UInt8] = [
            0x55,
            UInt8(totalLen & 0xff),
            UInt8((totalLen >> 8) & 0xff) | 0x04,
            0x00,
            0x5a, 0x02, 0x01, 0x00, 0x00, 0x5b, 0x03
        ]
        frame[3] = crc8Duml(Array(frame[0..<3]))
        frame.append(contentsOf: payload)
        let crc = crc16Duml(frame)
        frame.append(UInt8(crc & 0xff))
        frame.append(UInt8((crc >> 8) & 0xff))
        return frame.map { String(format: "%02x", $0) }.joined()
    }

    private static func crc8Duml(_ bytes: [UInt8]) -> UInt8 {
        var crc: UInt8 = 0x77
        for byte in bytes {
            crc ^= byte
            for _ in 0..<8 {
                crc = (crc & 1) != 0 ? (crc >> 1) ^ 0x8c : (crc >> 1)
            }
        }
        return crc
    }

    private static func crc16Duml(_ bytes: [UInt8]) -> UInt16 {
        var crc: UInt16 = 0x3692
        for byte in bytes {
            crc ^= UInt16(byte)
            for _ in 0..<8 {
                crc = (crc & 1) != 0 ? (crc >> 1) ^ 0x8408 : (crc >> 1)
            }
        }
        return crc
    }

    private static func pcmFixture(sample: UInt8) -> Data {
        Data([
            82, 73, 70, 70, 40, 0, 0, 0, 87, 65, 86, 69, 102, 109, 116, 32,
            16, 0, 0, 0, 1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0,
            100, 97, 116, 97, 4, 0, 0, 0, sample, 0, sample, 0
        ])
    }

    @Test("Wave 2 HostCommand encoding and PlaybackLaneSnapshot dji_backup label")
    func wave2CommandAndLaneContracts() throws {
        let syncData = try JSONEncoder().encode(HostCommand.configureDji(DjiConfigPatch(txQuickNoteSync: false)))
        let syncObj = try #require(JSONSerialization.jsonObject(with: syncData) as? [String: Any])
        #expect(syncObj["type"] as? String == "configure_dji")
        #expect(syncObj["txQuickNoteSync"] as? Bool == false)
        #expect(syncObj["autoImport"] == nil)

        let cleanData = try JSONEncoder().encode(
            HostCommand.djiAction(action: .cleanVerifiedVolume, volumeId: "vol-1", expectedCount: 2, confirmToken: "clean:vol-1:1")
        )
        let cleanObj = try #require(JSONSerialization.jsonObject(with: cleanData) as? [String: Any])
        #expect(cleanObj["type"] as? String == "dji_action")
        #expect(cleanObj["action"] as? String == "clean_verified_volume")
        #expect(cleanObj["volumeId"] as? String == "vol-1")
        #expect(cleanObj["expectedCount"] as? Int == 2)
        #expect(cleanObj["confirmToken"] as? String == "clean:vol-1:1")

        let promoteData = try JSONEncoder().encode(HostCommand.promoteRecordToMeeting(recordId: "rec-9"))
        let promoteObj = try #require(JSONSerialization.jsonObject(with: promoteData) as? [String: Any])
        #expect(promoteObj["type"] as? String == "promote_record_to_meeting")
        #expect(promoteObj["recordId"] as? String == "rec-9")

        let backupLane = PlaybackLaneSnapshot(id: "dji_backup", available: true, interruption: nil)
        #expect(backupLane.label == "DJI 内录备份")
        let tx2Backup = PlaybackLaneSnapshot(id: "dji_backup_tx2", available: true, interruption: nil)
        #expect(tx2Backup.label == "DJI TX2 内录备份")
    }

    @Test("TX button toggles QuickNote and cleanVerifiedDjiVolume verifies, deletes only imported WAVs, and rescans")
    @MainActor
    func txQuickNoteAndVerifiedCleanupRoundTrip() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("koe-w2-\(UUID().uuidString.prefix(8))")
        let mount = root.appendingPathComponent("case")
        try FileManager.default.createDirectory(at: mount, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer { store.shutdown() }

        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "2CA3:4015", name: "Wireless Mic Rx", transport: "usb", isDefault: true)
        ]))
        store.djiUsbConnected(productID: 0x4015)
        store.djiUsbPacket(hex: Self.makeTxPacketHex(charging: false, internalRecording: false))
        #expect(store.djiSlice.txQuickNoteSyncEnabled == true)

        // TX button false -> true starts QuickNote.
        store.djiUsbPacket(hex: Self.makeTxPacketHex(charging: false, internalRecording: true))
        #expect(store.activeCapture?.mode == .quickNote)
        // TX button true -> false stops it.
        store.djiUsbPacket(hex: Self.makeTxPacketHex(charging: false, internalRecording: false))
        #expect(store.snapshot.microphone?.phase == "stopping")
        if let mic = store.snapshot.microphone {
            store.send(.microphoneStopped(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone", sequence: 0, epoch: 0))
        }

        // Disable TX QuickNote sync toggle and verify snapshot updates.
        store.configureDji(DjiConfigPatch(txQuickNoteSync: false))
        #expect(store.djiSlice.txQuickNoteSyncEnabled == false)

        // Mount volume, import one WAV, promote it to Meeting, then add an unimported WAV and run safe cleanup.
        store.configureDji(DjiConfigPatch(autoImport: false))
        let importedName = "TX01_MIC001_20261206_100000_orig.wav"
        let unimportedName = "TX01_MIC002_20261206_101500_orig.wav"
        try Self.pcmFixture(sample: 11).write(to: mount.appendingPathComponent(importedName))
        store.djiVolumesChanged([
            HostDjiVolumeDescriptor(
                volumeId: "case-w2",
                label: "NO NAME",
                mountPath: mount.path,
                isRemovable: true,
                relativeWavPaths: [importedName]
            )
        ])
        store.importDjiVolume(volumeID: "case-w2")
        let deadline = ContinuousClock.now + .seconds(10)
        while store.djiSlice.volumes.first?.importing == true, ContinuousClock.now < deadline {
            store.pollTimers(elapsedMs: 0)
            try await Task.sleep(for: .milliseconds(5))
        }
        let recID = try #require(store.records.first?.id)
        store.send(.selectRecord(recordId: recID))
        _ = RecordDetailView(store: store).body
        store.promoteRecordToMeeting(recordID: recID)
        #expect(store.recordDetail.detail?.mode == "meeting")

        try Self.pcmFixture(sample: 22).write(to: mount.appendingPathComponent(unimportedName))
        store.djiVolumesChanged([
            HostDjiVolumeDescriptor(
                volumeId: "case-w2",
                label: "NO NAME",
                mountPath: mount.path,
                isRemovable: true,
                relativeWavPaths: [importedName, unimportedName]
            )
        ])
        let token = try #require(store.djiSlice.volumes.first?.cleanConfirmToken)

        var rescanned = false
        store.bridgeActions.rescanDjiVolumes = { complete in
            rescanned = true
            complete()
        }
        store.cleanVerifiedDjiVolume(volumeID: "case-w2", confirmToken: token)

        #expect(rescanned == true)
        #expect(store.djiSlice.volumes.first?.lastCleanedCount == 1)
        #expect(!FileManager.default.fileExists(atPath: mount.appendingPathComponent(importedName).path))
        #expect(FileManager.default.fileExists(atPath: mount.appendingPathComponent(unimportedName).path))

        _ = DjiDevicePopoverView(store: store).body
        _ = CaptureView(store: store).body
        _ = RecordDetailView(store: store).body
    }
}
