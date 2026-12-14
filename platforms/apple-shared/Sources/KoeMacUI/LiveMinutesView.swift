import SwiftUI

public struct LiveMinutesView: View {
    public let store: HostSessionStore
    private let onExportWorkspace: (WorkspaceExportRequest) -> Void

    @State private var includeAnalysis = true
    @State private var includeSources = true
    @State private var showExportPopover = false

    public init(
        store: HostSessionStore,
        onExportWorkspace: @escaping (WorkspaceExportRequest) -> Void = { _ in }
    ) {
        self.store = store
        self.onExportWorkspace = onExportWorkspace
    }

    private var lm: LiveMinutesWorkspaceSnapshot {
        store.liveMinutesWorkspace
    }

    private var activeActions: [CaptureAction] {
        guard lm.isActive else { return [] }
        let actions = store.activeCaptureActions
        return actions.isEmpty ? [.end] : actions
    }

    public var body: some View {
        GeometryReader { proxy in
            let contentWidth = max(0, min(proxy.size.width - AppSpacing.page * 2, 1180))
            ScrollView {
                VStack(alignment: .leading, spacing: AppSpacing.xl) {
                    headerAndControlStrip

                    if let recordId = lm.selectedRecordId {
                        selectedMeetingActionStrip(recordId: recordId)
                    }

                    LiveMinutesCoverageSlotView(store: store)

                    if !lm.isActive && !lm.pastMeetings.isEmpty {
                        pastMeetingsStrip
                    }

                    if !lm.isActive && lm.selectedRecordId == nil && lm.pastMeetings.isEmpty {
                        KoeCard {
                            EmptyState(
                                icon: CaptureMode.meeting.icon,
                                title: "暂无进行中或往期会议",
                                detail: "开启实时纪要后，这里会并排呈现实时转写与有原文依据的结构化纪要。"
                            )
                        }
                    } else {
                        LiveMinutesSplitBody(lm: lm, store: store, availableWidth: contentWidth)
                    }
                }
                .padding(AppSpacing.page)
                .frame(maxWidth: 1180, alignment: .leading)
                .frame(maxWidth: .infinity, alignment: .center)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.page)
    }

    private var headerAndControlStrip: some View {
        HStack(alignment: .top, spacing: AppSpacing.lg) {
            VStack(alignment: .leading, spacing: AppSpacing.sm) {
                PageHeading(
                    title: "实时纪要",
                    subtitle: "会议与深度讨论期间并排对照实时原文与有据纪要，结束后保留完整纪要与行动。"
                )
                HStack(spacing: AppSpacing.sm) {
                    KoeBadge(lm.sourceLabel, tint: AppColors.textSecondary)
                    HStack(spacing: 5) {
                        if lm.isActive {
                            Circle().fill(AppColors.brandLive).frame(width: 6, height: 6)
                        }
                        Text(lm.phaseBadgeLabel)
                            .font(.system(size: AppFontSizes.xs, weight: .medium))
                            .foregroundStyle(lm.isActive ? AppColors.brandAccent : AppColors.textSecondary)
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(
                        (lm.isActive ? AppColors.brandAccent : AppColors.textSecondary).opacity(0.12),
                        in: RoundedRectangle(cornerRadius: AppRadii.control)
                    )
                    if let capture = store.activeCapture, lm.isActive {
                        Text(TimeLabel.duration(capture.durationMs))
                            .font(.system(size: AppFontSizes.xs, weight: .medium))
                            .foregroundStyle(AppColors.textSecondary)
                            .monospacedDigit()
                        if let level = capture.level {
                            ProgressView(value: level)
                                .tint(AppColors.brandLive)
                                .frame(width: 56)
                                .accessibilityLabel("麦克风电平")
                        }
                    }
                }
            }
            Spacer(minLength: AppSpacing.md)
            HStack(spacing: AppSpacing.sm) {
                if !lm.isActive {
                    KoeActionButton("开始实时纪要", systemImage: CaptureMode.meeting.icon, isPrimary: true) {
                        store.startCapture(.meeting, stayOnPage: true)
                    }
                    .disabled(!lm.canStart)
                    .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.startButton)
                    .accessibilityValue("idle")
                } else {
                    if store.activeCapture?.phase == "recording" {
                        KoeActionButton("标记重点", systemImage: "bookmark") {
                            store.send(.markActiveCapture)
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.markHighlightButton)
                    }
                    ForEach(activeActions, id: \.self) { action in
                        KoeActionButton(
                            actionLabel(action),
                            systemImage: actionIcon(action),
                            isPrimary: action == .end || action == .resume
                        ) {
                            store.performCaptureAction(action)
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.actionButton(action.rawValue))
                        .accessibilityValue(store.activeCapture?.phase ?? "recording")
                    }
                }
            }
        }
    }

    private func selectedMeetingActionStrip(recordId: String) -> some View {
        KoeCard {
            VStack(alignment: .leading, spacing: AppSpacing.md) {
                HStack(spacing: AppSpacing.sm) {
                    Text(lm.selectedTitle ?? "当前会议")
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineLimit(1)
                    if lm.minutesStale {
                        KoeBadge("原文已改，待更新", tint: AppColors.warning)
                    }
                    Spacer(minLength: AppSpacing.sm)
                }

                HStack(spacing: AppSpacing.sm) {
                    KoeActionButton(
                        lm.liveSections.isEmpty && lm.finalSections.isEmpty ? "生成完整纪要" : "重新整理",
                        systemImage: "arrow.clockwise"
                    ) {
                        store.send(.summarize(recordId: recordId))
                    }
                    .disabled(!lm.canSummarize)
                    .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.summarizeButton)

                    KoeActionButton("问本场会议", systemImage: "bubble.left.and.text.bubble.right") {
                        store.send(.setAskScope(scope: "record", recordId: recordId))
                        store.send(.navigate(section: "ask"))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.askButton)

                    KoeActionButton("完整校对与播放", systemImage: "slider.horizontal.below.rectangle") {
                        store.send(.selectRecord(recordId: recordId))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.openDetailButton)

                    Spacer(minLength: AppSpacing.sm)

                    KoeActionButton("导出纪要", systemImage: "square.and.arrow.up") {
                        showExportPopover.toggle()
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.exportButton)
                    .popover(isPresented: $showExportPopover, arrowEdge: .bottom) {
                        VStack(alignment: .leading, spacing: AppSpacing.md) {
                            Text("导出会议纪要")
                                .font(.system(size: AppFontSizes.sm, weight: .semibold))
                                .foregroundStyle(AppColors.textPrimary)
                            Toggle("附带 AI 整理", isOn: $includeAnalysis)
                                .font(.system(size: AppFontSizes.xs))
                                .toggleStyle(.checkbox)
                                .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.exportIncludeAnalysisToggle)
                                .accessibilityValue(includeAnalysis ? "enabled" : "disabled")
                            Toggle("附带来源标签", isOn: $includeSources)
                                .font(.system(size: AppFontSizes.xs))
                                .toggleStyle(.checkbox)
                                .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.exportIncludeSourcesToggle)
                                .accessibilityValue(includeSources ? "enabled" : "disabled")
                            HStack {
                                Spacer()
                                KoeActionButton("导出 Markdown", systemImage: "square.and.arrow.up", isPrimary: true) {
                                    showExportPopover = false
                                    onExportWorkspace(
                                        WorkspaceExportRequest.forMeeting(
                                            recordId: recordId,
                                            title: lm.selectedTitle,
                                            includeAnalysis: includeAnalysis,
                                            includeSources: includeSources
                                        )
                                    )
                                }
                                .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.exportConfirmButton)
                            }
                        }
                        .padding(AppSpacing.lg)
                        .frame(width: 240)
                        .background(AppColors.surfaceElevated)
                        .foregroundStyle(AppColors.textPrimary)
                        .tint(AppColors.brandAccent)
                    }
                }
            }
        }
    }

    private var pastMeetingsStrip: some View {
        VStack(alignment: .leading, spacing: AppSpacing.sm) {
            Text("往期会议")
                .font(.system(size: AppFontSizes.sm, weight: .semibold))
                .foregroundStyle(AppColors.textSecondary)

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: AppSpacing.md) {
                    ForEach(lm.pastMeetings) { meeting in
                        let selected = lm.selectedRecordId == meeting.id
                        Button {
                            store.send(.selectLiveMinutesRecord(recordId: meeting.id))
                        } label: {
                            VStack(alignment: .leading, spacing: AppSpacing.xs) {
                                HStack(spacing: 6) {
                                    Text(meeting.title)
                                        .font(.system(size: AppFontSizes.sm, weight: selected ? .semibold : .medium))
                                        .foregroundStyle(AppColors.textPrimary)
                                        .lineLimit(1)
                                    Spacer(minLength: 4)
                                    KoeBadge(meeting.status, tint: AppColors.textSecondary)
                                }
                                Text("\(TimeLabel.date(meeting.createdAtEpochSec))  \(TimeLabel.duration(meeting.durationMs))")
                                    .font(.system(size: AppFontSizes.xs))
                                    .foregroundStyle(AppColors.textMuted)
                                    .monospacedDigit()
                                Text("\(meeting.segmentCount) 段原文  \(meeting.decisionCount) 项决定")
                                    .font(.system(size: AppFontSizes.xs))
                                    .foregroundStyle(AppColors.textMuted)
                                    .monospacedDigit()
                            }
                            .padding(AppSpacing.md)
                            .frame(width: 248, alignment: .leading)
                            .background(
                                selected ? AppColors.accentSoft : AppColors.surface1,
                                in: RoundedRectangle(cornerRadius: AppRadii.cardOuter)
                            )
                            .overlay(
                                RoundedRectangle(cornerRadius: AppRadii.cardOuter)
                                    .stroke(selected ? AppColors.accent : AppColors.border)
                            )
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier(KoeAccessibilityID.LiveMinutes.pastMeetingCard(meeting.id))
                        .accessibilityValue(selected ? "selected" : "unselected")
                    }
                }
            }
        }
    }

    private func actionLabel(_ action: CaptureAction) -> String {
        switch action {
        case .pause: "暂停"
        case .resume: "继续"
        case .end: "结束会议"
        case .retryStop: "重试停止"
        case .retrySave: "重试保存"
        case .cancel: "取消录音"
        }
    }

    private func actionIcon(_ action: CaptureAction) -> String {
        switch action {
        case .pause: "pause.fill"
        case .resume: "play.fill"
        default: "stop.fill"
        }
    }
}
