import AppKit
import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@MainActor
struct PlayerBarTests {
    @Test("The off-page player changes speed and opens the playing record")
    func openPlayingRecord() async throws {
        MacAXTestSupport.ensureAppLaunched()
        let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let store = HostSessionStore(workspacePath: root.path)
        defer { store.shutdown(); try? FileManager.default.removeItem(at: root) }
        store.send(.createNote(title: "周一项目例会及后续安排", text: "Audio", stayOnPage: false))
        let id = try #require(store.snapshot.detail?.id)
        var json = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(store.snapshot)) as? [String: Any])
        store.send(.navigate(section: "records"))
        try #require(store.navigation.section == "records")
        json["section"] = store.navigation.section
        json["playback"] = [
            "recordId": id, "positionMs": 10_000, "isPlaying": true,
            "asset": ["audioPath": "fixture.wav", "durationNs": 40_000_000_000,
                      "segments": [], "waveformPeaks": (0..<120).map { ($0 * 77 + $0 * $0) % 256 }]
        ] as [String: Any]
        let data = try JSONSerialization.data(withJSONObject: json)
        try #require(store.loadDebugSnapshotFixtureJSON(String(decoding: data, as: UTF8.self), resumeLiveOnCommand: true))
        try #require(store.navigation.hasPlayableDetailAsset)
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
