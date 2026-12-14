import SwiftUI

struct LiveCaptionBar: View {
    let store: HostSessionStore

    var body: some View {
        if let caption = store.liveCaption {
            HStack(alignment: .center, spacing: AppSpacing.md) {
                Circle()
                    .fill(AppColors.brandLive)
                    .frame(width: 8, height: 8)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: AppSpacing.xs) {
                    Text(caption.status)
                        .font(.system(size: AppFontSizes.xs, weight: .medium))
                        .foregroundStyle(AppColors.textSecondary)
                    Text(caption.text.isEmpty ? "开始说话，字幕会显示在这里" : caption.text)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineLimit(2)
                        .textSelection(.enabled)
                        .accessibilityIdentifier(KoeAccessibilityID.Capture.liveCaptionText)
                }
                Spacer(minLength: AppSpacing.sm)
                KoeActionButton("查看记录", systemImage: "text.alignleft") {
                    store.send(.selectRecord(recordId: caption.recordId))
                }
                .accessibilityIdentifier(KoeAccessibilityID.Capture.liveCaptionOpenRecordButton)
            }
            .padding(.horizontal, AppSpacing.page)
            .padding(.vertical, AppSpacing.md)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(AppColors.surface1)
            .overlay(alignment: .bottom) { Rectangle().fill(AppColors.border).frame(height: 1) }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier(KoeAccessibilityID.Capture.liveCaptionBar)
            .accessibilityValue(caption.status)
        }
    }
}
