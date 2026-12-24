import KoeAppleCore
import SwiftUI

struct IOSPlayerBarView: View {
    let store: HostSessionStore
    let recordId: String
    @State private var scrubbingMs: Double?

    var body: some View {
        let playback = store.playback
        let nav = store.navigation
        let detail = store.recordDetail.detail
        let joined = detail?.id == recordId && detail?.segments.contains(where: { $0.recordId != nil }) == true
        if playback.asset != nil, let playingId = playback.recordId, nav.detailId == recordId,
           playingId == recordId || (joined && detail?.segments.contains(where: { $0.recordId == playingId }) == true) {
            let scrubber = IOSPlaybackScrubber(draft: $scrubbingMs, positionMs: playback.positionMs) {
                guard store.playback.recordId == playingId else { return }
                store.send(.seek(positionMs: $0))
            }
            VStack(spacing: 8) {
                HStack(spacing: 12) {
                    IOSPlaybackToggle(store: store)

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
                }

                Slider(
                    value: scrubber.value,
                    in: 0...Double(max(nav.detailDurationMs, 1)),
                    onEditingChanged: scrubber.editingChanged
                )
                .tint(IOSColors.brand)
                .accessibilityLabel("播放进度")
                .accessibilityIdentifier("player-seek")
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

    static func miniPlayerRecordID(_ playback: PlaybackSnapshot, visibleRoute: IOSDetailRoute?) -> String? {
        guard playback.asset != nil, let id = playback.recordId, visibleRoute != .record(id) else { return nil }
        return id
    }

    var body: some View {
        if let recordId = Self.miniPlayerRecordID(store.playback, visibleRoute: visibleRoute) {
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
                    Text(record?.title ?? "录音回放")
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
    var detail: RecordDetailSnapshot? = nil

    var body: some View {
        let timed = segment.timed != false
        let enabled = timed && store.navigation.detailId == recordID
        Button {
            guard store.navigation.detailId == recordID else { return }
            if let detail, detail.inputVersion != nil {
                guard store.sendReturningError(detail.openSourceCommand(for: segment)) == nil else { return }
            } else {
                guard segment.recordId == nil, store.sendReturningError(.seek(positionMs: segment.startMs)) == nil else { return }
            }
            let playback = store.playback
            if playback.recordId == (segment.recordId ?? recordID), playback.asset != nil, !playback.isPlaying {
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
