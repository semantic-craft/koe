import KoeAppleCore
import SwiftUI

struct IOSTodayView: View {
    let store: HostSessionStore
    let onOpenDevice: () -> Void
    let onOpenWorkspace: (IOSModeWorkspaceRoute) -> Void
    var onOpenRecording: (HostCommand) -> Void = { _ in }
    @Environment(DjiStagedVolumeImporter.self) private var importer: DjiStagedVolumeImporter?
    @State private var djiExpanded: Bool?

    var body: some View {
        let today = store.today
        let cards = (today.picker?.cards.isEmpty == false ? today.picker?.cards : nil)
            ?? ModePickerSnapshot.defaultCards

        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                IOSCard {
                    VStack(spacing: 12) {
                        Button(action: onOpenDevice) {
                            IOSRecordingDeviceLabel(
                                title: "安克录音豆",
                                icon: "dot.radiowaves.left.and.right",
                                detail: today.deviceConnected ? "已连接 · 查看或取回录音" : "按键录音，靠近后蓝牙取回"
                            )
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("today-bean-device")

                        if let importer {
                            Divider()
                            IOSDjiImportCard(importer: importer, expanded: $djiExpanded)
                        }
                    }
                }

                recordingSection(today, quickNote: cards.first { $0.id == HostSection.notes.rawValue })

                if today.hasRecordingActions {
                    IOSCard { TodayRecordingActions(today: today, secondary: IOSColors.textSecondary, open: onOpenRecording) }
                }

                IOSCard {
                    VStack(spacing: 10) {
                        ForEach(cards) { card in
                            if card.id != cards.first?.id { Divider() }
                            workspaceRow(card)
                        }
                    }
                }
                Text("共 \(today.recordCount) 条记录  ·  待确认行动 \(today.proposedActionCount) 项")
                    .font(IOSFonts.caption)
                    .foregroundStyle(IOSColors.textMuted)
                    .monospacedDigit()
            }
            .frame(maxWidth: 820)
            .padding(16)
            .frame(maxWidth: .infinity)
        }
        .background(IOSColors.bgPanel)
        .navigationTitle("今天")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func recordingSection(_ today: TodaySlice, quickNote: ModePickerCardSnapshot?) -> some View {
        let capture = store.activeCapture
        return IOSCard {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    Text(capture == nil ? "录音来源" : "本次录音")
                        .font(IOSFonts.headline)
                    Spacer(minLength: 4)
                    IOSCaptureSourceButton(store: store, title: capture?.sourceLabel ?? today.captureSelectedLabel)
                }
                if let capture {
                    if capture.phase == "recording" {
                        HStack(spacing: 12) {
                            if let level = capture.level {
                                ProgressView(value: level)
                                    .tint(IOSColors.live)
                                    .accessibilityLabel("输入电平")
                            }
                            if capture.actions.contains(.end) {
                                IOSPrimaryButton("标记重点", systemImage: "bookmark", isPrimary: false, minimumHeight: 44) {
                                    store.send(.markActiveCapture)
                                }
                                .accessibilityIdentifier("today-mark-highlight")
                            }
                        }
                    }
                } else if let quickNote {
                    IOSPrimaryButton("开始录音", systemImage: "mic.fill", fillsWidth: true, minimumHeight: 46) {
                        store.toggleModeSession(quickNote)
                    }
                    .disabled(!quickNote.canToggleSession || quickNote.isSessionActive)
                    .accessibilityIdentifier("mode-switch-\(quickNote.id)")
                    if !quickNote.canToggleSession {
                        Text(today.captureSelectedSource == "bean" && !today.deviceConnected
                            ? "请先连接安克录音豆，或切换录音来源。"
                            : "暂时无法录音，请检查录音来源和设备状态。")
                            .font(IOSFonts.footnote)
                            .foregroundStyle(IOSColors.textSecondary)
                    }
                }
            }
        }
    }

    private func workspaceRow(_ card: ModePickerCardSnapshot) -> some View {
        let route = workspaceRoute(for: card.id)
        return HStack(spacing: 10) {
            Button {
                onOpenWorkspace(route)
            } label: {
                HStack(spacing: 10) {
                    Image(systemName: HostSection(rawValue: card.id)?.icon ?? "waveform")
                        .foregroundStyle(card.isSessionActive ? IOSColors.brand : IOSColors.accent)
                        .frame(width: 24)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(card.title)
                            .font(IOSFonts.subheadlineSemibold)
                            .foregroundStyle(IOSColors.textPrimary)
                        Text(card.isSessionActive ? card.statusBadge : card.metricText)
                            .font(IOSFonts.caption)
                            .foregroundStyle(card.isSessionActive ? IOSColors.brand : IOSColors.textSecondary)
                            .monospacedDigit()
                    }
                    Spacer(minLength: 4)
                    Image(systemName: "chevron.right")
                        .font(IOSFonts.captionSemibold)
                        .foregroundStyle(IOSColors.textMuted)
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint("打开\(card.title)")
            .accessibilityIdentifier("enter-workspace-\(card.id)")

            if route != .quickNote, !card.isSessionActive, store.activeCapture == nil {
                IOSPrimaryButton("开始", isPrimary: false) {
                    store.toggleModeSession(card)
                }
                .disabled(!card.canToggleSession)
                .accessibilityLabel("开始\(card.title)")
                .accessibilityIdentifier("mode-switch-\(card.id)")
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
}

struct IOSRecordingDeviceLabel: View {
    let title: String
    let icon: String
    let detail: String
    var chevron = "chevron.right"

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: icon)
                .font(IOSFonts.title3)
                .foregroundStyle(IOSColors.accent)
                .frame(width: 38, height: 38)
                .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
            VStack(alignment: .leading, spacing: 3) {
                Text(title)
                    .font(IOSFonts.headline)
                    .foregroundStyle(IOSColors.textPrimary)
                Text(detail)
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
            }
            Spacer(minLength: 4)
            Image(systemName: chevron)
                .font(IOSFonts.captionSemibold)
                .foregroundStyle(IOSColors.textMuted)
        }
        .frame(minHeight: 44)
        .contentShape(Rectangle())
    }
}
