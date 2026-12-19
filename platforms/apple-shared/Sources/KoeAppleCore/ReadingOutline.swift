import Foundation

extension RecordDetailSnapshot {
    public static func deduplicatedHighlights(_ highlights: [SourceSnapshot]) -> [SourceSnapshot] {
        var seenSegmentIds = Set<String>()
        return highlights.filter { seenSegmentIds.insert($0.segmentId).inserted }
    }

    public static func highlightPreviewQuote(_ quote: String, maxCharacters: Int = 24) -> String {
        let normalized = quote.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard !normalized.isEmpty else { return "重点段落" }
        guard normalized.count > maxCharacters else { return normalized }
        return String(normalized.prefix(maxCharacters)) + "…"
    }

    public var currentMinutes: StructuredMinutesSnapshot? {
        minutesStale ? nil : structuredMinutes
    }

    public var visibleSummary: [SummarySnapshot] {
        currentMinutes == nil ? summary : summary.filter { $0.imported == true }
    }

    public func transcriptSource(_ segmentId: String) -> SourceSnapshot? {
        guard let segment = segments.first(where: { $0.id == segmentId }) else { return nil }
        return SourceSnapshot(recordId: id, title: title, segment: segment)
    }
}

extension StructuredMinutesSnapshot {
    public static let nextStepsQuestion = "根据这条记录，下一步最值得做什么？请列出具体行动并引用原文。"

    public struct Section: Identifiable {
        public let id: String
        public let heading: String
        public let body: String
        public let citations: [String]
        public let points: [StructuredPointSnapshot]
    }

    public func sections(recordTitle: String) -> [Section] {
        let heading = title.isEmpty || title == recordTitle ? "总览" : title
        var result = [Section(id: "overview", heading: heading, body: overview, citations: [], points: [])]
        for (index, topic) in topics.enumerated() {
            result.append(Section(
                id: "topic-\(index)", heading: "\(index + 1)  \(topic.title)",
                body: topic.summary, citations: topic.citations, points: topic.points
            ))
        }
        for (heading, points) in [("决策", decisions), ("行动", actions), ("问题", questions)] where !points.isEmpty {
            result.append(Section(id: heading, heading: heading, body: "", citations: [], points: points))
        }
        return result
    }
}

extension StructuredPointSnapshot {
    public var label: String {
        [text, owner, due].compactMap { $0 }.joined(separator: " · ")
    }
}

extension HostSessionStore {
    public func prepareNextSteps(recordId: String) -> Bool {
        guard sendReturningError(.setAskScope(scope: "record", recordId: recordId)) == nil else { return false }
        if askDraft.isEmpty { askDraft = StructuredMinutesSnapshot.nextStepsQuestion }
        return true
    }
}
