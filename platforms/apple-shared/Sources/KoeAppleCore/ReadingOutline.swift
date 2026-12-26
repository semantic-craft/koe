import Foundation

extension RecordDetailSnapshot {
    public static func deduplicatedHighlights(_ highlights: [SourceSnapshot]) -> [SourceSnapshot] {
        var seenSources = Set<String>()
        return highlights.filter { seenSources.insert($0.id).inserted }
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

    public var showsEmptyMinutes: Bool {
        !minutesStale && summary.isEmpty && structuredMinutes == nil && shortOriginal == nil
    }

    public var visibleChapters: [SummaryChapterSnapshot] {
        guard let minutes = currentMinutes else { return [] }
        if mode == "quick_note", segments.count == 1, minutes.topics.count <= 1, minutes.chapters.count == 1 {
            return []
        }
        return minutes.chapters
    }

    public var visibleSummary: [SummarySnapshot] {
        if minutesStale || structuredMinutes != nil { return summary.filter { $0.imported == true } }
        return summary
    }

    public var shortOriginal: String? {
        guard (mode ?? "quick_note") == "quick_note", segments.count == 1,
              visibleSummary.isEmpty, let text = segments.first?.text.noteText else { return nil }
        let sections = currentMinutes?.sections(recordTitle: title) ?? []
        if sections.isEmpty { return text }
        guard sections.count == 1, let first = sections.first, first.id == "overview",
              first.body.sentenceKey == text.sentenceKey else { return nil }
        return text
    }

    public func transcriptSource(_ segmentId: String) -> SourceSnapshot? {
        guard let segment = segments.first(where: { $0.id == segmentId }) else { return nil }
        return source(for: segment)
    }

    public func source(for segment: SegmentSnapshot) -> SourceSnapshot {
        SourceSnapshot(recordId: id, title: title, segment: segment)
    }

    public func segment(for source: SourceSnapshot) -> SegmentSnapshot? {
        segments.first {
            ($0.recordId ?? id) == source.recordId && ($0.segmentId ?? $0.id) == source.segmentId
        }
    }

    public func openSourceCommand(for segment: SegmentSnapshot, markMs: UInt64? = nil) -> HostCommand {
        openSourceCommand(for: source(for: segment), markMs: markMs)
    }

    public func openSourceCommand(for source: SourceSnapshot, markMs: UInt64? = nil) -> HostCommand {
        source.openCommand(detailId: id, inputVersion: inputVersion, markMs: markMs)
    }
}

extension SourceSnapshot {
    fileprivate func openCommand(detailId: String, inputVersion: UInt64?, markMs: UInt64?) -> HostCommand {
        guard let inputVersion else { return .openSource(recordId: recordId, segmentId: segmentId) }
        return .openVoiceSource(
            recordId: recordId, segmentId: segmentId, inputVersion: inputVersion,
            markMs: markMs, detailId: detailId == recordId ? nil : detailId
        )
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
        var result = [Section]()
        if let points = overviewPoints, !points.isEmpty {
            result.append(Section(id: "overview", heading: heading, body: "", citations: [], points: points))
        } else if let text = overview.noteText {
            let key = text.sentenceKey
            let repeated = topics.contains { $0.summary.sentenceKey == key || $0.title.sentenceKey == key }
                || (decisions + actions + questions).contains { $0.text.sentenceKey == key }
            if !repeated {
                result.append(Section(id: "overview", heading: heading, body: text, citations: [], points: []))
            }
        }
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

private extension String {
    var noteText: String? {
        let text = trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? nil : text
    }

    var sentenceKey: String {
        trimmingCharacters(in: .whitespacesAndNewlines.union(CharacterSet(charactersIn: "。！？.!?")))
    }

    var originalExcerpt: String {
        var sentence = ""
        for character in prefix(120) {
            if character.isNewline { break }
            sentence.append(character)
            if "。！？!?".contains(character) { break }
        }
        return "原话 · \(sentence)"
    }
}

extension RecordSnapshot {
    public var listPreview: String? {
        summaryPreview?.noteText ?? preview.noteText?.originalExcerpt
    }
}

extension QuickNoteCardSnapshot {
    public func openSourceCommand(for segment: SegmentSnapshot, markMs: UInt64? = nil) -> HostCommand {
        openSourceCommand(for: SourceSnapshot(recordId: id, title: title, segment: segment), markMs: markMs)
    }

    public func openSourceCommand(for source: SourceSnapshot, markMs: UInt64? = nil) -> HostCommand {
        source.openCommand(detailId: id, inputVersion: inputVersion, markMs: markMs)
    }

    public var listPreview: String? {
        if !minutesStale, let summary = summaryPreview?.noteText ?? gist?.noteText,
           summary.sentenceKey != title.sentenceKey {
            return summary
        }
        return segments.lazy.compactMap { $0.text.noteText }.first?.originalExcerpt
    }

    public var listTime: String {
        let date = TimeLabel.date(createdAtEpochSec)
        return durationMs > 0 ? "\(date) · \(TimeLabel.duration(durationMs))" : date
    }

    public var visibleTopics: [QuickNoteTopicSnapshot] {
        minutesStale ? [] : topics.filter { $0.title.noteText != nil || $0.summary.noteText != nil || !$0.sources.isEmpty }
    }

    public var visibleGist: String? {
        guard !minutesStale, let text = gist?.noteText else { return nil }
        let key = text.sentenceKey
        if segments.count == 1, segments[0].text.sentenceKey == key { return nil }
        if visibleTopics.contains(where: { $0.title.sentenceKey == key || $0.summary.sentenceKey == key })
            || nextSteps.contains(where: { $0.text.sentenceKey == key }) { return nil }
        return text
    }

    public var hasAnalysis: Bool { visibleGist != nil || !visibleTopics.isEmpty }
}
