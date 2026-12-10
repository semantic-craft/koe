import SwiftUI

public enum SettingsTab: String, CaseIterable {
    case hardware = "硬件与音频"
    case models = "转写与模型"
    case diagnostics = "诊断与更新"
}

public struct SettingsDoctorView: View {
    let store: HostSessionStore
    private let onExportDiagnostics: (() -> Void)?
    @State private var tab: SettingsTab
    @State private var draft = ModelSettingsDraft()
    @State private var didInitialize = false

    public init(store: HostSessionStore, initialTab: SettingsTab = .hardware, onExportDiagnostics: (() -> Void)? = nil) {
        _tab = State(initialValue: initialTab)
        self.store = store
        self.onExportDiagnostics = onExportDiagnostics
    }

    public var body: some View {
        let provider = store.settings.provider
        let speech = store.settings.speech
        ScrollView {
            VStack(alignment: .leading, spacing: AppSpacing.xl) {
                Picker("设置", selection: $tab) {
                    ForEach(SettingsTab.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }
                .labelsHidden()
                .pickerStyle(.segmented)
                .fixedSize()
                switch tab {
                case .hardware:
                    CaptureView(store: store)
                case .models:
                    presetBar(speechEngine: speech.engine)
                    ModelSettingsCredentialsCard(store: store, draft: $draft, onSave: saveConfiguration)
                    SpeechSettingsCard(store: store, draft: $draft)
                    TextServiceSettingsCard(store: store, draft: $draft, onSave: saveConfiguration)
                    footerSaveBar(speech: speech)
                case .diagnostics:
                    AppUpdateSettingsCard(store: store)
                    if let onExportDiagnostics {
                        KoeActionButton("导出诊断包", systemImage: "square.and.arrow.up", action: onExportDiagnostics)
                    }
                }
            }
            .padding(AppSpacing.page)
            .frame(maxWidth: 920, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .onChange(of: store.navigation.section) { _, section in
            if section == "capture" { tab = .hardware }
        }
        .onChange(of: tab) { _, selection in
            if selection != .hardware && store.navigation.section == "capture" {
                store.send(.navigate(section: "settings"))
            }
        }
        .onAppear {
            if !didInitialize {
                draft.sync(from: provider)
                didInitialize = true
            }
        }
        .onChange(of: store.settings.provider.persistedModelFingerprint) { _, _ in
            draft.sync(from: store.settings.provider)
        }
        .onDisappear {
            draft.qwenApiKey = ""
            draft.deepseekApiKey = ""
        }
    }

    private func presetBar(speechEngine: String) -> some View {
        let catalog = store.settings.provider.effectiveCatalog
        let matched = draft.matchedPreset(speechEngine: speechEngine, catalog: catalog)
        return HStack(spacing: 8) {
            Text("快捷组合")
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textMuted)
            presetChip("Qwen 语音 + DeepSeek 文本（推荐）", id: "hybrid", active: matched == "hybrid")
            presetChip("DeepSeek 官方全套", id: "deepseek-full", active: matched == "deepseek-full")
            Spacer(minLength: 0)
        }
        .padding(.horizontal, AppSpacing.md)
        .padding(.vertical, AppSpacing.sm)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
    }

    private func presetChip(_ title: String, id: String, active: Bool) -> some View {
        Button {
            if store.settings.speech.engine != "cloud" {
                store.send(.configureSpeech(engine: "cloud"))
            }
            draft.applyPreset(id, catalog: store.settings.provider.effectiveCatalog)
        } label: {
            Text(title)
                .font(.system(size: AppFontSizes.xs, weight: .medium))
                .foregroundStyle(active ? AppColors.onAccent : AppColors.textSecondary)
                .padding(.horizontal, 12)
                .frame(minHeight: 28)
                .background(active ? AppColors.accent : AppColors.bgSubtle, in: Capsule())
                .overlay(Capsule().stroke(active ? AppColors.accent : AppColors.border))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private func footerSaveBar(speech: SpeechSnapshot) -> some View {
        HStack(spacing: 12) {
            Text(summaryLine(speech: speech))
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .lineLimit(2)
            Spacer(minLength: 8)
            KoeActionButton("恢复官方默认") {
                draft.applyPreset("hybrid", catalog: store.settings.provider.effectiveCatalog)
                draft.qwenWorkspaceId = ""
                draft.enableThinking = false
                if speech.engine != "cloud" {
                    store.send(.configureSpeech(engine: "cloud"))
                }
                saveConfiguration()
            }
            KoeActionButton("保存模型设置", isPrimary: true) {
                saveConfiguration()
            }
        }
        .padding(.top, 4)
    }

    private func summaryLine(speech: SpeechSnapshot) -> String {
        let asrText: String = switch speech.engine {
        case "cloud":
            draft.asrProvider == "deepseek"
                ? "DeepSeek ASR（/v1/tools/asr）"
                : "Qwen ASR（\(draft.qwenAsrModel)）"
        case "downloaded":
            "离线模型（\(speech.modelId ?? "未选择")）"
        default:
            "Apple 本机识别"
        }
        let llmText: String = switch draft.llmProvider {
        case "custom":
            "自定义 LLM（\(draft.activeLlmModel.isEmpty ? "未填写" : draft.activeLlmModel)）"
        default:
            "DeepSeek LLM（\(draft.deepseekLlmModel)）"
        }
        return "当前组合：\(asrText) + \(llmText)"
    }

    private func saveConfiguration() {
        store.send(draft.configureProviderCommand)
        if store.navigation.effectiveError == nil {
            draft.qwenApiKey = ""
            draft.deepseekApiKey = ""
        }
    }
}
