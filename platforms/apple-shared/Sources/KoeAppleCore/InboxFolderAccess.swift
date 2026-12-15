import Darwin
import Foundation
import os

public enum InboxFolderKind: Equatable, Sendable {
    case iCloudDrive(displayName: String)
    case externalFolder(displayName: String)
    case localSandboxFallback

    public var shortLabel: String {
        switch self {
        case let .iCloudDrive(displayName):
            Self.formatICloudLabel(displayName)
        case let .externalFolder(displayName):
            "已选目录 · \(displayName)"
        case .localSandboxFallback:
            "仅本机沙盒"
        }
    }

    public var displayLabel: String {
        switch self {
        case let .iCloudDrive(displayName):
            Self.formatICloudLabel(displayName)
        case let .externalFolder(displayName):
            "同步目录 · \(displayName)"
        case .localSandboxFallback:
            "本机沙盒目录（未跨设备同步）"
        }
    }

    private static func formatICloudLabel(_ displayName: String) -> String {
        let trimmed = displayName.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty || trimmed == "iCloud Drive" {
            return "iCloud Drive"
        }
        return "iCloud Drive · \(trimmed)"
    }
}

public enum InboxFolderAccessState: Equatable, Sendable {
    case unconfigured
    case ready(path: String, kind: InboxFolderKind, securityScoped: Bool)
    case permissionRequired(path: String, kind: InboxFolderKind, reason: String)
    case unavailable(path: String, reason: String)

    public var isReady: Bool {
        if case .ready = self {
            return true
        }
        return false
    }

    public var needsFolderSelection: Bool {
        !isReady
    }

    public var badgeText: String {
        switch self {
        case .unconfigured:
            "未选择目录"
        case let .ready(_, kind, _):
            kind.shortLabel
        case .permissionRequired:
            "需重新授权"
        case .unavailable:
            "目录不可用"
        }
    }

    public var detailText: String {
        switch self {
        case .unconfigured:
            "未选择同步目录（建议在 iCloud Drive 选择或新建 KoeInbox）"
        case let .ready(_, kind, _):
            kind.displayLabel
        case let .permissionRequired(_, _, reason), let .unavailable(_, reason):
            reason
        }
    }

    public var accessibilityValue: String {
        switch self {
        case .unconfigured:
            "unconfigured"
        case let .ready(_, kind, _):
            switch kind {
            case .iCloudDrive: "ready:icloud"
            case .externalFolder: "ready:external"
            case .localSandboxFallback: "ready:local_sandbox"
            }
        case .permissionRequired:
            "permission_required"
        case .unavailable:
            "unavailable"
        }
    }
}

public enum InboxBookmarkError: LocalizedError, Equatable, Sendable {
    case securityScopeDenied(String)
    case bookmarkCreationFailed(String)

    public var errorDescription: String? {
        switch self {
        case let .securityScopeDenied(message), let .bookmarkCreationFailed(message):
            message
        }
    }
}

public struct ResolvedInboxFolderLease: Sendable {
    private final class SecurityScopeToken: @unchecked Sendable {
        private let urlBox: OSAllocatedUnfairLock<URL?>

        init(url: URL) {
            self.urlBox = OSAllocatedUnfairLock(uncheckedState: url)
        }

        deinit {
            release()
        }

        func release() {
            let scopedURL = urlBox.withLockUnchecked { slot -> URL? in
                let current = slot
                slot = nil
                return current
            }
            scopedURL?.stopAccessingSecurityScopedResource()
        }
    }

    public let url: URL
    public let standardizedPath: String
    public let securityScoped: Bool
    public let pathMigrated: Bool
    private let token: SecurityScopeToken?

    fileprivate init(
        url: URL,
        standardizedPath: String,
        securityScoped: Bool,
        pathMigrated: Bool,
        scopedResourceURL: URL?
    ) {
        self.url = url
        self.standardizedPath = standardizedPath
        self.securityScoped = securityScoped
        self.pathMigrated = pathMigrated
        self.token = scopedResourceURL.map(SecurityScopeToken.init(url:))
    }

    public func release() {
        token?.release()
    }
}

public enum InboxBookmarkStore {
    public static let activeBookmarkRecordDefaultsKey = "koe.inboxSync.activeBookmarkRecord"
    private static let permissionDeniedMessage = "同步目录缺少读写授权，请在设置中重新选择同步目录"
    private static let bookmarkGenerationLock = OSAllocatedUnfairLock<UInt64>(initialState: 0)

    public static var currentBookmarkGeneration: UInt64 {
        bookmarkGenerationLock.withLock { $0 }
    }

    private struct ActiveBookmarkRecord: Codable {
        let standardizedPath: String
        let bookmarkData: Data
    }

    #if os(macOS)
    private static let bookmarkCreationOptions: URL.BookmarkCreationOptions = [.withSecurityScope]
    private static let bookmarkResolutionOptions: URL.BookmarkResolutionOptions = [.withSecurityScope]
    #else
    private static let bookmarkCreationOptions: URL.BookmarkCreationOptions = []
    private static let bookmarkResolutionOptions: URL.BookmarkResolutionOptions = []
    #endif

    public static func bookmarkDefaultsKey(for standardizedPath: String) -> String {
        "koe.inboxSync.securityBookmark.\(standardizedPath)"
    }

    public static func persistBookmark(
        for url: URL,
        defaults: UserDefaults = .standard
    ) -> Result<String, InboxBookmarkError> {
        guard url.isFileURL else {
            return .failure(.bookmarkCreationFailed("同步目录必须是本地或 iCloud Drive 文件夹"))
        }

        let scoped = url.startAccessingSecurityScopedResource()
        defer {
            if scoped {
                url.stopAccessingSecurityScopedResource()
            }
        }

        let standardized = url.standardizedFileURL
        if symlinkComponentPath(for: standardized) != nil {
            return .failure(.bookmarkCreationFailed("拒绝使用符号链接作为同步目录"))
        }

        var st = stat()
        if Darwin.lstat(standardized.path, &st) != 0 {
            let code = errno
            if code == EACCES || code == EPERM {
                return .failure(.securityScopeDenied(permissionDeniedMessage))
            }
            return .failure(.bookmarkCreationFailed("所选同步目录不可用（errno=\(code)）"))
        }

        let fileType = st.st_mode & S_IFMT
        if fileType != S_IFDIR {
            return .failure(.bookmarkCreationFailed("请选择常规文件夹作为同步目录"))
        }
        guard Darwin.access(standardized.path, R_OK | W_OK) == 0 else {
            return .failure(.securityScopeDenied(permissionDeniedMessage))
        }

        do {
            let data = try url.bookmarkData(
                options: bookmarkCreationOptions,
                includingResourceValuesForKeys: nil,
                relativeTo: nil
            )
            saveBookmarkData(data, forStandardizedPath: standardized.path, defaults: defaults)
            return .success(standardized.path)
        } catch {
            if isPermissionDeniedError(error) {
                return .failure(.securityScopeDenied(permissionDeniedMessage))
            }
            return .failure(.bookmarkCreationFailed("无法保存目录书签：\(error.localizedDescription)"))
        }
    }

    public static func acquireLease(
        forPath rawPath: String,
        defaults: UserDefaults = .standard,
        refreshStaleBookmark: Bool = true
    ) -> ResolvedInboxFolderLease? {
        let trimmed = rawPath.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        let requestedURL = URL(fileURLWithPath: trimmed, isDirectory: true).standardizedFileURL
        let requestedPath = requestedURL.path
        if symlinkComponentPath(for: requestedURL) != nil {
            return nil
        }

        var reqStat = stat()
        if Darwin.lstat(requestedPath, &reqStat) == 0 {
            if (reqStat.st_mode & S_IFMT) != S_IFDIR {
                return nil
            }
        }
        let canonicalRequestedPath = requestedURL.resolvingSymlinksInPath().standardizedFileURL.path

        guard let resolvedResult = resolveCandidateBookmark(
            requestedPath: requestedPath,
            canonicalRequestedPath: canonicalRequestedPath,
            defaults: defaults
        ) else {
            return nil
        }

        let resolved = resolvedResult.url
        let stale = resolvedResult.stale
        let scoped = resolved.startAccessingSecurityScopedResource()
        let resolvedStdURL = resolved.standardizedFileURL
        let resolvedPath = resolvedStdURL.path

        var st = stat()
        guard symlinkComponentPath(for: resolvedStdURL) == nil,
              Darwin.lstat(resolvedPath, &st) == 0,
              (st.st_mode & S_IFMT) == S_IFDIR,
              Darwin.access(resolvedPath, R_OK | W_OK) == 0 else {
            if scoped {
                resolved.stopAccessingSecurityScopedResource()
            }
            return nil
        }

        let pathMigrated = resolvedPath != requestedPath
        if refreshStaleBookmark && (stale || pathMigrated) {
            if let refreshed = try? resolved.bookmarkData(
                options: bookmarkCreationOptions,
                includingResourceValuesForKeys: nil,
                relativeTo: nil
            ) {
                saveBookmarkData(refreshed, forStandardizedPath: resolvedPath, defaults: defaults)
                if pathMigrated {
                    defaults.removeObject(forKey: bookmarkDefaultsKey(for: requestedPath))
                    if canonicalRequestedPath != requestedPath && canonicalRequestedPath != resolvedPath {
                        defaults.removeObject(forKey: bookmarkDefaultsKey(for: canonicalRequestedPath))
                    }
                }
            }
        }

        return ResolvedInboxFolderLease(
            url: resolvedStdURL,
            standardizedPath: resolvedPath,
            securityScoped: scoped,
            pathMigrated: pathMigrated,
            scopedResourceURL: scoped ? resolved : nil
        )
    }

    public static func classifyFolder(
        at url: URL,
        workspacePath: String?
    ) -> InboxFolderKind {
        classifyFolder(at: url, workspacePath: workspacePath, probeResourceValues: true)
    }

    public static func previewStateWithoutProbe(
        configuredPath: String?,
        workspacePath: String?
    ) -> InboxFolderAccessState {
        guard let raw = configuredPath?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else {
            return .unconfigured
        }
        let stdURL = URL(fileURLWithPath: raw, isDirectory: true).standardizedFileURL
        let kind = classifyFolder(at: stdURL, workspacePath: workspacePath, probeResourceValues: false)
        return .ready(path: stdURL.path, kind: kind, securityScoped: false)
    }

    public static func evaluateAccess(
        configuredPath: String?,
        workspacePath: String?,
        defaults: UserDefaults = .standard
    ) -> InboxFolderAccessState {
        guard let raw = configuredPath?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else {
            return .unconfigured
        }

        let requestedURL = URL(fileURLWithPath: raw, isDirectory: true).standardizedFileURL
        if symlinkComponentPath(for: requestedURL) != nil {
            return .unavailable(path: requestedURL.path, reason: "同步目录或其上级路径不能是符号链接")
        }

        var requestedStat = stat()
        if Darwin.lstat(requestedURL.path, &requestedStat) == 0 {
            if (requestedStat.st_mode & S_IFMT) != S_IFDIR {
                return .unavailable(path: requestedURL.path, reason: "同步路径不是常规文件夹")
            }
        }

        let lease = acquireLease(
            forPath: requestedURL.path,
            defaults: defaults,
            refreshStaleBookmark: false
        )
        defer { lease?.release() }

        let targetURL = lease?.url.standardizedFileURL ?? requestedURL
        let targetPath = targetURL.path
        if symlinkComponentPath(for: targetURL) != nil {
            return .unavailable(path: targetPath, reason: "同步目录或其上级路径不能是符号链接")
        }
        let kind = classifyFolder(at: targetURL, workspacePath: workspacePath, probeResourceValues: true)

        var st = stat()
        if Darwin.lstat(targetPath, &st) == 0 {
            let fileType = st.st_mode & S_IFMT
            if fileType == S_IFLNK {
                return .unavailable(path: targetPath, reason: "同步目录不能是符号链接")
            }
            if fileType != S_IFDIR {
                return .unavailable(path: targetPath, reason: "同步路径不是常规文件夹")
            }
            if Darwin.access(targetPath, R_OK | W_OK) == 0 {
                return .ready(path: targetPath, kind: kind, securityScoped: lease?.securityScoped ?? false)
            }
            return .permissionRequired(path: targetPath, kind: kind, reason: permissionDeniedMessage)
        }

        let statError = errno
        if statError == EACCES || statError == EPERM {
            return .permissionRequired(path: targetPath, kind: kind, reason: permissionDeniedMessage)
        }

        if statError == ENOENT {
            let parentURL = targetURL.deletingLastPathComponent().standardizedFileURL
            var parentStat = stat()
            if Darwin.lstat(parentURL.path, &parentStat) != 0 {
                let parentErr = errno
                if parentErr == EACCES || parentErr == EPERM {
                    return .permissionRequired(path: targetPath, kind: kind, reason: permissionDeniedMessage)
                }
                return .unavailable(path: targetPath, reason: "同步目录或其上级目录不存在")
            }
            let parentType = parentStat.st_mode & S_IFMT
            if parentType == S_IFLNK || parentType != S_IFDIR {
                return .unavailable(path: targetPath, reason: "同步目录的上级路径无效")
            }
            if Darwin.access(parentURL.path, R_OK | W_OK) != 0 {
                return .permissionRequired(path: targetPath, kind: kind, reason: permissionDeniedMessage)
            }
            if lease == nil && kind == .localSandboxFallback {
                return .ready(path: targetPath, kind: kind, securityScoped: false)
            }
            return .unavailable(path: targetPath, reason: "同步目录不存在，请在设置中重新选择同步目录")
        }

        return .unavailable(path: targetPath, reason: "同步目录当前不可访问（errno=\(statError)）")
    }

    public static func isPermissionDeniedError(_ error: Error) -> Bool {
        var current: NSError? = error as NSError
        var depth = 0
        while let nsError = current, depth < 5 {
            if nsError.domain == NSCocoaErrorDomain &&
                (nsError.code == NSFileReadNoPermissionError || nsError.code == NSFileWriteNoPermissionError) {
                return true
            }
            if nsError.domain == NSPOSIXErrorDomain &&
                (nsError.code == Int(EACCES) || nsError.code == Int(EPERM)) {
                return true
            }
            current = nsError.userInfo[NSUnderlyingErrorKey] as? NSError
            depth += 1
        }
        return false
    }

    static func symlinkComponentPath(for url: URL) -> String? {
        let stdURL = url.standardizedFileURL
        var st = stat()
        if Darwin.lstat(stdURL.path, &st) == 0, (st.st_mode & S_IFMT) == S_IFLNK {
            return stdURL.path
        }
        let parentURL = stdURL.deletingLastPathComponent()
        if !parentURL.path.isEmpty,
           parentURL.path != stdURL.path,
           Darwin.lstat(parentURL.path, &st) == 0,
           (st.st_mode & S_IFMT) == S_IFLNK {
            return parentURL.path
        }
        return nil
    }

    private static func classifyFolder(
        at url: URL,
        workspacePath: String?,
        probeResourceValues: Bool
    ) -> InboxFolderKind {
        let stdURL = url.standardizedFileURL
        let stdPath = stdURL.path
        let resolvedPath = probeResourceValues
            ? stdURL.resolvingSymlinksInPath().standardizedFileURL.path
            : stdPath

        if let rawWorkspace = workspacePath?.trimmingCharacters(in: .whitespacesAndNewlines),
           !rawWorkspace.isEmpty {
            let wsURL = URL(fileURLWithPath: rawWorkspace, isDirectory: true).standardizedFileURL
            let wsPath = wsURL.path
            let wsResolved = probeResourceValues
                ? wsURL.resolvingSymlinksInPath().standardizedFileURL.path
                : wsPath
            if stdPath == wsPath || stdPath.hasPrefix(wsPath + "/")
                || resolvedPath == wsResolved || resolvedPath.hasPrefix(wsResolved + "/") {
                return .localSandboxFallback
            }
        }

        let rawName = stdURL.lastPathComponent
        let displayName = (rawName.isEmpty || rawName == "com~apple~CloudDocs") ? "iCloud Drive" : rawName
        let isUbiquitous = probeResourceValues
            && (try? stdURL.resourceValues(forKeys: [.isUbiquitousItemKey]))?.isUbiquitousItem == true
        if isUbiquitous || isICloudDrivePath(stdPath) || isICloudDrivePath(resolvedPath) {
            return .iCloudDrive(displayName: displayName)
        }
        return .externalFolder(displayName: displayName)
    }

    private static func saveBookmarkData(
        _ data: Data,
        forStandardizedPath standardizedPath: String,
        defaults: UserDefaults
    ) {
        defaults.set(data, forKey: bookmarkDefaultsKey(for: standardizedPath))
        let record = ActiveBookmarkRecord(standardizedPath: standardizedPath, bookmarkData: data)
        if let encoded = try? JSONEncoder().encode(record) {
            defaults.set(encoded, forKey: activeBookmarkRecordDefaultsKey)
        }
        bookmarkGenerationLock.withLock { $0 &+= 1 }
    }

    private static func resolveCandidateBookmark(
        requestedPath: String,
        canonicalRequestedPath: String,
        defaults: UserDefaults
    ) -> (url: URL, stale: Bool)? {
        if let directData = defaults.data(forKey: bookmarkDefaultsKey(for: requestedPath)),
           let resolved = resolveBookmarkData(directData) {
            return resolved
        }

        if canonicalRequestedPath != requestedPath,
           let canonicalData = defaults.data(forKey: bookmarkDefaultsKey(for: canonicalRequestedPath)),
           let resolved = resolveBookmarkData(canonicalData) {
            return resolved
        }

        guard let encodedActive = defaults.data(forKey: activeBookmarkRecordDefaultsKey),
              let active = try? JSONDecoder().decode(ActiveBookmarkRecord.self, from: encodedActive),
              let resolved = resolveBookmarkData(active.bookmarkData) else {
            return nil
        }

        let resolvedStdURL = resolved.url.standardizedFileURL
        let resolvedCanonicalPath = resolvedStdURL.resolvingSymlinksInPath().standardizedFileURL.path
        if active.standardizedPath == requestedPath
            || active.standardizedPath == canonicalRequestedPath
            || resolvedStdURL.path == requestedPath
            || resolvedCanonicalPath == canonicalRequestedPath {
            return resolved
        }
        return nil
    }

    private static func resolveBookmarkData(_ data: Data) -> (url: URL, stale: Bool)? {
        var stale = false
        guard let resolved = try? URL(
            resolvingBookmarkData: data,
            options: bookmarkResolutionOptions,
            relativeTo: nil,
            bookmarkDataIsStale: &stale
        ) else {
            return nil
        }
        return (resolved, stale)
    }

    private static func isICloudDrivePath(_ path: String) -> Bool {
        path.contains("/Mobile Documents/com~apple~CloudDocs")
            || path.contains("/Mobile Documents/iCloud~")
    }
}
