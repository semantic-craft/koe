import KoeAppleCore
import SwiftUI

struct IOSActiveCaptureBar: View {
    let store: HostSessionStore

    var body: some View {
        if let capture = store.activeCapture {
            let isRecording = capture.phase == "recording"
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 10) {
                    captureInfo(capture)
                    Spacer(minLength: 4)
                    IOSCaptureActionButtons(store: store, mode: capture.mode)
                }
                VStack(alignment: .leading, spacing: 4) {
                    captureInfo(capture)
                    IOSCaptureActionButtons(store: store, mode: capture.mode)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
            .overlay(
                RoundedRectangle(cornerRadius: IOSRadii.card)
                    .stroke(isRecording ? IOSColors.live.opacity(0.42) : IOSColors.border, lineWidth: 1)
            )
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("active-capture-bar")
        }
    }

    private func captureInfo(_ capture: ActiveCaptureSnapshot) -> some View {
        let isRecording = capture.phase == "recording"
        return HStack(spacing: 8) {
            ZStack {
                Circle()
                    .fill(isRecording ? IOSColors.brandSoft : IOSColors.bgSubtle)
                    .frame(width: 28, height: 28)
                Image(systemName: capture.mode.icon)
                    .font(IOSFonts.captionSemibold)
                    .foregroundStyle(isRecording ? IOSColors.live : IOSColors.textSecondary)
            }
            .accessibilityHidden(true)

            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 5) {
                    if isRecording {
                        Circle()
                            .fill(IOSColors.live)
                            .frame(width: 6, height: 6)
                    }
                    Text("\(capture.mode.title) · \(phaseLabel(capture.phase))")
                        .font(IOSFonts.captionSemibold)
                        .foregroundStyle(IOSColors.textPrimary)
                        .lineLimit(1)
                }
                Text(capture.error ?? "\(capture.sourceLabel) · \(TimeLabel.duration(capture.durationMs))")
                    .font(IOSFonts.caption)
                    .foregroundStyle(IOSColors.textSecondary)
                    .monospacedDigit()
                    .lineLimit(1)
            }
        }
    }

    private func phaseLabel(_ phase: String) -> String {
        switch phase {
        case "starting": "正在启动"
        case "recording": "正在记录"
        case "pausing": "正在暂停"
        case "paused": "已暂停"
        case "cancelling": "正在取消"
        default: "正在保存"
        }
    }
}

struct IOSCaptureActionButtons: View {
    let store: HostSessionStore
    let mode: CaptureMode
    var identifierPrefix = "capture-action"

    var body: some View {
        if store.activeCaptureMode == mode {
            HStack(spacing: 6) {
                if store.activeCapture?.phase == "recording" {
                    IOSPrimaryButton("标记重点", isPrimary: false, minimumHeight: 34) {
                        store.send(.markActiveCapture)
                    }
                    .accessibilityIdentifier("\(identifierPrefix)-mark")
                }
                ForEach(store.activeCaptureActions, id: \.self) { action in
                    IOSPrimaryButton(action.iosTitle, isPrimary: action == .end, minimumHeight: 34) {
                        store.performCaptureAction(action)
                    }
                    .accessibilityIdentifier("\(identifierPrefix)-\(action.rawValue)")
                }
            }
        }
    }
}

private extension CaptureAction {
    var iosTitle: String {
        switch self {
        case .pause: "暂停"
        case .resume: "继续"
        case .end: "结束"
        case .retryStop: "重试停止"
        case .retrySave: "重试保存"
        case .cancel: "取消"
        }
    }
}
