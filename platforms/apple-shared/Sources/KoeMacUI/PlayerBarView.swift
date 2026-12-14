import SwiftUI

public struct PlayerBarView: View {
    let store: HostSessionStore
    @State private var isPlayHovered = false

    public init(store: HostSessionStore) { self.store = store }

    public var body: some View {
        let playback = store.playback
        let nav = store.navigation
        if playback.asset != nil, playback.recordId == nav.detailId {
            HStack(spacing: AppSpacing.md) {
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

                Text(nav.detailTitle ?? "录音")
                    .lineLimit(1)
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(AppColors.textPrimary)
                    .frame(maxWidth: 180, alignment: .leading)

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

                Text(TimeLabel.duration(playback.positionMs))
                    .font(.system(size: AppFontSizes.xs))
                    .monospacedDigit()
                    .foregroundStyle(AppColors.textSecondary)

                Slider(value: Binding(
                    get: { Double(playback.positionMs) },
                    set: { store.send(.seek(positionMs: UInt64($0))) }
                ), in: 0...Double(max(nav.detailDurationMs, 1)))
                    .tint(AppColors.brandAccent)
                    .accessibilityLabel("播放位置")
                    .accessibilityIdentifier(KoeAccessibilityID.Player.seekSlider)
                    .accessibilityValue(TimeLabel.duration(playback.positionMs))

                Text(TimeLabel.duration(nav.detailDurationMs))
                    .font(.system(size: AppFontSizes.xs))
                    .monospacedDigit()
                    .foregroundStyle(AppColors.textSecondary)
            }
            .padding(.horizontal, AppSpacing.page)
            .padding(.vertical, AppSpacing.sm)
            .background(AppColors.surface1)
            .overlay(alignment: .top) { Rectangle().fill(AppColors.border).frame(height: 1) }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier(KoeAccessibilityID.Player.bar)
            .accessibilityValue(playback.isPlaying ? "playing" : "paused")
        }
    }
}
