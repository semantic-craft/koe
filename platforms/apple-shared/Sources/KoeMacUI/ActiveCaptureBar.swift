import SwiftUI

struct ActiveCaptureBar: View {
    let store: HostSessionStore
    var isLiveMinutesSection: Bool = false
    var compact = false

    var body: some View {
        if let capture = store.activeCapture {
            let isLive = capture.phase == "recording"
            let content = HStack(spacing: AppSpacing.md) {
                ZStack {
                    if isLive {
                        Circle()
                            .fill(AppColors.brandLive.opacity(0.16))
                            .frame(width: 28, height: 28)
                    }
                    Image(systemName: capture.mode.icon)
                        .font(.system(size: AppFontSizes.sm, weight: .medium))
                        .foregroundStyle(isLive ? AppColors.brandLive : AppColors.textSecondary)
                }
                .frame(width: 28, height: 28)
                .accessibilityHidden(true)

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        if isLive {
                            Circle()
                                .fill(AppColors.brandLive)
                                .frame(width: 6, height: 6)
                        }
                        Text("\(capture.mode.title)  \(phaseLabel(capture))")
                            .font(.system(size: AppFontSizes.sm, weight: .semibold))
                            .foregroundStyle(AppColors.textPrimary)
                            .lineLimit(1)
                    }
                    Text(capture.error ?? "\(capture.sourceLabel)  \(TimeLabel.duration(capture.durationMs))")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(capture.error == nil ? AppColors.textSecondary : AppColors.danger)
                        .monospacedDigit()
                        .lineLimit(1)
                }
                if !compact, let level = capture.level {
                    ProgressView(value: level)
                        .tint(AppColors.brandLive)
                        .frame(width: 68)
                        .accessibilityLabel("麦克风电平")
                }
                Spacer(minLength: 4)
                let hasMinutes = (capture.mode == .meeting || capture.mode == .allDay) && !isLiveMinutesSection
                if hasMinutes && !compact {
                    KoeActionButton("查看实时纪要", systemImage: "doc.text") {
                        store.send(.navigate(section: "live_minutes"))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.activeBarLiveMinutesButton)
                }
                if isLive && capture.actions.contains(.end) {
                    KoeActionButton("标记重点", systemImage: "bookmark") { store.send(.markActiveCapture) }
                        .accessibilityIdentifier(KoeAccessibilityID.Capture.activeBarMarkButton)
                }
                let collapseExtras = compact && capture.actions.contains(.end)
                ForEach(collapseExtras ? [.end] : capture.actions, id: \.self) { action in
                    KoeActionButton(actionTitle(action), isPrimary: action == .end) {
                        store.performCaptureAction(action)
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.activeBarAction(action.rawValue))
                    .accessibilityValue(capture.phase)
                }
                if compact && (hasMinutes || (collapseExtras && capture.actions.count > 1)) {
                    Menu {
                        if hasMinutes {
                            Button("查看实时纪要") { store.send(.navigate(section: "live_minutes")) }
                        }
                        if collapseExtras {
                            ForEach(capture.actions.filter { $0 != .end }, id: \.self) { action in
                                Button(actionTitle(action)) { store.performCaptureAction(action) }
                            }
                        }
                    } label: {
                        Image(systemName: "ellipsis.circle")
                            .foregroundStyle(AppColors.textSecondary)
                    }
                    .fixedSize()
                    .accessibilityLabel("更多录音操作")
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.activeBarMoreMenu)
                }
            }
            .padding(.horizontal, compact ? AppSpacing.lg : AppSpacing.page)
            .padding(.vertical, AppSpacing.md)

            Group {
                if compact {
                    content
                        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
                        .overlay(
                            RoundedRectangle(cornerRadius: AppRadii.cardOuter)
                                .stroke(isLive ? AppColors.brandAccent.opacity(0.40) : AppColors.border)
                        )
                } else {
                    content
                        .background(AppColors.surface1)
                        .overlay(alignment: .top) { Rectangle().fill(AppColors.border).frame(height: 1) }
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier(KoeAccessibilityID.Capture.activeBar)
            .accessibilityValue(capture.phase)
        }
    }

    private func phaseLabel(_ capture: ActiveCaptureSnapshot) -> String {
        switch capture.phase {
        case "starting": "正在启动"
        case "recording": "正在记录"
        case "pausing": "正在暂停"
        case "paused": "已暂停"
        case "cancelling": "正在取消"
        default: "正在保存"
        }
    }

    private func actionTitle(_ action: CaptureAction) -> String {
        switch action {
        case .pause: "暂停"
        case .resume: "继续"
        case .end: "结束"
        case .retryStop: "重试停止"
        case .retrySave: "重试保存"
        case .cancel: "取消录音"
        }
    }
}
