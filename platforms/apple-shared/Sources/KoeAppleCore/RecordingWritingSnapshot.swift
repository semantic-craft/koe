import Foundation

public struct RecordingWritingSnapshot: Codable, Equatable, Sendable {
    public struct Paragraph: Codable, Equatable, Sendable {
        public let text: String
        public let citations: [String]
    }

    public struct Change: Codable, Equatable, Identifiable, Sendable {
        public let id: String
        public let kind: String
        public let before: String?
        public let after: String?
        public let citations: [String]

        var label: String {
            switch kind {
            case "added": "新增"
            case "removed": "移除"
            case "reclassified": "分类变化"
            case "updated": "更新"
            default: "变动"
            }
        }
    }

    public struct Review: Codable, Equatable, Sendable {
        public let draftId: UInt64
        public let oldTitle: String
        public let newTitle: String
        public let oldText: String
        public let newText: String
        public let paragraphs: [Paragraph]
        public let changes: [Change]
    }

    public let recordId: String
    public let inputVersion: UInt64
    public let revision: UInt64
    public let text: String
    public let edited: Bool
    public let stale: Bool
    public let paragraphs: [Paragraph]
    public let review: Review?

    func editCommand(_ draft: String) -> HostCommand? {
        guard !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        return .editOrganizedText(recordId: recordId, inputVersion: inputVersion, revision: revision, text: draft)
    }

    func reviewCommand(accept: Bool, selection: Set<String>) -> HostCommand? {
        guard let review else { return nil }
        let selected = accept ? review.changes.map(\.id).filter(selection.contains) : []
        return .reviewSummary(recordId: recordId, inputVersion: inputVersion, draftId: review.draftId,
                              accept: accept, acceptedChangeIds: selected)
    }

    var visibleParagraphs: [Paragraph] {
        edited || stale ? [] : paragraphs
    }
}
