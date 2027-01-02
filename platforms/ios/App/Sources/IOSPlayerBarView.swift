import KoeAppleCore
import SwiftUI

struct IOSPlayerBarView: View {
    let store: HostSessionStore
    let recordId: String
    var preferences: PlaybackPreferences = .shared
    @State private var scrubbingMs: Double?

    private func skipButton(forward: Bool) -> some View {
        Button {
            store.send(.seek(positionMs: PlaybackPreferences.clampedSeek(
                positionMs: store.playback.positionMs, deltaMs: forward ? 15_000 : -15_000,
                durationMs: store.navigation.detailDurationMs)))
        } label: {
            Image(systemName: forward ? "goforward.15" : "gobackward.15")
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(forward ? "快进 15 秒" : "后退 15 秒")
        .accessibilityIdentifier(forward ? "player-skip-forward" : "player-skip-backward")
    }

    var body: some View {
        let playback = store.playback
        let nav = store.navigation
        let detail = store.recordDetail.detail
        let joined = detail?.id == recordId && detail?.segments.contains(where: { $0.recordId != nil }) == true
        if nav.hasPlayableDetailAsset, nav.detailId == recordId, let playingId = playback.recordId {
            let scrubber = IOSPlaybackScrubber(draft: $scrubbingMs, positionMs: playback.positionMs) {
                guard store.playback.recordId == playingId else { return }
                store.send(.seek(positionMs: $0))
            }
            VStack(spacing: 8) {
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(joined ? "当前片段回放" : (nav.detailTitle ?? "录音回放"))
                            .font(IOSFonts.footnoteSemibold)
                            .foregroundStyle(IOSColors.textPrimary)
                            .lineLimit(1)
                        HStack(spacing: 6) {
                            Text(TimeLabel.duration(UInt64(scrubber.value.wrappedValue)))
                                .monospacedDigit()
                            Text("/")
                            Text(TimeLabel.duration(nav.detailDurationMs))
                                .monospacedDigit()
                        }
                        .font(IOSFonts.caption)
                        .foregroundStyle(IOSColors.textMuted)
                    }

                    Spacer(minLength: 4)

                    if playback.lanes.count > 1 {
                        Menu {
                            ForEach(playback.lanes) { lane in
                                Button(lane.label) {
                                    store.send(.selectPlaybackLane(lane: lane.id))
                                }
                                .disabled(!lane.available)
                            }
                        } label: {
                            IOSBadge(
                                playback.lanes.first(where: { $0.id == playback.lane })?.label ?? "音源",
                                tint: IOSColors.textSecondary
                            )
                        }
                    }

                    let currentSpeed = PlaybackSpeed.nearest(playback.rate)
                    Button {
                        let next = currentSpeed.next
                        preferences.speed = next
                        store.send(.setPlaybackRate(rate: next.rawValue))
                    } label: {
                        Text(currentSpeed.label)
                            .font(IOSFonts.captionSemibold)
                            .foregroundStyle(IOSColors.brand)
                            .frame(minWidth: 52, minHeight: 28)
                            .background(IOSColors.brandSoft, in: Capsule())
                            .frame(minHeight: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("player-speed-button")
                }

                HStack(spacing: 4) {
                    skipButton(forward: false)
                    IOSPlaybackToggle(store: store)
                    skipButton(forward: true)
                    Group {
                        if let peaks = playback.asset?.waveformPeaks, !peaks.isEmpty {
                            WaveformScrubberView(peaks: peaks, positionMs: playback.positionMs,
                                                 durationMs: nav.detailDurationMs, draft: $scrubbingMs,
                                                 played: IOSColors.brand, unplayed: IOSColors.border,
                                                 seek: scrubber.seek)
                                .frame(height: 44)
                        } else {
                            Slider(value: scrubber.value, in: 0...Double(max(nav.detailDurationMs, 1)),
                                   onEditingChanged: scrubber.editingChanged)
                                .tint(IOSColors.brand)
                        }
                    }
                    .accessibilityLabel("播放进度")
                    .accessibilityIdentifier("player-seek")
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            .iosChromeSurface(IOSColors.surface1)
            .overlay(alignment: .top) {
                Rectangle()
                    .fill(IOSColors.border)
                    .frame(height: 0.5)
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("ios-player-bar")
            .onAppear { preferences.restoreIfNeeded(to: store) }
            .onDisappear { scrubbingMs = nil }
        }
    }
}

@MainActor
struct IOSPlaybackScrubber {
    let draft: Binding<Double?>
    let positionMs: UInt64
    let seek: (UInt64) -> Void

    var value: Binding<Double> {
        let draft = self.draft
        let positionMs = self.positionMs
        return Binding(get: { draft.wrappedValue ?? Double(positionMs) }, set: { draft.wrappedValue = $0 })
    }

    func editingChanged(_ editing: Bool) {
        guard !editing, let position = draft.wrappedValue else { return }
        draft.wrappedValue = nil
        seek(UInt64(position))
    }
}

private struct IOSPlaybackToggle: View {
    let store: HostSessionStore

    var body: some View {
        let playback = store.playback
        Button {
            store.send(.playback(isPlaying: !playback.isPlaying))
        } label: {
            Image(systemName: playback.isPlaying ? "pause.fill" : "play.fill")
                .font(IOSFonts.footnoteSemibold)
                .foregroundStyle(IOSColors.onAccent)
                .frame(width: 34, height: 34)
                .background(IOSColors.accent, in: Circle())
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(playback.isPlaying ? "暂停播放" : "开始播放")
        .accessibilityIdentifier("player-toggle-button")
    }
}

struct IOSMiniPlayerBar: View {
    let store: HostSessionStore
    let visibleRoute: IOSDetailRoute?
    let openRecord: (String) -> Void

    static func miniPlayerRecordID(_ navigation: NavigationChromeSlice, visibleRoute: IOSDetailRoute?) -> String? {
        let visibleId: String? = if case .record(let id) = visibleRoute { id } else { nil }
        return navigation.miniPlayerRecordId(visibleRecordId: visibleId)
    }

    var body: some View {
        if let recordId = Self.miniPlayerRecordID(store.navigation, visibleRoute: visibleRoute) {
            bar(for: recordId)
        }
    }

    private func bar(for recordId: String) -> some View {
        let playback = store.playback
        let record = store.records.first { $0.id == recordId }
        let duration = max(record?.durationMs ?? 0, UInt64(max(0, playback.asset?.durationNs ?? 0) / 1_000_000))
        return HStack(spacing: 6) {
            IOSPlaybackToggle(store: store)
            Button { openRecord(recordId) } label: {
                HStack(spacing: 8) {
                    Text(record?.displayTitle ?? record?.title ?? "录音回放")
                        .font(IOSFonts.footnoteMedium)
                        .foregroundStyle(IOSColors.textPrimary)
                        .lineLimit(1)
                    Spacer()
                    Text("\(TimeLabel.duration(playback.positionMs)) / \(TimeLabel.duration(duration))")
                        .font(IOSFonts.caption)
                        .foregroundStyle(IOSColors.textMuted)
                        .monospacedDigit()
                    Image(systemName: "chevron.right")
                        .font(IOSFonts.captionSemibold)
                        .foregroundStyle(IOSColors.textMuted)
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("mini-player-open-record")
        }
        .padding(.leading, 4)
        .padding(.trailing, 12)
        .padding(.vertical, 2)
        .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
        .overlay(
            RoundedRectangle(cornerRadius: IOSRadii.card)
                .stroke(IOSColors.border, lineWidth: 1)
        )
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("ios-mini-player")
    }
}

struct IOSSegmentPlaybackButton: View {
    let store: HostSessionStore
    let recordID: String
    let segment: SegmentSnapshot
    var detail: RecordDetailSnapshot?

    var body: some View {
        let timed = segment.timed != false
        let enabled = segment.canReplay && store.navigation.detailId == recordID
        Button {
            guard segment.canReplay, store.navigation.detailId == recordID else { return }
            if let detail, detail.inputVersion != nil {
                guard store.sendReturningError(detail.openSourceCommand(for: segment)) == nil else { return }
            } else {
                guard segment.recordId == nil, store.sendReturningError(.seek(positionMs: segment.startMs)) == nil else { return }
            }
            let playback = store.playback
            if playback.recordId == (segment.recordId ?? recordID), playback.canRequestPlayback, !playback.isPlaying {
                store.send(.playback(isPlaying: true))
            }
        } label: {
            Text(timed ? TimeLabel.duration(segment.startMs) : "无时码")
                .font(IOSFonts.captionSemibold)
                .monospacedDigit()
                .foregroundStyle(enabled ? IOSColors.brand : IOSColors.textMuted)
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(
                    enabled ? IOSColors.brandSoft : IOSColors.bgSubtle,
                    in: Capsule()
                )
                .frame(minWidth: 44, minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!enabled)
        .accessibilityIdentifier("segment-time-\(segment.id)")
    }
}
