import AppKit
import AVFoundation
import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@MainActor
struct PlayerBarTests {
    @Test("The off-page player changes speed via Rust and opens the playing record")
    func openPlayingRecord() async throws {
        MacAXTestSupport.ensureAppLaunched()
        let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let wavURL = root.appendingPathComponent("meeting.wav")
        let format = try #require(AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000,
                                                channels: 1, interleaved: true))
        do {
            let file = try AVAudioFile(forWriting: wavURL, settings: format.settings,
                                       commonFormat: .pcmFormatInt16, interleaved: true)
            let pcm = try #require(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 32_000))
            pcm.frameLength = pcm.frameCapacity
            pcm.int16ChannelData?[0].update(repeating: 1024, count: Int(pcm.frameLength))
            try file.write(from: pcm)
        }
        let store = HostSessionStore(workspacePath: root.path)
        defer { store.shutdown() }
        store.send(.importFile(path: wavURL.path))
        let id = try #require(store.snapshot.detail?.id)
        store.send(.navigate(section: "records"))
        try #require(store.navigation.section == "records")
        try #require(store.navigation.hasPlayableDetailAsset)
        try #require(store.playback.asset?.waveformPeaks.isEmpty == false)
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let preferences = PlaybackPreferences(defaults: defaults)
        let bar = PlayerBarView(store: store, preferences: preferences)
        let (window, host) = MacAXTestSupport.makeOffscreenWindow(rootView: bar)
        defer { MacAXTestSupport.tearDownWindow(window) }
        let play = try await MacAXTestSupport.waitForAXNode(host: host, identifier: KoeAccessibilityID.Player.playPauseButton)
        #expect(play.enabled == true)
        let ids = KoeAccessibilityID.Player.self
        for id in [ids.skipBackwardButton, ids.skipForwardButton, ids.seekSlider] {
            _ = try await MacAXTestSupport.waitForAXNode(host: host, identifier: id)
        }
        let speed = try await MacAXTestSupport.waitForAXNode(host: host, identifier: ids.speedButton)
        #expect(MacAXTestSupport.pressElement(pid: getpid(), identifier: speed.identifier))
        #expect(preferences.speed == .x125)
        #expect(store.playback.rate == 1.25)
        let title = try await MacAXTestSupport.waitForAXNode(host: host, identifier: ids.openRecordButton)
        #expect(MacAXTestSupport.pressElement(pid: getpid(), identifier: title.identifier))
        #expect(store.navigation.section == "detail")
        #expect(store.navigation.detailId == id)
    }

    @Test func waveformRendersPlayedAndRemainingPeaks() throws {
        let waveform = WaveformScrubberView(peaks: [255, 20, 255, 20], positionMs: 500, durationMs: 1000,
                                            draft: .constant(nil), played: .red, unplayed: .blue) { _ in }
        let renderer = ImageRenderer(content: waveform.frame(width: 120, height: 32))
        let bitmap = NSBitmapImageRep(cgImage: try #require(renderer.cgImage))
        let left = try #require(bitmap.colorAt(x: 16, y: 16)?.usingColorSpace(.sRGB))
        let right = try #require(bitmap.colorAt(x: 76, y: 16)?.usingColorSpace(.sRGB))
        #expect(left.redComponent > left.blueComponent)
        #expect(right.blueComponent > right.redComponent)
        #expect(bitmap.colorAt(x: 16, y: 8)?.alphaComponent == 1)
        #expect(bitmap.colorAt(x: 46, y: 8)?.alphaComponent == 0)
        #expect(waveform.position(at: -5, width: 120) == 0)
        #expect(waveform.position(at: 30, width: 120) == 250)
        #expect(waveform.position(at: 125, width: 120) == 1000)
    }
}
