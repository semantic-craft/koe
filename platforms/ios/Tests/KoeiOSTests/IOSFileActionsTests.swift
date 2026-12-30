import AVFoundation
import KoeAppleCore
import XCTest
@testable import KoeiOSApp

@MainActor
final class IOSFileActionsTests: XCTestCase {
    private let fm = FileManager.default

    private struct Fixture {
        let source: URL
        let staging: URL
        let store: HostSessionStore
        let files: IOSFileActions
    }

    private func fixture(beforeLaunch: (URL) throws -> Void = { _ in }) throws -> Fixture {
        let source = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let staging = source.appendingPathComponent("staging")
        try fm.createDirectory(at: source, withIntermediateDirectories: true)
        addTeardownBlock { try FileManager.default.removeItem(at: source) }
        try beforeLaunch(staging)
        let store = HostSessionStore(workspacePath: source.appendingPathComponent("workspace").path,
                                     credentials: NativeCredentialsiOS(forceIsolated: true))
        XCTAssertNotEqual(store.handle, 0)
        return Fixture(source: source, staging: staging, store: store,
                       files: IOSFileActions(store: store, stagingRoot: staging))
    }

    private func assertClean(_ staging: URL, file: StaticString = #filePath, line: UInt = #line) throws {
        if fm.fileExists(atPath: staging.path) {
            XCTAssertEqual(try fm.contentsOfDirectory(atPath: staging.path), [], file: file, line: line)
        }
    }

    private func writeWAV(to url: URL, sample: Int16 = 123) throws {
        let format = try XCTUnwrap(AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000,
                                                 channels: 1, interleaved: true))
        let file = try AVAudioFile(forWriting: url, settings: format.settings,
                                   commonFormat: .pcmFormatInt16, interleaved: true)
        let buffer = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 16_000))
        buffer.frameLength = 16_000
        let channel = try XCTUnwrap(buffer.int16ChannelData?.pointee)
        channel.update(repeating: sample, count: Int(buffer.frameLength))
        try file.write(from: buffer)
    }

    func testFourImportFormatsKeepSourceTimestampAndReleaseStaging() async throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        try writeWAV(to: f.source.appendingPathComponent("sample.wav"))
        try Data("text source".utf8).write(to: f.source.appendingPathComponent("notes.txt"))
        try Data("# Markdown source".utf8).write(to: f.source.appendingPathComponent("draft.md"))
        let pack = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "minutes-v2", withExtension: "koepack"))
        try fm.copyItem(at: pack, to: f.source.appendingPathComponent("archive.koepack"))

        let timestamp: UInt64 = 1_600_000_001
        for (name, title) in [("sample.wav", "sample"), ("notes.txt", "notes"),
                              ("draft.md", "draft"), ("archive.koepack", "归档会议")] {
            let input = f.source.appendingPathComponent(name)
            try fm.setAttributes([.modificationDate: Date(timeIntervalSince1970: Double(timestamp))],
                                 ofItemAtPath: input.path)
            await f.files.importFile(input)
            let record = f.store.records.first { $0.title == title }
            XCTAssertEqual(record?.createdAtEpochSec, timestamp, "\(name): \(f.store.navigation.effectiveError ?? "")")
            if name == "sample.wav" { XCTAssertEqual(record?.durationMs, 1_000) }
            if name == "archive.koepack" { XCTAssertTrue(record?.preview.contains("资料包原文") == true) }
            XCTAssertTrue(fm.fileExists(atPath: input.path))
            try assertClean(f.staging)
        }
        XCTAssertEqual(f.store.records.count, 4)
    }

    func testOversizeSparseFileIsRejectedBeforeImport() async throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        let input = f.source.appendingPathComponent("large.txt")
        try Data().write(to: input)
        let handle = try FileHandle(forWritingTo: input)
        try handle.truncate(atOffset: 256 * 1024 * 1024 + 1)
        try handle.close()

        await f.files.importFile(input)
        XCTAssertTrue(f.store.nativeError?.contains("256") == true)
        XCTAssertTrue(f.store.records.isEmpty)
        try assertClean(f.staging)
    }

    func testInvalidTypeDirectoryFilenameAndReadFailureReportErrorsAndCleanStaging() async throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        let unsupported = f.source.appendingPathComponent("image.jpg")
        let directory = f.source.appendingPathComponent("folder.txt")
        let unsafeName = f.source.appendingPathComponent("..\\outside.txt")
        let missing = f.source.appendingPathComponent("missing.txt")
        try Data("source".utf8).write(to: unsupported)
        try fm.createDirectory(at: directory, withIntermediateDirectories: false)
        try Data("source".utf8).write(to: unsafeName)
        for input in [unsupported, directory, unsafeName, missing] {
            f.store.clearError()
            await f.files.importFile(input)
            XCTAssertNotNil(f.store.nativeError, input.lastPathComponent)
            XCTAssertTrue(f.store.records.isEmpty)
            try assertClean(f.staging)
        }
    }

    func testRustRejectsInvalidPackAndStagingIsRemoved() async throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        let input = f.source.appendingPathComponent("corrupt.koepack")
        try Data("invalid pack".utf8).write(to: input)
        await f.files.importFile(input)
        XCTAssertNotNil(f.store.navigation.effectiveError)
        XCTAssertTrue(f.store.records.isEmpty)
        try assertClean(f.staging)
    }

    private func readExport(_ url: URL, in staging: URL) throws -> String {
        XCTAssertTrue(url.standardizedFileURL.path.hasPrefix(staging.standardizedFileURL.path + "/"))
        XCTAssertEqual(url.pathExtension, "md")
        return try String(contentsOf: url, encoding: .utf8)
    }

    func testBluetoothErrorDoesNotMaskFileCommandResult() async throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        let bluetoothError = "蓝牙已关闭"
        for title in ["旧提示", "回调提示"] {
            if title == "回调提示" {
                f.store.onSnapshotChanged = { [weak store = f.store] _ in
                    store?.reportNativeError(bluetoothError)
                }
            }
            let source = f.source.appendingPathComponent("\(title).txt")
            try Data(title.utf8).write(to: source)
            f.store.reportNativeError(bluetoothError)
            await f.files.importFile(source)
            let record = try XCTUnwrap(f.store.records.first { $0.title == title })
            XCTAssertFalse(f.store.nativeError?.contains("导入失败") == true)
            f.store.reportNativeError(bluetoothError)
            f.files.exportRecord(record.id)
            let url = try XCTUnwrap(f.files.exportURLs.first, title)
            XCTAssertTrue(try readExport(url, in: f.staging).contains(title))
            f.files.finishExport()
            try assertClean(f.staging)
        }
        f.files.exportRecord("missing-record")
        XCTAssertTrue(f.store.nativeError?.contains("记录不存在") == true)
        try assertClean(f.staging)
    }

    func testWorkspaceExportProducesVisibleNamesForDotAndInvalidTitles() throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        f.store.send(.createNote(title: "导出", text: "原文"))
        let record = try XCTUnwrap(f.store.records.first)
        for (name, expected) in [("..md", "Koe 记录.md"), ("/:\\\0.md", "Koe 记录.md"),
                                 ("...笔\0记.md", "笔-记.md"), (".hidden.md", "hidden.md"),
                                 ("架构/周会.md", "架构-周会.md"), ("   .md", "Koe 记录.md")] {
            f.files.exportWorkspace(.init(recordId: record.id, suggestedFilename: name))
            let url = try XCTUnwrap(f.files.exportURLs.first)
            XCTAssertEqual(url.lastPathComponent, expected)
            XCTAssertTrue(try readExport(url, in: f.staging).contains("原文"))
            f.files.finishExport()
        }
        f.store.clearError()
        f.files.exportWorkspace(.init(recordId: record.id, suggestedFilename: "invalid.txt"))
        XCTAssertTrue(f.store.nativeError?.contains("导出文件名无效") == true)
        XCTAssertTrue(f.files.exportURLs.isEmpty)
        try assertClean(f.staging)
    }

    func testEmptyBatchLeavesPriorFeedbackAndStagingUntouched() throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        f.store.reportNativeError("蓝牙已关闭")
        f.files.exportRecords([])
        XCTAssertEqual(f.store.nativeError, "蓝牙已关闭")
        XCTAssertTrue(f.files.exportURLs.isEmpty)
        try assertClean(f.staging)
    }

    func testRecordExportSanitizesTitlePreservesMarkdownAndReleasesStaging() throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        f.store.send(.createNote(title: "导出/标题:一", text: "单条导出原文"))
        let record = try XCTUnwrap(f.store.records.first)
        f.files.exportRecord(record.id)
        let url = try XCTUnwrap(f.files.exportURLs.first)
        XCTAssertEqual(url.lastPathComponent, "导出-标题-一.md")
        let markdown = try readExport(url, in: f.staging)
        XCTAssertTrue(markdown.contains("# 导出/标题:一"))
        XCTAssertTrue(markdown.contains("单条导出原文"))
        f.files.finishExport()
        XCTAssertTrue(f.files.exportURLs.isEmpty)
        XCTAssertNil(f.store.navigation.effectiveError)
        try assertClean(f.staging)
    }

    func testDayExportUsesRequestedDateAndReleasesStaging() throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        let date = "2025-08-12"
        f.files.exportWorkspace(.forAllDay(date: date))
        let url = try XCTUnwrap(f.files.exportURLs.first)
        let markdown = try readExport(url, in: f.staging)
        XCTAssertTrue(markdown.hasPrefix("# 全天听记 \(date)"))
        XCTAssertTrue(markdown.contains("## 原文时间线"))
        f.files.finishExport()
        XCTAssertNil(f.store.navigation.effectiveError)
        try assertClean(f.staging)
    }

    func testBatchExportIncludesOnlySelectedRecordsWithDistinctFilesAndReleasesStaging() throws {
        let f = try fixture()
        defer { f.store.shutdown() }
        for text in ["第一条原文", "第二条原文", "不导出的原文"] {
            f.store.send(.createNote(title: "同名", text: text))
        }
        let selected = f.store.records.filter { $0.preview != "不导出的原文" }.map(\.id)
        XCTAssertEqual(selected.count, 2)
        f.files.exportRecords(selected)
        let urls = f.files.exportURLs
        XCTAssertEqual(Set(urls.map(\.lastPathComponent)).count, 2)
        let markdown = try urls.map { try readExport($0, in: f.staging) }.joined(separator: "\n")
        XCTAssertTrue(markdown.contains("第一条原文"))
        XCTAssertTrue(markdown.contains("第二条原文"))
        XCTAssertFalse(markdown.contains("不导出的原文"))
        f.files.finishExport()
        XCTAssertTrue(f.files.exportURLs.isEmpty)
        XCTAssertNil(f.store.navigation.effectiveError)
        try assertClean(f.staging)
    }

    func testLaunchRemovesOrphanWithoutDeletingAdjacentFile() throws {
        let f = try fixture { staging in
            let orphan = staging.appendingPathComponent("abandoned")
            try fm.createDirectory(at: orphan, withIntermediateDirectories: true)
            try Data("partial transfer".utf8).write(to: orphan.appendingPathComponent("partial.txt"))
            try Data("original".utf8).write(to: staging.deletingLastPathComponent().appendingPathComponent("keep.txt"))
        }
        defer { f.store.shutdown() }
        try assertClean(f.staging)
        XCTAssertEqual(try String(contentsOf: f.source.appendingPathComponent("keep.txt"), encoding: .utf8), "original")
    }

    func testExportDiagnosticsBundleStagesSanitizedJsonAndCleansStaging() throws {
        let f = try fixture()
        defer { f.store.shutdown() }

        let now: UInt64 = 1_800_310_000
        f.store.send(
            .configureProvider(apiKey: "sk-ios-export-secret-7777", model: "deepseek-flash"),
            nowEpochSec: now
        )
        f.store.send(
            .createNote(title: "iOS私密标题", text: "iOS私密正文"),
            nowEpochSec: now + 1
        )

        f.files.exportDiagnosticsBundle(nowEpochSec: now + 2)
        let url = try XCTUnwrap(f.files.exportURLs.first)
        XCTAssertEqual(f.files.exportURLs.count, 1)
        XCTAssertEqual(url.lastPathComponent, "koe-diagnostics-1800310002.json")

        let raw = try String(contentsOf: url, encoding: .utf8)
        for forbidden in ["sk-ios-export-secret-7777", "iOS私密标题", "iOS私密正文"] {
            XCTAssertFalse(raw.contains(forbidden), "leaked \(forbidden)")
        }
        let parsed = try XCTUnwrap(
            try JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any]
        )
        let rust = try XCTUnwrap(parsed["rust"] as? [String: Any])
        XCTAssertEqual(rust["bundleVersion"] as? Int, 1)
        let doctor = try XCTUnwrap(rust["doctor"] as? [String: Any])
        XCTAssertTrue(doctor["runtimeState"] is [String: Any])
        let flightRecorder = try XCTUnwrap(rust["flightRecorder"] as? [String: Any])
        let entries = try XCTUnwrap(flightRecorder["entries"] as? [Any])
        XCTAssertGreaterThanOrEqual(entries.count, 2)
        XCTAssertTrue(parsed["hostDiagnostics"] is [Any])
        XCTAssertTrue(parsed["hostTrace"] is [Any])

        f.files.finishExport(delivered: true)
        XCTAssertTrue(f.files.exportURLs.isEmpty)
        XCTAssertNil(f.store.navigation.effectiveError)
        try assertClean(f.staging)
    }
}

extension IOSFileActionsTests {
    func testLibraryBackupPickerKeepsOriginalAndCannotImportAsRecord() async throws {
        let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        let staging = root.appendingPathComponent("stage", isDirectory: true)
        try fm.createDirectory(at: staging, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        let backup = root.appendingPathComponent("synthetic.koebackup")
        let pack = root.appendingPathComponent("synthetic.koepack")
        let data = Data("synthetic archive".utf8)
        try data.write(to: backup)
        try data.write(to: pack)
        do {
            _ = try await IOSFileActions.stage(backup, in: staging, kind: .record)
            XCTFail("Record import accepted a whole-library backup")
        } catch {
            XCTAssertTrue(error.localizedDescription.contains("Koe 资料包"))
        }
        do {
            _ = try await IOSFileActions.stage(pack, in: staging, kind: .libraryBackup)
            XCTFail("Backup preview accepted an inbox package")
        } catch {
            XCTAssertTrue(error.localizedDescription.contains(".koebackup"))
        }
        try assertClean(staging)
        let copy = try await IOSFileActions.stage(backup, in: staging, kind: .libraryBackup)
        XCTAssertEqual(copy.lastPathComponent, backup.lastPathComponent)
        XCTAssertEqual(try Data(contentsOf: copy), data)
        try fm.removeItem(at: staging)
        XCTAssertEqual(try Data(contentsOf: backup), data)
    }
}

extension IOSFileActionsTests {
    func testQueueSearchAndListeningPositionSurviveReopeningTheSandbox() async throws {
        let fixture = try fixture()
        let store = fixture.store
        defer { store.shutdown() }
        for (index, title) in ["春季访谈", "秋季访谈"].enumerated() {
            let source = fixture.source.appendingPathComponent(title + ".wav")
            try writeWAV(to: source, sample: Int16(100 + index))
            await fixture.files.importFile(source)
        }
        XCTAssertNil(store.sendReturningError(.searchRecords(query: "春季")))
        let match = try XCTUnwrap(store.recordSearch.hits.first)
        XCTAssertEqual(match.record.title, "春季访谈")
        XCTAssertEqual(match.category, "title")
        XCTAssertNil(store.sendReturningError(.navigate(section: "today")))
        let queue = store.today.pendingQueue.items
        XCTAssertEqual(queue.count, 2)
        let first = try XCTUnwrap(queue.first)
        let last = try XCTUnwrap(queue.last)
        XCTAssertNil(store.sendReturningError(.openPending(recordId: first.recordId)))
        XCTAssertNil(store.sendReturningError(try XCTUnwrap(store.recordDetail.nextPending)))
        XCTAssertEqual(store.navigation.detailId, last.recordId)
        XCTAssertNil(store.recordDetail.nextPending)
        XCTAssertFalse(store.recentTraceEntries.contains { ["transcribe", "summarize"].contains($0.name) })

        // Report the playback position directly to Rust, without starting a device audio player.
        XCTAssertNil(store.sendReturningError(.playback(isPlaying: true)))
        store.reportPlaybackProgress(recordId: last.recordId, requestId: store.playback.requestId,
                                     positionMs: 400, isPlaying: true)
        XCTAssertNil(store.sendReturningError(.playback(isPlaying: false)))
        XCTAssertEqual(store.today.resumeListening?.positionMs, 400)
        store.shutdown()

        let reopened = HostSessionStore(workspacePath: store.workspacePath, credentials: NativeCredentialsiOS(forceIsolated: true))
        defer { reopened.shutdown() }
        let resume = try XCTUnwrap(reopened.today.resumeListening)
        XCTAssertEqual(resume.recordId, last.recordId)
        XCTAssertFalse(reopened.playback.isPlaying)
        XCTAssertNil(reopened.sendReturningError(.resumeListening(recordId: resume.recordId)))
        XCTAssertEqual(reopened.playback.positionMs, 400)
        XCTAssertTrue(reopened.playback.isPlaying)
    }

    func testRealLibraryBackupPreviewRetainsStagingUntilRustFinishesAndCancelPreservesRecords() async throws {
        let fixture = try fixture()
        let store = fixture.store
        defer { store.shutdown() }
        let source = fixture.source.appendingPathComponent("sample.wav")
        try writeWAV(to: source)
        await fixture.files.importFile(source)
        let record = try XCTUnwrap(store.records.first)
        XCTAssertEqual(store.today.pendingQueue.items.first?.recordId, record.id)
        XCTAssertNil(store.sendReturningError(.openPending(recordId: record.id)))
        XCTAssertEqual(store.navigation.detailId, record.id)
        XCTAssertEqual(store.recordDetail.pendingRecording?.recordId, record.id)
        let autoConnect = store.device.autoConnect
        XCTAssertNil(store.sendReturningError(.setBeanAutoDownload(enabled: false)))
        XCTAssertFalse(store.device.autoDownload)
        XCTAssertEqual(store.device.autoConnect, autoConnect)
        XCTAssertNil(store.sendReturningError(.configureLibraryBackup(intervalDays: 0, keepCount: 5, includeAudio: true)))
        XCTAssertEqual(store.settings.libraryBackup?.keepCount, 5)
        XCTAssertNil(store.sendReturningError(.createLibraryBackup))
        try await waitForLibraryBackup(store)
        let entry = try XCTUnwrap(store.settings.libraryBackup?.entries.first, store.navigation.effectiveError ?? "")
        XCTAssertEqual(entry.recordCount, 1)
        XCTAssertEqual(entry.audioCount, 1)
        let local = URL(fileURLWithPath: entry.path)
        let external = fixture.source.appendingPathComponent("external.koebackup")
        try LibraryBackupFile.copy(local, to: external)
        await fixture.files.previewLibraryBackup(external)
        if store.settings.libraryBackup?.busy == true {
            XCTAssertFalse(try fm.contentsOfDirectory(atPath: fixture.staging.path).isEmpty)
        }
        try await waitForLibraryBackup(store)
        let preview = try XCTUnwrap(store.settings.libraryBackup?.preview, store.navigation.effectiveError ?? "")
        XCTAssertEqual(preview.recordCount, 1)
        XCTAssertEqual(preview.currentRecordCount, 1)
        XCTAssertEqual(preview.audioCount, 1)
        XCTAssertFalse(preview.token.isEmpty)
        try assertClean(fixture.staging)
        XCTAssertNil(store.sendReturningError(.cancelLibraryRestore))
        XCTAssertNil(store.settings.libraryBackup?.preview)
        XCTAssertEqual(store.records.map(\.id), [record.id])
        XCTAssertTrue(fm.fileExists(atPath: local.path))
        XCTAssertTrue(fm.fileExists(atPath: external.path))
        XCTAssertNil(store.sendReturningError(.deleteLibraryBackup(id: entry.id)))
        try await waitForLibraryBackup(store)
        XCTAssertFalse(fm.fileExists(atPath: local.path))
        XCTAssertTrue(fm.fileExists(atPath: external.path))
        XCTAssertEqual(store.records.map(\.id), [record.id])
    }

    func testConfirmedRestoreReplacesTheDestinationAndReopensWithSearchableAudio() async throws {
        let origin = try fixture()
        defer { origin.store.shutdown() }
        let source = origin.source.appendingPathComponent("晨间访谈.wav")
        try writeWAV(to: source)
        await origin.files.importFile(source)
        XCTAssertNil(origin.store.sendReturningError(.configureLibraryBackup(intervalDays: 0, keepCount: 3, includeAudio: true)))
        XCTAssertNil(origin.store.sendReturningError(.createLibraryBackup))
        try await waitForLibraryBackup(origin.store)
        let entry = try XCTUnwrap(origin.store.settings.libraryBackup?.entries.first)

        let target = try fixture()
        let store = target.store
        defer { store.shutdown() }
        store.send(.createNote(title: "替换前", text: "仅限测试"))
        let external = target.source.appendingPathComponent("transfer.koebackup")
        try LibraryBackupFile.copy(URL(fileURLWithPath: entry.path), to: external)
        await target.files.previewLibraryBackup(external)
        try await waitForLibraryBackup(store)
        let preview = try XCTUnwrap(store.settings.libraryBackup?.preview)
        XCTAssertEqual(preview.currentRecordCount, 1)
        XCTAssertEqual(store.records.map(\.title), ["替换前"])
        try assertClean(target.staging)
        try fm.removeItem(at: external)
        XCTAssertNil(store.sendReturningError(.confirmLibraryRestore(token: preview.token)))
        try await waitForLibraryBackup(store)
        XCTAssertNil(store.settings.libraryBackup?.preview)
        XCTAssertEqual(store.records.map(\.title), ["晨间访谈"])
        store.shutdown()

        let reopened = HostSessionStore(workspacePath: store.workspacePath, credentials: NativeCredentialsiOS(forceIsolated: true))
        defer { reopened.shutdown() }
        XCTAssertNil(reopened.sendReturningError(.searchRecords(query: "晨间")))
        let hit = try XCTUnwrap(reopened.recordSearch.hits.first)
        XCTAssertEqual(hit.record.title, "晨间访谈")
        XCTAssertNil(reopened.sendReturningError(.selectRecord(recordId: hit.record.id)))
        let path = try XCTUnwrap(reopened.playback.asset?.audioPath)
        let restoredURL = URL(fileURLWithPath: path).resolvingSymlinksInPath()
        let targetRoot = URL(fileURLWithPath: reopened.workspacePath).resolvingSymlinksInPath()
        XCTAssertTrue(restoredURL.path.hasPrefix(targetRoot.path + "/"))
        let audio = try AVAudioFile(forReading: restoredURL)
        XCTAssertEqual(audio.length, 16_000)
        let buffer = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: audio.processingFormat, frameCapacity: 128))
        try audio.read(into: buffer, frameCount: 128)
        XCTAssertEqual(buffer.frameLength, 128)
    }

    private func waitForLibraryBackup(_ store: HostSessionStore) async throws {
        let deadline = ContinuousClock.now + .seconds(20)
        while store.settings.libraryBackup?.busy == true && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(25))
            store.pollTimers(elapsedMs: 25, nowEpochSec: UInt64(Date().timeIntervalSince1970))
            store.refreshSnapshot()
        }
        XCTAssertEqual(store.settings.libraryBackup?.busy, false)
    }
}
