import KoeAppleCore
import SwiftUI
import UniformTypeIdentifiers

enum IOSSettingsFocusSection: Hashable {
    case speech, textService
}

struct IOSSettingsView: View {
    private struct AccessProbeKey: Equatable {
        let configuredInboxDir: String?
        let enabled: Bool
        let lastError: String?
        let lastSyncedAtEpochSec: UInt64?
        let refreshNonce: UInt64
    }

    private struct CachedAccessState: Equatable {
        let key: AccessProbeKey
        let state: InboxFolderAccessState
    }

    let store: HostSessionStore
    private let initialSection: IOSSettingsFocusSection?
    @State private var confirmingCloud = false
    private let onExportDiagnostics: (() -> Void)?
    private let bookmarkDefaults: UserDefaults
    private let accessEvaluator: (String?, String?, UserDefaults) -> InboxFolderAccessState
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @FocusState private var focusedField: String?
    @State private var draft = ModelSettingsDraft()
    @State private var didInitialize = false

    @State private var trace: IOSTraceDocument?
    @State private var exportingTrace = false
    @State private var pickingInboxFolder = false
    @State private var cachedAccess: CachedAccessState?
    @State private var accessRefreshNonce: UInt64 = 0

    init(
        store: HostSessionStore,
        onExportDiagnostics: (() -> Void)? = nil,
        bookmarkDefaults: UserDefaults = .standard,
        accessEvaluator: @escaping (String?, String?, UserDefaults) -> InboxFolderAccessState = InboxBookmarkStore.evaluateAccess,
        initialSection: IOSSettingsFocusSection? = nil
    ) {
        self.store = store
        self.initialSection = initialSection
        self.onExportDiagnostics = onExportDiagnostics
        self.bookmarkDefaults = bookmarkDefaults
        self.accessEvaluator = accessEvaluator
    }

    private var configuredInboxDir: String? {
        guard let trimmed = store.settings.inboxSync.inboxDir?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty else {
            return nil
        }
        return trimmed
    }

    private var accessProbeKey: AccessProbeKey {
        let inboxSync = store.settings.inboxSync
        return AccessProbeKey(
            configuredInboxDir: configuredInboxDir,
            enabled: inboxSync.enabled,
            lastError: inboxSync.lastError,
            lastSyncedAtEpochSec: inboxSync.lastSyncedAtEpochSec,
            refreshNonce: accessRefreshNonce
        )
    }

    private var displayedAccessState: InboxFolderAccessState {
        if let cachedAccess, cachedAccess.key.configuredInboxDir == configuredInboxDir {
            return cachedAccess.state
        }
        return InboxBookmarkStore.previewStateWithoutProbe(
            configuredPath: configuredInboxDir,
            workspacePath: store.workspacePath
        )
    }

    var currentAccessState: InboxFolderAccessState {
        if let cachedAccess, cachedAccess.key.configuredInboxDir == configuredInboxDir {
            return cachedAccess.state
        }
        return accessEvaluator(configuredInboxDir, store.workspacePath, bookmarkDefaults)
    }

    var body: some View {
        NavigationStack {
            ScrollViewReader { proxy in
                settingsForm
                    .task(id: initialSection) {
                        if let initialSection {
                            await Task.yield()
                            proxy.scrollTo(initialSection, anchor: .center)
                        }
                    }
            }
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .scrollDismissesKeyboard(.interactively)
            .safeAreaInset(edge: .bottom) {
                if let error = store.navigation.effectiveError {
                    HStack(spacing: 8) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(IOSFonts.footnote)
                            .foregroundStyle(IOSColors.danger)
                        Text(error)
                            .font(IOSFonts.footnote)
                            .foregroundStyle(IOSColors.danger)
                            .lineLimit(2)
                        Spacer(minLength: 4)
                        IOSPrimaryButton("知道了", isPrimary: false, minimumHeight: 32) {
                            store.clearError()
                        }
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(.regularMaterial)
                    .overlay(alignment: .top) {
                        Rectangle()
                            .fill(IOSColors.border)
                            .frame(height: 0.5)
                    }
                }
            }
            .navigationTitle("设置")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { dismiss() }
                        .accessibilityIdentifier("settings-close")
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存", action: saveConfiguration)
                        .accessibilityIdentifier("settings-save-button")
                }
            }
        }
        .tint(IOSColors.brand)
        .fileExporter(isPresented: $exportingTrace, document: trace, contentType: .json, defaultFilename: "koe-trace") { result in
            trace = nil
            if case .failure(let error) = result { store.reportNativeError(error.localizedDescription) }
        }
        .fileImporter(
            isPresented: $pickingInboxFolder,
            allowedContentTypes: [.folder],
            allowsMultipleSelection: false
        ) { result in
            handleInboxFolderImport(result)
        }
        .onAppear {
            if !didInitialize {
                draft.sync(from: store.settings.provider)
                didInitialize = true
            }
            _ = refreshAccessState()
        }
        .onChange(of: store.settings.provider.persistedModelFingerprint) { _, _ in
            draft.sync(from: store.settings.provider)
        }
        .onChange(of: accessProbeKey) { _, newKey in
            guard cachedAccess?.key != newKey else { return }
            _ = refreshAccessState()
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active {
                _ = refreshAccessState()
            }
        }
        .onDisappear {
            draft.qwenApiKey = ""
            draft.deepseekApiKey = ""
            draft.doubaoApiKey = ""
        }
    }

    private var settingsForm: some View {
        let platform = store.platform
        let provider = store.settings.provider
        let catalog = provider.effectiveCatalog
        let speech = store.settings.speech
        let inboxSync = store.settings.inboxSync
        let accessState = displayedAccessState

        return Form {
            Section("设备与能力") {
                DisclosureGroup {
                    LabeledContent("平台标识", value: platform.id)
                    LabeledContent("本机语音引擎", value: platform.nativeSpeechLabel)
                    LabeledContent("识别模式", value: engineLabel(speech.engine))
                    LabeledContent("Apple 本机状态", value: appleStateLabel(speech.appleState))
                    LabeledContent {
                        Text(platform.supportsSystemAudio ? "可用" : "iOS 端不可用")
                    } label: {
                        HStack {
                            Text("系统音频录制")
                            IOSInfoTip("iOS 端不支持系统音频内录，请使用本机麦克风或 Soundcore Work 录音豆。", title: "iOS 音频限制")
                        }
                    }
                    LabeledContent("应用更新通道", value: platform.supportsSelfUpdate ? "应用内更新" : "App Store 分发")
                } label: {
                    LabeledContent("宿主设备", value: platform.hostDisplayName)
                }
            }

            Section("本地原声与收件箱同步") {
                Picker("本地原声保留天数", selection: Binding<UInt32>(
                    get: { inboxSync.localAudioRetentionDays },
                    set: { days in
                        guard days != inboxSync.localAudioRetentionDays else { return }
                        store.send(.setLocalAudioRetentionDays(days: days))
                    }
                )) {
                    Text("7 天（默认）").tag(UInt32(7))
                    Text("14 天").tag(UInt32(14))
                    Text("30 天").tag(UInt32(30))
                    Text("90 天").tag(UInt32(90))
                    Text("永久保留").tag(UInt32(0))
                    if !([7, 14, 30, 90, 0] as [UInt32]).contains(inboxSync.localAudioRetentionDays) {
                        Text("\(inboxSync.localAudioRetentionDays) 天").tag(inboxSync.localAudioRetentionDays)
                    }
                }
                .accessibilityIdentifier("settings-audio-retention-picker")

                Text("本机录音默认保留 7 天。设定天数时，音频超过 1 GiB 可能提前清理较早且已转写的录音。含重点、已归档、回收站内及未完成转写的录音不自动清理。原文、纪要和设备原件不受影响。即使永久保留，本机音频也可能被压缩。")
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)

                Toggle(isOn: Binding<Bool>(
                    get: { inboxSync.enabled },
                    set: { enabled in
                        setInboxSyncEnabled(enabled)
                    }
                )) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("纯文字收件箱同步")
                        Text(accessState.detailText)
                            .font(IOSFonts.footnote)
                            .foregroundStyle(accessDetailTint(inboxSync: inboxSync, accessState: accessState))
                    }
                }
                .accessibilityIdentifier("settings-inbox-sync-toggle")

                LabeledContent(
                    "同步状态",
                    value: inboxSyncStatusLabel(inboxSync: inboxSync, accessState: accessState)
                )

                Button("选择同步目录") {
                    pickingInboxFolder = true
                }
                .accessibilityIdentifier("settings-inbox-pick-folder")

                if inboxSync.enabled {
                    Button("立即同步") {
                        triggerManualInboxSync()
                    }
                    .accessibilityIdentifier("settings-inbox-sync-now")
                }

                if let lastError = inboxSync.lastError, !lastError.isEmpty {
                    Label(lastError, systemImage: "exclamationmark.triangle.fill")
                        .font(IOSFonts.footnote)
                        .foregroundStyle(IOSColors.warning)
                } else if inboxSync.enabled && !accessState.isReady {
                    Label(accessState.detailText, systemImage: "exclamationmark.triangle.fill")
                        .font(IOSFonts.footnote)
                        .foregroundStyle(IOSColors.warning)
                }
            }

            if store.settings.libraryBackup != nil {
                Section {
                    NavigationLink {
                        IOSLibraryBackupView(store: store)
                    } label: {
                        Label("整库备份与恢复", systemImage: "externaldrive")
                    }
                    .accessibilityIdentifier("settings-library-backup")
                }
            }
            Section("官方模型组合") {
                IOSModelPresets(store: store, draft: $draft)
                Text("组合只更改服务商和模型。启用云端语音需要另行确认上传音频。")
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
            }
            Section("服务商凭据") {
                if [provider.credentialState, provider.deepseekCredentialState, provider.doubaoCredentialState].contains(where: { ["unavailable", "missing_saved", "reopen_required"].contains($0) }) {
                    VStack(alignment: .leading, spacing: 8) {
                        Label("服务商凭据需要恢复", systemImage: "exclamationmark.triangle")
                            .foregroundStyle(IOSColors.warning)
                        Button("重试读取安全配置") { store.send(.retryProviderCredentials(authorize: true)) }
                    }
                }
                LabeledContent("凭据存储", value: provider.isolated ? "隔离会话内存" : "系统钥匙串")
            }

            Section("语音识别（ASR）") {
                LabeledContent("Apple 本机状态", value: appleStateLabel(speech.appleState))
                    .id(IOSSettingsFocusSection.speech)
                if #available(iOS 26, *) {
                    if let message = speech.appleMessage { Text(message).font(.footnote) }
                    Button("重新检查 / 下载本机语音") {
                        store.send(.requestLocalSpeechPrepare(recordId: nil))
                    }
                    .disabled(speech.appleState == "preparing")
                } else {
                    Text("Apple 离线语音需要 iOS 26 或更高版本，原音可先保留在手机。")
                }
                Toggle("云端识别（会上传音频）", isOn: Binding(
                    get: { speech.engine == "cloud" && provider.meetingAudioPolicy == "cloud_allowed" },
                    set: { enabled in
                        if enabled {
                            confirmingCloud = true
                        } else if store.sendReturningError(.setMeetingAudioPolicy(policy: "local_only")) == nil {
                            store.send(.configureSpeech(engine: "apple_speech"))
                        }
                    }
                ))
                .accessibilityIdentifier("settings-speech-engine")
                .confirmationDialog("允许上传录音到云端语音服务？", isPresented: $confirmingCloud, titleVisibility: .visible) {
                    Button("允许上传并开启云端识别") {
                        store.send(.resolveSpeechAndTranscribe(engine: "cloud", recordId: nil, allowCloudAudio: true))
                    }
                    Button("取消", role: .cancel) {}
                }
                if speech.engine == "cloud" && provider.meetingAudioPolicy == "cloud_allowed" {
                    cloudOptions(catalog)
                    credentialField("Qwen", key: $draft.qwenApiKey, slot: "qwen",
                                    state: provider.credentialState, configured: provider.qwenConfigured)
                    credentialField("豆包语音识别 2.0", key: $draft.doubaoApiKey, slot: "doubao",
                                    state: provider.doubaoCredentialState, configured: provider.doubaoConfigured)
                    settingsField("Qwen 业务空间 ID（可选）", text: $draft.qwenWorkspaceId)
                }
                if let message = provider.meetingAudioPolicyError ?? provider.meetingAudioStatus {
                    Text(message).foregroundStyle(IOSColors.warning)
                }
            }

            Section("文本整理与问答（LLM）") {
                Picker("文字整理许可", selection: Binding(
                    get: { provider.textSummaryConsent ?? "ask" },
                    set: { store.send(.setTextSummaryConsent(consent: $0, recordId: nil, remember: true)) }
                )) {
                    Text("每次整理前确认").tag("ask")
                    Text("允许自动发送文字整理").tag("allowed")
                    Text("仅转写文字，不自动整理").tag("local_only")
                }
                .id(IOSSettingsFocusSection.textService)
                .accessibilityIdentifier("settings-text-consent")
                Text("问 AI 仅在主动点击发送时发出。")
                    .font(IOSFonts.footnote).foregroundStyle(IOSColors.textSecondary)
                credentialField("DeepSeek", key: $draft.deepseekApiKey, slot: "deepseek",
                                state: provider.deepseekCredentialState, configured: provider.deepseekConfigured)
                Picker("提供方", selection: Binding(
                    get: { draft.llmProvider },
                    set: { draft.selectLlmProvider($0) }
                )) {
                    Text("DeepSeek").tag("deepseek")
                    Text("自定义兼容").tag("custom")
                }
                if draft.llmProvider == "custom" {
                    settingsField("自定义模型 ID", text: $draft.customLlmModel)
                    chatEndpoint
                } else {
                    Picker("模型", selection: $draft.deepseekLlmModel) {
                        ForEach(catalog.deepseekLlmModels) { option in
                            Text(option.id).tag(option.id)
                        }
                    }
                    .accessibilityIdentifier("settings-llm-model")
                    DisclosureGroup("自定义对话端点") { chatEndpoint }
                }
                Toggle("纪要与问答启用深度思考", isOn: $draft.enableThinking)
            }
            Section("关于 Koe") {
                LabeledContent("版本", value: store.settings.appUpdate.versionWithBuildLabel)
                if let onExportDiagnostics {
                    Button("导出诊断包") {
                        onExportDiagnostics()
                        dismiss()
                    }
                    .accessibilityIdentifier("settings-export-diagnostics-bundle")
                }
                Button("导出诊断追踪") {
                    trace = IOSTraceDocument(json: store.exportTraceJSON())
                    exportingTrace = true
                }
            }
        }
    }

    @ViewBuilder private func cloudOptions(_ catalog: ProviderCatalogSnapshot) -> some View {
        Picker("提供方", selection: Binding(
            get: { draft.asrProvider },
            set: {
                draft.asrProvider = $0
                draft.customAsrEndpoint = ""
            }
        )) {
            Text("Qwen").tag("qwen")
            Text("豆包 2.0").tag("doubao")
            Text("DeepSeek").tag("deepseek")
        }
        .accessibilityIdentifier("settings-asr-provider")
        if draft.asrProvider == "qwen" {
            Picker("模型", selection: Binding(
                get: { draft.qwenAsrModel },
                set: {
                    draft.qwenAsrModel = $0
                    draft.customAsrEndpoint = ""
                }
            )) {
                ForEach(catalog.qwenAsrModels) { option in
                    Text(option.id).tag(option.id)
                }
            }
        }
        if draft.asrProvider == "doubao" {
            Picker("模型", selection: Binding(
                get: { draft.doubaoAsrModel },
                set: {
                    draft.doubaoAsrModel = $0
                    draft.customAsrEndpoint = ""
                }
            )) {
                ForEach(catalog.doubaoAsrModels) { option in
                    Text(option.id).tag(option.id)
                }
            }
            if let option = catalog.doubaoAsrModels.first(where: { $0.id == draft.doubaoAsrModel }) {
                Text(option.note).font(.caption)
            }
        }
        IOSSpeechModeNotice(draft: draft, catalog: catalog)
        DisclosureGroup("自定义识别端点") {
            settingsField(draft.computedDefaultAsrEndpoint(catalog: catalog), text: $draft.customAsrEndpoint)
                .accessibilityLabel("识别接口地址")
                .keyboardType(.URL)
        }
    }

    @discardableResult
    private func refreshAccessState() -> InboxFolderAccessState {
        let key = accessProbeKey
        let evaluated = accessEvaluator(key.configuredInboxDir, store.workspacePath, bookmarkDefaults)
        cachedAccess = CachedAccessState(key: key, state: evaluated)
        return evaluated
    }

    @discardableResult
    func setInboxSyncEnabled(_ enabled: Bool, accessState: InboxFolderAccessState? = nil) -> Bool {
        let inboxSync = store.settings.inboxSync
        guard enabled != inboxSync.enabled else { return false }
        if enabled {
            let state = accessState ?? refreshAccessState()
            if state.isReady, let configuredInboxDir {
                store.send(.configureInboxSync(enabled: true, inboxDir: configuredInboxDir))
                store.bridgeActions.flushInboxOutbox()
                return false
            } else {
                pickingInboxFolder = true
                return true
            }
        } else {
            store.send(.configureInboxSync(enabled: false, inboxDir: configuredInboxDir))
            return false
        }
    }

    @discardableResult
    func handleInboxFolderImport(_ result: Result<[URL], Error>) -> Bool {
        let applied = TextInboxSyncBridge.applyPickedInboxFolder(result, store: store, defaults: bookmarkDefaults)
        accessRefreshNonce &+= 1
        _ = refreshAccessState()
        return applied
    }

    func accessDetailTint(inboxSync: InboxSyncSnapshot, accessState: InboxFolderAccessState) -> Color {
        switch accessState {
        case .unconfigured:
            IOSColors.textSecondary
        case let .ready(_, kind, _):
            (kind == .localSandboxFallback && inboxSync.enabled) ? IOSColors.warning : IOSColors.textSecondary
        case .permissionRequired, .unavailable:
            IOSColors.warning
        }
    }

    func triggerManualInboxSync() {
        store.send(.pollInboxSync)
        store.bridgeActions.flushInboxOutbox()
        accessRefreshNonce &+= 1
        _ = refreshAccessState()
    }

    private func inboxSyncStatusLabel(
        inboxSync: InboxSyncSnapshot,
        accessState: InboxFolderAccessState
    ) -> String {
        guard inboxSync.enabled else {
            return "未开启（回 Mac 可蓝牙直拉）"
        }
        guard accessState.isReady else {
            return accessState.badgeText
        }
        if !inboxSync.outboxPendingFiles.isEmpty {
            return "待发送 \(inboxSync.outboxPendingFiles.count) 条 · 已投递 \(inboxSync.exportedCount) 条"
        }
        return "已投递 \(inboxSync.exportedCount) 条"
    }

    private func saveConfiguration() {
        if store.sendReturningError(draft.configureProviderCommand) == nil {
            draft.qwenApiKey = ""
            draft.deepseekApiKey = ""
            draft.doubaoApiKey = ""
            dismiss()
        }
    }

    private func settingsField(_ placeholder: String, text: Binding<String>) -> some View {
        TextField(placeholder, text: text)
            .focused($focusedField, equals: placeholder)
            .submitLabel(.done)
            .onSubmit { focusedField = nil }
    }

    private var chatEndpoint: some View {
        settingsField("https://your-host/v1/chat/completions", text: $draft.customChatEndpoint)
            .accessibilityLabel("对话接口地址")
            .keyboardType(.URL)
    }

    private func credentialField(
        _ name: String, key: Binding<String>, slot: String, state: String, configured: Bool
    ) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(name).fontWeight(.semibold)
                Spacer()
                IOSBadge(credentialLabel(state), tint: configured ? IOSColors.success : IOSColors.textMuted)
            }
            HStack {
                let hint = slot == "doubao" ? "API Key 或 App Key:Access Key" : "输入 API Key"
                SecureField(configured ? "留空保留已有密钥" : hint, text: key)
                    .focused($focusedField, equals: slot)
                    .accessibilityLabel("\(name) API Key")
                    .submitLabel(.done)
                    .onSubmit { focusedField = nil }
                if configured {
                    Button("清除", role: .destructive) {
                        key.wrappedValue = ""
                        store.send(.clearProviderCredential(provider: slot))
                    }
                    .buttonStyle(.borderless)
                    .accessibilityLabel("清除 \(name) 凭据")
                }
            }
        }
    }

    private func engineLabel(_ engine: String) -> String {
        switch engine {
        case "apple_speech": "Apple 本机"
        case "cloud": "云端识别"
        case "downloaded": "请重新选择识别方式"
        default: "未知引擎"
        }
    }

    private func appleStateLabel(_ state: String) -> String {
        switch state {
        case "ready": "已就绪"
        case "preparing": "准备中"
        case "unavailable": "暂不可用"
        default: "状态未知"
        }
    }

    private func credentialLabel(_ state: String) -> String {
        switch state {
        case "ready": "已就绪"
        case "reopen_required": "需重新打开工作区"
        case "missing_saved": "需重新输入"
        case "unavailable": "暂不可用"
        default: "未设置"
        }
    }
}

private struct IOSTraceDocument: FileDocument {
    static let readableContentTypes: [UTType] = [.json]
    let data: Data

    init(json: String) { data = Data(json.utf8) }
    init(configuration: ReadConfiguration) throws {
        guard let contents = configuration.file.regularFileContents else { throw CocoaError(.fileReadCorruptFile) }
        data = contents
    }
    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: data)
    }
}

struct IOSLibraryBackupView: View {
    let store: HostSessionStore
    @Environment(IOSFileActions.self) private var files
    @State private var export: LibraryBackupSnapshot.Entry?

    var body: some View {
        ScrollView {
            LibraryBackupControls(store: store, previewFile: files.previewLibraryBackup) { entry in
                export = entry
            }
            .padding(20)
        }
        .navigationTitle("整库备份与恢复")
        .navigationBarTitleDisplayMode(.inline)
        .safeAreaInset(edge: .bottom) { IOSHostErrorBar(store: store) }
        .sheet(item: $export) { entry in
            // The system exports a copy. The source is managed by Rust, never by finishExport().
            IOSFilePicker(urls: [URL(fileURLWithPath: entry.path)]) { _ in export = nil }
        }
    }
}
