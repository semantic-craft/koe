import Foundation
import Testing
@testable import KoeAppleCore

@MainActor
struct LibraryBackupTests {
    private func fixture(generation: UInt64 = 30, busy: Bool = false, token: String? = "preview1") throws -> HostSnapshot {
        var json = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(HostSnapshot.empty)) as? [String: Any])
        json["generation"] = generation
        json["section"] = "settings"
        var backup: [String: Any] = [
            "intervalDays": 7, "keepCount": 3, "includeAudio": true,
            "busy": busy, "status": "正在校验", "lastSuccessEpochSec": 1_800_000_000,
            "entries": [["id": "a.koebackup", "path": "/test/a.koebackup", "createdEpochSec": 1_800_000_000,
                         "byteCount": 5_120_000_000, "recordCount": 12, "audioCount": 9,
                         "includeAudio": true, "scheduled": false] as [String: Any]]
        ]
        if let token {
            backup["preview"] = ["token": token, "createdEpochSec": 1_800_000_000,
                                 "recordCount": 12, "audioCount": 0, "includeAudio": false,
                                 "currentRecordCount": 10] as [String: Any]
        }
        json["libraryBackup"] = backup
        return try JSONDecoder().decode(HostSnapshot.self, from: JSONSerialization.data(withJSONObject: json))
    }

    @Test func restoreStaysBoundToPreviewAcrossProgressAndSettingsUpdates() throws {
        #expect(SettingsSlice(snapshot: .empty).libraryBackup == nil)
        let store = HostSessionStore(workspacePath: URL.temporaryDirectory.path, deferInitialOpen: true)
        defer { store.shutdown() }
        let original = try fixture()
        #expect(store.decodeAndApplySnapshot(original).accepted)
        let backup = try #require(store.settings.libraryBackup)
        #expect(backup.entries.first?.byteCount == 5_120_000_000)
        let playing = store.snapshot.updatingPlayback(generation: 31, positionMs: 2_000, isPlaying: true)
        let capturing = playing.updatingMicrophoneProgress(
            generation: 32, lane: "mic", nextSequence: 2, durationMs: 50, level: 0.1, sampleCount: 800
        )
        #expect(capturing.libraryBackup == backup)
        let preview = try #require(backup.preview)
        #expect(preview.currentRecordCount == 10)
        #expect(!preview.includeAudio)
        let restore = LibraryBackupSnapshot.Confirmation.restore(preview)
        #expect(restore.command(in: backup) == .confirmLibraryRestore(token: "preview1"))
        let changed = try fixture(generation: 33, token: "preview2")
        #expect(restore.command(in: changed.libraryBackup) == nil)
        let busy = try fixture(busy: true)
        #expect(restore.command(in: busy.libraryBackup) == nil)
        let idle = try fixture(token: nil)
        #expect(restore.command(in: idle.libraryBackup) == nil)
        let delete = LibraryBackupSnapshot.Confirmation.delete(try #require(backup.entries.first))
        #expect(delete.command(in: idle.libraryBackup) == .deleteLibraryBackup(id: "a.koebackup"))
        #expect(delete.command(in: backup) == nil)
        #expect(delete.command(in: nil) == nil)
    }

    @Test func preflightRetainsFileUntilAcceptedIdleSnapshotEvenOffscreen() throws {
        let store = HostSessionStore(workspacePath: URL.temporaryDirectory.path, deferInitialOpen: true)
        defer { store.shutdown() }
        let busy = try fixture(generation: 32, busy: true, token: nil)
        let stale = try fixture(generation: 31)
        let ready = try fixture(generation: 33)
        store.setUISlicesActive(false)
        #expect(store.decodeAndApplySnapshot(busy).accepted)
        var releases = 0
        store.releaseAfterLibraryBackup { releases += 1 }
        #expect(!store.decodeAndApplySnapshot(stale).accepted)
        #expect(releases == 0)
        #expect(store.decodeAndApplySnapshot(ready).accepted)
        #expect(releases == 1)
        store.setUISlicesActive(true)
        #expect(store.settings.libraryBackup == ready.libraryBackup)
        store.releaseAfterLibraryBackup { releases += 1 }
        #expect(releases == 2)
    }

    @Test func separateBackupAndRestoreCommandsEncodeOnlyRequestedData() throws {
        let snapshot = try fixture()
        let backup = try #require(snapshot.libraryBackup)
        #expect(backup.configure(keepCount: 5) == .configureLibraryBackup(intervalDays: 7, keepCount: 5, includeAudio: true))
        #expect(backup.configure(intervalDays: 0) == .configureLibraryBackup(intervalDays: 0, keepCount: 3, includeAudio: true))
        let pairs: [(HostCommand, [String: Any])] = [
            (backup.configure(includeAudio: false), ["type": "configure_library_backup",
                                                     "intervalDays": 7, "keepCount": 3, "includeAudio": false]),
            (.createLibraryBackup, ["type": "create_library_backup"]),
            (.previewLibraryRestore(path: "/test/a.koebackup"), ["type": "preview_library_restore", "path": "/test/a.koebackup"]),
            (.cancelLibraryRestore, ["type": "cancel_library_restore"]),
            (.confirmLibraryRestore(token: "opaque"), ["type": "confirm_library_restore", "token": "opaque"]),
            (.deleteLibraryBackup(id: "a.koebackup"), ["type": "delete_library_backup", "id": "a.koebackup"])
        ]
        for (command, expected) in pairs {
            let payload = try JSONSerialization.jsonObject(with: JSONEncoder().encode(command))
            #expect(NSDictionary(dictionary: expected).isEqual(payload))
        }
    }
}

#if os(macOS)
extension LibraryBackupTests {
    @Test func exportingCopiesAndProtectsTheLocalBackupFolder() throws {
        let manager = FileManager.default
        let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? manager.removeItem(at: root) }
        let local = root.appendingPathComponent("stored", isDirectory: true)
        try manager.createDirectory(at: local, withIntermediateDirectories: true)
        let source = local.appendingPathComponent("test.koebackup")
        let destination = root.appendingPathComponent("export.koebackup")
        let backup = Data("synthetic archive".utf8)
        try backup.write(to: source)
        try LibraryBackupFile.export(source, to: destination)
        #expect(try Data(contentsOf: destination) == backup)
        try Data("old".utf8).write(to: destination)
        try LibraryBackupFile.export(source, to: destination)
        #expect(try Data(contentsOf: destination) == backup)
        #expect(throws: Error.self) { try LibraryBackupFile.export(source, to: source) }
        #expect(throws: Error.self) { try LibraryBackupFile.export(source, to: local.appendingPathComponent("other.koebackup")) }
        #expect(throws: Error.self) { try LibraryBackupFile.export(source, to: root.appendingPathComponent("wrong.koepack")) }
        #expect(throws: Error.self) { try LibraryBackupFile.export(local, to: destination) }
        let link = root.appendingPathComponent("link.koebackup")
        try manager.createSymbolicLink(at: link, withDestinationURL: source)
        #expect(throws: Error.self) { try LibraryBackupFile.export(link, to: destination) }
        #expect(try Data(contentsOf: destination) == backup)
        #expect(try Data(contentsOf: source) == backup)
    }
}
#endif
