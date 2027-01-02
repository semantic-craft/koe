import KoeAppleCore
import SwiftUI

struct IOSTextConsentCard: View {
    let recordId: String
    let provider: ProviderSnapshot
    let send: (HostCommand) -> Void

    var body: some View {
        let service = provider.llmProvider == "deepseek" ? "DeepSeek" : "文字整理服务"
        VStack(alignment: .leading, spacing: 14) {
            Label("整理重点前确认", systemImage: "checkmark.shield")
                .font(.title2.bold()).foregroundStyle(IOSColors.textPrimary, IOSColors.brand)
            Text("要把转好的文字发给\(service)整理重点和待办吗？")
            Text("只发送转写文字，整理时不发送原音。").font(IOSFonts.subheadlineSemibold)
            Text("同意后，新录音也会自动发送文字。你可以在设置里改回每次询问。")
                .font(IOSFonts.footnote).foregroundStyle(IOSColors.textSecondary)
            Button("同意并整理重点") {
                send(.setTextSummaryConsent(consent: "allowed", recordId: recordId, remember: true))
            }
            .buttonStyle(IOSBeanButtonStyle())
            Button("这次只看文字") {
                send(.setTextSummaryConsent(consent: "dismiss_once", recordId: recordId, remember: nil))
            }
            .buttonStyle(IOSBeanButtonStyle(primary: false))
        }
        .foregroundStyle(IOSColors.textPrimary)
    }
}

struct IOSProcessingGuidance: View {
    let store: HostSessionStore
    let detail: RecordDetailSnapshot
    let openSettings: (IOSSettingsFocusSection) -> Void

    static func hasSpeechCard(_ detail: RecordDetailSnapshot, speech: SpeechSnapshot) -> Bool {
        guard speech.blocker != nil else { return false }
        return detail.recordStage == "pending_transcribe" ||
            (detail.recordStage == "failed" && speech.pendingRetryRecordId == detail.id)
    }

    static func needsTextSetup(_ detail: RecordDetailSnapshot, provider: ProviderSnapshot) -> Bool {
        !provider.configured && provider.textSummaryConsent == "allowed" &&
            detail.recordStage == "ready" && detail.currentMinutes == nil && !detail.segments.isEmpty
    }

    var body: some View {
        let provider = store.settings.provider
        let speech = store.settings.speech
        if detail.needsTextSummaryConsent {
            IOSTextConsentCard(recordId: detail.id, provider: provider) { store.send($0) }
        } else if Self.hasSpeechCard(detail, speech: speech) {
            IOSSpeechReadinessCard(speech: speech, recordId: detail.id, openSettings: { openSettings(.speech) }) {
                store.send($0)
            }
            .id(detail.id)
        } else if Self.needsTextSetup(detail, provider: provider) {
            Button("配置文字服务以整理重点") { openSettings(.textService) }
                .buttonStyle(IOSBeanButtonStyle())
        }
    }
}
