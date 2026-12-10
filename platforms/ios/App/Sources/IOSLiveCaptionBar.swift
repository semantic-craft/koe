import KoeAppleCore
import SwiftUI

struct IOSLiveCaptionBar: View {
    let store: HostSessionStore
    let onOpenRecord: (String) -> Void

    var body: some View {
        if let caption = store.liveCaption {
            HStack(alignment: .center, spacing: 8) {
                Image(systemName: "waveform")
                    .font(IOSFonts.footnoteSemibold)
                    .foregroundStyle(IOSColors.live)
                    .accessibilityHidden(true)

                VStack(alignment: .leading, spacing: 1) {
                    Text(caption.status)
                        .font(IOSFonts.captionMedium)
                        .foregroundStyle(IOSColors.textMuted)
                    Text(caption.text.isEmpty ? "开始说话，字幕会显示在这里" : caption.text)
                        .font(IOSFonts.footnote)
                        .foregroundStyle(IOSColors.textPrimary)
                        .lineLimit(1)
                        .accessibilityIdentifier("live-caption-text")
                }

                Spacer(minLength: 4)

                IOSPrimaryButton("查看", isPrimary: false, minimumHeight: 32) {
                    onOpenRecord(caption.recordId)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 4)
            .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
            .overlay(
                RoundedRectangle(cornerRadius: IOSRadii.card)
                    .stroke(IOSColors.border, lineWidth: 1)
            )
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("live-caption-bar")
        }
    }
}
