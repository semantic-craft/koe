import AppKit
import Foundation
@testable import Koe
@testable import KoeAppleCore
import KoeMacUI
import Testing
import UserNotifications

@MainActor
private final class SpyNotificationBackend: KoeUserNotificationDelivering {
    var onOpenRecord: ((String) -> Void)?
    private(set) var payloads: [KoeQuietNotificationPayload] = []
    var onDeliver: ((KoeQuietNotificationPayload) -> Void)?

    func deliver(_ payload: KoeQuietNotificationPayload) {
        payloads.append(payload)
        onDeliver?(payload)
    }
}

extension SerializedMacHostSuites {
@Suite("macOS quiet Bean sync notification coordinator and session holder wiring", .serialized)
struct KoeNotificationCoordinatorTests {
    private func makeDevice(
        recording: Bool = false,
        transferPhase: String = "idle",
        liveRecordId: String? = nil,
        files: [DeviceFileSnapshot] = []
    ) -> DeviceSnapshot {
        DeviceSnapshot(
            phase: recording ? "recording" : "connected",
            state: recording ? "录音中" : "已连接",
            statusDetail: "",
            connected: true,
            busy: transferPhase == "pulling_offline",
            recording: recording,
            stopping: false,
            deviceName: "Soundcore Work",
            batteryPercent: 85,
            charging: false,
            boxBatteryPercent: nil,
            boxCharging: false,
            serialNumber: "SN-BEAN",
            firmwareVersion: "1.0",
            storageLabel: "10%",
            storageUsedRatio: 0.1,
            files: files,
            progress: 0,
            guide: nil,
            transferPhase: transferPhase,
            liveDurationMs: 0,
            liveBytes: 0,
            liveRecordId: liveRecordId,
            autoConnect: true,
            teardownStopFramesHex: []
        )
    }

    private func makeRecord(
        id: String,
        title: String,
        createdAtEpochSec: UInt64,
        source: String = "录音豆",
        status: String,
        isTranscribing: Bool
    ) -> RecordSnapshot {
        RecordSnapshot(
            id: id,
            title: title,
            createdAtEpochSec: createdAtEpochSec,
            durationMs: 45_000,
            source: source,
            status: status,
            segmentCount: status == "已整理" ? 4 : 0,
            preview: title,
            archived: false,
            isTranscribing: isTranscribing
        )
    }

    private func makeSnapshot(
        generation: UInt64,
        records: [RecordSnapshot],
        device: DeviceSnapshot = .empty
    ) -> HostSnapshot {
        HostSnapshot(
            version: 2,
            generation: generation,
            section: "today",
            canGoBack: false,
            selectedRecordId: nil,
            focusSegmentId: nil,
            records: records,
            trashRecords: [],
            undoTrash: nil,
            detail: nil,
            tasks: [],
            memories: [],
            ask: HostSnapshot.empty.ask,
            device: device,
            provider: .empty,
            playback: HostSnapshot.empty.playback,
            error: nil,
            notice: nil
        )
    }

    @Test("Baseline snapshot with already-organized Bean records emits zero notifications")
    @MainActor
    func baselineAlreadyOrganizedBeanRecordsEmitZeroNotifications() {
        let backend = SpyNotificationBackend()
        let coordinator = KoeNotificationCoordinator(backend: backend)

        let existingA = makeRecord(
            id: "bean-existing-1",
            title: "昨日散步闪记",
            createdAtEpochSec: 1_800_000_100,
            status: "已整理",
            isTranscribing: false
        )
        let existingB = makeRecord(
            id: "bean-existing-2",
            title: "通勤备忘",
            createdAtEpochSec: 1_800_000_200,
            status: "已整理",
            isTranscribing: false
        )
        let settledLegacy = makeRecord(
            id: "bean-settled-failed",
            title: "旧失败条目",
            createdAtEpochSec: 1_800_000_050,
            status: "处理失败",
            isTranscribing: false
        )
        let files = [
            DeviceFileSnapshot(id: 1, title: "clip1", durationMs: 30_000, synced: true, recordId: existingA.id),
            DeviceFileSnapshot(id: 2, title: "clip2", durationMs: 30_000, synced: true, recordId: existingB.id)
        ]

        let baseline = makeSnapshot(
            generation: 1,
            records: [existingB, existingA, settledLegacy],
            device: makeDevice(transferPhase: "idle", files: files)
        )
        coordinator.process(snapshot: baseline)
        #expect(backend.payloads.isEmpty)

        let followUp = makeSnapshot(
            generation: 2,
            records: [existingB, existingA, settledLegacy],
            device: makeDevice(transferPhase: "idle", files: files)
        )
        coordinator.process(snapshot: followUp)
        #expect(backend.payloads.isEmpty)
    }

    @Test("An offline reconnect holds a ready notification until sync finishes")
    @MainActor
    func offlineReconnectHoldsNotification() throws {
        let backend = SpyNotificationBackend()
        let coordinator = KoeNotificationCoordinator(backend: backend)
        coordinator.process(snapshot: makeSnapshot(generation: 1, records: []))
        let ready = makeRecord(
            id: "bean-ready", title: "会议", createdAtEpochSec: 1_800_010_100, status: "已整理", isTranscribing: false
        )
        coordinator.process(snapshot: makeSnapshot(
            generation: 2, records: [ready], device: makeDevice(transferPhase: "reconnecting")
        ))
        #expect(backend.payloads.isEmpty)
        let queued = DeviceFileSnapshot(id: 2, title: "next", durationMs: 4_000, queued: true)
        coordinator.process(snapshot: makeSnapshot(
            generation: 3, records: [ready], device: makeDevice(files: [queued])
        ))
        #expect(backend.payloads.isEmpty)
        coordinator.process(snapshot: makeSnapshot(generation: 4, records: [ready]))
        #expect(backend.payloads.count == 1)
    }

    @Test("Background multi-file Bean sync wave consolidates into one quiet notification without stealing focus or re-notifying")
    @MainActor
    func multiFileBeanSyncWaveConsolidatesToOneQuietNotification() throws {
        let backend = SpyNotificationBackend()
        let coordinator = KoeNotificationCoordinator(backend: backend)

        let probeWindow = NSWindow(
            contentRect: NSRect(x: -16_000, y: -16_000, width: 480, height: 320),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        probeWindow.isReleasedWhenClosed = false
        probeWindow.alphaValue = 0
        probeWindow.orderOut(nil)
        defer { probeWindow.orderOut(nil) }

        let wasAppActiveBeforeDelivery = NSApp?.isActive ?? false
        var windowBecameVisibleDuringDelivery = false
        var appActivatedDuringDelivery = false
        backend.onDeliver = { _ in
            windowBecameVisibleDuringDelivery = probeWindow.isVisible || probeWindow.isKeyWindow
            if !wasAppActiveBeforeDelivery, NSApp?.isActive == true {
                appActivatedDuringDelivery = true
            }
        }

        coordinator.process(snapshot: makeSnapshot(generation: 1, records: []))
        #expect(backend.payloads.isEmpty)

        let rec1Transcribing = makeRecord(
            id: "bean-wave-1",
            title: "第一条想法",
            createdAtEpochSec: 1_800_010_100,
            status: "in_flight",
            isTranscribing: true
        )
        let pullingFirst = makeSnapshot(
            generation: 2,
            records: [rec1Transcribing],
            device: makeDevice(
                transferPhase: "pulling_offline",
                files: [
                    DeviceFileSnapshot(id: 10, title: "f10", durationMs: 20_000, synced: true, recordId: rec1Transcribing.id),
                    DeviceFileSnapshot(id: 11, title: "f11", durationMs: 25_000, synced: false, downloading: true)
                ]
            )
        )
        coordinator.process(snapshot: pullingFirst)
        #expect(backend.payloads.isEmpty)

        let rec1Ready = makeRecord(
            id: "bean-wave-1",
            title: "第一条想法",
            createdAtEpochSec: 1_800_010_100,
            status: "已整理",
            isTranscribing: false
        )
        let pullingWhileFirstAlreadyReady = makeSnapshot(
            generation: 3,
            records: [rec1Ready],
            device: makeDevice(
                transferPhase: "pulling_offline",
                files: [
                    DeviceFileSnapshot(id: 10, title: "f10", durationMs: 20_000, synced: true, recordId: rec1Ready.id),
                    DeviceFileSnapshot(id: 11, title: "f11", durationMs: 25_000, synced: false, downloading: true)
                ]
            )
        )
        coordinator.process(snapshot: pullingWhileFirstAlreadyReady)
        #expect(backend.payloads.isEmpty)

        let rec2Transcribing = makeRecord(
            id: "bean-wave-2",
            title: "第二条复盘",
            createdAtEpochSec: 1_800_010_200,
            status: "in_flight",
            isTranscribing: true
        )
        let transferIdleSecondStillTranscribing = makeSnapshot(
            generation: 4,
            records: [rec2Transcribing, rec1Ready],
            device: makeDevice(
                transferPhase: "idle",
                files: [
                    DeviceFileSnapshot(id: 10, title: "f10", durationMs: 20_000, synced: true, recordId: rec1Ready.id),
                    DeviceFileSnapshot(id: 11, title: "f11", durationMs: 25_000, synced: true, recordId: rec2Transcribing.id)
                ]
            )
        )
        coordinator.process(snapshot: transferIdleSecondStillTranscribing)
        #expect(backend.payloads.isEmpty)

        let rec2Summarizing = RecordSnapshot(
            id: "bean-wave-2",
            title: "第二条复盘",
            createdAtEpochSec: 1_800_010_200,
            durationMs: 45_000,
            source: "录音豆",
            status: "summarizing",
            segmentCount: 3,
            preview: "第二条复盘",
            archived: false,
            isTranscribing: false
        )
        let secondSummarizingNotSelected = makeSnapshot(
            generation: 5,
            records: [rec2Summarizing, rec1Ready],
            device: makeDevice(
                transferPhase: "idle",
                files: [
                    DeviceFileSnapshot(id: 10, title: "f10", durationMs: 20_000, synced: true, recordId: rec1Ready.id),
                    DeviceFileSnapshot(id: 11, title: "f11", durationMs: 25_000, synced: true, recordId: rec2Summarizing.id)
                ]
            )
        )
        coordinator.process(snapshot: secondSummarizingNotSelected)
        #expect(backend.payloads.isEmpty)

        let rec2Ready = makeRecord(
            id: "bean-wave-2",
            title: "第二条复盘",
            createdAtEpochSec: 1_800_010_200,
            status: "已整理",
            isTranscribing: false
        )
        let waveComplete = makeSnapshot(
            generation: 6,
            records: [rec2Ready, rec1Ready],
            device: makeDevice(
                transferPhase: "idle",
                files: [
                    DeviceFileSnapshot(id: 10, title: "f10", durationMs: 20_000, synced: true, recordId: rec1Ready.id),
                    DeviceFileSnapshot(id: 11, title: "f11", durationMs: 25_000, synced: true, recordId: rec2Ready.id)
                ]
            )
        )
        coordinator.process(snapshot: waveComplete)

        #expect(backend.payloads.count == 1)
        let payload = try #require(backend.payloads.first)
        #expect(payload.title == "录音豆同步完成")
        #expect(payload.body == "已完成 2 条录音同步与纪要整理")
        #expect(payload.syncedCount == 2)
        #expect(payload.recordId == "bean-wave-2")
        #expect(payload.isSilent)
        #expect(payload.threadIdentifier == KoeNotificationCoordinator.beanSyncThreadIdentifier)
        #expect(KoeNotificationCoordinator.foregroundPresentationOptions == [.banner, .list])
        #expect(!windowBecameVisibleDuringDelivery)
        #expect(!appActivatedDuringDelivery)

        coordinator.process(
            snapshot: makeSnapshot(
                generation: 7,
                records: [rec2Ready, rec1Ready],
                device: makeDevice(transferPhase: "idle")
            )
        )
        #expect(backend.payloads.count == 1)
    }

    @Test("Single Bean record sync completion includes record title and click dispatches selectRecord")
    @MainActor
    func singleBeanSyncCompletionAndClickSelectsRecord() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("koe-notify-click-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        store.send(.createNote(title: "产品灵感速记", text: "上车后单按侧键记录这条重点。"))
        let targetId = try #require(store.snapshot.records.first?.id)
        store.send(.createNote(title: "另一条笔记", text: "切换当前选中项以验证通知点击跳回目标记录。"))
        #expect(store.snapshot.selectedRecordId != targetId)

        let backend = SpyNotificationBackend()
        let coordinator = KoeNotificationCoordinator(backend: backend)
        coordinator.onOpenRecord = { recordId in
            store.send(.selectRecord(recordId: recordId))
        }

        coordinator.process(snapshot: makeSnapshot(generation: 1, records: []))

        let singleReady = makeRecord(
            id: targetId,
            title: "产品灵感速记",
            createdAtEpochSec: 1_800_020_000,
            status: "已整理",
            isTranscribing: false
        )
        coordinator.process(
            snapshot: makeSnapshot(
                generation: 2,
                records: [singleReady],
                device: makeDevice(
                    transferPhase: "idle",
                    files: [DeviceFileSnapshot(id: 21, title: "f21", durationMs: 15_000, synced: true, recordId: targetId)]
                )
            )
        )

        #expect(backend.payloads.count == 1)
        let payload = try #require(backend.payloads.first)
        #expect(payload.title == "录音豆同步完成")
        #expect(payload.body == "已完成 1 条录音同步与纪要整理：产品灵感速记")
        #expect(payload.syncedCount == 1)
        #expect(payload.recordId == targetId)
        #expect(payload.isSilent)

        coordinator.handleNotificationClick(recordId: payload.recordId)
        #expect(store.snapshot.selectedRecordId == targetId)
    }

    @Test("KoeAppDelegate and KoeSessionHolder preserve onSnapshotChanged chaining with closed background windows and unbundled guard")
    @MainActor
    func appDelegateAndSessionHolderChainingWithClosedWindowsAndSelfCheckSafety() async throws {
        #expect(!KoeNotificationCoordinator.canUseSystemNotificationCenter(
            bundleIdentifier: nil,
            bundlePathExtension: "",
            environment: [:]
        ))
        #expect(!KoeNotificationCoordinator.canUseSystemNotificationCenter(
            bundleIdentifier: "com.semanticcraft.koe",
            bundlePathExtension: "xctest",
            environment: [:]
        ))
        #expect(!KoeNotificationCoordinator.canUseSystemNotificationCenter(
            bundleIdentifier: "com.semanticcraft.koe",
            bundlePathExtension: "app",
            environment: ["XCTestConfigurationFilePath": "/tmp/test.xctestconfiguration"]
        ))
        #expect(KoeNotificationCoordinator.canUseSystemNotificationCenter(
            bundleIdentifier: "com.semanticcraft.koe",
            bundlePathExtension: "app",
            environment: [:]
        ))
        #expect(KoeNotificationCoordinator.makeDefaultBackend() is NoopUserNotificationBackend)
        #expect(KoeSelfCheckRunner.runVerifySelf() == 0)
        #expect(KoeSelfCheckRunner.runSmokeTest() == 0)

        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("koe-notify-delegate-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        let delegate = KoeAppDelegate(playback: NativePlayback(), defaultInputsProvider: { [] })
        let backend = SpyNotificationBackend()
        delegate.sessionHolder.notificationCoordinator.setBackend(backend)

        let statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        delegate.statusItem = statusItem
        defer {
            KoeWindowPresenter.hideWorkspaceWindows()
            NSStatusBar.system.removeStatusItem(statusItem)
            delegate.store = nil
            store.shutdown()
        }

        store.send(.createNote(title: "预置普通笔记", text: "用于验证点击通知后切换选中记录。"))
        let targetNote = "后台录音豆同步条目"
        store.send(.createNote(title: targetNote, text: "关闭窗口时在后台完成同步与纪要。"))
        let targetRecordId = try #require(store.snapshot.records.first(where: { $0.title == targetNote })?.id)
        let otherRecordId = try #require(store.snapshot.records.first(where: { $0.id != targetRecordId })?.id)
        store.send(.selectRecord(recordId: otherRecordId))

        delegate.store = store
        await Task.yield()
        delegate.sessionHolder.installSnapshotHookIfNeeded(on: store)
        delegate.sessionHolder.store = store
        await Task.yield()
        delegate.sessionHolder.installSnapshotHookIfNeeded(on: store)

        store.setUISlicesActive(false)
        #expect(!store.isUISlicesActive)
        let frozenSliceRecordIds = store.recordsSlice.records.map(\.id)

        let encoder = JSONEncoder()
        let syncingSnapshot = makeSnapshot(
            generation: store.snapshot.generation + 10,
            records: [
                makeRecord(
                    id: targetRecordId,
                    title: targetNote,
                    createdAtEpochSec: 1_800_050_000,
                    status: "in_flight",
                    isTranscribing: true
                )
            ],
            device: makeDevice(transferPhase: "pulling_offline")
        )
        let syncingJSON = try #require(String(data: encoder.encode(syncingSnapshot), encoding: .utf8))
        #expect(store.loadDebugSnapshotFixtureJSON(syncingJSON, resumeLiveOnCommand: true))
        #expect(delegate.renderedStatusIconState == .syncing)
        #expect(store.recordsSlice.records.map(\.id) == frozenSliceRecordIds)
        #expect(backend.payloads.isEmpty)

        let completedSnapshot = makeSnapshot(
            generation: store.snapshot.generation + 11,
            records: [
                makeRecord(
                    id: targetRecordId,
                    title: targetNote,
                    createdAtEpochSec: 1_800_050_000,
                    status: "已整理",
                    isTranscribing: false
                )
            ],
            device: makeDevice(
                transferPhase: "idle",
                files: [DeviceFileSnapshot(id: 99, title: "f99", durationMs: 18_000, synced: true, recordId: targetRecordId)]
            )
        )
        let completedJSON = try #require(String(data: encoder.encode(completedSnapshot), encoding: .utf8))
        #expect(store.loadDebugSnapshotFixtureJSON(completedJSON, resumeLiveOnCommand: true))
        #expect(!store.isUISlicesActive)
        #expect(store.recordsSlice.records.map(\.id) == frozenSliceRecordIds)
        #expect(delegate.renderedStatusIconState == .idle)
        #expect(backend.payloads.count == 1)

        let delivered = try #require(backend.payloads.first)
        #expect(delivered.recordId == targetRecordId)
        #expect(delivered.syncedCount == 1)
        #expect(delivered.isSilent)

        backend.onOpenRecord?(delivered.recordId)
        #expect(store.snapshot.selectedRecordId == targetRecordId)

        delegate.store = store
        await Task.yield()
        delegate.sessionHolder.installSnapshotHookIfNeeded(on: store)
        delegate.sessionHolder.store = store
        await Task.yield()
        delegate.sessionHolder.installSnapshotHookIfNeeded(on: store)
        let secondRecordId = "bean-after-same-store"
        let secondReadySnapshot = makeSnapshot(
            generation: store.snapshot.generation + 12,
            records: [
                makeRecord(
                    id: secondRecordId,
                    title: "同实例重赋不重复推送",
                    createdAtEpochSec: 1_800_050_100,
                    status: "已整理",
                    isTranscribing: false
                )
            ],
            device: makeDevice(
                transferPhase: "idle",
                files: [DeviceFileSnapshot(id: 100, title: "f100", durationMs: 12_000, synced: true, recordId: secondRecordId)]
            )
        )
        let secondJSON = try #require(String(data: encoder.encode(secondReadySnapshot), encoding: .utf8))
        #expect(store.loadDebugSnapshotFixtureJSON(secondJSON, resumeLiveOnCommand: true))
        #expect(backend.payloads.count == 2)
    }

    @Test("Bean record settling to 无语音 emits no notification, stays handled, and does not block sibling ready records")
    @MainActor
    func beanNoSpeechSettlesSilentlyWithoutBlockingSiblingReadyRecord() throws {
        let backend = SpyNotificationBackend()
        let coordinator = KoeNotificationCoordinator(backend: backend)

        let baselineSilent = makeRecord(
            id: "bean-baseline-silent",
            title: "历史静音段",
            createdAtEpochSec: 1_800_000_010,
            status: "无语音",
            isTranscribing: false
        )
        coordinator.process(
            snapshot: makeSnapshot(
                generation: 1,
                records: [baselineSilent],
                device: makeDevice(transferPhase: "pulling_offline")
            )
        )
        #expect(backend.payloads.isEmpty)

        let baselineRetranscribed = makeRecord(
            id: "bean-baseline-silent",
            title: "历史静音段",
            createdAtEpochSec: 1_800_000_010,
            status: "已整理",
            isTranscribing: false
        )
        coordinator.process(
            snapshot: makeSnapshot(
                generation: 2,
                records: [baselineRetranscribed],
                device: makeDevice(transferPhase: "idle")
            )
        )
        #expect(backend.payloads.isEmpty)

        let readyTranscribing = makeRecord(
            id: "bean-wave-ready",
            title: "有语音读书笔记",
            createdAtEpochSec: 1_800_030_100,
            status: "转写中",
            isTranscribing: true
        )
        let silentTranscribing = makeRecord(
            id: "bean-wave-silent",
            title: "翻页静音段",
            createdAtEpochSec: 1_800_030_200,
            status: "转写中",
            isTranscribing: true
        )
        let files = [
            DeviceFileSnapshot(id: 31, title: "f31", durationMs: 60_000, synced: true, recordId: readyTranscribing.id),
            DeviceFileSnapshot(id: 32, title: "f32", durationMs: 60_000, synced: true, recordId: silentTranscribing.id)
        ]
        coordinator.process(
            snapshot: makeSnapshot(
                generation: 3,
                records: [silentTranscribing, readyTranscribing],
                device: makeDevice(transferPhase: "idle", files: files)
            )
        )
        #expect(backend.payloads.isEmpty)

        let readyDone = makeRecord(
            id: "bean-wave-ready",
            title: "有语音读书笔记",
            createdAtEpochSec: 1_800_030_100,
            status: "已整理",
            isTranscribing: false
        )
        let silentDone = makeRecord(
            id: "bean-wave-silent",
            title: "翻页静音段",
            createdAtEpochSec: 1_800_030_200,
            status: "无语音",
            isTranscribing: false
        )
        coordinator.process(
            snapshot: makeSnapshot(
                generation: 4,
                records: [silentDone, readyDone],
                device: makeDevice(transferPhase: "idle", files: files)
            )
        )
        #expect(backend.payloads.count == 1)
        let payload = try #require(backend.payloads.first)
        #expect(payload.recordId == "bean-wave-ready")
        #expect(payload.syncedCount == 1)
        #expect(payload.body == "已完成 1 条录音同步与纪要整理：有语音读书笔记")

        let silentManuallyRetranscribed = makeRecord(
            id: "bean-wave-silent",
            title: "翻页静音段",
            createdAtEpochSec: 1_800_030_200,
            status: "已整理",
            isTranscribing: false
        )
        coordinator.process(
            snapshot: makeSnapshot(
                generation: 5,
                records: [silentManuallyRetranscribed, readyDone],
                device: makeDevice(transferPhase: "idle", files: files)
            )
        )
        #expect(backend.payloads.count == 1)
    }
}
}
