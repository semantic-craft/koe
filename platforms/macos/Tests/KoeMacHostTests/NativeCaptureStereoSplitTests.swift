import AVFAudio
import Foundation
import Testing
@testable import KoeAppleCore

@MainActor
@Suite("NativeCapture live RX Stereo L/R split")
struct NativeCaptureStereoSplitTests {
    private static let rxFrameHex =
        "5536043d5a02b4ec005b0303260003000000002080310c0000000000000000000000000000000000030000000000000012000000d290"

    private final class StereoFakeMicrophone: MicrophoneSource, @unchecked Sendable {
        var permissionRequests = 0
        var stereoStartCount = 0
        var monoStartCount = 0
        var stopCount = 0
        var receiveStereo: (@Sendable (CapturedStereoPCM) -> Void)?

        func requestPermission(_ completion: @escaping @Sendable (Bool) -> Void) {
            permissionRequests += 1
            completion(true)
        }

        func start(
            inputID: String,
            expectedSampleRate: UInt32?,
            receive: @escaping @Sendable (CapturedPCM) -> Void,
            failed: @escaping @Sendable (String) -> Void
        ) throws -> UInt32 {
            monoStartCount += 1
            return expectedSampleRate ?? 16_000
        }

        func startStereoSplit(
            inputID: String,
            expectedSampleRate: UInt32?,
            receive: @escaping @Sendable (CapturedStereoPCM) -> Void,
            failed: @escaping @Sendable (String) -> Void
        ) throws -> UInt32 {
            stereoStartCount += 1
            receiveStereo = receive
            return expectedSampleRate ?? 16_000
        }

        func stop() {
            stopCount += 1
            receiveStereo = nil
        }
    }

    private static func makeDualTxStereoHex() -> String {
        let rxBytes = stride(from: 0, to: rxFrameHex.count, by: 2).compactMap { offset -> UInt8? in
            let start = rxFrameHex.index(rxFrameHex.startIndex, offsetBy: offset)
            let end = rxFrameHex.index(start, offsetBy: 2)
            return UInt8(rxFrameHex[start..<end], radix: 16)
        }
        var payload = Array(rxBytes[11..<52])
        payload[10] = (payload[10] & ~0x0c) | 0x04 // Stereo
        for unitMask: UInt8 in [1, 2] {
            var slot = [UInt8](repeating: 0, count: 32)
            slot[0] = 2
            slot[1] = unitMask
            slot[7] = 4 // online, not charging
            payload.append(contentsOf: slot)
        }
        let totalLen = UInt16(payload.count + 13)
        var frame: [UInt8] = [
            0x55,
            UInt8(totalLen & 0xff),
            UInt8((totalLen >> 8) & 0xff) | 0x04,
            0x00,
            0x5a, 0x02, 0x01, 0x00, 0x00, 0x5b, 0x03
        ]
        var crc8: UInt8 = 0x77
        for byte in frame[0..<3] {
            crc8 ^= byte
            for _ in 0..<8 { crc8 = (crc8 & 1) != 0 ? (crc8 >> 1) ^ 0x8c : (crc8 >> 1) }
        }
        frame[3] = crc8
        frame.append(contentsOf: payload)
        var crc16: UInt16 = 0x3692
        for byte in frame {
            crc16 ^= UInt16(byte)
            for _ in 0..<8 { crc16 = (crc16 & 1) != 0 ? (crc16 >> 1) ^ 0x8408 : (crc16 >> 1) }
        }
        frame.append(UInt8(crc16 & 0xff))
        frame.append(UInt8((crc16 >> 8) & 0xff))
        return frame.map { String(format: "%02x", $0) }.joined()
    }

    @Test("NativeCapture uses a single permission + tap to feed dji_tx1 and dji_tx2 mailboxes")
    func nativeCaptureStereoSplitLifecycle() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-w4-cap-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = HostSessionStore(workspacePath: dir.path)
        let fakeMic = StereoFakeMicrophone()
        let baseClock: UInt64 = 1_000_000_000
        let capture = NativeCapture(source: fakeMic, nowNanoseconds: { baseClock })
        capture.store = store

        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "2CA3:4015", name: "Wireless Mic Rx", transport: "usb", isDefault: true)
        ]))
        store.djiUsbConnected(productID: 0x4015)
        store.djiUsbPacket(hex: Self.makeDualTxStereoHex())
        store.startCapture(.quickNote)

        #expect(store.microphone?.stereoSplit == true)
        #expect(store.microphone?.lanes.keys.sorted() == ["dji_tx1", "dji_tx2"])

        capture.apply()
        try await Task.sleep(for: .milliseconds(30))
        capture.apply()

        #expect(fakeMic.permissionRequests == 1)
        #expect(fakeMic.stereoStartCount == 1)
        #expect(fakeMic.monoStartCount == 0)
        #expect(store.microphone?.phase == "recording")

        let receiveStereo = try #require(fakeMic.receiveStereo)
        for idx in 0..<3 {
            let ts = baseClock + UInt64(idx) * 100_000_000
            receiveStereo(CapturedStereoPCM(
                left: CapturedPCM(samples: Array(repeating: 1500, count: 1600), capturedStartNs: ts),
                right: CapturedPCM(samples: Array(repeating: -2500, count: 1600), capturedStartNs: ts)
            ))
        }
        capture.apply()
        #expect(store.microphone?.lanes["dji_tx1"]?.nextSequence == 3)
        #expect(store.microphone?.lanes["dji_tx2"]?.nextSequence == 3)

        let recordId = try #require(store.microphone?.recordId)
        store.performCaptureAction(.end)
        capture.apply()
        #expect(store.microphone == nil)
        #expect(store.snapshot.records.contains(where: { $0.id == recordId }))
    }

    @Test("CapturedPCM.captureStereoSplit separates Left and Right channels with shared host timestamp")
    func stereoPcmSplitPreservesDistinctChannelsAndRejectsMono() throws {
        let format = try #require(
            AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 2, interleaved: false)
        )
        let buffer = try #require(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 8))
        buffer.frameLength = 4
        let channels = try #require(buffer.floatChannelData)
        let leftInput: [Float] = [0.5, -0.5, 1.0, -1.0]
        let rightInput: [Float] = [-0.25, 0.25, 0.0, 0.75]
        for idx in 0..<4 {
            channels[0][idx] = leftInput[idx]
            channels[1][idx] = rightInput[idx]
        }

        let when = AVAudioTime(hostTime: mach_absolute_time())
        let stereo = try CapturedPCM.captureStereoSplit(buffer, when: when, expectedSampleRate: 48_000)
        #expect(stereo.left.capturedStartNs == stereo.right.capturedStartNs)
        #expect(stereo.left.samples == [16383, -16383, 32767, -32767])
        #expect(stereo.right.samples == [-8191, 8191, 0, 24575])

        let monoFormat = try #require(
            AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 1, interleaved: false)
        )
        let monoBuffer = try #require(AVAudioPCMBuffer(pcmFormat: monoFormat, frameCapacity: 4))
        monoBuffer.frameLength = 4
        #expect(throws: Error.self) {
            _ = try CapturedPCM.captureStereoSplit(monoBuffer, when: when, expectedSampleRate: 48_000)
        }
    }
}
