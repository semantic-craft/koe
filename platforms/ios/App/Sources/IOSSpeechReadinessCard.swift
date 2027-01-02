import KoeAppleCore
import SwiftUI

struct IOSSpeechCardVisible: PreferenceKey {
    static let defaultValue = false
    static func reduce(value: inout Bool, nextValue: () -> Bool) {
        value = value || nextValue()
    }
}

struct IOSBeanButtonStyle: ButtonStyle {
    var primary = true
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(IOSFonts.headline)
            .multilineTextAlignment(.center)
            .foregroundStyle(primary ? IOSColors.onAccent : IOSColors.textPrimary)
            .padding(.horizontal, 10)
            .frame(maxWidth: .infinity, minHeight: primary ? 50 : 44)
            .background(primary ? IOSColors.brand : IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
            .opacity(enabled ? (configuration.isPressed ? 0.75 : 1) : 0.55)
    }
}

struct IOSSpeechReadinessCard: View {
    let speech: SpeechSnapshot
    let recordId: String
    var supportsApple: Bool = {
        if #available(iOS 26, *) { return true }
        return false
    }()
    let openSettings: () -> Void
    let send: (HostCommand) -> Void
    @State private var confirmingCloud = false
    @State private var deferred = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if deferred {
                Text("原音已保留在手机上。")
                Button("继续处理") { deferred = false }.frame(minHeight: 44)
            } else {
                guidance
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .foregroundStyle(IOSColors.textPrimary)
        .preference(key: IOSSpeechCardVisible.self, value: !deferred)
        .onChange(of: speech.blocker) { deferred = false }
        .confirmationDialog("允许上传音频？", isPresented: $confirmingCloud, titleVisibility: .visible) {
            Button("允许上传并使用云端转写") {
                send(.resolveSpeechAndTranscribe(engine: "cloud", recordId: recordId, allowCloudAudio: true))
            }
            Button("取消", role: .cancel) {}
        } message: {
            Text("这条录音和之后使用云端转写的录音将发送给语音服务商。可在设置中关闭。")
        }
    }

    @ViewBuilder private var guidance: some View {
        switch speech.blocker {
        case "apple_preparing" where supportsApple:
            ProgressView().tint(IOSColors.brand)
            Text("准备中文语音包").font(IOSFonts.title3)
            explanation("正在准备 Apple 中文离线语音包（原音不上传），就绪后自动继续转写")
        case "cloud_selected_local_only" where supportsApple:
            symbol("iphone")
            Text("改用本机语音").font(IOSFonts.title3)
            explanation("当前选了云端转写。切换到 Apple 本机语音后，原音只留手机。")
            Button("改用 Apple 本机并开始转写", action: useApple)
                .buttonStyle(IOSBeanButtonStyle())
        case "cloud_unconfigured":
            symbol("cloud")
            Text("还没配置云端语音").font(IOSFonts.title3)
            Button("去配置云端语音凭据", action: openSettings)
                .buttonStyle(IOSBeanButtonStyle())
            if supportsApple {
                Button("改回 Apple 本机语音", action: useApple)
                    .buttonStyle(IOSBeanButtonStyle(primary: false))
            }
        default:
            symbol("icloud.slash")
            Text(supportsApple ? "本机语音暂时不可用" : "当前系统暂不支持本机转写").font(IOSFonts.title3)
            if supportsApple {
                explanation(speech.appleMessage ?? "请检查本机语音包。原音已保存在手机。")
                Button("重试检查 / 下载本机语音") {
                    send(.requestLocalSpeechPrepare(recordId: recordId))
                }
                .buttonStyle(IOSBeanButtonStyle())
            } else {
                explanation("本机系统不支持 Apple 离线语音，原音已安全留在手机。升级到 iOS 26 或更高版本后可以再试。")
            }
            Button("先保留原音稍后处理") { deferred = true }
                .buttonStyle(IOSBeanButtonStyle(primary: !supportsApple))
            Button("使用云端转写（会上传音频）") { confirmingCloud = true }
                .font(IOSFonts.footnoteSemibold)
                .foregroundStyle(IOSColors.textSecondary)
                .frame(maxWidth: .infinity, minHeight: 44)
        }
    }

    private func useApple() {
        send(.resolveSpeechAndTranscribe(engine: "apple_speech", recordId: recordId, allowCloudAudio: false))
    }

    private func symbol(_ name: String) -> some View {
        Image(systemName: name).font(.title).foregroundStyle(IOSColors.brand).accessibilityHidden(true)
    }

    private func explanation(_ text: String) -> some View {
        Text(text).font(IOSFonts.subheadline).lineSpacing(4).foregroundStyle(IOSColors.textSecondary)
    }
}
