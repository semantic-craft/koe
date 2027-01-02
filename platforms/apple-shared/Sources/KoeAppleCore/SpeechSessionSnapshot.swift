import Foundation

public struct SpeechModelSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let name: String
    public let sizeBytes: UInt64
    public let languages: [String]
    public let state: String
    public let downloadedBytes: UInt64
    public let message: String?

    private enum CodingKeys: String, CodingKey {
        case id, name, sizeBytes, languages, state, downloadedBytes, message
    }

    public init(
        id: String,
        name: String,
        sizeBytes: UInt64,
        languages: [String] = [],
        state: String,
        downloadedBytes: UInt64,
        message: String?
    ) {
        self.id = id
        self.name = name
        self.sizeBytes = sizeBytes
        self.languages = languages
        self.state = state
        self.downloadedBytes = downloadedBytes
        self.message = message
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        sizeBytes = try c.decode(UInt64.self, forKey: .sizeBytes)
        languages = try c.decodeIfPresent([String].self, forKey: .languages) ?? []
        state = try c.decode(String.self, forKey: .state)
        downloadedBytes = try c.decode(UInt64.self, forKey: .downloadedBytes)
        message = try c.decodeIfPresent(String.self, forKey: .message)
    }
}

public struct SpeechSnapshot: Codable, Equatable, Sendable {
    public let engine: String
    public let modelId: String?
    public let models: [SpeechModelSnapshot]
    public let appleState: String
    public let appleMessage: String?
    public let blocker: String?
    public let prepareRequestSeq: UInt64
    public let pendingRetryRecordId: String?
    public let supportsDownloadedModels: Bool?

    private enum CodingKeys: String, CodingKey {
        case engine, modelId, models, appleState, appleMessage
        case blocker, prepareRequestSeq, pendingRetryRecordId, supportsDownloadedModels
    }

    public init(engine: String, modelId: String?, models: [SpeechModelSnapshot], appleState: String,
                appleMessage: String?, blocker: String? = nil, prepareRequestSeq: UInt64 = 0,
                pendingRetryRecordId: String? = nil, supportsDownloadedModels: Bool? = nil) {
        self.engine = engine
        self.modelId = modelId
        self.models = models
        self.appleState = appleState
        self.appleMessage = appleMessage
        self.blocker = blocker
        self.prepareRequestSeq = prepareRequestSeq
        self.pendingRetryRecordId = pendingRetryRecordId
        self.supportsDownloadedModels = supportsDownloadedModels
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        engine = try c.decode(String.self, forKey: .engine)
        modelId = try c.decodeIfPresent(String.self, forKey: .modelId)
        models = try c.decode([SpeechModelSnapshot].self, forKey: .models)
        appleState = try c.decode(String.self, forKey: .appleState)
        appleMessage = try c.decodeIfPresent(String.self, forKey: .appleMessage)
        blocker = try c.decodeIfPresent(String.self, forKey: .blocker)
        prepareRequestSeq = try c.decodeIfPresent(UInt64.self, forKey: .prepareRequestSeq) ?? 0
        pendingRetryRecordId = try c.decodeIfPresent(String.self, forKey: .pendingRetryRecordId)
        supportsDownloadedModels = try c.decodeIfPresent(Bool.self, forKey: .supportsDownloadedModels)
    }

    public static let empty = SpeechSnapshot(
        engine: "apple_speech", modelId: nil, models: [], appleState: "unavailable", appleMessage: nil
    )
}

public struct LiveCaptionSnapshot: Codable, Equatable, Sendable {
    public let recordId: String
    public let text: String
    public let status: String

    public init(recordId: String, text: String, status: String) {
        self.recordId = recordId
        self.text = text
        self.status = status
    }
}
