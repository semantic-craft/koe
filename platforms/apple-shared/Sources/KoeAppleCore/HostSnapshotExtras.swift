import Foundation

public struct ReviewCountsSnapshot: Codable, Equatable, Sendable {
    public let proposedTaskCount: Int
    public let proposedMemoryCount: Int
    public let proposedActionCount: Int
    public let activeMemoryCount: Int

    public init(
        proposedTaskCount: Int = 0,
        proposedMemoryCount: Int = 0,
        proposedActionCount: Int = 0,
        activeMemoryCount: Int = 0
    ) {
        self.proposedTaskCount = proposedTaskCount
        self.proposedMemoryCount = proposedMemoryCount
        self.proposedActionCount = proposedActionCount
        self.activeMemoryCount = activeMemoryCount
    }
}

public struct CaptureSpanSnapshot: Codable, Equatable, Sendable {
    public let epoch: UInt64
    public let startNs: UInt64
    public let sampleOffset: UInt64
    public let sampleCount: UInt64

    public init(epoch: UInt64, startNs: UInt64, sampleOffset: UInt64, sampleCount: UInt64) {
        self.epoch = epoch
        self.startNs = startNs
        self.sampleOffset = sampleOffset
        self.sampleCount = sampleCount
    }
}

public struct CaptureLaneDetailSnapshot: Codable, Equatable, Identifiable, Sendable {
    public var id: String { lane }
    public let lane: String
    public let audioPath: String?
    public let sampleRate: UInt32?
    public let durationMs: UInt64
    public let interruption: String?
    public let timeline: [CaptureSpanSnapshot]

    private enum CodingKeys: String, CodingKey {
        case lane, audioPath, sampleRate, durationMs, interruption, timeline
    }

    public init(
        lane: String,
        audioPath: String? = nil,
        sampleRate: UInt32? = nil,
        durationMs: UInt64 = 0,
        interruption: String? = nil,
        timeline: [CaptureSpanSnapshot] = []
    ) {
        self.lane = lane
        self.audioPath = audioPath
        self.sampleRate = sampleRate
        self.durationMs = durationMs
        self.interruption = interruption
        self.timeline = timeline
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        lane = try c.decode(String.self, forKey: .lane)
        audioPath = try c.decodeIfPresent(String.self, forKey: .audioPath)
        sampleRate = try c.decodeIfPresent(UInt32.self, forKey: .sampleRate)
        durationMs = try c.decodeIfPresent(UInt64.self, forKey: .durationMs) ?? 0
        interruption = try c.decodeIfPresent(String.self, forKey: .interruption)
        timeline = try c.decodeIfPresent([CaptureSpanSnapshot].self, forKey: .timeline) ?? []
    }
}

public struct RecordWindowSnapshot: Codable, Equatable, Sendable {
    public let windowDays: UInt32?
    public let loadedCount: Int
    public let totalLiveCount: Int
    public let hasMore: Bool
    public let oldestLoadedEpochSec: UInt64?
    public let distinctProjects: [String]

    public static let empty = RecordWindowSnapshot(
        windowDays: 7,
        loadedCount: 0,
        totalLiveCount: 0,
        hasMore: false,
        oldestLoadedEpochSec: nil,
        distinctProjects: []
    )

    private enum CodingKeys: String, CodingKey {
        case windowDays, loadedCount, totalLiveCount, hasMore, oldestLoadedEpochSec, distinctProjects
    }

    public init(
        windowDays: UInt32? = nil,
        loadedCount: Int = 0,
        totalLiveCount: Int = 0,
        hasMore: Bool = false,
        oldestLoadedEpochSec: UInt64? = nil,
        distinctProjects: [String] = []
    ) {
        self.windowDays = windowDays
        self.loadedCount = loadedCount
        self.totalLiveCount = totalLiveCount
        self.hasMore = hasMore
        self.oldestLoadedEpochSec = oldestLoadedEpochSec
        self.distinctProjects = distinctProjects
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        windowDays = try c.decodeIfPresent(UInt32.self, forKey: .windowDays)
        loadedCount = try c.decodeIfPresent(Int.self, forKey: .loadedCount) ?? 0
        totalLiveCount = try c.decodeIfPresent(Int.self, forKey: .totalLiveCount) ?? loadedCount
        hasMore = try c.decodeIfPresent(Bool.self, forKey: .hasMore) ?? (loadedCount < totalLiveCount)
        oldestLoadedEpochSec = try c.decodeIfPresent(UInt64.self, forKey: .oldestLoadedEpochSec)
        distinctProjects = try c.decodeIfPresent([String].self, forKey: .distinctProjects) ?? []
    }

    public static func fallback(for records: [RecordSnapshot]) -> RecordWindowSnapshot {
        RecordWindowSnapshot(
            windowDays: nil,
            loadedCount: records.count,
            totalLiveCount: records.count,
            hasMore: false,
            oldestLoadedEpochSec: records.map(\.createdAtEpochSec).min(),
            distinctProjects: []
        )
    }

    public static func nextWindowDays(after currentDays: UInt32?) -> UInt32? {
        guard let currentDays else { return nil }
        if currentDays < 30 { return 30 }
        if currentDays < 90 { return 90 }
        return nil
    }
}

public struct PendingRecordingSnapshot: Codable, Equatable, Identifiable, Sendable {
    public var id: String { recordId }
    public let recordId: String
    public let title: String
    public let reason: String
    public let action: String

    public var processingAction: (title: String, command: HostCommand)? {
        switch action {
        case "transcribe": ("转写录音", .transcribe(recordId: recordId))
        case "summarize": ("整理纪要", .summarize(recordId: recordId))
        default: nil
        }
    }
}

public struct PendingQueueSnapshot: Codable, Equatable, Sendable {
    public let totalCount: Int
    public let items: [PendingRecordingSnapshot]
    public let currentId: String?
    public let nextId: String?

    public static let empty = Self(totalCount: 0, items: [], currentId: nil, nextId: nil)
}

public struct ResumeListeningSnapshot: Codable, Equatable, Sendable {
    public let recordId: String
    public let title: String
    public let positionMs: UInt64
    public let durationMs: UInt64
}

public struct RecordSearchHitSnapshot: Codable, Equatable, Identifiable, Sendable {
    public var id: String {
        if let matchedSegmentId {
            return "\(record.id):\(matchedSegmentId)"
        }
        return record.id
    }
    public let record: RecordSnapshot
    public let matchedSegmentId: String?
    public let category: String?
    public var categoryLabel: String? {
        switch category {
        case "title": "标题"
        case "project": "项目"
        case "summary": "纪要"
        case "item": "事项"
        case "transcript": "原文"
        case "mode": "模式"
        default: nil
        }
    }
    public let snippet: String
    public var visibleSnippet: String? {
        guard !snippet.isEmpty, category != "title" || snippet != record.title else { return nil }
        return snippet
    }
    public let startMs: UInt64?

    private enum CodingKeys: String, CodingKey {
        case record, matchedSegmentId, category, snippet, startMs
    }

    public init(
        record: RecordSnapshot,
        matchedSegmentId: String? = nil,
        category: String? = nil,
        snippet: String,
        startMs: UInt64? = nil
    ) {
        self.record = record
        self.matchedSegmentId = matchedSegmentId
        self.category = category
        self.snippet = snippet
        self.startMs = startMs
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        record = try c.decode(RecordSnapshot.self, forKey: .record)
        matchedSegmentId = try c.decodeIfPresent(String.self, forKey: .matchedSegmentId)
        category = try c.decodeIfPresent(String.self, forKey: .category)
        snippet = try c.decodeIfPresent(String.self, forKey: .snippet) ?? ""
        startMs = try c.decodeIfPresent(UInt64.self, forKey: .startMs)
    }
}

public struct RecordSearchSnapshot: Codable, Equatable, Sendable {
    public let query: String
    public let totalHits: Int
    public let hits: [RecordSearchHitSnapshot]

    public static let empty = RecordSearchSnapshot(query: "", totalHits: 0, hits: [])

    private enum CodingKeys: String, CodingKey {
        case query, totalHits, hits
    }

    public init(query: String = "", totalHits: Int = 0, hits: [RecordSearchHitSnapshot] = []) {
        self.query = query
        self.totalHits = totalHits
        self.hits = hits
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        query = try c.decodeIfPresent(String.self, forKey: .query) ?? ""
        hits = try c.decodeIfPresent([RecordSearchHitSnapshot].self, forKey: .hits) ?? []
        totalHits = try c.decodeIfPresent(Int.self, forKey: .totalHits) ?? hits.count
    }
}
