import KoeMacUI
import SwiftUI
import Testing
@testable import Koe

struct KoeCommandShortcutTests {
    private typealias Actions = KoeCommandShortcutActions

    @Test("Command 1 through 5 navigate in sidebar order")
    func navigation() {
        let items = Actions.navigation
        #expect(items.map(\.key) == [KeyEquivalent("1"), "2", "3", "4", "5"])
        #expect(items.map(\.title) == ["今天", "记录", "行动与记忆", "问 AI", "设置"])
        let expected = ["today", "records", "tasks", "ask", "settings"].map { HostCommand.navigate(section: $0) }
        #expect(items.map(\.command) == expected)
    }

    @Test("Highlight is available only while recording")
    func mark() {
        #expect(Actions.mark(phase: "recording") == HostCommand.markActiveCapture)
        for phase in [nil, "preparing", "paused", "stopping", "failed"] {
            #expect(Actions.mark(phase: phase) == nil)
        }
    }

    @Test("Playback requires a playable detail asset and toggles the current state")
    func playback() {
        for action in [Actions.Playback.toggle, .backward, .forward] {
            #expect(action.command(playable: false, isPlaying: false, positionMs: 0, durationMs: 100) == nil)
        }
        for playing in [true, false] {
            let result = Actions.Playback.toggle.command(playable: true, isPlaying: playing, positionMs: 0, durationMs: 100)
            #expect(result == HostCommand.playback(isPlaying: !playing))
        }
    }

    @Test("Fifteen-second skips stay inside the recording without unsigned overflow")
    func seek() {
        func skip(_ action: Actions.Playback, from position: UInt64, duration: UInt64 = 60_000) -> HostCommand? {
            action.command(playable: true, isPlaying: true, positionMs: position, durationMs: duration)
        }
        #expect(skip(.backward, from: 30_001) == .seek(positionMs: 15_001))
        #expect(skip(.forward, from: 30_001) == .seek(positionMs: 45_001))
        #expect(skip(.backward, from: 12) == .seek(positionMs: 0))
        #expect(skip(.forward, from: 59_999) == .seek(positionMs: 60_000))
        #expect(skip(.forward, from: 0, duration: 0) == .seek(positionMs: 0))
        #expect(skip(.backward, from: 90_000) == .seek(positionMs: 60_000))
        #expect(skip(.forward, from: .max - 1, duration: .max) == .seek(positionMs: .max))
    }
}
