import CKoeHostApi
import Dispatch
import Foundation
@testable import KoeAppleCore
import os
import Testing

@Suite("HostSnapshotDecodeQueue off-MainActor decoding, coalescing, and monotonic guards", .serialized)
@MainActor
struct HostSnapshotDecodeQueueTests {
    private struct DecodeProbeState: Sendable {
        var decodeCount = 0
        var sawMainThread = false
    }

    private final class DecodeProbe: Sendable {
        private let state = OSAllocatedUnfairLock(initialState: DecodeProbeState())

        var decodeCount: Int { state.withLock(\.decodeCount) }
        var sawMainThread: Bool { state.withLock(\.sawMainThread) }

        func reset() {
            state.withLock {
                $0.decodeCount = 0
                $0.sawMainThread = false
            }
        }

        func makeDecodeHook() -> HostSnapshotDecodeQueue.DecodeHandler {
            { [self] data in
                let onMain = Thread.isMainThread
                self.state.withLock {
                    $0.decodeCount += 1
                    if onMain { $0.sawMainThread = true }
                }
                return try JSONDecoder().decode(HostSnapshot.self, from: data)
            }
        }
    }

    private final class AsyncLatch: @unchecked Sendable {
        private struct State {
            var signaled = false
            var continuation: CheckedContinuation<Void, Never>?
        }

        private let state = OSAllocatedUnfairLock(initialState: State())

        func signal() {
            let continuation = state.withLock { current -> CheckedContinuation<Void, Never>? in
                current.signaled = true
                let waiting = current.continuation
                current.continuation = nil
                return waiting
            }
            continuation?.resume()
        }

        func wait() async {
            await withCheckedContinuation { continuation in
                let alreadySignaled = state.withLock { current -> Bool in
                    if current.signaled {
                        return true
                    }
                    current.continuation = continuation
                    return false
                }
                if alreadySignaled {
                    continuation.resume()
                }
            }
        }
    }

    private func makeStore() throws -> (HostSessionStore, URL) {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-decode-queue-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return (HostSessionStore(workspacePath: dir.path), dir)
    }

    @discardableResult
    private func dispatchRawCreateNote(handle: UInt64, title: String, text: String, nowEpochSec: UInt64 = 1_800_000_000) throws -> UInt64 {
        let data = try JSONEncoder().encode(HostCommand.createNote(title: title, text: text, stayOnPage: true))
        let json = try #require(String(bytes: data, encoding: .utf8))
        let ptr = json.withCString { koe_host_session_dispatch_json(handle, $0, nowEpochSec) }
        defer { koe_host_string_free(ptr) }
        _ = try #require(ptr)
        return koe_host_session_generation(handle)
    }

    @Test("refreshSnapshotAsync runs JSONDecoder strictly off main thread and updates slices on MainActor")
    func refreshSnapshotAsyncDecodesOffMainActorAndUpdatesSlices() async throws {
        let (store, dir) = try makeStore()
        defer {
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        let probe = DecodeProbe()
        store.decodeQueue.setTestHooks(decodeHook: probe.makeDecodeHook())

        var callbackOnMainThread = false
        var callbackCount = 0
        store.onSnapshotChanged = { _ in
            callbackOnMainThread = Thread.isMainThread
            callbackCount += 1
        }

        let expectedGeneration = try dispatchRawCreateNote(handle: store.handle, title: "后台解码", text: "验证非主线程解析")
        #expect(store.records.isEmpty)

        store.refreshSnapshotAsync()
        await store.decodeQueue.waitUntilIdleForTesting()

        #expect(probe.decodeCount == 1)
        #expect(!probe.sawMainThread)
        #expect(callbackCount == 1)
        #expect(callbackOnMainThread)
        #expect(store.snapshot.generation == expectedGeneration)
        #expect(store.records.count == 1)
        #expect(store.records.first?.title == "后台解码")
        #expect(store.sidebar.recordCount == 1)
        #expect(store.nativeError == nil)
    }

    @Test("50 rapid refreshSnapshotAsync calls coalesce to <= 2 decodes and converge on latest generation")
    func fiftyRapidRefreshCallsCoalesceAndConverge() async throws {
        let (store, dir) = try makeStore()
        defer {
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        let probe = DecodeProbe()
        let firstEntered = AsyncLatch()
        let releaseFirst = DispatchSemaphore(value: 0)
        let blockFirstOnce = OSAllocatedUnfairLock(initialState: true)

        store.decodeQueue.setTestHooks(
            preDecodeHook: {
                let shouldBlock = blockFirstOnce.withLock { pending -> Bool in
                    guard pending else { return false }
                    pending = false
                    return true
                }
                if shouldBlock {
                    firstEntered.signal()
                    _ = releaseFirst.wait(timeout: .now() + 5)
                }
            },
            decodeHook: probe.makeDecodeHook()
        )

        _ = try dispatchRawCreateNote(handle: store.handle, title: "第一条", text: "正文 1")
        store.refreshSnapshotAsync()
        await firstEntered.wait()

        var latestGeneration: UInt64 = 0
        for index in 0..<49 {
            if index == 48 {
                latestGeneration = try dispatchRawCreateNote(handle: store.handle, title: "最新一条", text: "正文最新")
            }
            store.refreshSnapshotAsync()
        }

        releaseFirst.signal()
        await store.decodeQueue.waitUntilIdleForTesting()

        #expect(probe.decodeCount <= 2)
        #expect(!probe.sawMainThread)
        #expect(store.snapshot.generation == latestGeneration)
        #expect(store.records.count == 2)
        #expect(store.records.contains(where: { $0.title == "最新一条" }))

        probe.reset()
        store.decodeQueue.setTestHooks(preDecodeHook: nil, decodeHook: probe.makeDecodeHook())
        let burstGeneration = try dispatchRawCreateNote(handle: store.handle, title: "突发合并", text: "正文突发")
        for _ in 0..<50 {
            store.refreshSnapshotAsync()
        }
        await store.decodeQueue.waitUntilIdleForTesting()

        #expect(probe.decodeCount >= 1 && probe.decodeCount <= 2)
        #expect(!probe.sawMainThread)
        #expect(store.snapshot.generation == burstGeneration)
        #expect(store.records.count == 3)
    }

    @Test("Slow background decode completing after a newer synchronous send is rejected monotonically")
    func slowBackgroundDecodeRejectedAfterNewerSyncSend() async throws {
        let (store, dir) = try makeStore()
        defer {
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        let initialGeneration = store.snapshot.generation
        let probe = DecodeProbe()
        let fetchedStaleJSON = AsyncLatch()
        let allowStaleDecode = DispatchSemaphore(value: 0)

        store.decodeQueue.setTestHooks(
            preDecodeHook: {
                fetchedStaleJSON.signal()
                _ = allowStaleDecode.wait(timeout: .now() + 5)
            },
            decodeHook: probe.makeDecodeHook()
        )

        store.refreshSnapshotAsync()
        await fetchedStaleJSON.wait()

        store.send(.createNote(title: "更新后的记录", text: "同步写入优先", stayOnPage: true))
        let newerGeneration = store.snapshot.generation
        #expect(newerGeneration > initialGeneration)
        #expect(store.records.count == 1)

        var unexpectedSnapshotChange = false
        store.onSnapshotChanged = { _ in
            unexpectedSnapshotChange = true
        }

        allowStaleDecode.signal()
        await store.decodeQueue.waitUntilIdleForTesting()

        #expect(probe.decodeCount == 1)
        #expect(!probe.sawMainThread)
        #expect(!unexpectedSnapshotChange)
        #expect(store.snapshot.generation == newerGeneration)
        #expect(store.records.count == 1)
        #expect(store.records.first?.title == "更新后的记录")
        #expect(store.nativeError == nil)
    }

    @Test("shutdown() mid-decode 20 times causes zero crashes and zero nativeError leaks")
    func shutdownMidDecodeTwentyTimesClean() async throws {
        for iteration in 0..<20 {
            let (store, dir) = try makeStore()
            defer { try? FileManager.default.removeItem(at: dir) }

            if iteration.isMultiple(of: 2) {
                let entered = AsyncLatch()
                let release = DispatchSemaphore(value: 0)
                store.decodeQueue.setTestHooks(preDecodeHook: {
                    entered.signal()
                    _ = release.wait(timeout: .now() + 5)
                })
                store.refreshSnapshotAsync()
                await entered.wait()
                store.shutdown()
                release.signal()
            } else {
                store.refreshSnapshotAsync()
                store.sendAsync(.setRecordWindow(windowDays: nil))
                store.shutdown()
            }

            await store.decodeQueue.waitUntilIdleForTesting()
            #expect(store.handle == 0)
            #expect(store.nativeError == nil)
            #expect(store.navigation.effectiveError == nil)
        }
    }

    @Test("sendAsync setRecordWindow, searchRecords, and pollTimersAsync work end-to-end off MainActor")
    func sendAsyncWindowSearchAndPollTimersEndToEnd() async throws {
        let (store, dir) = try makeStore()
        defer {
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        let now: UInt64 = 1_800_000_000
        let day: UInt64 = 86_400
        store.send(
            .createNote(title: "半年前预算评审", text: "讨论年度预算分配方案与交付节奏。", stayOnPage: true),
            nowEpochSec: now - 180 * day
        )
        let oldId = try #require(store.records.first?.id)
        for index in 0..<25 {
            store.send(
                .createNote(title: "近期记录 \(index)", text: "常规周会纪要 \(index)", stayOnPage: true),
                nowEpochSec: now - UInt64(index) * 300
            )
        }
        store.refreshSnapshot(nowEpochSec: now)
        #expect(store.recordWindow.windowDays == 7)
        #expect(store.recordWindow.hasMore)
        #expect(!store.records.contains(where: { $0.id == oldId }))

        let probe = DecodeProbe()
        store.decodeQueue.setTestHooks(decodeHook: probe.makeDecodeHook())

        store.sendAsync(.searchRecords(query: "预算", limit: 40), nowEpochSec: now)
        await store.decodeQueue.waitUntilIdleForTesting()

        #expect(probe.decodeCount == 1)
        #expect(!probe.sawMainThread)
        #expect(store.recordSearch.query == "预算")
        #expect(store.recordSearch.totalHits == 1)
        #expect(store.recordSearch.hits.first?.record.id == oldId)

        store.sendAsync(.setRecordWindow(windowDays: nil), nowEpochSec: now)
        await store.decodeQueue.waitUntilIdleForTesting()

        #expect(probe.decodeCount == 2)
        #expect(!probe.sawMainThread)
        #expect(store.recordWindow.windowDays == nil)
        #expect(!store.recordWindow.hasMore)
        #expect(store.records.contains(where: { $0.id == oldId }))

        store.send(.trashRecord(recordId: oldId), nowEpochSec: now)
        #expect(store.navigation.undoTrash?.recordId == oldId)

        store.pollTimersAsync(elapsedMs: 8_500, nowEpochSec: now + 9)
        await store.decodeQueue.waitUntilIdleForTesting()

        #expect(probe.decodeCount == 3)
        #expect(!probe.sawMainThread)
        #expect(store.navigation.undoTrash == nil)
        #expect(store.nativeError == nil)
    }
}
