import Foundation

public struct ProviderCatalogSnapshot: Codable, Equatable, Sendable {
    public let doubaoAsrModels: [QwenAsrModelOption]
    public let defaultDoubaoAsrEndpoint: String
    public let defaultDoubaoAsrModel: String
    public let qwenAsrModels: [QwenAsrModelOption]
    public let deepseekLlmModels: [LlmModelOption]
    public let defaultQwenHost: String
    public let qwenWorkspaceHostSuffix: String
    public let defaultDeepseekAsrEndpoint: String
    public let defaultDeepseekChatEndpoint: String
    public let defaultQwenAsrModel: String
    public let defaultDeepseekLlmModel: String

    public init(
        doubaoAsrModels: [QwenAsrModelOption] = ModelSettingsCatalog.doubaoAsrModels,
        defaultDoubaoAsrEndpoint: String = "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel_nostream",
        defaultDoubaoAsrModel: String = "volc.seedasr.sauc.duration",
        qwenAsrModels: [QwenAsrModelOption],
        deepseekLlmModels: [LlmModelOption],
        defaultQwenHost: String,
        qwenWorkspaceHostSuffix: String,
        defaultDeepseekAsrEndpoint: String,
        defaultDeepseekChatEndpoint: String,
        defaultQwenAsrModel: String,
        defaultDeepseekLlmModel: String
    ) {
        self.doubaoAsrModels = doubaoAsrModels
        self.defaultDoubaoAsrEndpoint = defaultDoubaoAsrEndpoint
        self.defaultDoubaoAsrModel = defaultDoubaoAsrModel
        self.qwenAsrModels = qwenAsrModels
        self.deepseekLlmModels = deepseekLlmModels
        self.defaultQwenHost = defaultQwenHost
        self.qwenWorkspaceHostSuffix = qwenWorkspaceHostSuffix
        self.defaultDeepseekAsrEndpoint = defaultDeepseekAsrEndpoint
        self.defaultDeepseekChatEndpoint = defaultDeepseekChatEndpoint
        self.defaultQwenAsrModel = defaultQwenAsrModel
        self.defaultDeepseekLlmModel = defaultDeepseekLlmModel
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        doubaoAsrModels = try values.decodeIfPresent([QwenAsrModelOption].self, forKey: .doubaoAsrModels)
            ?? Self.fallback.doubaoAsrModels
        defaultDoubaoAsrEndpoint = try values.decodeIfPresent(String.self, forKey: .defaultDoubaoAsrEndpoint)
            ?? Self.fallback.defaultDoubaoAsrEndpoint
        defaultDoubaoAsrModel = try values.decodeIfPresent(String.self, forKey: .defaultDoubaoAsrModel)
            ?? Self.fallback.defaultDoubaoAsrModel
        qwenAsrModels = try values.decode([QwenAsrModelOption].self, forKey: .qwenAsrModels)
        deepseekLlmModels = try values.decode([LlmModelOption].self, forKey: .deepseekLlmModels)
        defaultQwenHost = try values.decode(String.self, forKey: .defaultQwenHost)
        qwenWorkspaceHostSuffix = try values.decode(String.self, forKey: .qwenWorkspaceHostSuffix)
        defaultDeepseekAsrEndpoint = try values.decode(String.self, forKey: .defaultDeepseekAsrEndpoint)
        defaultDeepseekChatEndpoint = try values.decode(String.self, forKey: .defaultDeepseekChatEndpoint)
        defaultQwenAsrModel = try values.decode(String.self, forKey: .defaultQwenAsrModel)
        defaultDeepseekLlmModel = try values.decode(String.self, forKey: .defaultDeepseekLlmModel)
    }

    public func qwenHost(workspaceId: String) -> String {
        let cleaned = workspaceId.trimmingCharacters(in: .whitespacesAndNewlines)
        return cleaned.isEmpty ? defaultQwenHost : "\(cleaned)\(qwenWorkspaceHostSuffix)"
    }

    public func qwenAsrOption(for id: String) -> QwenAsrModelOption {
        qwenAsrModels.first(where: { $0.id == id })
            ?? qwenAsrModels.first
            ?? ModelSettingsCatalog.qwenAsrModels[0]
    }

    public static let fallback = ProviderCatalogSnapshot(
        qwenAsrModels: ModelSettingsCatalog.qwenAsrModels,
        deepseekLlmModels: ModelSettingsCatalog.deepseekLlmModels,
        defaultQwenHost: "dashscope.aliyuncs.com",
        qwenWorkspaceHostSuffix: ".cn-beijing.maas.aliyuncs.com",
        defaultDeepseekAsrEndpoint: "https://api.deepseek.com/v1/tools/asr",
        defaultDeepseekChatEndpoint: "https://api.deepseek.com/chat/completions",
        defaultQwenAsrModel: "qwen-audio-3.1-asr-flash-streaming",
        defaultDeepseekLlmModel: "deepseek-flash"
    )
}

public struct ProviderSnapshot: Codable, Equatable, Sendable {
    public let textSummaryConsent: String?
    public let meetingAudioPolicy: String
    public let meetingAudioStatus: String?
    public let meetingAudioPolicyError: String?
    public let configured: Bool
    public let qwenConfigured: Bool
    public let deepseekConfigured: Bool
    public let doubaoConfigured: Bool
    public let asrConfigured: Bool
    public let asrIsRealtime: Bool
    public let asrProvider: String
    public let asrModel: String
    public let llmProvider: String
    public let model: String
    public let enableThinking: Bool
    public let qwenWorkspaceId: String
    public let asrEndpoint: String
    public let chatEndpoint: String
    public let defaultAsrEndpoint: String?
    public let defaultChatEndpoint: String?
    public let catalog: ProviderCatalogSnapshot?
    public let credentialState: String
    public let deepseekCredentialState: String
    public let doubaoCredentialState: String
    public let isolated: Bool

    public var effectiveCatalog: ProviderCatalogSnapshot { catalog ?? .fallback }

    private enum CodingKeys: String, CodingKey {
        case textSummaryConsent
        case configured, qwenConfigured, deepseekConfigured, doubaoConfigured, asrConfigured, asrIsRealtime
        case asrProvider, asrModel, llmProvider, model, enableThinking, qwenWorkspaceId
        case asrEndpoint, chatEndpoint, defaultAsrEndpoint, defaultChatEndpoint, catalog
        case credentialState, deepseekCredentialState, doubaoCredentialState, isolated
        case meetingAudioPolicy, meetingAudioStatus, meetingAudioPolicyError
    }

    public init(
        meetingAudioPolicy: String,
        meetingAudioStatus: String?,
        meetingAudioPolicyError: String?,
        configured: Bool,
        qwenConfigured: Bool,
        deepseekConfigured: Bool,
        doubaoConfigured: Bool = false,
        asrConfigured: Bool,
        asrIsRealtime: Bool,
        asrProvider: String,
        asrModel: String,
        llmProvider: String,
        model: String,
        enableThinking: Bool,
        qwenWorkspaceId: String,
        asrEndpoint: String,
        chatEndpoint: String,
        defaultAsrEndpoint: String? = nil,
        defaultChatEndpoint: String? = nil,
        catalog: ProviderCatalogSnapshot? = nil,
        credentialState: String,
        deepseekCredentialState: String,
        doubaoCredentialState: String = "missing",
        isolated: Bool,
        textSummaryConsent: String? = nil
    ) {
        self.textSummaryConsent = textSummaryConsent
        self.meetingAudioPolicy = meetingAudioPolicy
        self.meetingAudioStatus = meetingAudioStatus
        self.meetingAudioPolicyError = meetingAudioPolicyError
        self.configured = configured
        self.qwenConfigured = qwenConfigured
        self.deepseekConfigured = deepseekConfigured
        self.doubaoConfigured = doubaoConfigured
        self.asrConfigured = asrConfigured
        self.asrIsRealtime = asrIsRealtime
        self.asrProvider = asrProvider
        self.asrModel = asrModel
        self.llmProvider = llmProvider
        self.model = model
        self.enableThinking = enableThinking
        self.qwenWorkspaceId = qwenWorkspaceId
        self.asrEndpoint = asrEndpoint
        self.chatEndpoint = chatEndpoint
        self.defaultAsrEndpoint = defaultAsrEndpoint
        self.defaultChatEndpoint = defaultChatEndpoint
        self.catalog = catalog
        self.credentialState = credentialState
        self.deepseekCredentialState = deepseekCredentialState
        self.doubaoCredentialState = doubaoCredentialState
        self.isolated = isolated
    }

    public var persistedModelFingerprint: [String] {
        [
            asrProvider,
            asrModel,
            llmProvider,
            model,
            String(enableThinking),
            qwenWorkspaceId,
            asrEndpoint,
            chatEndpoint,
        ]
    }

    public static let empty = ProviderSnapshot(
        meetingAudioPolicy: "local_only",
        meetingAudioStatus: nil,
        meetingAudioPolicyError: nil,
        configured: false,
        qwenConfigured: false,
        deepseekConfigured: false,
        doubaoConfigured: false,
        asrConfigured: false,
        asrIsRealtime: true,
        asrProvider: "qwen",
        asrModel: "qwen-audio-3.1-asr-flash-streaming",
        llmProvider: "deepseek",
        model: "deepseek-flash",
        enableThinking: false,
        qwenWorkspaceId: "",
        asrEndpoint: "wss://dashscope.aliyuncs.com/api-ws/v1/inference",
        chatEndpoint: "https://api.deepseek.com/chat/completions",
        credentialState: "missing",
        deepseekCredentialState: "missing",
        doubaoCredentialState: "missing",
        isolated: true
    )
}

extension ProviderSnapshot {
    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        textSummaryConsent = try values.decodeIfPresent(String.self, forKey: .textSummaryConsent)
        meetingAudioPolicy = try values.decodeIfPresent(String.self, forKey: .meetingAudioPolicy) ?? "local_only"
        meetingAudioStatus = try values.decodeIfPresent(String.self, forKey: .meetingAudioStatus)
        meetingAudioPolicyError = try values.decodeIfPresent(String.self, forKey: .meetingAudioPolicyError)
        let configured = try values.decode(Bool.self, forKey: .configured)
        self.configured = configured
        qwenConfigured = try values.decodeIfPresent(Bool.self, forKey: .qwenConfigured) ?? configured
        deepseekConfigured = try values.decodeIfPresent(Bool.self, forKey: .deepseekConfigured) ?? false
        doubaoConfigured = try values.decodeIfPresent(Bool.self, forKey: .doubaoConfigured) ?? false
        asrConfigured = try values.decodeIfPresent(Bool.self, forKey: .asrConfigured) ?? qwenConfigured
        asrIsRealtime = try values.decodeIfPresent(Bool.self, forKey: .asrIsRealtime) ?? true
        asrProvider = try values.decodeIfPresent(String.self, forKey: .asrProvider) ?? "qwen"
        asrModel = try values.decodeIfPresent(String.self, forKey: .asrModel) ?? "qwen-audio-3.1-asr-flash-streaming"
        llmProvider = try values.decodeIfPresent(String.self, forKey: .llmProvider) ?? "deepseek"
        model = try values.decode(String.self, forKey: .model)
        enableThinking = try values.decodeIfPresent(Bool.self, forKey: .enableThinking) ?? false
        qwenWorkspaceId = try values.decodeIfPresent(String.self, forKey: .qwenWorkspaceId) ?? ""
        asrEndpoint = try values.decodeIfPresent(String.self, forKey: .asrEndpoint) ?? ""
        chatEndpoint = try values.decodeIfPresent(String.self, forKey: .chatEndpoint) ?? ""
        defaultAsrEndpoint = try values.decodeIfPresent(String.self, forKey: .defaultAsrEndpoint)
        defaultChatEndpoint = try values.decodeIfPresent(String.self, forKey: .defaultChatEndpoint)
        catalog = try values.decodeIfPresent(ProviderCatalogSnapshot.self, forKey: .catalog)
        credentialState = try values.decodeIfPresent(String.self, forKey: .credentialState) ?? (configured ? "ready" : "missing")
        deepseekCredentialState = try values.decodeIfPresent(String.self, forKey: .deepseekCredentialState) ?? "missing"
        doubaoCredentialState = try values.decodeIfPresent(String.self, forKey: .doubaoCredentialState) ?? "missing"
        isolated = try values.decodeIfPresent(Bool.self, forKey: .isolated) ?? true
    }
}

public struct LifecycleSnapshot: Codable, Equatable, Sendable {
    public let keepAwake: Bool
    public let quitPhase: String
    public let message: String?
    public let windowRequestSeq: UInt64
    public let windowRequestAction: String?

    private enum CodingKeys: String, CodingKey {
        case keepAwake, quitPhase, message, windowRequestSeq, windowRequestAction
    }

    public init(
        keepAwake: Bool,
        quitPhase: String,
        message: String? = nil,
        windowRequestSeq: UInt64 = 0,
        windowRequestAction: String? = nil
    ) {
        self.keepAwake = keepAwake
        self.quitPhase = quitPhase
        self.message = message
        self.windowRequestSeq = windowRequestSeq
        self.windowRequestAction = windowRequestAction
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        keepAwake = try values.decode(Bool.self, forKey: .keepAwake)
        quitPhase = try values.decode(String.self, forKey: .quitPhase)
        message = try values.decodeIfPresent(String.self, forKey: .message)
        windowRequestSeq = try values.decodeIfPresent(UInt64.self, forKey: .windowRequestSeq) ?? 0
        windowRequestAction = try values.decodeIfPresent(String.self, forKey: .windowRequestAction)
    }
}
