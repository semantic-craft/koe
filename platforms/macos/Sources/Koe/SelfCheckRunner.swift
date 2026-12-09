import AppKit
import Foundation
import KoeMacUI
import os
import UniformTypeIdentifiers

private final class SmokeBluetoothDefaultsStore: BluetoothDefaultsStore {
    private let storage = OSAllocatedUnfairLock<[String: String]>(initialState: [:])

    func string(forKey defaultName: String) -> String? {
        storage.withLock { $0[defaultName] }
    }

    func set(_ value: String, forKey defaultName: String) {
        storage.withLock { $0[defaultName] = value }
    }

    func removeObject(forKey defaultName: String) {
        storage.withLock { _ = $0.removeValue(forKey: defaultName) }
    }
}

private final class SmokeCoreAudioPropertyListener: CoreAudioPropertyListening {
    private let active = OSAllocatedUnfairLock(initialState: false)

    func startListening(queue: DispatchQueue, onPropertyChanged: @escaping @Sendable () -> Void) {
        active.withLock { $0 = true }
    }

    func stopListening(queue: DispatchQueue) {
        active.withLock { $0 = false }
    }

    var isActive: Bool { active.withLock { $0 } }
}

@MainActor
private final class SmokeFilePanelPresenter: FilePanelPresenting {
    let exportURL: URL

    init(exportURL: URL) {
        self.exportURL = exportURL
    }

    func chooseImportURL(allowedContentTypes: [UTType]) -> URL? { nil }

    func chooseExportFileURL(title: String, suggestedFilename: String, allowedContentTypes: [UTType]) -> URL? {
        exportURL
    }

    func chooseExportDirectoryURL(title: String, message: String) -> URL? { nil }
}

public enum KoeSelfCheckRunner {
    @MainActor
    public static func runVerifySelf() -> Int32 {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("koe-verify-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        guard store.handle != 0, store.snapshot.records.isEmpty else { return fail("initial workspace") }
        guard !store.snapshot.appUpdate.currentVersion.isEmpty,
              !store.snapshot.appUpdate.currentBuild.isEmpty,
              store.snapshot.appUpdate.phase == "idle" else { return fail("initial app version metadata") }
        guard store.snapshot.device.autoConnect == true else { return fail("initial device state") }
        store.send(.deviceRelease)
        guard store.snapshot.device.autoConnect == false else { return fail("device release") }
        store.send(.setBleAutoConnect(enabled: true))
        guard store.snapshot.device.autoConnect == true else { return fail("restore device autoConnect") }
        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "built-in-mic", name: "MacBook Pro 麦克风", transport: "built_in", isDefault: true),
            HostAudioInputDescriptor(id: "bt-airpods", name: "AirPods Pro", transport: "bluetooth", isDefault: false)
        ]))
        guard store.snapshot.capture.selectedSource == "input:bt-airpods",
              store.snapshot.capture.selectedBadge == "Mac 蓝牙",
              store.snapshot.capture.inputs.first?.id == "bt-airpods" else { return fail("sync audio inputs bluetooth priority") }
        store.send(.selectCaptureSource(source: "input:built-in-mic"))
        guard store.snapshot.capture.selectedSource == "input:built-in-mic",
              store.snapshot.capture.selectionMode == "manual" else { return fail("select capture source") }
        store.send(.navigate(section: "capture"))
        guard store.snapshot.section == "capture", store.snapshot.canGoBack == true else { return fail("navigate capture") }
        store.send(.back)
        guard store.snapshot.section == "today" else { return fail("navigate back from capture") }
        guard store.snapshot.workspaces != nil else { return fail("mode workspaces projection") }
        for modeSection in ["notes", "all_day", "live_minutes", "today"] {
            store.send(.navigate(section: modeSection))
            guard store.snapshot.section == modeSection,
                  store.snapshot.activeCapture == nil else {
                return fail("pure navigation \(modeSection)")
            }
        }
        store.send(.createNote(
            title: "Architecture review",
            text: "Keep recording ownership in Rust. The native host renders snapshots.\nVerify speaker merge and reversible inline edits."
        ))
        guard let first = store.snapshot.detail, first.segments.count == 2 else { return fail("create note") }
        let segment = first.segments[0]
        let secondSegment = first.segments[1]
        store.send(.createTask(recordId: first.id, segmentId: segment.id))
        guard let task = store.snapshot.tasks.first else { return fail("create task") }
        store.send(.reviewItem(itemId: task.id, decision: .accept))
        store.send(.createNote(title: "Independent discussion", text: "The blue notebook is on the shelf. 讨论季度预算安排。"))
        guard let second = store.snapshot.detail, store.snapshot.records.count == 2 else { return fail("record isolation") }
        store.send(.selectRecord(recordId: first.id))
        guard store.snapshot.detail?.segments == first.segments else { return fail("select record") }
        store.send(.setSegmentSpeaker(recordId: first.id, segmentId: segment.id, speaker: "发言人 1："))
        store.send(.setSegmentSpeaker(recordId: first.id, segmentId: secondSegment.id, speaker: "林工"))
        guard store.snapshot.detail?.speakers.first?.name == "发言人 1",
              store.snapshot.detail?.speakers.count == 2 else { return fail("set segment speaker") }
        store.send(.editSegmentText(
            recordId: first.id,
            segmentId: segment.id,
            text: "Keep recording ownership strictly in Rust. The native host renders snapshots."
        ))
        guard let editedSeg = store.snapshot.detail?.segments.first(where: { $0.id == segment.id }),
              editedSeg.isEdited == true,
              editedSeg.originalText == segment.text else { return fail("edit segment text") }
        store.send(.renameSpeaker(recordId: first.id, fromSpeaker: "发言人 1", toSpeaker: "林工"))
        guard store.snapshot.detail?.speakers == [
            SpeakerSummarySnapshot(name: "林工", segmentCount: 2, firstSegmentId: segment.id)
        ] else { return fail("rename speaker merge") }
        store.send(.editSegmentText(recordId: first.id, segmentId: segment.id, text: segment.text))
        guard let revertedSeg = store.snapshot.detail?.segments.first(where: { $0.id == segment.id }),
              revertedSeg.isEdited == false,
              revertedSeg.originalText == nil else { return fail("revert segment text") }
        store.send(.ask(question: "recording ownership", scope: "record", recordId: first.id))
        guard let answer = store.snapshot.ask.messages.last,
              answer.role == "assistant", !answer.sources.isEmpty,
              answer.sources.allSatisfy({ $0.recordId == first.id }) else { return fail("scoped source retrieval") }
        let source = answer.sources[0]
        store.send(.openSource(recordId: source.recordId, segmentId: source.segmentId))
        guard store.snapshot.selectedRecordId == first.id, store.snapshot.focusSegmentId == segment.id else {
            return fail("source navigation")
        }
        store.searchRecords("预算")
        guard store.recordSearch.query == "预算",
              let searchHit = store.recordSearch.hits.first(where: { $0.record.id == second.id }),
              searchHit.matchedSegmentId != nil,
              !searchHit.snippet.isEmpty else {
            return fail("search records fts5")
        }
        store.searchRecords("")
        guard store.recordSearch.query.isEmpty,
              store.recordSearch.hits.isEmpty else {
            return fail("clear search records")
        }
        store.setRecordWindow(30)
        guard store.recordWindow.windowDays == 30 else { return fail("set record window 30") }
        store.setRecordWindow(nil)
        guard store.recordWindow.windowDays == nil else { return fail("set record window all") }
        store.send(.setRecordArchived(recordId: second.id, archived: true), nowEpochSec: 1_800_000_000)
        guard store.snapshot.records.first(where: { $0.id == second.id })?.archived == true else {
            return fail("archive lock")
        }
        store.send(.trashRecord(recordId: second.id), nowEpochSec: 1_800_000_005)
        guard store.snapshot.error != nil,
              store.snapshot.trashRecords.isEmpty,
              store.snapshot.records.contains(where: { $0.id == second.id }) else {
            return fail("archive blocks trash")
        }
        store.clearError()
        store.send(.setRecordArchived(recordId: second.id, archived: false), nowEpochSec: 1_800_000_010)
        store.send(.trashRecord(recordId: second.id), nowEpochSec: 1_800_000_015)
        guard !store.snapshot.records.contains(where: { $0.id == second.id }),
              store.snapshot.trashRecords.contains(where: { $0.id == second.id }),
              store.snapshot.undoTrash?.recordId == second.id else {
            return fail("trash record")
        }
        store.send(.restoreRecord(recordId: second.id), nowEpochSec: 1_800_000_020)
        guard store.snapshot.records.contains(where: { $0.id == second.id }),
              store.snapshot.trashRecords.isEmpty,
              store.snapshot.undoTrash == nil else {
            return fail("restore record")
        }
        store.send(.trashRecord(recordId: second.id), nowEpochSec: 1_800_000_025)
        store.send(.purgeRecord(recordId: second.id), nowEpochSec: 1_800_000_030)
        guard !store.snapshot.records.contains(where: { $0.id == second.id }),
              store.snapshot.trashRecords.isEmpty,
              store.snapshot.undoTrash == nil else {
            return fail("purge record")
        }
        guard store.snapshot.error == nil, store.nativeError == nil else { return fail("unexpected error") }
        print("koe-verify-self: PASS (version=2, records=1, scoped_sources=\(answer.sources.count))")
        return 0
    }

    @MainActor
    public static func runSmokeTest() -> Int32 {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("koe-smoke-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        store.send(.createNote(title: "Persistence check", text: "Use a durable recording identifier for every saved item."))
        guard let detail = store.snapshot.detail, let segment = detail.segments.first else {
            store.shutdown()
            return fail("create persistence fixture")
        }
        store.send(.saveMemory(recordId: detail.id, segmentId: segment.id))
        guard let memory = store.snapshot.memories.first else { store.shutdown(); return fail("save memory") }
        store.send(.reviewItem(itemId: memory.id, decision: .accept))
        store.send(.setRecordProject(recordId: detail.id, project: "自检项目"))
        guard store.snapshot.workspaces?.quickNote.inboxCount == 0 else {
            store.shutdown()
            return fail("set record project inbox count")
        }
        store.send(.setBleAutoConnect(enabled: false))
        store.shutdown()
        let restored = HostSessionStore(workspacePath: directory.path)
        defer { restored.shutdown() }
        restored.send(.selectRecord(recordId: detail.id))
        guard restored.snapshot.records.count == 1,
              restored.snapshot.records.first?.project == "自检项目",
              restored.snapshot.detail?.segments == detail.segments,
              restored.snapshot.memories.contains(where: { $0.id == memory.id && $0.state == "accepted" }),
              restored.snapshot.device.autoConnect == false,
              restored.snapshot.error == nil, restored.nativeError == nil else { return fail("restore saved state") }
        restored.shutdown()

        if let wiringFailure = runHostDelegateSmokeWiring(workspaceDirectory: directory, recordId: detail.id) {
            return fail(wiringFailure)
        }
        print("koe-smoke-test: PASS (version=2, persisted_record=1, accepted_memory=1, host_wiring=ok)")
        return 0
    }

    @MainActor
    private static func runHostDelegateSmokeWiring(workspaceDirectory: URL, recordId: String) -> String? {
        let diagnostics = HostDiagnosticLog()
        let bleDefaults = SmokeBluetoothDefaultsStore()
        let audioListener = SmokeCoreAudioPropertyListener()
        let exportFileURL = workspaceDirectory.appendingPathComponent("smoke-export.md")
        let panelPresenter = SmokeFilePanelPresenter(exportURL: exportFileURL)
        let smokeInputs = [
            MicrophoneInput(id: "smoke-mic", name: "Smoke Mic", transport: "built_in", isDefault: true)
        ]

        let delegate = KoeAppDelegate(
            playback: NativePlayback(),
            bluetoothBridge: BluetoothBridge(defaultsStore: bleDefaults),
            files: NativeFileActions(panelPresenter: panelPresenter),
            audioInputMonitor: CoreAudioInputMonitor(listener: audioListener),
            defaultInputsProvider: { smokeInputs },
            makeDefaultStore: {
                HostSessionStore(
                    workspacePath: workspaceDirectory.path,
                    credentials: NativeCredentials(workspaceOverride: true),
                    diagnostics: diagnostics
                )
            }
        )

        let store = delegate.ensureSessionStore()
        guard store.handle != 0 else { return "host delegate ensureSessionStore" }

        let metadata: [String: Any]
        if let bundleInfo = Bundle.main.infoDictionary,
           let version = bundleInfo["CFBundleShortVersionString"] as? String,
           !version.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            metadata = bundleInfo
        } else {
            metadata = [
                "CFBundleShortVersionString": AppUpdateSnapshot.defaultVersion,
                "CFBundleVersion": AppUpdateSnapshot.defaultBuild
            ]
        }
        delegate.syncAppMetadataIfNeeded(infoDictionary: metadata)
        delegate.syncAudioInputsIfNeeded(force: true, inputsProvider: { smokeInputs })
        guard store.snapshot.capture.inputs.contains(where: { $0.id == "smoke-mic" }) else {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            return "host delegate syncAudioInputsIfNeeded"
        }

        let menu = delegate.buildStatusMenu()
        guard menu.items.count >= HostSection.menuSections.count else {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            return "host delegate buildStatusMenu"
        }

        delegate.bluetoothBridge.activateHost(allowsCoreBluetooth: false)
        guard delegate.bluetoothBridge.isHostActivated else {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            return "host delegate bluetooth activateHost"
        }

        delegate.files.exportRecord(recordId)
        guard FileManager.default.fileExists(atPath: exportFileURL.path) else {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            return "host delegate file export"
        }

        delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
        guard store.handle == 0,
              !delegate.bluetoothBridge.isHostActivated,
              !audioListener.isActive,
              store.snapshot.error == nil,
              store.nativeError == nil,
              diagnostics.recentEntries().filter({ $0.level == "error" }).isEmpty else {
            return "host delegate clean teardown"
        }
        return nil
    }

    private static func fail(_ stage: String) -> Int32 {
        fputs("Koe self-check failed: \(stage)\n", stderr)
        return 1
    }
}
