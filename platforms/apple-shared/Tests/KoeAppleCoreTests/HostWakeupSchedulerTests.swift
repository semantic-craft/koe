import Dispatch
import Foundation
@testable import KoeAppleCore
import Testing

@Suite("HostWakeupScheduler event-driven timer and callback coalescing", .serialized)
@MainActor
struct HostWakeupSchedulerTests {
    private func makeStore() throws -> (HostSessionStore, URL) {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-wakeup-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let store = HostSessionStore(workspacePath: dir.path)
        return (store, dir)
    }

    @Test("Idle Rust session disarms scheduler completely with zero armed timers")
    func idleSessionDisarmsTimer() throws {
        let (store, dir) = try makeStore()
        let scheduler = HostWakeupScheduler()
        defer {
            scheduler.detach(handle: store.handle)
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        #expect(store.nextTimerDelayMs() == -1)
        scheduler.attach(handle: store.handle) {}
        scheduler.reschedule(handle: store.handle, streamingActive: false)
        #expect(!scheduler.isTimerArmed)
        #expect(scheduler.armedDelayMs == nil)
    }

    @Test("Trashing a record arms a one-shot timer <= 8s, fires to clear undoTrash, and disarms after emptying")
    func trashRecordArmsTimerFiresClearsUndoAndDisarms() async throws {
        let (store, dir) = try makeStore()
        let scheduler = HostWakeupScheduler()
        defer {
            scheduler.detach(handle: store.handle)
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        var wakeCount = 0
        scheduler.attach(handle: store.handle) {
            wakeCount += 1
            store.pollTimers(elapsedMs: 300)
            scheduler.reschedule(handle: store.handle, streamingActive: false)
        }

        store.send(.createNote(title: "即将到期", text: "正文"))
        let recordId = try #require(store.snapshot.records.first?.id)
        store.send(.trashRecord(recordId: recordId))
        #expect(store.navigation.undoTrash?.recordId == recordId)

        scheduler.reschedule(handle: store.handle, streamingActive: false)
        #expect(scheduler.isTimerArmed)
        let fullUndoDelay = try #require(scheduler.armedDelayMs)
        #expect(fullUndoDelay > 0 && fullUndoDelay <= 8_000)

        store.pollTimers(elapsedMs: 7_800)
        scheduler.reschedule(handle: store.handle, streamingActive: false)
        #expect(scheduler.isTimerArmed)
        let shortDelay = try #require(scheduler.armedDelayMs)
        #expect(shortDelay > 0 && shortDelay <= 250)

        let deadline = ContinuousClock.now + .seconds(2)
        while store.navigation.undoTrash != nil, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        #expect(wakeCount >= 1)
        #expect(store.navigation.undoTrash == nil)

        store.send(.emptyTrash)
        scheduler.reschedule(handle: store.handle, streamingActive: false)
        #expect(store.nextTimerDelayMs() == -1)
        #expect(!scheduler.isTimerArmed)
        #expect(scheduler.armedDelayMs == nil)
    }

    @Test("50 rapid C-callback triggers coalesce cleanly without crashes or dropped wakeups")
    func rapidCallbackTriggersCoalesceCleanly() async throws {
        let (store, dir) = try makeStore()
        let scheduler = HostWakeupScheduler()
        defer {
            scheduler.detach(handle: store.handle)
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        var wakeCount = 0
        scheduler.attach(handle: store.handle) {
            wakeCount += 1
        }
        let rawBits = scheduler.rawCallbackContextBitsForTesting()
        #expect(rawBits != 0)

        for _ in 0..<50 {
            HostWakeupScheduler.invokeWakeupTrampolineForTesting(contextBits: rawBits)
        }
        await drainMainQueue()
        #expect(wakeCount == 1)

        wakeCount = 0
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                DispatchQueue.concurrentPerform(iterations: 50) { _ in
                    HostWakeupScheduler.invokeWakeupTrampolineForTesting(contextBits: rawBits)
                }
                continuation.resume()
            }
        }
        await drainMainQueue()
        #expect(wakeCount >= 1)
        #expect(wakeCount < 50)
    }

    @Test("streamingActive caps delay at <= 250ms, suspendWhenIdle suspends, and idle disarms immediately")
    func streamingActiveCapsDelayAndSuspendDisarms() throws {
        let (store, dir) = try makeStore()
        let scheduler = HostWakeupScheduler()
        defer {
            scheduler.detach(handle: store.handle)
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        scheduler.attach(handle: store.handle) {}
        scheduler.reschedule(handle: store.handle, streamingActive: true)
        #expect(scheduler.isTimerArmed)
        #expect(scheduler.armedDelayMs == 250)

        scheduler.reschedule(handle: store.handle, streamingActive: false)
        #expect(!scheduler.isTimerArmed)
        #expect(scheduler.armedDelayMs == nil)

        let nowSec: UInt64 = 1_800_100_000
        store.send(.createNote(title: "测试", text: "内容"), nowEpochSec: nowSec)
        let id = try #require(store.snapshot.records.first?.id)
        store.send(.trashRecord(recordId: id), nowEpochSec: nowSec)

        scheduler.reschedule(handle: store.handle, nowEpochSec: nowSec, streamingActive: true)
        #expect(scheduler.isTimerArmed)
        #expect(scheduler.armedDelayMs == 250)

        scheduler.reschedule(handle: store.handle, nowEpochSec: nowSec, streamingActive: false)
        #expect(scheduler.isTimerArmed)
        #expect(scheduler.armedDelayMs == 8_000)

        scheduler.reschedule(
            handle: store.handle,
            nowEpochSec: nowSec,
            streamingActive: false,
            suspendWhenIdle: true
        )
        #expect(!scheduler.isTimerArmed)
        #expect(scheduler.armedDelayMs == nil)
    }

    @Test("detach and shutdown clear wakeup callback before destroy and suppress queued wakeups")
    func detachBeforeDestroyLeavesZeroDanglingCallbacks() async throws {
        let (store, dir) = try makeStore()
        let scheduler = HostWakeupScheduler()
        defer {
            scheduler.detach(handle: store.handle)
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        var wakeCount = 0
        var beforeDestroyHandles: [UInt64] = []
        let originalHandle = store.handle

        store.onBeforeDestroySession = { handle in
            beforeDestroyHandles.append(handle)
            scheduler.detach(handle: handle)
        }
        scheduler.attach(handle: originalHandle) {
            wakeCount += 1
        }
        scheduler.reschedule(handle: originalHandle, streamingActive: true)
        #expect(scheduler.isTimerArmed)

        let rawBits = scheduler.rawCallbackContextBitsForTesting()
        #expect(rawBits != 0)
        HostWakeupScheduler.invokeWakeupTrampolineForTesting(contextBits: rawBits)
        store.shutdown()

        #expect(beforeDestroyHandles == [originalHandle])
        #expect(store.handle == 0)
        #expect(store.nextTimerDelayMs() == -1)
        #expect(!scheduler.isTimerArmed)
        #expect(scheduler.armedDelayMs == nil)
        #expect(scheduler.rawCallbackContextBitsForTesting() == 0)

        await drainMainQueue()
        #expect(wakeCount == 0)

        scheduler.detach(handle: originalHandle)
        scheduler.reschedule(handle: 0, streamingActive: true)
        #expect(!scheduler.isTimerArmed)
    }

    @Test("repeated streaming reschedules preserve earlier deadline instead of starving the 250ms tick")
    func repeatedReschedulesDoNotStarveStreamingTimer() async throws {
        let (store, dir) = try makeStore()
        let scheduler = HostWakeupScheduler()
        defer {
            scheduler.detach(handle: store.handle)
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        var wakeCount = 0
        scheduler.attach(handle: store.handle) {
            wakeCount += 1
        }
        scheduler.reschedule(handle: store.handle, streamingActive: true)
        for _ in 0..<6 {
            try await Task.sleep(for: .milliseconds(80))
            scheduler.reschedule(handle: store.handle, streamingActive: true)
        }
        #expect(wakeCount >= 1)
    }

    private func drainMainQueue() async {
        await withCheckedContinuation { continuation in
            DispatchQueue.main.async {
                continuation.resume()
            }
        }
    }
}
