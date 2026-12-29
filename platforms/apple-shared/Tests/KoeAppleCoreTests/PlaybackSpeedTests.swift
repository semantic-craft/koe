import AVFoundation
import Testing
@testable import KoeAppleCore

@MainActor
struct PlaybackSpeedTests {
    @Test func cyclePersistsInInjectedDefaults() throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let preferences = PlaybackPreferences(defaults: defaults)
        #expect(preferences.speed == .x1)
        for label in ["1.25x", "1.5x", "2x", "1x"] {
            preferences.cycleSpeed()
            #expect(preferences.speed.label == label)
            #expect(PlaybackPreferences(defaults: defaults).speed.label == label)
        }
        defaults.set(1.45, forKey: "test")
        #expect(PlaybackPreferences(defaults: defaults, key: "test").speed == .x15)
        #expect(defaults.float(forKey: "koe.playback.speed") == 1)
        #expect(PlaybackSpeed.nearest(-1) == .x1)
        #expect(PlaybackSpeed.nearest(3) == .x2)
        #expect(PlaybackSpeed.nearest(.nan) == .x1)
    }

    @Test func seekClampsAfterApplyingDeltaWithoutOverflow() {
        let seek = PlaybackPreferences.clampedSeek
        #expect(seek(5_000, -15_000, 30_000) == 0)
        #expect(seek(20_000, 15_000, 30_000) == 30_000)
        #expect(seek(40_000, -15_000, 31_234) == 25_000)
        #expect(seek(10_000, 15_000, 60_000) == 25_000)
        #expect(seek(1, 0, 0) == 0)
        #expect(seek(.max, .max, .max) == .max)
        #expect(seek(.max, .min, .max) == UInt64(Int64.max))
        #expect(seek(0, .min, .max) == 0)
    }

    @Test func readyPlayerTracksSpeedWithoutRestartingPausedAudio() async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let preferences = PlaybackPreferences(defaults: defaults)
        preferences.speed = .x15
        let root = URL.temporaryDirectory.appendingPathComponent(suite)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let url = root.appendingPathComponent("silence.wav")
        let format = try #require(AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000,
                                               channels: 1, interleaved: true))
        do {
            let file = try AVAudioFile(forWriting: url, settings: format.settings,
                                       commonFormat: .pcmFormatInt16, interleaved: true)
            let pcm = try #require(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 64_000))
            pcm.frameLength = pcm.frameCapacity
            pcm.int16ChannelData?[0].update(repeating: 0, count: Int(pcm.frameLength))
            try file.write(from: pcm)
        }
        let store = HostSessionStore(workspacePath: root.path)
        defer { store.shutdown() }
        store.send(.importFile(path: url.path))
        store.send(.playback(isPlaying: true))
        try #require(store.playback.isPlaying)
        let player = AVPlayer()
        player.isMuted = true
        let playback = NativePlayback(player: player, preferences: preferences)
        playback.store = store
        defer { playback.stop() }
        playback.tick()
        let deadline = ContinuousClock.now + .seconds(5)
        while player.rate == 0, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
            playback.tick()
        }
        try #require(player.currentItem?.status == .readyToPlay)
        #expect(player.rate == 1.5)
        preferences.cycleSpeed()
        #expect(player.rate == 2)
        store.send(.playback(isPlaying: false))
        playback.tick()
        preferences.cycleSpeed()
        #expect(player.rate == 0)
    }
}
