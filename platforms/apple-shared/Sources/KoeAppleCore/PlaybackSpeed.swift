import SwiftUI

public enum PlaybackSpeed: Float, CaseIterable, Sendable, Equatable {
    case x1 = 1.0, x125 = 1.25, x15 = 1.5, x2 = 2.0

    public var label: String {
        switch self {
        case .x1: "1x"
        case .x125: "1.25x"
        case .x15: "1.5x"
        case .x2: "2x"
        }
    }

    public var next: PlaybackSpeed {
        switch self {
        case .x1: .x125
        case .x125: .x15
        case .x15: .x2
        case .x2: .x1
        }
    }

    public static func nearest(_ raw: Float) -> PlaybackSpeed {
        if raw >= x2.rawValue { return .x2 }
        return allCases.min { abs($0.rawValue - raw) < abs($1.rawValue - raw) } ?? .x1
    }
}

@MainActor @Observable
public final class PlaybackPreferences {
    public static let shared = PlaybackPreferences()
    private let defaults: UserDefaults
    private let key: String
    private let changes = NotificationCenter()
    private let speedChanged = Notification.Name("koe.playback.speedChanged")

    public var speed: PlaybackSpeed {
        didSet {
            defaults.set(speed.rawValue, forKey: key)
            if speed != oldValue { changes.post(name: speedChanged, object: nil) }
        }
    }

    public init(defaults: UserDefaults = .standard, key: String = "koe.playback.speed") {
        self.defaults = defaults
        self.key = key
        speed = .nearest(defaults.float(forKey: key))
    }

    public func cycleSpeed() { speed = speed.next }

    public func observeSpeed(_ action: @escaping @MainActor @Sendable () -> Void) -> NotificationToken {
        let token = changes.addObserver(forName: speedChanged, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { action() }
        }
        return NotificationToken(center: changes, token: token)
    }

    public nonisolated static func clampedSeek(positionMs: UInt64, deltaMs: Int64, durationMs: UInt64) -> UInt64 {
        if deltaMs < 0 {
            return min(durationMs, positionMs - min(positionMs, deltaMs.magnitude))
        }
        let position = min(positionMs, durationMs)
        return position + min(UInt64(deltaMs), durationMs - position)
    }
}

public struct WaveformScrubberView: View {
    let peaks: [UInt8]
    let positionMs: UInt64
    let durationMs: UInt64
    @Binding var draft: Double?
    @GestureState private var dragDraft: Double?
    let played: Color
    let unplayed: Color
    let seek: (UInt64) -> Void

    public init(peaks: [UInt8], positionMs: UInt64, durationMs: UInt64, draft: Binding<Double?>,
                played: Color, unplayed: Color, seek: @escaping (UInt64) -> Void) {
        self.peaks = peaks
        self.positionMs = positionMs
        self.durationMs = durationMs
        _draft = draft
        self.played = played
        self.unplayed = unplayed
        self.seek = seek
    }

    var effectiveValue: Double { dragDraft ?? draft ?? Double(min(positionMs, durationMs)) }

    func position(at x: CGFloat, width: CGFloat) -> Double {
        guard width > 0 else { return 0 }
        return min(1, max(0, x / width)) * Double(durationMs)
    }

    private func commit(_ position: Double) {
        draft = nil
        seek(position >= Double(durationMs) ? durationMs : UInt64(position))
    }

    public var body: some View {
        GeometryReader { geometry in
            let width = geometry.size.width
            let progress = effectiveValue / Double(max(1, durationMs))
            Canvas { context, size in
                guard !peaks.isEmpty else { return }
                let count = max(1, Int(size.width / 3))
                let step = size.width / CGFloat(count)
                for index in 0..<count {
                    let start = index * peaks.count / count
                    let end = max(start + 1, (index + 1) * peaks.count / count)
                    let peak = peaks[start..<end].max() ?? 0
                    let height = max(2, size.height * 0.8 * CGFloat(peak) / 255)
                    let center = (CGFloat(index) + 0.5) * step
                    let barWidth = min(3, step * 0.7)
                    let rect = CGRect(x: center - barWidth / 2, y: (size.height - height) / 2,
                                      width: barWidth, height: height)
                    context.fill(Path(roundedRect: rect, cornerRadius: 1),
                                 with: .color(center <= size.width * progress ? played : unplayed))
                }
            }
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 0)
                .updating($dragDraft) { value, state, _ in
                    state = position(at: value.location.x, width: width)
                }
                .onEnded { commit(position(at: $0.location.x, width: width)) })
            .onChange(of: dragDraft) { _, updated in
                draft = updated
            }
        }
        .accessibilityRepresentation {
            Slider(value: Binding(get: { effectiveValue }, set: { commit($0) }), in: 0...Double(max(1, durationMs)))
        }
    }
}
