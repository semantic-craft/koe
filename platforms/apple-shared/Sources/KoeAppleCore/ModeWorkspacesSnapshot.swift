import Foundation

public struct WorkspaceExportRequest: Equatable, Sendable {
    public var recordId: String?
    public var date: String?
    public var suggestedFilename: String
    public var includeAnalysis: Bool
    public var includeSources: Bool

    public init(
        recordId: String? = nil,
        date: String? = nil,
        suggestedFilename: String,
        includeAnalysis: Bool = true,
        includeSources: Bool = true
    ) {
        self.recordId = recordId
        self.date = date
        self.suggestedFilename = suggestedFilename
        self.includeAnalysis = includeAnalysis
        self.includeSources = includeSources
    }

    public static func forQuickNote(
        _ card: QuickNoteCardSnapshot,
        includeAnalysis: Bool = true,
        includeSources: Bool = true
    ) -> WorkspaceExportRequest {
        WorkspaceExportRequest(
            recordId: card.id,
            date: nil,
            suggestedFilename: ExportFilenameSanitizer.markdownFilename(
                stem: card.title,
                fallback: CaptureMode.quickNote.title
            ),
            includeAnalysis: includeAnalysis,
            includeSources: includeSources
        )
    }

    public static func forAllDay(
        date: String,
        includeAnalysis: Bool = true,
        includeSources: Bool = true
    ) -> WorkspaceExportRequest {
        let trimmedDate = date.trimmingCharacters(in: .whitespacesAndNewlines)
        let stem = trimmedDate.isEmpty
            ? CaptureMode.allDay.title
            : "\(CaptureMode.allDay.title)-\(trimmedDate)"
        return WorkspaceExportRequest(
            recordId: nil,
            date: date,
            suggestedFilename: ExportFilenameSanitizer.markdownFilename(
                stem: stem,
                fallback: CaptureMode.allDay.title
            ),
            includeAnalysis: includeAnalysis,
            includeSources: includeSources
        )
    }

    public static func forMeeting(
        recordId: String,
        title: String?,
        includeAnalysis: Bool = true,
        includeSources: Bool = true
    ) -> WorkspaceExportRequest {
        WorkspaceExportRequest(
            recordId: recordId,
            date: nil,
            suggestedFilename: ExportFilenameSanitizer.markdownFilename(
                stem: title,
                fallback: CaptureMode.meeting.title
            ),
            includeAnalysis: includeAnalysis,
            includeSources: includeSources
        )
    }

    public func command(path: String) -> HostCommand {
        .exportWorkspaceMarkdown(
            recordId: recordId,
            date: date,
            path: path,
            includeAnalysis: includeAnalysis,
            includeSources: includeSources
        )
    }
}

public enum QuickNoteFilterSelection: Equatable, Sendable {
    case all
    case inbox
    case project(String)
}

public enum RecordFilterCategory: String, CaseIterable, Identifiable, Sendable {
    case all
    case quickNote
    case inbox
    case allDay
    case meeting
    case archived

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .all: "全部"
        case .quickNote: CaptureMode.quickNote.title
        case .inbox: "收件箱"
        case .allDay: CaptureMode.allDay.title
        case .meeting: CaptureMode.meeting.title
        case .archived: "已归档"
        }
    }
}

extension RecordSnapshot {
    public var effectiveMode: String {
        if let mode, !mode.isEmpty { return mode }
        return runId != nil ? "all_day" : "quick_note"
    }

    public var modeLabel: String {
        (CaptureMode(rawValue: effectiveMode) ?? .quickNote).title
    }

    public var isQuickNoteInbox: Bool {
        effectiveMode == "quick_note"
            && (project?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
            && !archived
    }

    public func matches(filter: RecordFilterCategory, query: String) -> Bool {
        let passesCategory: Bool = switch filter {
        case .all: true
        case .quickNote: effectiveMode == "quick_note"
        case .inbox: isQuickNoteInbox
        case .allDay: effectiveMode == "all_day"
        case .meeting: effectiveMode == "meeting"
        case .archived: archived
        }
        guard passesCategory else { return false }
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return true }
        return title.localizedCaseInsensitiveContains(trimmed)
            || preview.localizedCaseInsensitiveContains(trimmed)
            || source.localizedCaseInsensitiveContains(trimmed)
            || (project?.localizedCaseInsensitiveContains(trimmed) == true)
    }
}

extension RecordDetailSnapshot {
    public var modeLabel: String {
        (CaptureMode(rawValue: mode ?? "quick_note") ?? .quickNote).title
    }
}

public struct ModeWorkspacesSnapshot: Codable, Equatable, Sendable {
    public let picker: ModePickerSnapshot
    public let quickNote: QuickNoteWorkspaceSnapshot
    public let allDay: AllDayWorkspaceSnapshot
    public let liveMinutes: LiveMinutesWorkspaceSnapshot

    public static let empty = ModeWorkspacesSnapshot(
        picker: .empty,
        quickNote: .empty,
        allDay: .empty,
        liveMinutes: .empty
    )
}

public struct ModePickerSnapshot: Codable, Equatable, Sendable {
    public let primaryHardwareKind: String
    public let primaryHardwareTitle: String
    public let primaryHardwareBadge: String
    public let secondaryDjiReady: Bool
    public let sourceLabel: String
    public let sourceBadge: String
    public let djiState: String
    public let djiBadge: String
    public let djiBadgeTone: String
    public let djiSummary: String?
    public let djiImportVolumeId: String?
    public let djiImporting: Bool
    public let canSwitchToDji: Bool
    public let beanBadge: String
    public let beanBadgeTone: String
    public let beanControlOwner: String
    public let beanControlState: String
    public let guidanceText: String
    public let canSwitchToBean: Bool
    public let canConnectBean: Bool
    public let canReleaseToPhone: Bool
    public let cards: [ModePickerCardSnapshot]

    private enum CodingKeys: String, CodingKey {
        case primaryHardwareKind, primaryHardwareTitle, primaryHardwareBadge, secondaryDjiReady
        case sourceLabel, sourceBadge, djiState, djiBadge, djiBadgeTone, djiSummary
        case djiImportVolumeId, djiImporting, canSwitchToDji
        case beanBadge, beanBadgeTone, beanControlOwner, beanControlState, guidanceText
        case canSwitchToBean, canConnectBean, canReleaseToPhone, cards
    }

    public init(
        primaryHardwareKind: String? = nil,
        primaryHardwareTitle: String? = nil,
        primaryHardwareBadge: String? = nil,
        secondaryDjiReady: Bool = false,
        sourceLabel: String,
        sourceBadge: String,
        djiState: String = "disconnected",
        djiBadge: String = "DJI 未连接",
        djiBadgeTone: String = "muted",
        djiSummary: String? = nil,
        djiImportVolumeId: String? = nil,
        djiImporting: Bool = false,
        canSwitchToDji: Bool = false,
        beanBadge: String = "录音豆 未连接",
        beanBadgeTone: String = "muted",
        beanControlOwner: String = "mac",
        beanControlState: String? = nil,
        guidanceText: String? = nil,
        canSwitchToBean: Bool = false,
        canConnectBean: Bool = true,
        canReleaseToPhone: Bool = true,
        cards: [ModePickerCardSnapshot]
    ) {
        let resolvedKind = primaryHardwareKind ?? (djiState != "disconnected" ? "dji" : "system")
        self.primaryHardwareKind = resolvedKind
        self.primaryHardwareTitle = primaryHardwareTitle ?? (resolvedKind == "dji" ? "DJI Mic Mini 2S" : sourceLabel)
        self.primaryHardwareBadge = primaryHardwareBadge ?? (resolvedKind == "dji" ? djiBadge : sourceBadge)
        self.secondaryDjiReady = secondaryDjiReady
        self.sourceLabel = sourceLabel
        self.sourceBadge = sourceBadge
        self.djiState = djiState
        self.djiBadge = djiBadge
        self.djiBadgeTone = djiBadgeTone
        self.djiSummary = djiSummary
        self.djiImportVolumeId = djiImportVolumeId
        self.djiImporting = djiImporting
        self.canSwitchToDji = canSwitchToDji
        self.beanBadge = beanBadge
        self.beanBadgeTone = beanBadgeTone
        self.beanControlOwner = beanControlOwner
        self.beanControlState = beanControlState ?? (beanControlOwner == "phone" ? "released" : "this_device")
        self.guidanceText = guidanceText ?? "当前使用「\(sourceLabel)」，可连接录音豆随身记录，或直接打开下方模式开关。"
        self.canSwitchToBean = canSwitchToBean
        self.canConnectBean = canConnectBean
        self.canReleaseToPhone = canReleaseToPhone
        self.cards = cards
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let decodedSourceLabel = try c.decode(String.self, forKey: .sourceLabel)
        let decodedSourceBadge = try c.decode(String.self, forKey: .sourceBadge)
        let decodedDjiState = try c.decodeIfPresent(String.self, forKey: .djiState) ?? "disconnected"
        let decodedDjiBadge = try c.decodeIfPresent(String.self, forKey: .djiBadge) ?? "DJI 未连接"
        let decodedBeanBadge = try c.decodeIfPresent(String.self, forKey: .beanBadge) ?? "录音豆 未连接"
        let fallbackKind = decodedDjiState != "disconnected" ? "dji" : (decodedSourceBadge == "录音豆" ? "bean" : "system")
        let resolvedKind = try c.decodeIfPresent(String.self, forKey: .primaryHardwareKind) ?? fallbackKind
        primaryHardwareKind = resolvedKind
        primaryHardwareTitle = try c.decodeIfPresent(String.self, forKey: .primaryHardwareTitle)
            ?? (resolvedKind == "dji" ? "DJI Mic Mini 2S" : decodedSourceLabel)
        primaryHardwareBadge = try c.decodeIfPresent(String.self, forKey: .primaryHardwareBadge)
            ?? (resolvedKind == "dji" ? decodedDjiBadge : (resolvedKind == "bean" ? decodedBeanBadge : decodedSourceBadge))
        secondaryDjiReady = try c.decodeIfPresent(Bool.self, forKey: .secondaryDjiReady) ?? false
        sourceLabel = decodedSourceLabel
        sourceBadge = decodedSourceBadge
        djiState = decodedDjiState
        djiBadge = decodedDjiBadge
        djiBadgeTone = try c.decodeIfPresent(String.self, forKey: .djiBadgeTone) ?? "muted"
        djiSummary = try c.decodeIfPresent(String.self, forKey: .djiSummary)
        djiImportVolumeId = try c.decodeIfPresent(String.self, forKey: .djiImportVolumeId)
        djiImporting = try c.decodeIfPresent(Bool.self, forKey: .djiImporting) ?? false
        canSwitchToDji = try c.decodeIfPresent(Bool.self, forKey: .canSwitchToDji) ?? false
        beanBadge = decodedBeanBadge
        beanBadgeTone = try c.decodeIfPresent(String.self, forKey: .beanBadgeTone) ?? "muted"
        let owner = try c.decodeIfPresent(String.self, forKey: .beanControlOwner) ?? "mac"
        beanControlOwner = owner
        beanControlState = try c.decodeIfPresent(String.self, forKey: .beanControlState)
            ?? (owner == "phone" ? "released" : "this_device")
        guidanceText = try c.decodeIfPresent(String.self, forKey: .guidanceText)
            ?? "当前使用「\(decodedSourceLabel)」，可连接录音豆随身记录，或直接打开下方模式开关。"
        canSwitchToBean = try c.decodeIfPresent(Bool.self, forKey: .canSwitchToBean) ?? false
        canConnectBean = try c.decodeIfPresent(Bool.self, forKey: .canConnectBean) ?? true
        canReleaseToPhone = try c.decodeIfPresent(Bool.self, forKey: .canReleaseToPhone) ?? true
        cards = try c.decode([ModePickerCardSnapshot].self, forKey: .cards)
    }

    public static let defaultCards: [ModePickerCardSnapshot] = [
        ModePickerCardSnapshot(
            id: HostSection.notes.rawValue,
            mode: CaptureMode.quickNote.rawValue,
            title: CaptureMode.quickNote.title,
            subtitle: "想到就记，原文优先，收件箱与项目自由归类",
            isSessionActive: false,
            canToggleSession: true,
            statusBadge: "就绪",
            metricText: "共 0 条闪记，收件箱 0 条"
        ),
        ModePickerCardSnapshot(
            id: HostSection.allDay.rawValue,
            mode: CaptureMode.allDay.rawValue,
            title: CaptureMode.allDay.title,
            subtitle: "按事件回看全天对话，自动标记暂停与未录音空档",
            isSessionActive: false,
            canToggleSession: true,
            statusBadge: "待开启",
            metricText: "今日 0 个事件，已录 0 分钟"
        ),
        ModePickerCardSnapshot(
            id: HostSection.liveMinutes.rawValue,
            mode: CaptureMode.meeting.rawValue,
            title: CaptureMode.meeting.title,
            subtitle: "边听边整理议题与待办，会后核对完整纪要",
            isSessionActive: false,
            canToggleSession: true,
            statusBadge: "就绪",
            metricText: "往期会议 0 场"
        )
    ]

    public static let empty = ModePickerSnapshot(
        sourceLabel: "系统默认麦克风",
        sourceBadge: "系统默认",
        cards: defaultCards
    )
}

public struct ModePickerCardSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let mode: String
    public let title: String
    public let subtitle: String
    public let isSessionActive: Bool
    public let canToggleSession: Bool
    public let statusBadge: String
    public let metricText: String
}

public struct QuickNoteProjectCountSnapshot: Codable, Equatable, Identifiable, Sendable {
    public var id: String { name }
    public let name: String
    public let count: Int

    public init(name: String, count: Int) {
        self.name = name
        self.count = count
    }
}

public struct QuickNoteTopicSnapshot: Codable, Equatable, Identifiable, Sendable {
    public var id: String { "\(title):\(summary)" }
    public let title: String
    public let summary: String
    public let sources: [SourceSnapshot]
}

public struct WorkspaceSourcedItemSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let kind: String
    public let text: String
    public let state: String
    public let completed: Bool
    public let due: String?
    public let sources: [SourceSnapshot]
}

public struct QuickNoteCardSnapshot: Codable, Equatable, Identifiable, Sendable {
    public var inputVersion: UInt64?
    public let id: String
    public let title: String
    public let createdAtEpochSec: UInt64
    public let durationMs: UInt64
    public let source: String
    public let status: String
    public let archived: Bool
    public let project: String?
    public let isInbox: Bool
    public let minutesStale: Bool
    public let canSummarize: Bool
    public let segments: [SegmentSnapshot]
    public var summaryPreview: String?
    public let gist: String?
    public let topics: [QuickNoteTopicSnapshot]
    public let nextSteps: [WorkspaceSourcedItemSnapshot]
}

public struct QuickNoteWorkspaceSnapshot: Codable, Equatable, Sendable {
    public let isActive: Bool
    public let canStart: Bool
    public let sourceLabel: String
    public let inboxCount: Int
    public let totalCount: Int
    public let projects: [QuickNoteProjectCountSnapshot]
    public let selectedRecordId: String?
    public let mcpReadNote: String
    public let cards: [QuickNoteCardSnapshot]

    private enum CodingKeys: String, CodingKey {
        case isActive, canStart, sourceLabel, inboxCount, totalCount
        case projects, selectedRecordId, mcpReadNote, cards
    }

    public init(
        isActive: Bool,
        canStart: Bool = true,
        sourceLabel: String,
        inboxCount: Int,
        totalCount: Int,
        projects: [QuickNoteProjectCountSnapshot],
        selectedRecordId: String?,
        mcpReadNote: String,
        cards: [QuickNoteCardSnapshot]
    ) {
        self.isActive = isActive
        self.canStart = canStart
        self.sourceLabel = sourceLabel
        self.inboxCount = inboxCount
        self.totalCount = totalCount
        self.projects = projects
        self.selectedRecordId = selectedRecordId
        self.mcpReadNote = mcpReadNote
        self.cards = cards
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        isActive = try c.decode(Bool.self, forKey: .isActive)
        canStart = try c.decodeIfPresent(Bool.self, forKey: .canStart) ?? false
        sourceLabel = try c.decode(String.self, forKey: .sourceLabel)
        inboxCount = try c.decode(Int.self, forKey: .inboxCount)
        totalCount = try c.decode(Int.self, forKey: .totalCount)
        projects = try c.decode([QuickNoteProjectCountSnapshot].self, forKey: .projects)
        selectedRecordId = try c.decodeIfPresent(String.self, forKey: .selectedRecordId)
        mcpReadNote = try c.decode(String.self, forKey: .mcpReadNote)
        cards = try c.decode([QuickNoteCardSnapshot].self, forKey: .cards)
    }

    public static let empty = QuickNoteWorkspaceSnapshot(
        isActive: false,
        canStart: true,
        sourceLabel: "系统默认麦克风",
        inboxCount: 0,
        totalCount: 0,
        projects: [],
        selectedRecordId: nil,
        mcpReadNote: "外部 Agent 可通过只读 MCP 检索已保存闪记原文与已采纳行动，不会自动改写记录。",
        cards: []
    )

    public func filteredCards(for filter: QuickNoteFilterSelection) -> [QuickNoteCardSnapshot] {
        switch filter {
        case .all:
            return cards
        case .inbox:
            return cards.filter(\.isInbox)
        case .project(let name):
            return cards.filter { $0.project == name }
        }
    }

    public func resolvedSelectedCard(for filter: QuickNoteFilterSelection) -> QuickNoteCardSnapshot? {
        let visible = filteredCards(for: filter)
        if let selectedRecordId, let matched = visible.first(where: { $0.id == selectedRecordId }) {
            return matched
        }
        return visible.first
    }
}

extension HostSessionStore {
    public var canReleaseToPhone: Bool {
        today.picker?.canReleaseToPhone ?? (device.transferPhase != "pulling_offline")
    }

    public func toggleModeSession(_ card: ModePickerCardSnapshot) {
        if card.isSessionActive {
            send(.captureAction(action: .end))
        } else if let mode = CaptureMode(rawValue: card.mode) {
            send(.startCaptureMode(mode: mode, stayOnPage: true))
        }
        bridgeActions.flushBleOutbound()
    }
}
