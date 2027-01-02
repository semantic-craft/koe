import Foundation

public struct SourceSnapshot: Codable, Equatable, Identifiable, Sendable {
    public var id: String { "\(recordId):\(segmentId)" }
    public let recordId: String
    public let segmentId: String
    public let title: String
    public let quote: String
    public let startMs: UInt64
    public var marksMs: [UInt64] = []
    public var speaker: String?
}

extension SourceSnapshot {
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        recordId = try c.decode(String.self, forKey: .recordId)
        segmentId = try c.decode(String.self, forKey: .segmentId)
        title = try c.decode(String.self, forKey: .title)
        quote = try c.decode(String.self, forKey: .quote)
        speaker = try c.decodeIfPresent(String.self, forKey: .speaker)
        startMs = try c.decode(UInt64.self, forKey: .startMs)
        marksMs = try c.decodeIfPresent([UInt64].self, forKey: .marksMs) ?? []
    }

    public init(recordId: String, title: String, segment: SegmentSnapshot) {
        self.init(recordId: segment.recordId ?? recordId, segmentId: segment.segmentId ?? segment.id,
                  title: title, quote: segment.text, startMs: segment.startMs, marksMs: segment.marksMs)
    }
}

public struct SpeakerSummarySnapshot: Codable, Equatable, Identifiable, Sendable {
    public var id: String { name }
    public let name: String
    public let segmentCount: Int
    public let firstSegmentId: String

    public init(name: String, segmentCount: Int, firstSegmentId: String) {
        self.name = name
        self.segmentCount = segmentCount
        self.firstSegmentId = firstSegmentId
    }
}

public struct SegmentSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let text: String
    public let originalText: String?
    public let isEdited: Bool
    public let startMs: UInt64
    public let endMs: UInt64
    public var timed: Bool?
    public let audioAvailable: Bool?
    public var canReplay: Bool { timed != false && audioAvailable != false }
    public let speaker: String?
    // id is entry-wide. These optional fields identify the original sentence within its recording.
    public let recordId: String?
    public let segmentId: String?
    public let contentRevision: UInt64?
    public let revision: UInt32?
    public var fileStartMs: UInt64?
    public let marksMs: [UInt64]

    private enum CodingKeys: String, CodingKey {
        case id, text, originalText, isEdited, startMs, endMs, timed, speaker, audioAvailable
        case recordId, segmentId, contentRevision, revision, marksMs, fileStartMs
    }

    public init(id: String, text: String, originalText: String? = nil, isEdited: Bool = false,
                startMs: UInt64, endMs: UInt64, timed: Bool? = nil, speaker: String? = nil,
                recordId: String? = nil, segmentId: String? = nil, contentRevision: UInt64? = nil,
                revision: UInt32? = nil, marksMs: [UInt64] = [], audioAvailable: Bool? = nil) {
        self.id = id; self.text = text; self.originalText = originalText; self.isEdited = isEdited
        self.startMs = startMs; self.endMs = endMs; self.timed = timed; self.speaker = speaker
        self.recordId = recordId; self.segmentId = segmentId; self.contentRevision = contentRevision
        self.revision = revision; self.marksMs = marksMs
        self.audioAvailable = audioAvailable
    }
}

extension SegmentSnapshot {
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        text = try c.decode(String.self, forKey: .text)
        originalText = try c.decodeIfPresent(String.self, forKey: .originalText)
        isEdited = try c.decodeIfPresent(Bool.self, forKey: .isEdited) ?? false
        startMs = try c.decode(UInt64.self, forKey: .startMs)
        endMs = try c.decode(UInt64.self, forKey: .endMs)
        timed = try c.decodeIfPresent(Bool.self, forKey: .timed)
        audioAvailable = try c.decodeIfPresent(Bool.self, forKey: .audioAvailable)
        speaker = try c.decodeIfPresent(String.self, forKey: .speaker)
        recordId = try c.decodeIfPresent(String.self, forKey: .recordId)
        segmentId = try c.decodeIfPresent(String.self, forKey: .segmentId)
        contentRevision = try c.decodeIfPresent(UInt64.self, forKey: .contentRevision)
        revision = try c.decodeIfPresent(UInt32.self, forKey: .revision)
        fileStartMs = try c.decodeIfPresent(UInt64.self, forKey: .fileStartMs)
        marksMs = try c.decodeIfPresent([UInt64].self, forKey: .marksMs) ?? []
    }
}

public struct RecordSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let displayTitle: String?
    public let beanOfflineNote: Bool?
    public let recordStage: String?
    public let id: String
    public let title: String
    public let createdAtEpochSec: UInt64
    public let durationMs: UInt64
    public let source: String
    public let status: String
    public let segmentCount: Int
    public var summaryPreview: String?
    public let preview: String
    public let archived: Bool
    public let canTrash: Bool
    public let isTranscribing: Bool
    public var runId: String?
    public var ordinal: UInt64?
    public var mode: String?
    public var project: String?

    private enum CodingKeys: String, CodingKey {
        case displayTitle, beanOfflineNote, recordStage
        case id, title, createdAtEpochSec, durationMs, source, status, segmentCount, preview, summaryPreview
        case archived, canTrash, isTranscribing, runId, ordinal, mode, project
    }

    public init(
        id: String,
        title: String,
        createdAtEpochSec: UInt64,
        durationMs: UInt64,
        source: String,
        status: String,
        segmentCount: Int,
        preview: String,
        archived: Bool,
        canTrash: Bool? = nil,
        isTranscribing: Bool = false,
        runId: String? = nil,
        ordinal: UInt64? = nil,
        mode: String? = nil,
        project: String? = nil,
        displayTitle: String? = nil,
        beanOfflineNote: Bool? = nil,
        recordStage: String? = nil
    ) {
        self.displayTitle = displayTitle
        self.beanOfflineNote = beanOfflineNote
        self.recordStage = recordStage
        self.id = id
        self.title = title
        self.createdAtEpochSec = createdAtEpochSec
        self.durationMs = durationMs
        self.source = source
        self.status = status
        self.segmentCount = segmentCount
        self.preview = preview
        self.archived = archived
        self.canTrash = canTrash ?? !archived
        self.isTranscribing = isTranscribing
        self.runId = runId
        self.ordinal = ordinal
        self.mode = mode
        self.project = project
    }
}

extension RecordSnapshot {
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        displayTitle = try c.decodeIfPresent(String.self, forKey: .displayTitle)
        beanOfflineNote = try c.decodeIfPresent(Bool.self, forKey: .beanOfflineNote)
        recordStage = try c.decodeIfPresent(String.self, forKey: .recordStage)
        id = try c.decode(String.self, forKey: .id)
        title = try c.decode(String.self, forKey: .title)
        createdAtEpochSec = try c.decode(UInt64.self, forKey: .createdAtEpochSec)
        durationMs = try c.decode(UInt64.self, forKey: .durationMs)
        source = try c.decode(String.self, forKey: .source)
        status = try c.decode(String.self, forKey: .status)
        segmentCount = try c.decode(Int.self, forKey: .segmentCount)
        summaryPreview = try c.decodeIfPresent(String.self, forKey: .summaryPreview)
        preview = try c.decode(String.self, forKey: .preview)
        let decodedArchived = try c.decodeIfPresent(Bool.self, forKey: .archived) ?? false
        archived = decodedArchived
        canTrash = try c.decodeIfPresent(Bool.self, forKey: .canTrash) ?? !decodedArchived
        isTranscribing = try c.decodeIfPresent(Bool.self, forKey: .isTranscribing) ?? false
        runId = try c.decodeIfPresent(String.self, forKey: .runId)
        ordinal = try c.decodeIfPresent(UInt64.self, forKey: .ordinal)
        mode = try c.decodeIfPresent(String.self, forKey: .mode)
        project = try c.decodeIfPresent(String.self, forKey: .project)
    }
}

public struct SummaryChapterSnapshot: Codable, Equatable, Sendable {
    public let title: String
    public let startMs: UInt64
    public let segmentId: String
}

public struct StructuredPointSnapshot: Codable, Equatable, Sendable {
    public let text: String
    public let owner: String?
    public let due: String?
    public let citations: [String]
}

public struct StructuredTopicSnapshot: Codable, Equatable, Sendable {
    public let title: String
    public let summary: String
    public let citations: [String]
    public let points: [StructuredPointSnapshot]
}

public struct StructuredTermSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let term: String
    public let definition: String
    public var heard: [String]?
    public let adoption: String
    public let citations: [String]

    public var id: String { term }
    public var isAdopted: Bool { adoption == "adopted" }
}

public struct StructuredMinutesSnapshot: Codable, Equatable, Sendable {
    public let title: String
    public let overview: String
    public let chapters: [SummaryChapterSnapshot]
    public let topics: [StructuredTopicSnapshot]
    public let decisions: [StructuredPointSnapshot]
    public let actions: [StructuredPointSnapshot]
    public let questions: [StructuredPointSnapshot]
    public var overviewPoints: [StructuredPointSnapshot]?
    public var terms: [StructuredTermSnapshot]?
}

public struct SummarySnapshot: Codable, Equatable, Identifiable, Sendable {
    public var imported: Bool?
    public let title: String
    public let text: String
    public let sources: [SourceSnapshot]

    public var id: String { "\(title)\u{1F}\(text)" }

    public init(title: String, text: String, sources: [SourceSnapshot]) {
        self.title = title
        self.text = text
        self.sources = sources
    }
}

public struct SummarySectionItem: Identifiable, Equatable, Sendable {
    public let id: String
    public let section: SummarySnapshot

    public static func keyed(_ sections: [SummarySnapshot]) -> [SummarySectionItem] {
        var used: Set<String> = []
        return sections.map { section in
            let base = section.id
            var candidate = base
            var suffix = 2
            while used.contains(candidate) {
                candidate = "\(base)#\(suffix)"
                suffix += 1
            }
            used.insert(candidate)
            return SummarySectionItem(id: candidate, section: section)
        }
    }
}

public struct RecordDetailSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let displayTitle: String?
    public let beanOfflineNote: Bool?
    public let recordStage: String?
    public let needsTextSummaryConsent: Bool
    public let id: String
    public let title: String
    public let createdAtEpochSec: UInt64
    public let durationMs: UInt64
    public let source: String
    public let status: String
    public let archived: Bool
    public var mode: String?
    public var project: String?
    public var runId: String?
    public var ordinal: UInt64?
    public let segments: [SegmentSnapshot]
    public var structuredMinutes: StructuredMinutesSnapshot?
    public var writing: RecordingWritingSnapshot?
    public let summary: [SummarySnapshot]
    public let highlights: [SourceSnapshot]
    public let inputVersion: UInt64?
    public let unalignedMarksMs: [UInt64]
    public let audioPath: String?
    public let canRetranscribe: Bool
    public let completedCloudChunks: UInt64
    private let retryEngineHint: String?

    public var transcriptionRetryHint: String? {
        if let retryEngineHint { return retryEngineHint }
        guard completedCloudChunks > 0 else { return nil }
        return "已保存 \(completedCloudChunks) 段转写。重试会复用原音和配置仍匹配的片段。其余片段会重新上传，可能再次计费。"
    }

    public let isProcessing: Bool
    public let canTrash: Bool
    public let minutesStale: Bool
    public let canEditTranscript: Bool
    public let speakers: [SpeakerSummarySnapshot]
    public let captureLanes: [CaptureLaneDetailSnapshot]

    private enum CodingKeys: String, CodingKey {
        case displayTitle, beanOfflineNote, recordStage, needsTextSummaryConsent
        case id, title, createdAtEpochSec, durationMs, source, status, archived, mode, project, runId, ordinal
        case segments, structuredMinutes, writing, summary, highlights, audioPath, canRetranscribe, isProcessing, canTrash
        case minutesStale, canEditTranscript, speakers, captureLanes, inputVersion, unalignedMarksMs, completedCloudChunks, retryEngineHint
    }

    public init(id: String, title: String, createdAtEpochSec: UInt64, durationMs: UInt64,
                source: String, status: String, archived: Bool = false, mode: String? = nil,
                project: String? = nil, runId: String? = nil, ordinal: UInt64? = nil,
                segments: [SegmentSnapshot],
                summary: [SummarySnapshot], highlights: [SourceSnapshot], audioPath: String? = nil,
                canRetranscribe: Bool = false, completedCloudChunks: UInt64 = 0, retryEngineHint: String? = nil,
                isProcessing: Bool = false, canTrash: Bool? = nil,
                minutesStale: Bool = false, canEditTranscript: Bool = false,
                speakers: [SpeakerSummarySnapshot] = [],
                captureLanes: [CaptureLaneDetailSnapshot] = [], inputVersion: UInt64? = nil,
                unalignedMarksMs: [UInt64] = [],
                displayTitle: String? = nil,
                beanOfflineNote: Bool? = nil,
                recordStage: String? = nil,
                needsTextSummaryConsent: Bool = false) {
        self.displayTitle = displayTitle
        self.beanOfflineNote = beanOfflineNote
        self.recordStage = recordStage
        self.needsTextSummaryConsent = needsTextSummaryConsent
        self.id = id; self.title = title; self.createdAtEpochSec = createdAtEpochSec; self.durationMs = durationMs
        self.source = source; self.status = status; self.archived = archived; self.mode = mode; self.project = project
        self.runId = runId; self.ordinal = ordinal
        self.segments = segments; self.summary = summary; self.highlights = highlights; self.audioPath = audioPath
        self.canRetranscribe = canRetranscribe; self.isProcessing = isProcessing
        self.completedCloudChunks = completedCloudChunks
        self.retryEngineHint = retryEngineHint
        self.canTrash = canTrash ?? (!archived && !isProcessing)
        self.minutesStale = minutesStale; self.canEditTranscript = canEditTranscript
        self.speakers = speakers; self.captureLanes = captureLanes
        self.inputVersion = inputVersion; self.unalignedMarksMs = unalignedMarksMs
    }
}

extension RecordDetailSnapshot {
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        displayTitle = try c.decodeIfPresent(String.self, forKey: .displayTitle)
        beanOfflineNote = try c.decodeIfPresent(Bool.self, forKey: .beanOfflineNote)
        recordStage = try c.decodeIfPresent(String.self, forKey: .recordStage)
        needsTextSummaryConsent = try c.decodeIfPresent(Bool.self, forKey: .needsTextSummaryConsent) ?? false
        id = try c.decode(String.self, forKey: .id)
        title = try c.decode(String.self, forKey: .title)
        createdAtEpochSec = try c.decode(UInt64.self, forKey: .createdAtEpochSec)
        durationMs = try c.decode(UInt64.self, forKey: .durationMs)
        source = try c.decode(String.self, forKey: .source)
        status = try c.decode(String.self, forKey: .status)
        let decodedArchived = try c.decodeIfPresent(Bool.self, forKey: .archived) ?? false
        archived = decodedArchived
        mode = try c.decodeIfPresent(String.self, forKey: .mode)
        project = try c.decodeIfPresent(String.self, forKey: .project)
        runId = try c.decodeIfPresent(String.self, forKey: .runId)
        ordinal = try c.decodeIfPresent(UInt64.self, forKey: .ordinal)
        segments = try c.decode([SegmentSnapshot].self, forKey: .segments)
        structuredMinutes = try c.decodeIfPresent(StructuredMinutesSnapshot.self, forKey: .structuredMinutes)
        writing = try c.decodeIfPresent(RecordingWritingSnapshot.self, forKey: .writing)
        summary = try c.decode([SummarySnapshot].self, forKey: .summary)
        highlights = try c.decode([SourceSnapshot].self, forKey: .highlights)
        inputVersion = try c.decodeIfPresent(UInt64.self, forKey: .inputVersion)
        unalignedMarksMs = try c.decodeIfPresent([UInt64].self, forKey: .unalignedMarksMs) ?? []
        audioPath = try c.decodeIfPresent(String.self, forKey: .audioPath)
        canRetranscribe = try c.decode(Bool.self, forKey: .canRetranscribe)
        completedCloudChunks = try c.decodeIfPresent(UInt64.self, forKey: .completedCloudChunks) ?? 0
        retryEngineHint = try c.decodeIfPresent(String.self, forKey: .retryEngineHint)
        let decodedProcessing = try c.decode(Bool.self, forKey: .isProcessing)
        isProcessing = decodedProcessing
        canTrash = try c.decodeIfPresent(Bool.self, forKey: .canTrash) ?? (!decodedArchived && !decodedProcessing)
        minutesStale = try c.decodeIfPresent(Bool.self, forKey: .minutesStale) ?? false
        canEditTranscript = try c.decodeIfPresent(Bool.self, forKey: .canEditTranscript) ?? false
        speakers = try c.decodeIfPresent([SpeakerSummarySnapshot].self, forKey: .speakers) ?? []
        captureLanes = try c.decodeIfPresent([CaptureLaneDetailSnapshot].self, forKey: .captureLanes) ?? []
    }
}

public struct TrashRecordSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let title: String
    public let createdAtEpochSec: UInt64
    public let durationMs: UInt64
    public let source: String
    public let segmentCount: Int
    public let preview: String
    public let trashedAtMs: UInt64
    public let expiresAtMs: UInt64
    public let remainingDays: Int
}

public struct UndoTrashSnapshot: Codable, Equatable, Sendable {
    public let recordId: String
    public let title: String
    public let recordIds: [String]?

    public var effectiveRecordIds: [String] {
        if let recordIds, !recordIds.isEmpty {
            return recordIds
        }
        return [recordId]
    }

    public var count: Int {
        effectiveRecordIds.count
    }

    public init(recordId: String, title: String, recordIds: [String]? = nil) {
        self.recordId = recordId
        self.title = title
        self.recordIds = recordIds
    }
}

public struct RelatedItemHintSnapshot: Codable, Equatable, Sendable {
    public let existingItemId: String
    public let existingText: String
    public var existingDue: String?
    public let relation: String
    public let scoreMilli: UInt16

    public var label: String {
        let prefix = relation == "possible_update" ? "疑似改期/修订" : "疑似重复"
        if let existingDue, !existingDue.isEmpty {
            return "\(prefix)：\(existingText)（\(existingDue)）"
        }
        return "\(prefix)：\(existingText)"
    }
}

public struct TaskSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let text: String
    public let state: String
    public let completed: Bool
    public let due: String?
    public let sources: [SourceSnapshot]
    public var relatedHint: RelatedItemHintSnapshot?
}

public struct MemorySnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let text: String
    public let state: String
    public let sources: [SourceSnapshot]
    public var relatedHint: RelatedItemHintSnapshot?
}

public struct AskMessageSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let role: String
    public let text: String
    public let mode: String
    public let sources: [SourceSnapshot]
}

public struct AskSnapshot: Codable, Equatable, Sendable {
    public let scope: String
    public let recordId: String?
    public let phase: String
    public let messages: [AskMessageSnapshot]
}

public struct CaptureLaneSnapshot: Codable, Equatable, Sendable {
    public let nextSequence: UInt64
    public let sampleRate: UInt32?
    public var durationMs: UInt64 = 0
    public let started: Bool
    public let stopped: Bool
    public let error: String?
    public let interruption: String?

    private enum CodingKeys: String, CodingKey {
        case nextSequence, sampleRate, durationMs, started, stopped, error, interruption
    }

    public init(nextSequence: UInt64, sampleRate: UInt32? = nil, durationMs: UInt64 = 0,
                started: Bool, stopped: Bool, error: String? = nil, interruption: String? = nil) {
        self.nextSequence = nextSequence; self.sampleRate = sampleRate; self.durationMs = durationMs
        self.started = started; self.stopped = stopped; self.error = error; self.interruption = interruption
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        nextSequence = try c.decode(UInt64.self, forKey: .nextSequence)
        sampleRate = try c.decodeIfPresent(UInt32.self, forKey: .sampleRate)
        durationMs = try c.decodeIfPresent(UInt64.self, forKey: .durationMs) ?? 0
        started = try c.decode(Bool.self, forKey: .started)
        stopped = try c.decode(Bool.self, forKey: .stopped)
        error = try c.decodeIfPresent(String.self, forKey: .error)
        interruption = try c.decodeIfPresent(String.self, forKey: .interruption)
    }
}

public struct MicrophoneSnapshot: Codable, Equatable, Sendable {
    public let recordId: String
    public let sessionId: String
    public let lane: String
    public let inputId: String
    public var inputLabel: String = "Mac 麦克风"
    public var inputBadge: String = "系统默认"
    public let phase: String
    public let nextSequence: UInt64
    public let durationMs: UInt64
    public var level: Double = 0.0
    public let error: String?
    public let interruption: String?
    public let epoch: UInt64
    public let clockNs: UInt64?
    public var includeSystem: Bool = false
    public var stereoSplit: Bool = false
    public let lanes: [String: CaptureLaneSnapshot]

    private enum CodingKeys: String, CodingKey {
        case recordId, sessionId, lane, inputId, inputLabel, inputBadge, phase, nextSequence, durationMs
        case level, error, interruption, epoch, clockNs, includeSystem, stereoSplit, lanes
    }
}

extension MicrophoneSnapshot {
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        recordId = try c.decode(String.self, forKey: .recordId)
        sessionId = try c.decode(String.self, forKey: .sessionId)
        lane = try c.decode(String.self, forKey: .lane)
        inputId = try c.decode(String.self, forKey: .inputId)
        inputLabel = try c.decodeIfPresent(String.self, forKey: .inputLabel) ?? "Mac 麦克风"
        inputBadge = try c.decodeIfPresent(String.self, forKey: .inputBadge) ?? "系统默认"
        phase = try c.decode(String.self, forKey: .phase)
        nextSequence = try c.decode(UInt64.self, forKey: .nextSequence)
        durationMs = try c.decode(UInt64.self, forKey: .durationMs)
        level = try c.decodeIfPresent(Double.self, forKey: .level) ?? 0.0
        error = try c.decodeIfPresent(String.self, forKey: .error)
        interruption = try c.decodeIfPresent(String.self, forKey: .interruption)
        epoch = try c.decode(UInt64.self, forKey: .epoch)
        clockNs = try c.decodeIfPresent(UInt64.self, forKey: .clockNs)
        includeSystem = try c.decodeIfPresent(Bool.self, forKey: .includeSystem) ?? false
        stereoSplit = try c.decodeIfPresent(Bool.self, forKey: .stereoSplit) ?? false
        lanes = try c.decode([String: CaptureLaneSnapshot].self, forKey: .lanes)
    }
}

public struct HostSnapshot: Codable, Equatable, Sendable {
    public var platform: HostPlatformSnapshot = .macosDefault
    public var speech: SpeechSnapshot = .empty
    public var appUpdate: AppUpdateSnapshot = .empty
    public var liveCaption: LiveCaptionSnapshot?
    public var microphone: MicrophoneSnapshot?
    public var capture: CaptureStudioSnapshot = .empty
    public var dji: DjiSnapshot = .empty
    public var inboxSync: InboxSyncSnapshot = .empty
    public var libraryBackup: LibraryBackupSnapshot?
    public var lifecycle: LifecycleSnapshot?
    public var activeCapture: ActiveCaptureSnapshot?
    public var workspaces: ModeWorkspacesSnapshot?
    public var reviewCounts: ReviewCountsSnapshot?
    public var recordWindow: RecordWindowSnapshot?
    public var recordSearch: RecordSearchSnapshot = .empty
    public var pendingQueue: PendingQueueSnapshot = .empty
    public var resumeListening: ResumeListeningSnapshot?
    public let version: UInt32
    public let generation: UInt64
    public let section: String
    public let canGoBack: Bool
    public let selectedRecordId: String?
    public let focusSegmentId: String?
    public let records: [RecordSnapshot]
    public let trashRecords: [TrashRecordSnapshot]
    public let undoTrash: UndoTrashSnapshot?
    public let detail: RecordDetailSnapshot?
    public let tasks: [TaskSnapshot]
    public let memories: [MemorySnapshot]
    public let ask: AskSnapshot
    public let device: DeviceSnapshot
    public let provider: ProviderSnapshot
    public let playback: PlaybackSnapshot
    public let error: String?
    public let notice: String?

    private enum CodingKeys: String, CodingKey {
        case platform, liveCaption, speech, appUpdate, pendingQueue, resumeListening
        case activeCapture, workspaces, reviewCounts, recordWindow, recordSearch, dji, inboxSync, libraryBackup
        case microphone, capture, lifecycle, version, generation, section, canGoBack
        case selectedRecordId, focusSegmentId, records
        case trashRecords, undoTrash, detail, tasks, memories, ask
        case device, provider, playback, error, notice
    }

    public static let empty = HostSnapshot(
        version: 2, generation: 0, section: "today", canGoBack: false,
        selectedRecordId: nil, focusSegmentId: nil, records: [],
        trashRecords: [], undoTrash: nil, detail: nil, tasks: [], memories: [],
        ask: AskSnapshot(scope: "all", recordId: nil, phase: "idle", messages: []),
        device: .empty,
        provider: .empty,
        playback: PlaybackSnapshot(recordId: nil, positionMs: 0, isPlaying: false, requestId: 0, lane: nil, lanes: [], asset: nil),
        error: nil, notice: nil
    )
}

extension HostSnapshot {
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        platform = try c.decodeIfPresent(HostPlatformSnapshot.self, forKey: .platform) ?? .macosDefault
        speech = try c.decodeIfPresent(SpeechSnapshot.self, forKey: .speech) ?? .empty
        appUpdate = try c.decodeIfPresent(AppUpdateSnapshot.self, forKey: .appUpdate) ?? .empty
        liveCaption = try c.decodeIfPresent(LiveCaptionSnapshot.self, forKey: .liveCaption)
        microphone = try c.decodeIfPresent(MicrophoneSnapshot.self, forKey: .microphone)
        capture = try c.decodeIfPresent(CaptureStudioSnapshot.self, forKey: .capture) ?? .empty
        dji = try c.decodeIfPresent(DjiSnapshot.self, forKey: .dji) ?? .empty
        inboxSync = try c.decodeIfPresent(InboxSyncSnapshot.self, forKey: .inboxSync) ?? .empty
        libraryBackup = try c.decodeIfPresent(LibraryBackupSnapshot.self, forKey: .libraryBackup)
        lifecycle = try c.decodeIfPresent(LifecycleSnapshot.self, forKey: .lifecycle)
        activeCapture = try c.decodeIfPresent(ActiveCaptureSnapshot.self, forKey: .activeCapture)
        workspaces = try c.decodeIfPresent(ModeWorkspacesSnapshot.self, forKey: .workspaces)
        reviewCounts = try c.decodeIfPresent(ReviewCountsSnapshot.self, forKey: .reviewCounts)
        version = try c.decode(UInt32.self, forKey: .version)
        generation = try c.decode(UInt64.self, forKey: .generation)
        section = try c.decode(String.self, forKey: .section)
        canGoBack = try c.decode(Bool.self, forKey: .canGoBack)
        selectedRecordId = try c.decodeIfPresent(String.self, forKey: .selectedRecordId)
        focusSegmentId = try c.decodeIfPresent(String.self, forKey: .focusSegmentId)
        let decodedRecords = try c.decode([RecordSnapshot].self, forKey: .records)
        records = decodedRecords
        recordWindow = try c.decodeIfPresent(RecordWindowSnapshot.self, forKey: .recordWindow)
            ?? RecordWindowSnapshot.fallback(for: decodedRecords)
        recordSearch = try c.decodeIfPresent(RecordSearchSnapshot.self, forKey: .recordSearch) ?? .empty
        pendingQueue = try c.decodeIfPresent(PendingQueueSnapshot.self, forKey: .pendingQueue) ?? .empty
        resumeListening = try c.decodeIfPresent(ResumeListeningSnapshot.self, forKey: .resumeListening)
        trashRecords = try c.decodeIfPresent([TrashRecordSnapshot].self, forKey: .trashRecords) ?? []
        undoTrash = try c.decodeIfPresent(UndoTrashSnapshot.self, forKey: .undoTrash)
        detail = try c.decodeIfPresent(RecordDetailSnapshot.self, forKey: .detail)
        tasks = try c.decode([TaskSnapshot].self, forKey: .tasks)
        memories = try c.decode([MemorySnapshot].self, forKey: .memories)
        ask = try c.decode(AskSnapshot.self, forKey: .ask)
        device = try c.decode(DeviceSnapshot.self, forKey: .device)
        provider = try c.decode(ProviderSnapshot.self, forKey: .provider)
        playback = try c.decode(PlaybackSnapshot.self, forKey: .playback)
        error = try c.decodeIfPresent(String.self, forKey: .error)
        notice = try c.decodeIfPresent(String.self, forKey: .notice)
    }
}
