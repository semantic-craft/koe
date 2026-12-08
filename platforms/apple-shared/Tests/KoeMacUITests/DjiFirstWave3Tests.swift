import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("DJI-first Wave 3 DUML hardware controls and settings drawer")
struct DjiFirstWave3Tests {
    private static let rxFrameHex =
        "5536043d5a02b4ec005b0303260003000000002080310c0000000000000000000000000000000000030000000000000012000000d290"

    private static func makeStatusHex(
        rxStereo: Bool = false,
        rxSafetyTrack: Bool = false,
        charging: Bool = false,
        internalRecording: Bool = false,
        float32: Bool = false,
        micLedOff: Bool = false,
        ncEnabled: Bool = false,
        ncStrong: Bool = false,
        autoRecordBits: UInt8 = 0,
        lowBatteryAutoRecord: Bool = false
    ) -> String {
        let rxBytes = stride(from: 0, to: rxFrameHex.count, by: 2).compactMap { offset -> UInt8? in
            let start = rxFrameHex.index(rxFrameHex.startIndex, offsetBy: offset)
            let end = rxFrameHex.index(start, offsetBy: 2)
            return UInt8(rxFrameHex[start..<end], radix: 16)
        }
        var payload = Array(rxBytes[11..<52])
        payload[10] = (payload[10] & ~0x0c) | (rxStereo ? 0x04 : 0x00)
        payload[37] = (payload[37] & ~0x40) | (rxSafetyTrack ? 0x40 : 0x00)
        var slot = [UInt8](repeating: 0, count: 32)
        slot[0] = 2
        slot[1] = 1 // TX1
        slot[6] = (micLedOff ? 0x02 : 0x00) | (ncStrong ? 0x20 : 0x00)
        slot[7] = 4 | (charging ? 0x02 : 0x00) | (ncEnabled ? 0x01 : 0x00)
        slot[9] = (internalRecording ? 0x10 : 0x00) | (float32 ? 0x08 : 0x00)
        slot[11] = lowBatteryAutoRecord ? 0x10 : 0x00
        slot[31] = autoRecordBits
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

    @Test("Wave 3 HostCommand encoding and backward-compatible DjiSnapshot decoding")
    func commandEncodingAndBackwardCompatibility() throws {
        let encoder = JSONEncoder()
        let cases: [(HostCommand, String, [String: Any])] = [
            (.configureDji(DjiConfigPatch(txSlot: 0, txFloat32: true)), "configure_dji", ["txSlot": 0, "txFloat32": true]),
            (.configureDji(DjiConfigPatch(micLedOff: true)), "configure_dji", ["micLedOff": true]),
            (.configureDji(DjiConfigPatch(noiseCancellation: "strong")), "configure_dji", ["noiseCancellation": "strong"]),
            (.configureDji(DjiConfigPatch(txSlot: 1, txAutoRecordMode: "with_rx")), "configure_dji", ["txSlot": 1, "txAutoRecordMode": "with_rx"]),
            (.configureDji(DjiConfigPatch(txSlot: 1, txLowBatteryAutoRecord: true)), "configure_dji", ["txSlot": 1, "txLowBatteryAutoRecord": true]),
            (.configureDji(DjiConfigPatch(rxChannelMode: "stereo")), "configure_dji", ["rxChannelMode": "stereo"]),
            (.configureDji(DjiConfigPatch(rxSafetyTrack: true)), "configure_dji", ["rxSafetyTrack": true]),
            (.djiAction(action: .setTxInternalRecording, slot: 0, active: true), "dji_action", ["action": "set_tx_internal_recording", "slot": 0, "active": true])
        ]
        for (command, expectedType, expectedFields) in cases {
            let data = try encoder.encode(command)
            let obj = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
            #expect(obj["type"] as? String == expectedType)
            for (key, value) in expectedFields {
                if let boolVal = value as? Bool {
                    #expect(obj[key] as? Bool == boolVal)
                } else if let intVal = value as? Int {
                    #expect(obj[key] as? Int == intVal)
                } else if let strVal = value as? String {
                    #expect(obj[key] as? String == strVal)
                }
            }
        }

        let multiPatch = DjiConfigPatch(
            autoStereoOnDualTx: false,
            autoImport: false,
            primaryTxSlot: 2,
            txSlot: 0,
            txFloat32: true,
            rxChannelMode: "stereo"
        )
        let multiData = try encoder.encode(HostCommand.configureDji(multiPatch))
        let multiObj = try #require(JSONSerialization.jsonObject(with: multiData) as? [String: Any])
        #expect(multiObj["type"] as? String == "configure_dji")
        #expect(multiObj["autoStereoOnDualTx"] as? Bool == false)
        #expect(multiObj["autoImport"] as? Bool == false)
        #expect(multiObj["primaryTxSlot"] as? Int == 2)
        #expect(multiObj["txSlot"] as? Int == 0)
        #expect(multiObj["txFloat32"] as? Bool == true)
        #expect(multiObj["rxChannelMode"] as? String == "stereo")
        #expect(multiObj["micLedOff"] == nil)

        // Legacy snapshot JSON without Wave 3 fields decodes cleanly with safe defaults.
        let legacyJSON = """
        {
          "connected": true,
          "rxCharging": false,
          "audioReady": true,
          "autoImportEnabled": true,
          "transmitters": [
            {
              "slot": 0,
              "connected": true,
              "charging": false,
              "internalRecording": false,
              "float32Recording": true
            }
          ],
          "volumes": [],
          "pendingOutbound": []
        }
        """
        let decoded = try JSONDecoder().decode(DjiSnapshot.self, from: Data(legacyJSON.utf8))
        #expect(decoded.rxChannelMode == nil)
        #expect(decoded.rxSafetyTrack == false)
        #expect(decoded.micLedOff == false)
        #expect(decoded.noiseCancellation == "off")
        #expect(decoded.transmitters.first?.micLedOff == false)
        #expect(decoded.transmitters.first?.noiseCancellation == "off")
        #expect(decoded.transmitters.first?.autoRecordMode == "off")
        #expect(decoded.transmitters.first?.lowBatteryAutoRecord == false)
    }

    @Test("Wave 3 hardware controls round-trip through Rust FFI with read-back truth and anti-loop guard")
    @MainActor
    func hardwareControlsAndAntiLoopRoundTrip() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("koe-w3-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let store = HostSessionStore(workspacePath: root.appendingPathComponent("workspace").path)
        defer { store.shutdown() }

        var flushedHexes: [String] = []
        store.bridgeActions = HostBridgeActions(flushDjiOutbound: { packets in
            flushedHexes.append(contentsOf: packets.map(\.hex))
        })

        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "2CA3:4015", name: "Wireless Mic Rx", transport: "usb", isDefault: true)
        ]))
        store.djiUsbConnected(productID: 0x4015)
        store.djiUsbPacket(hex: Self.makeStatusHex())
        if let clockOut = store.djiSlice.pendingOutbound.first {
            store.djiOutboundAck(upToSeq: clockOut.seq)
        }
        store.pollTimers(elapsedMs: 250)
        flushedHexes.removeAll()

        // Queue Mic LED off (inverted 0x0a -> 0x02) and verify no optimistic toggle before read-back.
        store.configureDji(DjiConfigPatch(micLedOff: true))
        #expect(store.djiSlice.micLedOff == false)
        #expect(flushedHexes.last?.count == 44) // 22-byte DUML frame
        if let out = store.djiSlice.pendingOutbound.first {
            store.djiOutboundAck(upToSeq: out.seq)
        }
        store.pollTimers(elapsedMs: 250)

        // Queue remote start TX1 internal recording (cmd 0x02) -> read-back MUST NOT start QuickNote!
        store.djiAction(.setTxInternalRecording, slot: 0, active: true)
        if let out = store.djiSlice.pendingOutbound.first {
            store.djiOutboundAck(upToSeq: out.seq)
        }
        store.djiUsbPacket(hex: Self.makeStatusHex(
            rxStereo: true,
            rxSafetyTrack: true,
            internalRecording: true,
            float32: true,
            micLedOff: true,
            ncEnabled: true,
            ncStrong: true,
            autoRecordBits: 0x20,
            lowBatteryAutoRecord: true
        ))
        #expect(store.activeCapture == nil)
        #expect(store.djiSlice.rxChannelMode == "stereo")
        #expect(store.djiSlice.rxSafetyTrack == true)
        #expect(store.djiSlice.micLedOff == true)
        #expect(store.djiSlice.noiseCancellation == "strong")
        let tx1 = try #require(store.djiSlice.transmitters.first)
        #expect(tx1.internalRecording == true)
        #expect(tx1.float32Recording == true)
        #expect(tx1.autoRecordMode == "with_rx")
        #expect(tx1.lowBatteryAutoRecord == true)

        #expect(DjiHardwareSettingsSection.channelModeBadge("mono") == "单声道")
        #expect(DjiHardwareSettingsSection.channelModeBadge("stereo") == "双人立体声")
        #expect(DjiHardwareSettingsSection.channelModeBadge("quadraphonic") == "四声道")
        #expect(DjiHardwareSettingsSection.channelModeSelection(for: nil).isEmpty)
        #expect(DjiHardwareSettingsSection.channelModeSelection(for: "mono") == "mono")
        #expect(DjiHardwareSettingsSection.channelModeSelection(for: "stereo") == "stereo")
        #expect(DjiHardwareSettingsSection.channelModeSelection(for: "quadraphonic") == "quadraphonic")

        // Verify RX safety track toggle round-trips via HostSessionStore without optimistic mutation.
        store.pollTimers(elapsedMs: 250)
        flushedHexes.removeAll()
        store.configureDji(DjiConfigPatch(rxSafetyTrack: false))
        #expect(store.djiSlice.rxSafetyTrack == true)
        #expect(flushedHexes.last?.count == 44)
        if let out = store.djiSlice.pendingOutbound.first {
            store.djiOutboundAck(upToSeq: out.seq)
        }
        store.djiUsbPacket(hex: Self.makeStatusHex(rxStereo: false, rxSafetyTrack: false, internalRecording: true))
        #expect(store.djiSlice.rxSafetyTrack == false)
        #expect(store.djiSlice.rxChannelMode == "mono")

        _ = DjiHardwareSettingsSection(store: store, dji: store.djiSlice).body
        _ = DjiDevicePopoverView(store: store).body
        _ = CaptureView(store: store).body
    }
}
