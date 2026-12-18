import Foundation
import Observation

struct DjiReadOnlyBookmarkStore {
    private static let key = "koe.djiCase.readOnlyBookmarks"
    #if os(macOS)
    private static let creation: URL.BookmarkCreationOptions = [.withSecurityScope]
    private static let resolution: URL.BookmarkResolutionOptions = [.withSecurityScope]
    #else
    private static let creation: URL.BookmarkCreationOptions = []
    private static let resolution: URL.BookmarkResolutionOptions = []
    #endif

    let defaults: UserDefaults
    var entries: [String: Data] {
        get { defaults.dictionary(forKey: Self.key) as? [String: Data] ?? [:] }
        nonmutating set { defaults.set(newValue, forKey: Self.key) }
    }

    @MainActor
    func remember(_ url: URL) async throws {
        let path = url.standardizedFileURL.path
        var saved = entries
        guard saved[path] != nil || saved.count < 4 else { throw DjiStageError.tooMany }
        saved[path] = try await Task.detached(priority: .userInitiated) {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let paths = try DjiStage.scan(url)
            guard try paths.contains(where: { relative in
                let file = url.appendingPathComponent(relative)
                return try file.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0 > 0
            }) else { throw DjiStageError.empty }
            return try url.bookmarkData(options: Self.creation, includingResourceValuesForKeys: nil, relativeTo: nil)
        }.value
        entries = saved
    }

    func clear() { defaults.removeObject(forKey: Self.key) }

    static func withLease(_ data: Data, read: (URL, Data) throws -> Void) throws {
        var stale = false
        guard let url = try? URL(resolvingBookmarkData: data, options: resolution, relativeTo: nil, bookmarkDataIsStale: &stale)
        else { return }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard Darwin.access(url.path, R_OK) == 0 else { return }
        try DjiStage.validateDirectory(url)
        let fresh = stale ? try url.bookmarkData(options: creation, includingResourceValuesForKeys: nil, relativeTo: nil) : data
        try read(url.standardizedFileURL, fresh)
    }
}

@MainActor @Observable
public final class DjiStagedVolumeImporter {
    private enum Phase {
        case idle, staging, publishing(DjiStage), importing(DjiStage), withdrawing(DjiStage, String)
    }

    private let store: HostSessionStore
    private let root: URL
    private let bookmarks: DjiReadOnlyBookmarkStore
    private var phase = Phase.idle
    public private(set) var rememberedCount: Int
    public private(set) var message = ""
    public var busy: Bool {
        if case .idle = phase { return false }
        return true
    }

    public init(store: HostSessionStore, stagingRoot: URL? = nil, defaults: UserDefaults = .standard) {
        self.store = store
        root = stagingRoot ?? URL.cachesDirectory.appendingPathComponent("dji-volume-stage")
        let saved = DjiReadOnlyBookmarkStore(defaults: defaults)
        bookmarks = saved
        rememberedCount = saved.entries.count
        clearOrphans()
    }

    private func clearOrphans() {
        let fm = FileManager.default
        guard (try? DjiStage.validateDirectory(root)) != nil,
              let items = try? fm.contentsOfDirectory(at: root, includingPropertiesForKeys: nil) else { return }
        for item in items where item.lastPathComponent.hasPrefix("batch-") {
            try? fm.removeItem(at: item)
        }
    }

    public func remember(_ url: URL) async throws {
        guard !busy else { return }
        phase = .staging
        message = "正在检查充电仓目录…"
        defer {
            phase = .idle
            message = ""
        }
        try await bookmarks.remember(url)
        rememberedCount = bookmarks.entries.count
    }

    public func clear() {
        guard !busy else { return }
        bookmarks.clear()
        rememberedCount = 0
        message = ""
    }

    public func refresh() async {
        guard !busy else { return }
        phase = .staging
        message = "正在只读复制充电仓录音…"
        let entries = bookmarks.entries
        do {
            let batch = try await Task.detached(priority: .userInitiated) { [root] in
                try DjiStage.create(root: root, bookmarks: entries)
            }.value
            guard case .staging = phase else { return }
            bookmarks.entries = batch.bookmarks
            rememberedCount = batch.bookmarks.count
            message = "正在导入…"
            // Each page may synchronously call back, including pages before the final commit.
            phase = .publishing(batch)
            store.djiVolumesChanged(batch.volumes)
            if case .publishing = phase {
                phase = .importing(batch)
                onSnapshotChanged(store.snapshot)
            }
        } catch {
            phase = .idle
            message = error.localizedDescription
        }
    }

    public func interrupt() {
        guard busy else { return }
        // Rust may still be reading. Only the next startup can reclaim this directory.
        phase = .idle
        message = "导入未完成，请重新连接充电仓后刷新"
    }

    public func onSnapshotChanged(_ snapshot: HostSnapshot) {
        let volumes = snapshot.dji.volumes
        switch phase {
        case .idle, .staging, .publishing:
            return
        case let .withdrawing(batch, summary):
            guard volumes.isEmpty else { return }
            do {
                try FileManager.default.removeItem(at: batch.directory)
                message = summary
            } catch {
                message = summary + "，暂存文件将在下次启动时清理"
            }
            phase = .idle
        case let .importing(batch):
            guard volumes.count == batch.volumes.count, batch.volumes.allSatisfy({ expected in
                volumes.contains {
                    $0.volumeId == expected.volumeId && $0.mountPath == expected.mountPath &&
                        $0.stagedReadOnly && $0.wavCount == expected.relativeWavPaths.count
                }
            }) else { return interrupt() }
            guard !volumes.contains(where: \.importing) else { return }
            guard volumes.allSatisfy({ $0.importedCount + $0.lastFailedCount == $0.wavCount }) else {
                return interrupt()
            }
            let imported = volumes.reduce(0) { $0 + $1.lastImportedCount }
            let skipped = volumes.reduce(0) { $0 + $1.lastSkippedCount }
            let failed = volumes.reduce(batch.stagedFailedCount) { $0 + $1.lastFailedCount }
            var summary = "已导入 \(imported) 个"
            if skipped > 0 { summary += "，跳过 \(skipped) 个" }
            if failed > 0 { summary += "，失败 \(failed) 个" }
            if batch.unavailableVolumeCount > 0 {
                summary += " · 另有 \(batch.unavailableVolumeCount) 卷未连接或不可读"
            }
            phase = .withdrawing(batch, summary + " · 实体卡只读，未改动")
            store.djiVolumesChanged([])
            if case .withdrawing = phase, !store.snapshot.dji.volumes.isEmpty { interrupt() }
        }
    }
}
