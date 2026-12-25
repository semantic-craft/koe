import CKoeHostApi
import Darwin
import Dispatch
import Foundation
import os

public enum SnapshotDecodeOutcome: Sendable {
    case decoded(HostSnapshot, projectedNowSec: UInt64)
    case nullResponse
    case decodeFailed(any Error)
    case cancelled
}

public enum SessionOpenOutcome: Sendable {
    case opened(handle: UInt64, snapshot: HostSnapshot, projectedNowSec: UInt64)
    case openedWithNullSnapshot(handle: UInt64)
    case openedWithDecodeFailure(handle: UInt64, error: any Error)
    case openFailed
    case cancelled

    var openedHandle: UInt64? {
        switch self {
        case let .opened(handle, _, _),
             let .openedWithNullSnapshot(handle),
             let .openedWithDecodeFailure(handle, _):
            return handle != 0 ? handle : nil
        case .openFailed, .cancelled:
            return nil
        }
    }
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
    private let releaseQueue = DispatchQueue(label: "com.semanticcraft.koe.snapshot-release", qos: .utility)
    private let lastPressureReliefNs = OSAllocatedUnfairLock<UInt64>(initialState: 0)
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

    public func enqueueSessionOpen(
        workspacePath: String,
        credentials: HostCredentials?,
        nowEpochSec: UInt64,
        onComplete: @escaping @MainActor @Sendable (SessionOpenOutcome) -> Void
    ) {
        let epoch = state.withLock(\.epoch)
        queue.async { [weak self] in
            guard let self else { return }
            let outcome = self.performSessionOpen(
                workspacePath: workspacePath,
                credentials: credentials,
                nowEpochSec: nowEpochSec,
                epoch: epoch
            )
            guard self.isActive(epoch: epoch) else {
                if let handle = outcome.openedHandle {
                    _ = koe_host_session_destroy(handle)
                }
                return
            }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isActive(epoch: epoch) else {
                    if let handle = outcome.openedHandle {
                        _ = koe_host_session_destroy(handle)
                    }
                    return
                }
                MainActor.assumeIsolated {
                    onComplete(outcome)
                }
            }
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
        releaseQueue.async { [weak self] in
            withExtendedLifetime(snapshot) {}
            self?.relieveMallocPressureIfDue()
        }
    }

    func releaseValuesOffMain<T: Sendable>(_ values: T) {
        releaseQueue.async { [weak self] in
            withExtendedLifetime(values) {}
            self?.relieveMallocPressureIfDue()
        }
    }

    public func reclaimMemoryPressureOffMain() {
        releaseQueue.async { [weak self] in
            self?.relieveMallocPressureIfDue()
        }
    }

    private func relieveMallocPressureIfDue() {
        let now = DispatchTime.now().uptimeNanoseconds
        let shouldRelieve = lastPressureReliefNs.withLock { last in
            if now >= last, now - last < 500_000_000 {
                return false
            }
            last = now
            return true
        }
        if shouldRelieve {
            _ = malloc_zone_pressure_relief(nil, 0)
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

    private func performSessionOpen(
        workspacePath: String,
        credentials: HostCredentials?,
        nowEpochSec: UInt64,
        epoch: UInt64
    ) -> SessionOpenOutcome {
        guard isActive(epoch: epoch) else { return .cancelled }
        let handle: UInt64
        if let credentials {
            let context = Unmanaged.passUnretained(credentials as AnyObject).toOpaque()
            handle = workspacePath.withCString {
                koe_host_session_create_with_credentials($0, hostCredentialCallback, context, credentials.isolated)
            }
        } else {
            handle = workspacePath.withCString { koe_host_session_create($0) }
        }
        guard handle != 0 else { return .openFailed }
        guard isActive(epoch: epoch) else {
            _ = koe_host_session_destroy(handle)
            return .cancelled
        }
        guard let pointer = koe_host_session_snapshot_json(handle, nowEpochSec) else {
            return .openedWithNullSnapshot(handle: handle)
        }
        defer { koe_host_string_free(pointer) }
        switch decodeResponsePointer(pointer, projectedNowSec: nowEpochSec, epoch: epoch) {
        case let .decoded(snapshot, projectedNowSec):
            return .opened(handle: handle, snapshot: snapshot, projectedNowSec: projectedNowSec)
        case let .decodeFailed(error):
            return .openedWithDecodeFailure(handle: handle, error: error)
        case .nullResponse:
            return .openedWithNullSnapshot(handle: handle)
        case .cancelled:
            _ = koe_host_session_destroy(handle)
            return .cancelled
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
        do {
            let snapshot: HostSnapshot = try autoreleasepool {
                // `pointer` stays valid until the caller's `defer { koe_host_string_free(pointer) }` runs.
                let data = Data(
                    bytesNoCopy: UnsafeMutableRawPointer(pointer),
                    count: strlen(pointer),
                    deallocator: .none
                )
                if let decodeHook = currentHooks.decodeHook {
                    return try decodeHook(data)
                }
                return try queueDecoder.decode(HostSnapshot.self, from: data)
            }
            guard isActive(epoch: epoch) else { return .cancelled }
            return .decoded(snapshot, projectedNowSec: projectedNowSec)
        } catch {
            return isActive(epoch: epoch) ? .decodeFailed(error) : .cancelled
        }
    }
}
