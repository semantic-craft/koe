import Foundation

public struct LibraryBackupSnapshot: Codable, Equatable, Sendable {
    public struct Entry: Codable, Equatable, Identifiable, Sendable {
        public let id: String
        public let path: String
        public let createdEpochSec: UInt64
        public let byteCount: UInt64
        public let recordCount: Int
        public let audioCount: Int
        public let includeAudio: Bool
        public let scheduled: Bool
    }

    public struct Preview: Codable, Equatable, Sendable {
        public let token: String
        public let createdEpochSec: UInt64
        public let recordCount: Int
        public let audioCount: Int
        public let includeAudio: Bool
        public let currentRecordCount: Int
    }

    public let intervalDays: Int
    public let keepCount: Int
    public let includeAudio: Bool
    public let busy: Bool
    public let status: String
    public let lastSuccessEpochSec: UInt64
    public let entries: [Entry]
    public let preview: Preview?

    func configure(intervalDays: Int? = nil, keepCount: Int? = nil, includeAudio: Bool? = nil) -> HostCommand {
        .configureLibraryBackup(intervalDays: intervalDays ?? self.intervalDays,
                                keepCount: keepCount ?? self.keepCount,
                                includeAudio: includeAudio ?? self.includeAudio)
    }

    enum Confirmation: Equatable {
        case restore(Preview)
        case delete(Entry)

        func command(in current: LibraryBackupSnapshot?) -> HostCommand? {
            guard let current, !current.busy else { return nil }
            switch self {
            case .restore(let preview):
                guard !preview.token.isEmpty, preview == current.preview else { return nil }
                return .confirmLibraryRestore(token: preview.token)
            case .delete(let entry):
                guard current.entries.contains(entry), current.preview == nil else { return nil }
                return .deleteLibraryBackup(id: entry.id)
            }
        }
    }
}
