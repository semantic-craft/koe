import KoeAppleCore
import SwiftUI

struct IOSTodayView: View {
    let store: HostSessionStore
    @Environment(DjiStagedVolumeImporter.self) private var importer: DjiStagedVolumeImporter?
    let onOpenWorkspace: (IOSModeWorkspaceRoute) -> Void

    var body: some View {
        let today = store.today
        let cards = (today.picker?.cards.isEmpty == false ? today.picker?.cards : nil)
            ?? ModePickerSnapshot.defaultCards

        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                headerSection(today)
                if let importer, importer.rememberedCount > 0 || importer.busy || !importer.message.isEmpty {
                    IOSDjiImportShortcut(importer: importer)
                }
                IOSQuickNoteComposer(store: store)
                VStack(spacing: 12) {
                    ForEach(cards) { card in
                        modeCard(card)
                    }
                }
            }
            .frame(maxWidth: 820)
            .padding(16)
            .frame(maxWidth: .infinity)
        }
        .background(IOSColors.bgPanel)
        .navigationTitle("今天")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func headerSection(_ today: TodaySlice) -> some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 4) {
                    Text("模式选择")
                        .font(IOSFonts.title3)
                        .foregroundStyle(IOSColors.textPrimary)
                    IOSInfoTip(
                        "三种模式共享本地录音与转写引擎，按场景独立组织内容。进入工作区不会自动开始录音。",
                        title: "模式说明"
                    )
                    Spacer(minLength: 4)
                    IOSCaptureSourceButton(store: store, title: today.picker?.sourceBadge ?? today.captureSelectedBadge)
                }
                Text(today.picker?.sourceLabel ?? today.captureSelectedLabel)
                    .font(IOSFonts.subheadlineMedium)
                    .foregroundStyle(IOSColors.textSecondary)
                Text("共 \(today.recordCount) 条记录  ·  待确认行动 \(today.proposedActionCount) 项")
                    .font(IOSFonts.caption)
                    .foregroundStyle(IOSColors.textMuted)
                    .monospacedDigit()
            }
        }
    }

    private func modeCard(_ card: ModePickerCardSnapshot) -> some View {
        let route = workspaceRoute(for: card.id)
        let iconName = HostSection(rawValue: card.id)?.icon ?? "waveform"
        return IOSCard(borderColor: card.isSessionActive ? IOSColors.live.opacity(0.4) : IOSColors.border) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 12) {
                    Image(systemName: iconName)
                        .font(IOSFonts.headline)
                        .foregroundStyle(card.isSessionActive ? IOSColors.live : IOSColors.accent)
                        .frame(width: 38, height: 38)
                        .background(
                            card.isSessionActive ? IOSColors.brandSoft : IOSColors.bgSubtle,
                            in: RoundedRectangle(cornerRadius: IOSRadii.control)
                        )

                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 6) {
                            Text(card.title)
                                .font(IOSFonts.headline)
                                .foregroundStyle(IOSColors.textPrimary)
                            IOSBadge(
                                card.statusBadge,
                                tint: card.isSessionActive ? IOSColors.brand : IOSColors.textSecondary
                            )
                        }
                        Text(card.metricText)
                            .font(IOSFonts.caption)
                            .foregroundStyle(IOSColors.textMuted)
                            .monospacedDigit()
                            .lineLimit(1)
                    }

                    Spacer(minLength: 4)
                }

                Text(card.subtitle)
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
                    .lineLimit(2)

                HStack(spacing: 10) {
                    HStack(spacing: 8) {
                        Toggle(
                            "\(card.title)录音开关",
                            isOn: Binding(
                                get: { card.isSessionActive },
                                set: { _ in store.toggleModeSession(card) }
                            )
                        )
                        .labelsHidden()
                        .tint(IOSColors.brand)
                        .disabled(!card.canToggleSession)
                        .accessibilityIdentifier("mode-switch-\(card.id)")

                        Text(card.isSessionActive ? "录音中" : "待机")
                            .font(IOSFonts.footnoteMedium)
                            .foregroundStyle(card.isSessionActive ? IOSColors.brand : IOSColors.textSecondary)
                            .accessibilityHidden(true)
                    }

                    Spacer(minLength: 8)

                    IOSPrimaryButton(
                        "进入工作区",
                        systemImage: "arrow.right",
                        isPrimary: card.isSessionActive,
                        trailingImage: true
                    ) {
                        onOpenWorkspace(route)
                    }
                    .accessibilityIdentifier("enter-workspace-\(card.id)")
                }
            }
        }
    }

    private func workspaceRoute(for cardId: String) -> IOSModeWorkspaceRoute {
        switch cardId {
        case HostSection.allDay.rawValue: .allDay
        case HostSection.liveMinutes.rawValue: .liveMinutes
        default: .quickNote
        }
    }

    static func submitQuickNote(draft: inout String, store: HostSessionStore) {
        let trimmed = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let title = String(trimmed.prefix(24))
        if store.sendReturningError(.createNote(title: title, text: trimmed, stayOnPage: true)) == nil {
            draft = ""
        }
    }
}
