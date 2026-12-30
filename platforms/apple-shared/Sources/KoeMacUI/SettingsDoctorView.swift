import AppKit
import SwiftUI
import UniformTypeIdentifiers

public enum SettingsTab: String, CaseIterable {
    case hardware = "硬件与音频"
    case models = "转写与模型"
    case diagnostics = "诊断与更新"

    var accessibilityValue: String {
        switch self {
        case .hardware: "hardware"
        case .models: "models"
        case .diagnostics: "diagnostics"
        }
    }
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
                KoeSegmentedControl(
                    selection: $tab,
                    options: SettingsTab.allCases.map { KoeSegmentedOption(value: $0, title: $0.rawValue) }
                )
                .accessibilityIdentifier(KoeAccessibilityID.Settings.tabPicker)
                .accessibilityValue(tab.accessibilityValue)
                switch tab {
                case .hardware:
                    CaptureView(store: store)
                    RetentionAndInboxSyncSettingsCard(store: store)
                    if store.settings.libraryBackup != nil {
                        LibraryBackupSettingsCard(store: store)
                    }
                case .models:
                    VStack(alignment: .leading, spacing: AppSpacing.sm) {
                        presetBar(speechEngine: speech.engine)
                        Text("录音无需配置模型。千问（Qwen）可将音频转成文字，DeepSeek 可接收文字整理。点选组合会立即切到云端识别，服务商配置需点「保存模型设置」。")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textSecondary)
                    }
                    ModelSettingsCredentialsCard(store: store, draft: $draft, onSave: saveConfiguration)
                    SpeechSettingsCard(store: store, draft: $draft)
                    TextServiceSettingsCard(store: store, draft: $draft, onSave: saveConfiguration)
                    footerSaveBar(speech: speech)
                case .diagnostics:
                    AppUpdateSettingsCard(store: store)
                    if let onExportDiagnostics {
                        KoeActionButton("导出诊断包", systemImage: "square.and.arrow.up", action: onExportDiagnostics)
                            .accessibilityIdentifier(KoeAccessibilityID.Settings.exportDiagnosticsButton)
                    }
                }
            }
            .padding(AppSpacing.page)
            .frame(maxWidth: 920, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Settings.page)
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
            draft.doubaoApiKey = ""
        }
    }

    private func presetBar(speechEngine: String) -> some View {
        let catalog = store.settings.provider.effectiveCatalog
        let matched = draft.matchedPreset(speechEngine: speechEngine, catalog: catalog)
        return HStack(spacing: 8) {
            Text("快捷组合")
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textMuted)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) { presetChips(matched) }
                VStack(alignment: .leading, spacing: 6) { presetChips(matched) }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, AppSpacing.md)
        .padding(.vertical, AppSpacing.sm)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
    }

    @ViewBuilder
    private func presetChips(_ matched: String?) -> some View {
        presetChip("Qwen 语音 + DeepSeek 文本（推荐）", id: "hybrid", active: matched == "hybrid")
        presetChip("豆包 2.0 语音 + DeepSeek 文本", id: "doubao-hybrid", active: matched == "doubao-hybrid")
        presetChip("DeepSeek 官方全套", id: "deepseek-full", active: matched == "deepseek-full")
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
                .overlay(Capsule().stroke((active ? AppColors.accent : AppColors.border).opacity(0.8), lineWidth: 0.5))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .accessibilityIdentifier(KoeAccessibilityID.Settings.presetChip(id))
        .accessibilityValue(active ? "selected" : "unselected")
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
            .accessibilityIdentifier(KoeAccessibilityID.Settings.restoreDefaultButton)
            KoeActionButton("保存模型设置", isPrimary: true) {
                saveConfiguration()
            }
            .accessibilityIdentifier(KoeAccessibilityID.Settings.saveModelsButton)
        }
        .padding(.top, 4)
    }

    private func summaryLine(speech: SpeechSnapshot) -> String {
        let asrText: String = switch speech.engine {
        case "cloud" where draft.asrProvider == "doubao":
            "豆包 ASR（\(draft.doubaoAsrModel)）"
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
            draft.doubaoApiKey = ""
        }
    }
}

struct RetentionAndInboxSyncSettingsCard: View {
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

    private static let presetRetentionDays: [UInt32] = [7, 14, 30, 90, 0]
    let store: HostSessionStore
    private let bookmarkDefaults: UserDefaults
    private let accessEvaluator: (String?, String?, UserDefaults) -> InboxFolderAccessState
    @State private var pickingInboxFolder = false
    @State private var cachedAccess: CachedAccessState?
    @State private var accessRefreshNonce: UInt64 = 0

    init(
        store: HostSessionStore,
        bookmarkDefaults: UserDefaults = .standard,
        accessEvaluator: @escaping (String?, String?, UserDefaults) -> InboxFolderAccessState = InboxBookmarkStore.evaluateAccess
    ) {
        self.store = store
        self.bookmarkDefaults = bookmarkDefaults
        self.accessEvaluator = accessEvaluator
    }

    private var inboxSync: InboxSyncSnapshot { store.settings.inboxSync }

    private var configuredInboxDir: String? {
        guard let trimmed = inboxSync.inboxDir?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty else {
            return nil
        }
        return trimmed
    }

    private var accessProbeKey: AccessProbeKey {
        AccessProbeKey(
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

    private var displayedInboxDir: String {
        configuredInboxDir ?? "未选择同步目录（建议在 iCloud Drive 选择或新建 KoeInbox）"
    }

    var body: some View {
        let accessState = displayedAccessState
        KoeCard {
            VStack(alignment: .leading, spacing: 16) {
                HStack(spacing: 8) {
                    Label("本地原声保留与收件箱同步", systemImage: "tray.and.arrow.down")
                        .font(.system(size: AppFontSizes.md, weight: .medium))
                        .foregroundStyle(AppColors.textPrimary)
                    KoeBadge(
                        "已入库 \(inboxSync.ingestedCount) 条",
                        tint: inboxSync.enabled ? AppColors.success : AppColors.textMuted
                    )
                    .accessibilityIdentifier(KoeAccessibilityID.Settings.inboxIngestedBadge)
                    .accessibilityValue("\(inboxSync.ingestedCount)")
                    KoeBadge(
                        "待处理 \(inboxSync.pendingTransitCount) 条",
                        tint: inboxSync.pendingTransitCount > 0 ? AppColors.info : AppColors.textMuted
                    )
                    .accessibilityIdentifier(KoeAccessibilityID.Settings.inboxPendingBadge)
                    .accessibilityValue("\(inboxSync.pendingTransitCount)")
                    KoeBadge(
                        accessState.badgeText,
                        tint: accessBadgeTint(accessState)
                    )
                    .accessibilityIdentifier(KoeAccessibilityID.Settings.inboxAccessBadge)
                    .accessibilityValue(accessState.accessibilityValue)
                    Spacer()
                }

                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 12) {
                        Text("本地原声保留天数")
                            .font(.system(size: AppFontSizes.sm, weight: .medium))
                            .foregroundStyle(AppColors.textPrimary)
                        Spacer()
                        Picker("本地原声保留天数", selection: Binding<UInt32>(
                            get: { inboxSync.localAudioRetentionDays },
                            set: { days in
                                guard days != inboxSync.localAudioRetentionDays else { return }
                                store.send(.setLocalAudioRetentionDays(days: days))
                            }
                        )) {
                            Text("7 天").tag(UInt32(7))
                            Text("14 天").tag(UInt32(14))
                            Text("30 天（推荐）").tag(UInt32(30))
                            Text("90 天").tag(UInt32(90))
                            Text("永久保留").tag(UInt32(0))
                            if !Self.presetRetentionDays.contains(inboxSync.localAudioRetentionDays) {
                                Text("\(inboxSync.localAudioRetentionDays) 天").tag(inboxSync.localAudioRetentionDays)
                            }
                        }
                        .labelsHidden()
                        .frame(width: 160)
                        .accessibilityIdentifier(KoeAccessibilityID.Settings.retentionDaysPicker)
                        .accessibilityValue("\(inboxSync.localAudioRetentionDays)")
                    }
                    Text("默认保留 30 天。设置期限后，本机音频超过 4 GiB 时可能提前清理较早的已转写录音。含重点、已归档、在回收站或未完成转写的录音不自动清理。原文、纪要和设备文件不受影响。即使永久保留，本机音频也可能压缩。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                }

                KoeHairlineDivider()

                VStack(alignment: .leading, spacing: 10) {
                    HStack(spacing: 12) {
                        Text("纯文字收件箱同步（.koepack v2）")
                            .font(.system(size: AppFontSizes.sm, weight: .medium))
                            .foregroundStyle(AppColors.textPrimary)
                        Spacer()
                        KoeActionButton("选择目录", systemImage: "folder") {
                            pickingInboxFolder = true
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.Settings.inboxSelectDirButton)
                        KoeActionButton("立即扫描", systemImage: "arrow.clockwise") {
                            triggerManualInboxPoll()
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.Settings.inboxPollNowButton)
                        Toggle("", isOn: Binding<Bool>(
                            get: { inboxSync.enabled },
                            set: { enabled in
                                setInboxSyncEnabled(enabled)
                            }
                        ))
                        .labelsHidden()
                        .toggleStyle(.switch)
                        .accessibilityLabel("纯文字收件箱同步（.koepack v2）")
                        .accessibilityIdentifier(KoeAccessibilityID.Settings.inboxSyncToggle)
                    }

                    HStack(spacing: 8) {
                        Text("收件箱目录")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                        Text(displayedInboxDir)
                            .font(.system(size: AppFontSizes.xs, design: .monospaced))
                            .foregroundStyle(AppColors.textSecondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.control))

                    if let lastError = inboxSync.lastError, !lastError.isEmpty {
                        HStack(spacing: 6) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .font(.system(size: AppFontSizes.xs))
                            Text(lastError)
                                .font(.system(size: AppFontSizes.xs))
                                .lineLimit(2)
                        }
                        .foregroundStyle(AppColors.danger)
                    } else if !accessState.isReady, configuredInboxDir != nil {
                        HStack(spacing: 6) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .font(.system(size: AppFontSizes.xs))
                            Text(accessState.detailText)
                                .font(.system(size: AppFontSizes.xs))
                                .lineLimit(2)
                        }
                        .foregroundStyle(AppColors.warning)
                    }
                }
            }
        }
        .fileImporter(
            isPresented: $pickingInboxFolder,
            allowedContentTypes: [.folder],
            allowsMultipleSelection: false
        ) { result in
            handleInboxFolderImport(result)
        }
        .onAppear {
            _ = refreshAccessState()
        }
        .onChange(of: accessProbeKey) { _, newKey in
            guard cachedAccess?.key != newKey else { return }
            _ = refreshAccessState()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            _ = refreshAccessState()
        }
    }

    func triggerManualInboxPoll() {
        store.send(.pollInboxSync)
        accessRefreshNonce &+= 1
        _ = refreshAccessState()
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
        guard enabled != inboxSync.enabled else { return false }
        if enabled {
            let state = accessState ?? refreshAccessState()
            if state.isReady, let configuredInboxDir {
                store.send(.configureInboxSync(enabled: true, inboxDir: configuredInboxDir))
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

    private func accessBadgeTint(_ state: InboxFolderAccessState) -> Color {
        switch state {
        case .unconfigured:
            AppColors.textMuted
        case let .ready(_, kind, _):
            switch kind {
            case .iCloudDrive, .externalFolder:
                AppColors.success
            case .localSandboxFallback:
                AppColors.warning
            }
        case .permissionRequired:
            AppColors.warning
        case .unavailable:
            AppColors.danger
        }
    }
}

struct LibraryBackupSettingsCard: View {
    let store: HostSessionStore

    var body: some View {
        KoeCard {
            VStack(alignment: .leading, spacing: 16) {
                Label("整库备份与恢复", systemImage: "externaldrive")
                    .font(.system(size: AppFontSizes.md, weight: .medium))
                    .foregroundStyle(AppColors.textPrimary)
                LibraryBackupControls(store: store, previewFile: preview, export: export)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("settings-library-backup")
    }

    private func preview(_ url: URL) async {
        let scoped = url.startAccessingSecurityScopedResource()
        store.send(.previewLibraryRestore(path: url.path))
        if scoped {
            store.releaseAfterLibraryBackup { url.stopAccessingSecurityScopedResource() }
        }
    }

    private func export(_ entry: LibraryBackupSnapshot.Entry) async {
        let source = URL(fileURLWithPath: entry.path)
        let panel = NSSavePanel()
        panel.title = "导出备份"
        panel.nameFieldStringValue = source.lastPathComponent
        panel.allowedContentTypes = [UTType(filenameExtension: "koebackup") ?? .data]
        guard panel.runModal() == .OK, let destination = panel.url else { return }
        let scoped = destination.startAccessingSecurityScopedResource()
        defer { if scoped { destination.stopAccessingSecurityScopedResource() } }
        do {
            try await Task.detached(priority: .userInitiated) {
                try LibraryBackupFile.export(source, to: destination)
            }.value
        } catch {
            store.reportNativeError("无法导出备份：\(error.localizedDescription)")
        }
    }
}
