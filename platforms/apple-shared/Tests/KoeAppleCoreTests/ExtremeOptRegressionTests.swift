import CKoeHostApi
import Foundation
import Testing
@testable import KoeAppleCore

@Suite("Extreme optimization core regressions", .serialized)
@MainActor
struct ExtremeOptRegressionTests {
    @Test("Sidebar activeTaskCount counts uncompleted non-dismissed tasks even when proposedTaskCount is 0, keeping 4-field ReviewCountsSnapshot intact")
    func sidebarActiveTaskCountAndReviewCountsContract() throws {
        let tasks = [
            TaskSnapshot(id: "t1", text: "跟进接口压测", state: "accepted", completed: false, due: nil, sources: []),
            TaskSnapshot(id: "t2", text: "补充回归用例", state: "accepted", completed: false, due: "2026-12-30", sources: []),
            TaskSnapshot(id: "t3", text: "检查内存归因", state: "accepted", completed: false, due: nil, sources: []),
            TaskSnapshot(id: "t4", text: "已完成任务", state: "accepted", completed: true, due: nil, sources: []),
            TaskSnapshot(id: "t5", text: "已忽略任务", state: "dismissed", completed: false, due: nil, sources: []),
        ]
        let memories = [
            MemorySnapshot(id: "m1", text: "已确认记忆", state: "accepted", sources: []),
            MemorySnapshot(id: "m2", text: "待确认记忆", state: "proposed", sources: []),
            MemorySnapshot(id: "m3", text: "已忽略记忆", state: "dismissed", sources: []),
        ]
        let counts = ReviewCountsSnapshot(
            proposedTaskCount: 0,
            proposedMemoryCount: 1,
            proposedActionCount: 1,
            activeMemoryCount: 2
        )

        let countsData = try JSONEncoder().encode(counts)
        let countsJSON = try #require(JSONSerialization.jsonObject(with: countsData) as? [String: Any])
        #expect(Set(countsJSON.keys) == [
            "proposedTaskCount",
            "proposedMemoryCount",
            "proposedActionCount",
            "activeMemoryCount",
        ])

        var snapshot = HostSnapshot(
            version: 2,
            generation: 12,
            section: "today",
            canGoBack: false,
            selectedRecordId: nil,
            focusSegmentId: nil,
            records: [],
            trashRecords: [],
            undoTrash: nil,
            detail: nil,
            tasks: tasks,
            memories: memories,
            ask: HostSnapshot.empty.ask,
            device: .empty,
            provider: .empty,
            playback: HostSnapshot.empty.playback,
            error: nil,
            notice: nil
        )
        snapshot.reviewCounts = counts

        let sidebar = SidebarSlice(snapshot: snapshot)
        // Regression guard: baseline SidebarView displayed proposedTaskCount (0) instead of activeTaskCount (3).
        #expect(sidebar.proposedTaskCount == 0)
        #expect(sidebar.activeTaskCount == 3)
        #expect(sidebar.memoryCount == 2)
    }

    @Test("HostSessionStore deferInitialOpen queues pendingDeferredCommands, drains on openSessionAsync, and preserves computed snapshot parity")
    func deferredOpenQueuesCommandsAndMaintainsSnapshotParity() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-deferred-open-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = HostSessionStore(workspacePath: dir.path, deferInitialOpen: true)
        defer { store.shutdown() }

        #expect(store.handle == 0)
        #expect(!store.isOpeningSession)
        #expect(store.pendingDeferredCommands.isEmpty)

        var readyCallbacks: [Bool] = []
        await withCheckedContinuation { continuation in
            store.openSessionAsync(nowEpochSec: 1_800_000_000) { ready in
                readyCallbacks.append(ready)
                continuation.resume()
            }
            #expect(store.isOpeningSession)
            store.sendAsync(
                .createNote(title: "延迟打开笔记", text: "验证挂起命令在 openSessionAsync 完成后自动回放", stayOnPage: true),
                nowEpochSec: 1_800_000_001
            )
            store.sendAsync(.navigate(section: "records"), nowEpochSec: 1_800_000_002)
            #expect(store.pendingDeferredCommands.count == 2)
        }

        await store.decodeQueue.waitUntilIdleForTesting()
        #expect(readyCallbacks == [true])
        #expect(store.handle != 0)
        #expect(store.pendingDeferredCommands.isEmpty)
        #expect(store.records.count == 1)
        #expect(store.records.first?.title == "延迟打开笔记")
        #expect(store.navigation.section == "records")
        #expect(store.nativeError == nil)

        // Computed store.snapshot must reconstruct all fields accurately from _core + slices.
        let computed = store.snapshot
        #expect(computed.version == 2)
        #expect(computed.generation == store.currentSnapshotGeneration)
        #expect(computed.section == store.navigation.section)
        #expect(computed.records == store.recordsSlice.records)
        #expect(computed.recordWindow == store.recordsSlice.window)
        #expect(computed.recordSearch == store.recordsSlice.search)
        #expect(computed.tasks == store.tasks)
        #expect(computed.memories == store.memories)
        #expect(computed.trashRecords == store.trashRecords)
        #expect(computed.workspaces?.quickNote == store.quickNoteWorkspace)
        #expect(computed.workspaces?.allDay == store.allDayWorkspace)
        #expect(computed.workspaces?.liveMinutes == store.liveMinutesWorkspace.withCoverage(store.liveMinutesCoverage))
        #expect(computed.ask == store.ask)
        #expect(computed.device == store.device)
        #expect(computed.playback == store.playback)
        #expect(computed.provider == store.settings.provider)
    }

    @Test("ViewRequestGeneration monotonically rejects stale out-of-order generations")
    func monotonicGenerationRejectsStaleRefreshes() throws {
        var gate = ViewRequestGeneration()
        let accept5 = gate.acceptRustGeneration(5)
        let reject4 = gate.acceptRustGeneration(4)
        let reject1 = gate.acceptRustGeneration(1)
        let acceptEqual5 = gate.acceptRustGeneration(5)
        let accept9 = gate.acceptRustGeneration(9)
        let reject8 = gate.acceptRustGeneration(8)
        #expect(accept5)
        #expect(!reject4)
        #expect(!reject1)
        #expect(acceptEqual5)
        #expect(accept9)
        #expect(!reject8)

        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-gen-gate-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let store = HostSessionStore(workspacePath: dir.path)
        defer { store.shutdown() }

        store.send(.createNote(title: "新版本笔记", text: "代数更高", stayOnPage: true), nowEpochSec: 1_800_000_000)
        let currentGen = store.snapshot.generation
        #expect(currentGen > 1)

        var staleSnapshot = HostSnapshot(
            version: 2,
            generation: currentGen - 1,
            section: "ask",
            canGoBack: true,
            selectedRecordId: nil,
            focusSegmentId: nil,
            records: [],
            trashRecords: [],
            undoTrash: nil,
            detail: nil,
            tasks: [],
            memories: [],
            ask: HostSnapshot.empty.ask,
            device: .empty,
            provider: .empty,
            playback: HostSnapshot.empty.playback,
            error: nil,
            notice: nil
        )
        staleSnapshot.reviewCounts = ReviewCountsSnapshot()
        let staleData = try JSONEncoder().encode(staleSnapshot)
        let staleJSON = try #require(String(data: staleData, encoding: .utf8))

        let err = store.applySnapshotJSON(staleJSON)
        #expect(err == nil)
        #expect(store.snapshot.generation == currentGen)
        #expect(store.records.count == 1)
        #expect(store.navigation.section != "ask")
    }

    private func openAndDeallocateBeforeMainCompletion(workspacePath: String) -> Bool {
        let decodeFinished = DispatchSemaphore(value: 0)
        weak var weakStore: HostSessionStore?
        do {
            var store: HostSessionStore? = HostSessionStore(workspacePath: workspacePath, deferInitialOpen: true)
            weakStore = store
            store?.decodeQueue.setTestHooks(decodeHook: { data in
                let decoded = try JSONDecoder().decode(HostSnapshot.self, from: data)
                decodeFinished.signal()
                return decoded
            })
            store?.openSessionAsync(nowEpochSec: 1_800_000_000)

            // Block MainActor synchronously until decodeHook completes; main queue cannot execute yet,
            // then allow enqueueSessionOpen to dispatch its main-queue completion and release self.
            let waited = decodeFinished.wait(timeout: .now() + 5)
            #expect(waited == .success)
            Thread.sleep(forTimeInterval: 0.05)

            // Drop the sole strong reference WITHOUT calling shutdown() before DispatchQueue.main.async runs.
            store = nil
        }
        return weakStore == nil
    }

    @Test("Deallocating HostSessionStore without shutdown() mid-openSessionAsync does not leak Rust handle, lock, or koe.sock")
    func deallocWithoutShutdownAfterOpenSessionAsyncDoesNotLeakHandle() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-dealloc-leak-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let socketPath = dir.appendingPathComponent("koe.sock").path
        let deallocated = openAndDeallocateBeforeMainCompletion(workspacePath: dir.path)
        #expect(deallocated)

        // Drain the main-queue completion block (where weak self is now nil) and allow off-main cleanup.
        await withCheckedContinuation { continuation in
            DispatchQueue.main.async {
                continuation.resume()
            }
        }
        for _ in 0..<25 {
            if !FileManager.default.fileExists(atPath: socketPath) {
                break
            }
            try await Task.sleep(for: .milliseconds(20))
        }

        #expect(
            !FileManager.default.fileExists(atPath: socketPath),
            "koe.sock leaked after HostSessionStore deinit without shutdown()"
        )
        let reopened = HostSessionStore(workspacePath: dir.path)
        defer { reopened.shutdown() }
        #expect(
            reopened.handle != 0,
            "Subsequent HostSessionStore failed to acquire workspace lock due to leaked Rust handle"
        )
    }
}
