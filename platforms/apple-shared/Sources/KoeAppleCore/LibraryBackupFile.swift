import Foundation

/// Backup packages can include gigabytes of local audio. Let the file system do the copy.
public enum LibraryBackupFile {
    public static func copy(_ source: URL, to destination: URL) throws {
        let values = try source.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey])
        guard values.isRegularFile == true, values.isSymbolicLink != true else {
            throw CocoaError(.fileReadInvalidFileName)
        }
        try FileManager.default.copyItem(at: source, to: destination)
    }

    #if os(macOS)
    /// Only replace a user-approved export destination after a complete, same-volume copy.
    public static func export(_ source: URL, to destination: URL) throws {
        let manager = FileManager.default
        guard destination.pathExtension.lowercased() == "koebackup",
              source.deletingLastPathComponent().resolvingSymlinksInPath() !=
                destination.deletingLastPathComponent().resolvingSymlinksInPath() else {
            throw CocoaError(.fileWriteInvalidFileName)
        }
        let exists = manager.fileExists(atPath: destination.path)
        if exists {
            let values = try destination.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey])
            guard values.isRegularFile == true, values.isSymbolicLink != true else {
                throw CocoaError(.fileWriteInvalidFileName)
            }
        }
        let staging = try manager.url(for: .itemReplacementDirectory, in: .userDomainMask,
                                      appropriateFor: destination, create: true)
        defer { try? manager.removeItem(at: staging) }
        let staged = staging.appendingPathComponent(destination.lastPathComponent)
        try copy(source, to: staged)
        if exists {
            _ = try manager.replaceItemAt(destination, withItemAt: staged)
        } else {
            try manager.moveItem(at: staged, to: destination)
        }
    }
    #endif
}
