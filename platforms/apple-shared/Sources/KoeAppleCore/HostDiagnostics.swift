import Darwin
import Foundation
import os
import OSLog

public enum HostDiagnosticLevel: String, Codable, Equatable, Sendable {
    case info
    case warning
    case error
}

public enum HostAcceptanceMarker: String, Codable, CaseIterable, Equatable, Sendable {
    case bleAutoReconnected = "ble_auto_reconnected"
    case bleYieldClean60s = "ble_yield_clean_60s"
    case inboxPackIngested = "inbox_pack_ingested"
}

public struct HostDiagnosticEntry: Codable, Equatable, Sendable {
    public let timestampEpochMs: UInt64
    public let level: String
    public let category: String
    public let event: String
    public let detail: String
    public let errorCode: String?

    public init(
        timestampEpochMs: UInt64,
        level: String,
        category: String,
        event: String,
        detail: String,
        errorCode: String? = nil
    ) {
        self.timestampEpochMs = timestampEpochMs
        self.level = level
        self.category = category
        self.event = event
        self.detail = detail
        self.errorCode = errorCode
    }
}

public final class HostDiagnosticLog: Sendable {
    public static let shared = HostDiagnosticLog()
    public static let defaultMaxCapacity = 200
    public static let maxDetailUTF8Bytes = 300
    public static let acceptanceMarkersFilename = "host-diagnostics.jsonl"
    private static let maxMarkerLines = 64
    private static let maxMarkerFileBytes = 32 * 1024

    private static let jsonAuthorizationRegex = try? NSRegularExpression(
        pattern: #"(?i)"authorization"\s*:\s*"[^"]*(?:"|$)"#
    )
    private static let kvAuthorizationRegex = try? NSRegularExpression(
        pattern: #"(?i)\bauthorization\s*([:=])\s*(?:"[^"]*(?:"|$)|'[^']*(?:'|$)|(?:[A-Za-z][A-Za-z0-9_-]*[ \t]+)?[^\s,;&}"'\]]+)"#
    )
    private static let bearerRegex = try? NSRegularExpression(
        pattern: #"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+"#
    )
    private static let apiKeyTokenRegex = try? NSRegularExpression(
        pattern: #"(?<![A-Za-z0-9])sk-[A-Za-z0-9_.-]+"#
    )
    private static let jsonSecretRegex = try? NSRegularExpression(
        pattern: #"(?i)"([A-Za-z0-9_.-]*(?:api[_-]?key|token|secret|password|(?:private|shared|wrap|audio|ble|enc(?:ryption)?|session)[_-]?key))"\s*:\s*"[^"]*(?:"|$)"#
    )
    private static let kvSecretRegex = try? NSRegularExpression(
        pattern: #"(?i)(?<![A-Za-z0-9_.-])(["']?)([A-Za-z0-9_.-]*(?:api[_-]?key|token|secret|password|(?:private|shared|wrap|audio|ble|enc(?:ryption)?|session)[_-]?key))\1\s*([:=])\s*(?:"(?!\[REDACTED\]")[^"]*(?:"|$)|'[^']*(?:'|$)|[^\s,;&}\]]+)"#
    )
    private static let jsonSerialOrTranscriptRegex = try? NSRegularExpression(
        pattern: #"(?i)"((?:device[_-]?)?(?:sn|serial(?:[_-]?number)?)|peripheral[_-]?(?:id|uuid)|mac(?:[_-]?addr(?:ess)?)?|(?:transcript|utterance|quote)(?:[_-]?(?:text|body))?)"\s*:\s*"[^"]*(?:"|$)"#
    )
    private static let kvSerialOrTranscriptRegex = try? NSRegularExpression(
        pattern: #"(?i)(?<![A-Za-z0-9_.-])(["']?)((?:device[_-]?)?(?:sn|serial(?:[_-]?number)?)|peripheral[_-]?(?:id|uuid)|mac(?:[_-]?addr(?:ess)?)?|(?:transcript|utterance|quote)(?:[_-]?(?:text|body))?)\1\s*([:=])\s*(?!"\[REDACTED\]")(?:"[^"]*(?:"|$)|'[^']*(?:'|$)|[^\s,;&}\]]+)"#
    )
    private static let hardwareSerialRegex = try? NSRegularExpression(
        pattern: #"(?i)(?<![A-Za-z0-9])D3200[-_A-Za-z0-9]{3,}"#
    )
    private static let macAddressRegex = try? NSRegularExpression(
        pattern: #"(?<![0-9A-Fa-f])(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}(?![0-9A-Fa-f])"#
    )

    private struct State: Sendable {
        var entries: [HostDiagnosticEntry] = []
    }

    private let maxCapacity: Int
    private let subsystem: String
    private let sink: (@Sendable (HostDiagnosticEntry) -> Void)?
    private let state = OSAllocatedUnfairLock(initialState: State())

    public init(
        maxCapacity: Int = defaultMaxCapacity,
        subsystem: String = "com.semanticcraft.koe",
        sink: (@Sendable (HostDiagnosticEntry) -> Void)? = nil
    ) {
        self.maxCapacity = max(1, maxCapacity)
        self.subsystem = subsystem
        self.sink = sink
    }

    public func recentEntries() -> [HostDiagnosticEntry] {
        state.withLock(\.entries)
    }

    public func clear() {
        state.withLock { $0.entries.removeAll() }
    }

    @discardableResult
    public func record(
        level: HostDiagnosticLevel,
        category: String,
        event: String,
        detail: String,
        errorCode: String? = nil
    ) -> HostDiagnosticEntry {
        let sanitizedDetail = Self.redact(detail)
        let sanitizedCode = errorCode.map { Self.redact($0) }
        let timestampEpochMs = UInt64(max(0, Date().timeIntervalSince1970 * 1000))
        let entry = HostDiagnosticEntry(
            timestampEpochMs: timestampEpochMs,
            level: level.rawValue,
            category: category,
            event: event,
            detail: sanitizedDetail,
            errorCode: sanitizedCode
        )
        state.withLock { box in
            box.entries.append(entry)
            if box.entries.count > maxCapacity {
                box.entries.removeFirst(box.entries.count - maxCapacity)
            }
        }
        emitToOSLog(entry, level: level)
        sink?(entry)
        return entry
    }

    @discardableResult
    public func info(
        category: String,
        event: String,
        detail: String = "",
        errorCode: String? = nil
    ) -> HostDiagnosticEntry {
        record(level: .info, category: category, event: event, detail: detail, errorCode: errorCode)
    }

    @discardableResult
    public func warning(
        category: String,
        event: String,
        detail: String,
        errorCode: String? = nil
    ) -> HostDiagnosticEntry {
        record(level: .warning, category: category, event: event, detail: detail, errorCode: errorCode)
    }

    @discardableResult
    public func warning(
        category: String,
        event: String,
        detailPrefix: String = "",
        error: any Error
    ) -> HostDiagnosticEntry {
        record(
            level: .warning,
            category: category,
            event: event,
            detail: "\(detailPrefix)\(Self.describe(error: error))",
            errorCode: Self.errorCode(for: error)
        )
    }

    @discardableResult
    public func error(
        category: String,
        event: String,
        detail: String,
        errorCode: String? = nil
    ) -> HostDiagnosticEntry {
        record(level: .error, category: category, event: event, detail: detail, errorCode: errorCode)
    }

    @discardableResult
    public func error(
        category: String,
        event: String,
        detailPrefix: String = "",
        error: any Error
    ) -> HostDiagnosticEntry {
        record(
            level: .error,
            category: category,
            event: event,
            detail: "\(detailPrefix)\(Self.describe(error: error))",
            errorCode: Self.errorCode(for: error)
        )
    }

    @discardableResult
    public func recordAcceptanceMarker(
        _ marker: HostAcceptanceMarker,
        category: String,
        detail: String,
        workspacePath: String? = nil
    ) -> HostDiagnosticEntry {
        let entry = record(level: .info, category: category, event: marker.rawValue, detail: detail)
        if let workspacePath, !workspacePath.isEmpty {
            state.withLock { _ in
                Self.persistAcceptanceMarker(entry, workspacePath: workspacePath)
            }
        }
        return entry
    }

    public static func redact(_ text: String) -> String {
        var result = text
            .replacingOccurrences(of: "\r\n", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .replacingOccurrences(of: "\r", with: " ")
            .replacingOccurrences(of: "\t", with: " ")
        result = replacingMatches(in: result, regex: jsonAuthorizationRegex, template: "\"authorization\":\"[REDACTED]\"")
        result = replacingMatches(in: result, regex: kvAuthorizationRegex, template: "Authorization$1 [REDACTED]")
        result = replacingMatches(in: result, regex: bearerRegex, template: "Bearer [REDACTED]")
        result = replacingMatches(in: result, regex: apiKeyTokenRegex, template: "[REDACTED]")
        result = replacingMatches(in: result, regex: jsonSecretRegex, template: "\"$1\":\"[REDACTED]\"")
        result = replacingMatches(in: result, regex: kvSecretRegex, template: "$1$2$1$3[REDACTED]")
        result = replacingMatches(in: result, regex: jsonSerialOrTranscriptRegex, template: "\"$1\":\"[REDACTED]\"")
        result = replacingMatches(in: result, regex: kvSerialOrTranscriptRegex, template: "$1$2$1$3[REDACTED]")
        result = replacingMatches(in: result, regex: hardwareSerialRegex, template: "[REDACTED]")
        result = replacingMatches(in: result, regex: macAddressRegex, template: "[REDACTED]")
        return truncateUTF8(result, maxBytes: maxDetailUTF8Bytes)
    }

    public static func describe(error: any Error) -> String {
        let raw: String
        switch error {
        case let DecodingError.keyNotFound(key, context):
            let path = formatCodingPath(context.codingPath, appending: key)
            raw = "keyNotFound path=\(path)"
        case let DecodingError.typeMismatch(type, context):
            let path = formatCodingPath(context.codingPath)
            raw = "typeMismatch expected=\(String(describing: type)) path=\(path)"
        case let DecodingError.valueNotFound(type, context):
            let path = formatCodingPath(context.codingPath)
            raw = "valueNotFound expected=\(String(describing: type)) path=\(path)"
        case let DecodingError.dataCorrupted(context):
            let path = formatCodingPath(context.codingPath)
            let underlying = context.underlyingError.map { " underlying=\(describe(error: $0))" } ?? ""
            raw = "dataCorrupted path=\(path) detail=\(redact(context.debugDescription))\(underlying)"
        case let EncodingError.invalidValue(_, context):
            let path = formatCodingPath(context.codingPath)
            raw = "invalidValue path=\(path) detail=\(redact(context.debugDescription))"
        default:
            let nsError = error as NSError
            raw = "domain=\(nsError.domain) code=\(nsError.code) detail=\(redact(error.localizedDescription))"
        }
        return redact(raw)
    }

    public static func errorCode(for error: any Error) -> String {
        switch error {
        case DecodingError.keyNotFound:
            return "decoding_key_not_found"
        case DecodingError.typeMismatch:
            return "decoding_type_mismatch"
        case DecodingError.valueNotFound:
            return "decoding_value_not_found"
        case DecodingError.dataCorrupted:
            return "decoding_data_corrupted"
        case EncodingError.invalidValue:
            return "encoding_invalid_value"
        default:
            let nsError = error as NSError
            return "\(nsError.domain):\(nsError.code)"
        }
    }

    private func emitToOSLog(_ entry: HostDiagnosticEntry, level: HostDiagnosticLevel) {
        let logger = Logger(subsystem: subsystem, category: entry.category)
        let codePart = entry.errorCode.map { " code=\($0)" } ?? ""
        switch level {
        case .info:
            logger.info("\(entry.event, privacy: .public)\(codePart, privacy: .public) \(entry.detail, privacy: .public)")
        case .warning:
            logger.warning("\(entry.event, privacy: .public)\(codePart, privacy: .public) \(entry.detail, privacy: .public)")
        case .error:
            logger.error("\(entry.event, privacy: .public)\(codePart, privacy: .public) \(entry.detail, privacy: .public)")
        }
    }

    private static func formatCodingPath(_ codingPath: [any CodingKey], appending extra: (any CodingKey)? = nil) -> String {
        let keys = extra.map { codingPath + [$0] } ?? codingPath
        guard !keys.isEmpty else { return "<root>" }
        var output = ""
        for key in keys {
            if let index = key.intValue {
                output += "[\(index)]"
            } else {
                if !output.isEmpty { output += "." }
                output += key.stringValue
            }
        }
        return output
    }

    private static func replacingMatches(
        in input: String,
        regex: NSRegularExpression?,
        template: String
    ) -> String {
        guard let regex else { return input }
        let range = NSRange(input.startIndex..<input.endIndex, in: input)
        return regex.stringByReplacingMatches(in: input, range: range, withTemplate: template)
    }

    private static func truncateUTF8(_ text: String, maxBytes: Int) -> String {
        guard text.utf8.count > maxBytes else { return text }
        let ellipsis = "..."
        let limit = max(0, maxBytes - ellipsis.utf8.count)
        var kept = ""
        var used = 0
        for character in text {
            let bytes = character.utf8.count
            if used + bytes > limit { break }
            kept.append(character)
            used += bytes
        }
        return kept + ellipsis
    }

    private struct PersistedMarkerLine: Codable {
        let timestampEpochMs: UInt64
        let pid: Int32
        let event: String
        let detail: String
    }

    private static func persistAcceptanceMarker(_ entry: HostDiagnosticEntry, workspacePath: String) {
        var cleanRoot = workspacePath
        while cleanRoot.count > 1 && cleanRoot.hasSuffix("/") {
            cleanRoot.removeLast()
        }
        var dirStat = Darwin.stat()
        guard Darwin.lstat(cleanRoot, &dirStat) == 0,
              (dirStat.st_mode & S_IFMT) == S_IFDIR else {
            return
        }
        let targetURL = URL(fileURLWithPath: cleanRoot, isDirectory: true)
            .appendingPathComponent(acceptanceMarkersFilename, isDirectory: false)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let payload = PersistedMarkerLine(
            timestampEpochMs: entry.timestampEpochMs,
            pid: ProcessInfo.processInfo.processIdentifier,
            event: entry.event,
            detail: entry.detail
        )
        guard var lineData = try? encoder.encode(payload) else { return }
        lineData.append(0x0A)

        let fd = Darwin.open(targetURL.path, O_WRONLY | O_CREAT | O_APPEND | O_NOFOLLOW, 0o600)
        guard fd >= 0 else { return }
        var fileStat = Darwin.stat()
        guard Darwin.fstat(fd, &fileStat) == 0, (fileStat.st_mode & S_IFMT) == S_IFREG else {
            _ = Darwin.close(fd)
            return
        }
        _ = Darwin.fchmod(fd, 0o600)
        let wroteAll = lineData.withUnsafeBytes { rawBuffer -> Bool in
            guard let base = rawBuffer.baseAddress else { return false }
            var written = 0
            while written < rawBuffer.count {
                let n = Darwin.write(fd, base.advanced(by: written), rawBuffer.count - written)
                if n <= 0 { return false }
                written += n
            }
            return true
        }
        let resultingSize = Int(fileStat.st_size) + lineData.count
        _ = Darwin.close(fd)
        if wroteAll && resultingSize > maxMarkerFileBytes {
            compactAcceptanceMarkers(at: targetURL, workspacePath: cleanRoot)
        }
    }

    private static func compactAcceptanceMarkers(at targetURL: URL, workspacePath: String) {
        let readFD = Darwin.open(targetURL.path, O_RDONLY | O_NOFOLLOW)
        guard readFD >= 0 else { return }
        var st = Darwin.stat()
        guard Darwin.fstat(readFD, &st) == 0, fileIsRegular(st.st_mode), st.st_size > 0 else {
            _ = Darwin.close(readFD)
            return
        }
        let cap = min(Int(st.st_size), maxMarkerFileBytes)
        let startOffset = max(off_t(0), st.st_size - off_t(cap))
        if startOffset > 0, Darwin.lseek(readFD, startOffset, SEEK_SET) != startOffset {
            _ = Darwin.close(readFD)
            return
        }
        var buf = Data(count: cap)
        let readCount = buf.withUnsafeMutableBytes { ptr -> Int in
            guard let base = ptr.baseAddress else { return 0 }
            var total = 0
            while total < cap {
                let n = Darwin.read(readFD, base.advanced(by: total), cap - total)
                if n <= 0 { break }
                total += n
            }
            return total
        }
        _ = Darwin.close(readFD)
        guard readCount > 0 else { return }
        var slice = buf.prefix(readCount)
        if startOffset > 0 {
            guard let firstNewline = slice.firstIndex(of: 0x0A) else { return }
            slice = slice.suffix(from: slice.index(after: firstNewline))
        }
        let rawLines = slice.split(separator: 0x0A)
        let keptStrings = rawLines.suffix(maxMarkerLines).compactMap { lineBytes -> String? in
            let data = Data(lineBytes)
            guard (try? JSONSerialization.jsonObject(with: data)) is [String: Any] else { return nil }
            return String(data: data, encoding: .utf8)
        }
        guard !keptStrings.isEmpty else { return }
        let compacted = Data((keptStrings.joined(separator: "\n") + "\n").utf8)

        let tmpPath = URL(fileURLWithPath: workspacePath, isDirectory: true)
            .appendingPathComponent(".\(acceptanceMarkersFilename).\(UUID().uuidString).tmp", isDirectory: false)
            .path
        let tmpFD = Darwin.open(tmpPath, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0o600)
        guard tmpFD >= 0 else { return }
        _ = Darwin.fchmod(tmpFD, 0o600)
        let ok = compacted.withUnsafeBytes { ptr -> Bool in
            guard let base = ptr.baseAddress else { return false }
            return Darwin.write(tmpFD, base, ptr.count) == ptr.count
        }
        _ = Darwin.close(tmpFD)
        if ok {
            if Darwin.rename(tmpPath, targetURL.path) != 0 {
                _ = Darwin.unlink(tmpPath)
            }
        } else {
            _ = Darwin.unlink(tmpPath)
        }
    }

    private static func fileIsRegular(_ mode: mode_t) -> Bool {
        (mode & S_IFMT) == S_IFREG
    }
}
