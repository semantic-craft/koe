import SwiftUI

public struct PlayerBarView: View {
    let store: HostSessionStore
    let preferences: PlaybackPreferences
    @State private var isPlayHovered = false
    @State private var scrubbingMs: Double?

    public init(store: HostSessionStore, preferences: PlaybackPreferences = .shared) {
        self.store = store
        self.preferences = preferences
    }

    private func skipButton(forward: Bool) -> some View {
        let label = forward ? "快进 15 秒" : "后退 15 秒"
        return Button {
            store.send(.seek(positionMs: PlaybackPreferences.clampedSeek(
                positionMs: store.playback.positionMs, deltaMs: forward ? 15_000 : -15_000,
                durationMs: store.navigation.detailDurationMs)))
        } label: {
            Image(systemName: forward ? "goforward.15" : "gobackward.15")
                .frame(width: 24, height: 32)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(label)
        .accessibilityLabel(label)
        .accessibilityIdentifier(forward ? KoeAccessibilityID.Player.skipForwardButton : KoeAccessibilityID.Player.skipBackwardButton)
    }

    public var body: some View {
        let playback = store.playback
        let nav = store.navigation
        if nav.hasPlayableDetailAsset, let playingId = playback.recordId {
            HStack(spacing: AppSpacing.sm) {
                skipButton(forward: false)
                Button { store.send(.playback(isPlaying: !playback.isPlaying)) } label: {
                    Image(systemName: playback.isPlaying ? "pause.fill" : "play.fill")
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textPrimary)
                        .frame(width: 32, height: 32)
                        .background(
                            isPlayHovered ? AppColors.hoverFill : AppColors.bgSubtle,
                            in: Circle()
                        )
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .onHover { hovering in isPlayHovered = hovering }
                .help(playback.isPlaying ? "暂停" : "播放")
                .accessibilityLabel(playback.isPlaying ? "暂停" : "播放")
                .accessibilityIdentifier(KoeAccessibilityID.Player.playPauseButton)
                .accessibilityValue(playback.isPlaying ? "playing" : "paused")

                skipButton(forward: true)

                let title = Text(nav.detailTitle ?? "录音")
                    .lineLimit(1)
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(AppColors.textPrimary)
                    .frame(maxWidth: 180, alignment: .leading)
                if nav.section != "detail" {
                    Button { store.send(.selectRecord(recordId: playingId)) } label: {
                        title.contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("打开正在播放的录音")
                    .accessibilityIdentifier(KoeAccessibilityID.Player.openRecordButton)
                } else {
                    title
                }

                if playback.lanes.count > 1 {
                    Picker("音源", selection: Binding(
                        get: { playback.lane ?? "" },
                        set: { store.send(.selectPlaybackLane(lane: $0)) }
                    )) {
                        ForEach(playback.lanes) { lane in
                            Text(lane.label).tag(lane.id).disabled(!lane.available)
                        }
                    }
                    .labelsHidden()
                    .frame(maxWidth: 130)
                    .accessibilityIdentifier(KoeAccessibilityID.Player.lanePicker)
                    .accessibilityValue(playback.lane ?? "mix")
                }

                Text(TimeLabel.duration(scrubbingMs.map { UInt64($0) } ?? playback.positionMs))
                    .font(.system(size: AppFontSizes.xs))
                    .monospacedDigit()
                    .foregroundStyle(AppColors.textSecondary)

                Group {
                    if let peaks = playback.asset?.waveformPeaks, !peaks.isEmpty {
                        WaveformScrubberView(peaks: peaks, positionMs: playback.positionMs,
                                             durationMs: nav.detailDurationMs, draft: $scrubbingMs,
                                             played: AppColors.brandAccent, unplayed: AppColors.border) {
                            guard store.playback.recordId == playingId else { return }
                            store.send(.seek(positionMs: $0))
                        }
                        .frame(minWidth: 64, minHeight: 32, maxHeight: 32)
                    } else {
                        Slider(value: Binding(
                            get: { Double(playback.positionMs) },
                            set: { store.send(.seek(positionMs: UInt64($0))) }
                        ), in: 0...Double(max(nav.detailDurationMs, 1)))
                        .tint(AppColors.brandAccent)
                    }
                }
                .accessibilityLabel("播放位置")
                .accessibilityIdentifier(KoeAccessibilityID.Player.seekSlider)

                Text(TimeLabel.duration(nav.detailDurationMs))
                    .font(.system(size: AppFontSizes.xs))
                    .monospacedDigit()
                    .foregroundStyle(AppColors.textSecondary)

                let currentSpeed = PlaybackSpeed.nearest(playback.rate)
                Button {
                    let next = currentSpeed.next
                    preferences.speed = next
                    store.send(.setPlaybackRate(rate: next.rawValue))
                } label: {
                    Text(currentSpeed.label)
                        .font(.system(size: AppFontSizes.xs, weight: .medium))
                        .frame(width: 44, height: 24)
                        .background(AppColors.bgSubtle, in: Capsule())
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("切换播放速度")
                .accessibilityIdentifier(KoeAccessibilityID.Player.speedButton)
            }
            .padding(.horizontal, AppSpacing.page)
            .padding(.vertical, AppSpacing.sm)
            .background(AppColors.surface1)
            .overlay(alignment: .top) { Rectangle().fill(AppColors.border).frame(height: 1) }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier(KoeAccessibilityID.Player.bar)
            .onAppear { preferences.restoreIfNeeded(to: store) }
            .onDisappear { scrubbingMs = nil }
        }
    }
}
