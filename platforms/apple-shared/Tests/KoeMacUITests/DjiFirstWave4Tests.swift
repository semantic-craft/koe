import AVFAudio
import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("DJI-first Wave 4 stereo L/R PCM split, primary TX preference, and dual-TX UI models")
struct DjiFirstWave4Tests {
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

        // Mono buffer must fail closed when stereo split is requested.
        let monoFormat = try #require(
            AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 1, interleaved: false)
        )
        let monoBuffer = try #require(AVAudioPCMBuffer(pcmFormat: monoFormat, frameCapacity: 4))
        monoBuffer.frameLength = 4
        #expect(throws: Error.self) {
            _ = try CapturedPCM.captureStereoSplit(monoBuffer, when: when, expectedSampleRate: 48_000)
        }
    }

    @Test("Wave 4 command encoding, snapshot defaults, and PlaybackLaneSnapshot TX1/TX2 labels")
    func commandEncodingSnapshotCompatibilityAndLaneLabels() throws {
        let encoded = try JSONEncoder().encode(HostCommand.configureDji(DjiConfigPatch(primaryTxSlot: 2)))
        let obj = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        #expect(obj["type"] as? String == "configure_dji")
        #expect(obj["primaryTxSlot"] as? Int == 2)

        // Legacy DjiSnapshot without primaryTxSlot decodes cleanly defaulting to TX1 (1).
        let legacyDji = try JSONDecoder().decode(DjiSnapshot.self, from: Data("{}".utf8))
        #expect(legacyDji.primaryTxSlot == 1)

        // Legacy MicrophoneSnapshot without stereoSplit decodes cleanly defaulting to false.
        let legacyMicJSON = """
        {"recordId":"m1","sessionId":"s1","lane":"microphone","inputId":"in1","phase":"recording","nextSequence":0,"durationMs":0,"epoch":0,"lanes":{}}
        """
        let legacyMic = try JSONDecoder().decode(MicrophoneSnapshot.self, from: Data(legacyMicJSON.utf8))
        #expect(legacyMic.stereoSplit == false)

        // Playback lane display labels cover dji_tx1 and dji_tx2.
        let tx1Lane = PlaybackLaneSnapshot(id: "dji_tx1", available: true, interruption: nil)
        let tx2Lane = PlaybackLaneSnapshot(id: "dji_tx2", available: true, interruption: nil)
        #expect(tx1Lane.label == "DJI TX1")
        #expect(tx2Lane.label == "DJI TX2")
    }

    @Test("HostSessionStore FFI persists primary TX slot selection")
    @MainActor
    func primaryTxSlotPersistsThroughRustFFI() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-w4-swift-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = HostSessionStore(workspacePath: dir.path)
        #expect(store.djiSlice.primaryTxSlot == 1)

        store.configureDji(DjiConfigPatch(primaryTxSlot: 2))
        #expect(store.snapshot.error == nil)
        #expect(store.djiSlice.primaryTxSlot == 2)
    }
}
