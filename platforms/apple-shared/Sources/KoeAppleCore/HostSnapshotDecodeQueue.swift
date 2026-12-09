import CKoeHostApi
import Dispatch
import Foundation
import os

public enum SnapshotDecodeOutcome: Sendable {
    case decoded(HostSnapshot, projectedNowSec: UInt64)
    case nullResponse
    case decodeFailed(any Error)
    case cancelled
}

public final class HostSnapshotDecodeQueue: @unchecked Sendable {
    public typealias DecodeHandler = @Sendable (Data) throws -> HostSnapshot

    private struct RefreshRequest: Sendable {
        let handle: UInt64
        let nowEpochSec: UInt64
        let onComplete: @MainActor @Sendable (SnapshotDecodeOutcome) -> Void
    }

    private struct DispatchRequest: Sendable {
        let handle: UInt64
        let encodedJSON: String
        let nowEpochSec: UInt64
        let onComplete: @MainActor @Sendable (SnapshotDecodeOutcome) -> Void
    }

    private struct CoalescingState: Sendable {
        var epoch: UInt64 = 0
        var refreshInFlight = false
        var pendingRefresh: RefreshRequest?
    }

    private struct Hooks: Sendable {
        var preDecodeHook: (@Sendable () -> Void)?
        var decodeHook: DecodeHandler?
    }

    private let queue: DispatchQueue
    private let queueDecoder = JSONDecoder()
    private let state = OSAllocatedUnfairLock(initialState: CoalescingState())
    private let hooks: OSAllocatedUnfairLock<Hooks>

    public init(
        label: String = "com.semanticcraft.koe.snapshot-decode",
        qos: DispatchQoS = .userInitiated,
        preDecodeHook: (@Sendable () -> Void)? = nil,
        decodeHook: DecodeHandler? = nil
    ) {
        queue = DispatchQueue(label: label, qos: qos)
        hooks = OSAllocatedUnfairLock(
            initialState: Hooks(preDecodeHook: preDecodeHook, decodeHook: decodeHook)
        )
    }

    var hasActiveRefresh: Bool {
        state.withLock { $0.refreshInFlight || $0.pendingRefresh != nil }
    }

    public func enqueueRefresh(
        handle: UInt64,
        nowEpochSec: UInt64,
        onComplete: @escaping @MainActor @Sendable (SnapshotDecodeOutcome) -> Void
    ) {
        guard handle != 0 else { return }
        let scheduled: (RefreshRequest, UInt64)? = state.withLock { current in
            let request = RefreshRequest(
                handle: handle,
                nowEpochSec: nowEpochSec,
                onComplete: onComplete
            )
            if current.refreshInFlight {
                current.pendingRefresh = request
                return nil
            }
            current.refreshInFlight = true
            current.pendingRefresh = nil
            return (request, current.epoch)
        }
        if let (request, epoch) = scheduled {
            scheduleRefresh(request, epoch: epoch)
        }
    }

    public func enqueueDispatch(
        handle: UInt64,
        encodedJSON: String,
        nowEpochSec: UInt64,
        onComplete: @escaping @MainActor @Sendable (SnapshotDecodeOutcome) -> Void
    ) {
        guard handle != 0 else { return }
        let epoch = state.withLock(\.epoch)
        let request = DispatchRequest(
            handle: handle,
            encodedJSON: encodedJSON,
            nowEpochSec: nowEpochSec,
            onComplete: onComplete
        )
        queue.async { [weak self] in
            guard let self else { return }
            let outcome = self.performDispatch(request, epoch: epoch)
            self.deliver(outcome, epoch: epoch, to: request.onComplete)
        }
    }

    public func cancelAll() {
        state.withLock { current in
            current.epoch &+= 1
            current.refreshInFlight = false
            current.pendingRefresh = nil
        }
    }

    func releaseOffMain(_ snapshot: HostSnapshot) {
        queue.async {
            withExtendedLifetime(snapshot) {}
        }
    }

    func setTestHooks(
        preDecodeHook: (@Sendable () -> Void)? = nil,
        decodeHook: DecodeHandler? = nil
    ) {
        hooks.withLock { current in
            current.preDecodeHook = preDecodeHook
            current.decodeHook = decodeHook
        }
    }

    func waitUntilIdleForTesting() async {
        while true {
            await withCheckedContinuation { continuation in
                queue.async {
                    continuation.resume()
                }
            }
            if !hasActiveRefresh {
                break
            }
        }
        await withCheckedContinuation { continuation in
            DispatchQueue.main.async {
                continuation.resume()
            }
        }
    }

    private func isActive(epoch: UInt64) -> Bool {
        state.withLock { $0.epoch == epoch }
    }

    private func scheduleRefresh(_ request: RefreshRequest, epoch: UInt64) {
        queue.async { [weak self] in
            guard let self else { return }
            let outcome = self.performRefresh(request, epoch: epoch)
            let next: RefreshRequest? = self.state.withLock { current in
                guard current.epoch == epoch else { return nil }
                if let pending = current.pendingRefresh {
                    current.pendingRefresh = nil
                    return pending
                }
                current.refreshInFlight = false
                return nil
            }
            self.deliver(outcome, epoch: epoch, to: request.onComplete)
            if let next {
                self.scheduleRefresh(next, epoch: epoch)
            }
        }
    }

    private func deliver(
        _ outcome: SnapshotDecodeOutcome,
        epoch: UInt64,
        to onComplete: @escaping @MainActor @Sendable (SnapshotDecodeOutcome) -> Void
    ) {
        guard isActive(epoch: epoch) else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isActive(epoch: epoch) else { return }
            MainActor.assumeIsolated {
                onComplete(outcome)
            }
        }
    }

    private func performRefresh(_ request: RefreshRequest, epoch: UInt64) -> SnapshotDecodeOutcome {
        guard isActive(epoch: epoch) else { return .cancelled }
        guard let pointer = koe_host_session_snapshot_json(request.handle, request.nowEpochSec) else {
            guard isActive(epoch: epoch), koe_host_session_generation(request.handle) != 0 else {
                return .cancelled
            }
            return .nullResponse
        }
        defer { koe_host_string_free(pointer) }
        return decodeResponsePointer(pointer, projectedNowSec: request.nowEpochSec, epoch: epoch)
    }

    private func performDispatch(_ request: DispatchRequest, epoch: UInt64) -> SnapshotDecodeOutcome {
        guard isActive(epoch: epoch) else { return .cancelled }
        let pointer = request.encodedJSON.withCString {
            koe_host_session_dispatch_json(request.handle, $0, request.nowEpochSec)
        }
        guard let pointer else {
            guard isActive(epoch: epoch), koe_host_session_generation(request.handle) != 0 else {
                return .cancelled
            }
            return .nullResponse
        }
        defer { koe_host_string_free(pointer) }
        return decodeResponsePointer(pointer, projectedNowSec: request.nowEpochSec, epoch: epoch)
    }

    private func decodeResponsePointer(
        _ pointer: UnsafeMutablePointer<CChar>,
        projectedNowSec: UInt64,
        epoch: UInt64
    ) -> SnapshotDecodeOutcome {
        let currentHooks = hooks.withLock { $0 }
        currentHooks.preDecodeHook?()
        guard isActive(epoch: epoch) else { return .cancelled }
        // `pointer` stays valid until the caller's `defer { koe_host_string_free(pointer) }` runs.
        let data = Data(
            bytesNoCopy: UnsafeMutableRawPointer(pointer),
            count: strlen(pointer),
            deallocator: .none
        )
        do {
            let snapshot: HostSnapshot
            if let decodeHook = currentHooks.decodeHook {
                snapshot = try decodeHook(data)
            } else {
                snapshot = try queueDecoder.decode(HostSnapshot.self, from: data)
            }
            guard isActive(epoch: epoch) else { return .cancelled }
            return .decoded(snapshot, projectedNowSec: projectedNowSec)
        } catch {
            return isActive(epoch: epoch) ? .decodeFailed(error) : .cancelled
        }
    }
}
