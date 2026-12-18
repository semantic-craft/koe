import Foundation

enum DjiStageError: LocalizedError, Equatable {
    case invalid, tooMany, space, empty, offline
    case noUsableFiles(Int)

    var errorDescription: String? {
        switch self {
        case .invalid: "无法安全读取目录，请检查文件和目录权限"
        case .tooMany: "目录内容过多，请选择内录子目录"
        case .space: "文件过大或本机可用空间不足"
        case .empty: "未找到大疆内录 WAV，请重新选择录音目录"
        case let .noUsableFiles(count): "暂存失败 \(count) 个，录音文件为空"
        case .offline: "未能访问充电仓，请重新连接或选择目录"
        }
    }
}

struct DjiStage: Sendable {
    let directory: URL
    let volumes: [HostDjiVolumeDescriptor]
    let bookmarks: [String: Data]
    let stagedFailedCount: Int
    let unavailableVolumeCount: Int

    static func create(root: URL, bookmarks: [String: Data]) throws -> Self {
        let fm = FileManager.default
        let batch = root.appendingPathComponent("batch-\(UUID())")
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        try validateDirectory(root)
        try fm.createDirectory(at: batch, withIntermediateDirectories: false)
        var volumes: [HostDjiVolumeDescriptor] = []
        var unresolved = bookmarks
        var refreshed: [String: Data] = [:]
        var stagedFailedCount = 0
        var budget = CopyBudget()
        do {
            for (path, data) in bookmarks.sorted(by: { $0.key < $1.key }) {
                try DjiReadOnlyBookmarkStore.withLease(data) { source, fresh in
                    unresolved.removeValue(forKey: path)
                    guard refreshed.updateValue(fresh, forKey: source.path) == nil else { return }
                    let index = volumes.count
                    let mount = batch.appendingPathComponent("vol-\(index)")
                    var stagedPaths: [String] = []
                    for relative in try scan(source) {
                        let target = mount.appendingPathComponent(relative)
                        try fm.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
                        if try budget.copy(source.appendingPathComponent(relative), to: target) {
                            stagedPaths.append(relative)
                        } else {
                            stagedFailedCount += 1
                        }
                    }
                    guard !stagedPaths.isEmpty else { return }
                    volumes.append(HostDjiVolumeDescriptor(
                        volumeId: "transient:\(batch.lastPathComponent)-\(index)", label: "NO NAME",
                        mountPath: mount.path, isRemovable: true, relativeWavPaths: stagedPaths, stagedReadOnly: true
                    ))
                }
            }
            guard !volumes.isEmpty else {
                if stagedFailedCount > 0 { throw DjiStageError.noUsableFiles(stagedFailedCount) }
                throw refreshed.isEmpty ? DjiStageError.offline : DjiStageError.empty
            }
            // A moved bookmark may now occupy another entry's old path.
            let updated = refreshed.merging(unresolved) { fresh, _ in fresh }
            return Self(directory: batch, volumes: volumes, bookmarks: updated,
                        stagedFailedCount: stagedFailedCount,
                        unavailableVolumeCount: unresolved.count + refreshed.count - volumes.count)
        } catch {
            try? fm.removeItem(at: batch)
            throw error
        }
    }

    static func validateDirectory(_ url: URL) throws {
        guard url.isFileURL, Darwin.access(url.path, R_OK) == 0,
              try fileType(url) == S_IFDIR else { throw DjiStageError.invalid }
        try rejectLinks(url)
    }

    private static func rejectLinks(_ url: URL) throws {
        var path = ""
        for component in url.pathComponents where component != "/" && component != "." {
            guard component != ".." else { throw DjiStageError.invalid }
            path += "/" + component
            // Darwin exposes its temporary and sandbox roots through these system aliases.
            if path == "/var" || path == "/tmp" { continue }
            var info = stat()
            if lstat(path, &info) == 0, info.st_mode & S_IFMT == S_IFLNK { throw DjiStageError.invalid }
        }
    }

    private static func fileType(_ url: URL) throws -> mode_t {
        var info = stat()
        guard lstat(url.path, &info) == 0, info.st_mode & S_IFMT != S_IFLNK else { throw DjiStageError.invalid }
        return info.st_mode & S_IFMT
    }

    static func scan(_ root: URL) throws -> [String] {
        try validateDirectory(root)
        var remaining = 20_000
        var paths: [String] = []
        var seen = Set<String>()
        func visit(_ folder: URL, prefix: String, depth: Int) throws {
            var failure: Error?
            guard let entries = FileManager.default.enumerator(
                at: folder, includingPropertiesForKeys: [], options: [.skipsSubdirectoryDescendants],
                errorHandler: { _, error in failure = error; return false }
            ) else { throw DjiStageError.invalid }
            for case let child as URL in entries {
                remaining -= 1
                guard remaining >= 0 else { throw DjiStageError.tooMany }
                let name = child.lastPathComponent
                let kind = try fileType(child)
                if name.hasPrefix(".") || name.hasPrefix("~") || name.lowercased().hasSuffix(".tmp") { continue }
                let relative = prefix + name
                guard name.utf8.count <= 255, !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                      name.rangeOfCharacter(from: .controlCharacters.union(CharacterSet(charactersIn: "/\\:*?\"<>|"))) == nil,
                      seen.insert(relative.lowercased()).inserted else { throw DjiStageError.invalid }
                if kind == S_IFDIR, depth < 3 {
                    try visit(child, prefix: relative + "/", depth: depth + 1)
                } else if kind == S_IFREG, isRecording(name) {
                    paths.append(relative)
                }
            }
            if let failure { throw failure }
        }
        try visit(root, prefix: "", depth: 1)
        return paths.sorted()
    }

    private static func isRecording(_ name: String) -> Bool {
        let pattern = #"\A(?:TX0[1-4]_MIC[0-9]{3}_[0-9]{8}_[0-9]{6}(?:_orig|_edit)?|DJI_(?:[0-9]{2}_)?[0-9]{8}_[0-9]{6}|DJI_[0-9]{14}_[0-9]{4})\.wav\z"#
        guard name.utf8.allSatisfy({ $0 < 128 }),
              name.range(of: pattern, options: [.regularExpression, .caseInsensitive]) != nil,
              let range = name.range(of: #"[0-9]{8}_?[0-9]{6}"#, options: .regularExpression) else { return false }
        let stamp = name[range].filter { $0 != "_" }
        let fields = stride(from: 0, to: 14, by: 2).compactMap { Int(stamp.dropFirst($0).prefix(2)) }
        var date = DateComponents()
        date.calendar = Calendar(identifier: .gregorian)
        date.timeZone = TimeZone(secondsFromGMT: 0)
        date.year = fields[0] * 100 + fields[1]
        date.month = fields[2]
        date.day = fields[3]
        date.hour = fields[4]
        date.minute = fields[5]
        date.second = fields[6]
        return fields[0] == 20 && fields[1] >= 20 && date.isValidDate
    }

    private struct CopyBudget {
        private var total: Int64 = 0
        private let reserve: Int64 = 256 << 20

        mutating func copy(_ source: URL, to target: URL) throws -> Bool {
            var coordinationError: NSError?
            var result: Result<Int64, Error> = .failure(DjiStageError.invalid)
            let budget = self
            NSFileCoordinator().coordinate(readingItemAt: source, options: [], error: &coordinationError) { url in
                result = Result {
                    try rejectLinks(source)
                    guard source.standardizedFileURL.path == url.standardizedFileURL.path else { throw DjiStageError.invalid }
                    return try budget.stream(url, to: target)
                }
            }
            if let coordinationError { throw coordinationError }
            let bytes = try result.get()
            total += bytes
            return bytes > 0
        }

        private func available(_ folder: URL) throws -> Int64 {
            guard let capacity = try folder.resourceValues(forKeys: [.volumeAvailableCapacityKey]).volumeAvailableCapacity
            else { throw DjiStageError.space }
            return Int64(capacity)
        }

        private func stream(_ url: URL, to target: URL) throws -> Int64 {
            try rejectLinks(url)
            guard try fileType(url) == S_IFREG else { throw DjiStageError.invalid }
            let descriptor = open(url.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
            guard descriptor >= 0 else { throw DjiStageError.invalid }
            let input = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
            defer { try? input.close() }
            var info = stat()
            guard fstat(descriptor, &info) == 0, info.st_mode & S_IFMT == S_IFREG else { throw DjiStageError.invalid }
            if info.st_size == 0 { return 0 }
            let folder = target.deletingLastPathComponent()
            let limit = min(2 << 30, (8 << 30) - total, (try available(folder) - reserve - 2 * total) / 3)
            guard info.st_size <= limit else { throw DjiStageError.space }
            let temp = folder.appendingPathComponent("\(UUID()).part")
            let fm = FileManager.default
            guard fm.createFile(atPath: temp.path, contents: nil) else { throw DjiStageError.space }
            let output = try FileHandle(forWritingTo: temp)
            var bytes: Int64 = 0
            while let data = try input.read(upToCount: 64 * 1024), !data.isEmpty {
                bytes += Int64(data.count)
                guard bytes <= info.st_size else { throw DjiStageError.invalid }
                if bytes % (8 << 20) < data.count, try available(folder) <= reserve + 2 * (total + bytes) {
                    throw DjiStageError.space
                }
                try output.write(contentsOf: data)
            }
            try output.close()
            guard bytes == info.st_size else { throw DjiStageError.invalid }
            let modified = info.st_mtimespec
            let date = Date(timeIntervalSince1970: Double(modified.tv_sec) + Double(modified.tv_nsec) / 1e9)
            try fm.setAttributes([.modificationDate: date], ofItemAtPath: temp.path)
            try fm.moveItem(at: temp, to: target)
            return bytes
        }
    }
}
