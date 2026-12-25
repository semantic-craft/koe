import CKoeHostApi
import Foundation

extension HostSessionStore {
    public func openSessionAsync(
        nowEpochSec: UInt64 = 0,
        onReady: (@MainActor @Sendable (Bool) -> Void)? = nil
    ) {
        if handle != 0 {
            onReady?(true)
            return
        }
        guard !isShutDown, Self.apiVersion() == 2 else {
            onReady?(false)
            return
        }
        if let onReady {
            pendingOpenCallbacks.append(onReady)
        }
        guard !isOpeningSession else { return }
        isOpeningSession = true
        let effectiveNow = nowEpochSec > 0 ? nowEpochSec : UInt64(Date().timeIntervalSince1970)
        decodeQueue.enqueueSessionOpen(
            workspacePath: workspacePath,
            credentials: sessionCredentials,
            nowEpochSec: effectiveNow
        ) { [weak self] outcome in
            guard let self else {
                if let opened = outcome.openedHandle {
                    _ = koe_host_session_destroy(opened)
                }
                return
            }
            self.finishAsyncSessionOpen(outcome)
        }
    }

    public func refreshSnapshotAsync(nowEpochSec: UInt64 = 0, minGeneration: UInt64 = 0) {
        let currentHandle = handle
        guard currentHandle != 0 else { return }
        if minGeneration > inFlightRefreshMinGeneration {
            inFlightRefreshMinGeneration = minGeneration
        }
        let effectiveNow = nowEpochSec > 0 ? nowEpochSec : UInt64(Date().timeIntervalSince1970)
        decodeQueue.enqueueRefresh(
            handle: currentHandle,
            nowEpochSec: effectiveNow
        ) { [weak self] outcome in
            self?.finishAsyncRefresh(outcome, expectedHandle: currentHandle)
        }
    }

    public func pollTimersAsync(elapsedMs: UInt64, nowEpochSec: UInt64 = 0) {
        guard handle != 0 else { return }
        let generation = koe_host_session_poll_timers(handle, elapsedMs, nowEpochSec)
        let latestKnownGeneration = max(currentSnapshotGeneration, inFlightRefreshMinGeneration)
        if generation > latestKnownGeneration {
            refreshSnapshotAsync(nowEpochSec: nowEpochSec, minGeneration: generation)
        } else {
            flushPendingDjiOutbound()
        }
        onRuntimeStateMutated?()
    }

    public func sendAsync(_ command: HostCommand, nowEpochSec: UInt64 = 0) {
        let currentHandle = handle
        if currentHandle == 0 {
            if isOpeningSession && !isShutDown {
                pendingDeferredCommands.append((payload: .command(command), nowEpochSec: nowEpochSec))
            }
            return
        }
        encodeAndDispatchAsync(
            command,
            traceKind: "command",
            commandType: command.commandType,
            nowEpochSec: nowEpochSec,
            currentHandle: currentHandle
        )
    }

    public func sendAsync(_ event: HostAdapterEvent, nowEpochSec: UInt64 = 0) {
        let currentHandle = handle
        if currentHandle == 0 {
            if isOpeningSession && !isShutDown {
                pendingDeferredCommands.append((payload: .event(event), nowEpochSec: nowEpochSec))
            }
            return
        }
        encodeAndDispatchAsync(
            event,
            traceKind: "event",
            commandType: event.eventType,
            nowEpochSec: nowEpochSec,
            currentHandle: currentHandle
        )
    }

    private func encodeAndDispatchAsync<T: Encodable>(
        _ value: T,
        traceKind: String,
        commandType: String,
        nowEpochSec: UInt64,
        currentHandle: UInt64
    ) {
        let encodedJSON: String
        do {
            let data = try Self.encoder.encode(value)
            guard let utf8 = String(bytes: data, encoding: .utf8) else {
                let entry = diagnostics.error(
                    category: "session",
                    event: "\(traceKind)_utf8_failed",
                    detail: "\(traceKind)=\(commandType) invalid UTF-8 payload",
                    errorCode: "utf8_decode_failed"
                )
                nativeError = "操作未能完成，请重试。工作区数据仍然保留。"
                recordTrace(kind: traceKind, name: commandType, errorDetail: entry.detail)
                return
            }
            encodedJSON = utf8
        } catch {
            let entry = diagnostics.error(
                category: "session",
                event: "encode_\(traceKind)_failed",
                detailPrefix: "\(traceKind)=\(commandType) ",
                error: error
            )
            nativeError = "无法发送这次操作，请重试。"
            recordTrace(kind: traceKind, name: commandType, errorDetail: entry.detail)
            return
        }
        prepareDispatch(traceKind: traceKind, commandType: commandType)
        let effectiveNow = nowEpochSec > 0 ? nowEpochSec : UInt64(Date().timeIntervalSince1970)
        decodeQueue.enqueueDispatch(
            handle: currentHandle,
            encodedJSON: encodedJSON,
            nowEpochSec: effectiveNow
        ) { [weak self] outcome in
            self?.finishAsyncDispatch(
                outcome,
                traceKind: traceKind,
                commandType: commandType,
                expectedHandle: currentHandle
            )
        }
    }

    private func finishAsyncSessionOpen(_ outcome: SessionOpenOutcome) {
        isOpeningSession = false
        let callbacks = pendingOpenCallbacks
        pendingOpenCallbacks.removeAll()
        guard !isShutDown, handle == 0 else {
            if let openedHandle = outcome.openedHandle {
                _ = koe_host_session_destroy(openedHandle)
            }
            for callback in callbacks { callback(handle != 0 && !isShutDown) }
            return
        }
        switch outcome {
        case let .opened(openedHandle, decoded, projectedNowSec):
            installOpenedSessionHandle(openedHandle)
            let result = decodeAndApplySnapshot(decoded, projectedNowSec: projectedNowSec)
            recordTrace(kind: "snapshot", name: "snapshot", errorDetail: result.errorDetail)
            onRuntimeStateMutated?()
            let queued = pendingDeferredCommands
            pendingDeferredCommands.removeAll()
            for item in queued {
                switch item.payload {
                case let .command(command):
                    sendAsync(command, nowEpochSec: item.nowEpochSec)
                case let .event(event):
                    sendAsync(event, nowEpochSec: item.nowEpochSec)
                }
            }
            for callback in callbacks { callback(true) }
        case let .openedWithNullSnapshot(openedHandle):
            installOpenedSessionHandle(openedHandle)
            let entry = diagnostics.error(
                category: "session",
                event: "snapshot_null_response",
                detail: "bridge returned null snapshot",
                errorCode: "ffi_snapshot_null"
            )
            nativeError = "无法读取工作区状态。"
            recordTrace(kind: "snapshot", name: "snapshot", errorDetail: entry.detail)
            pendingDeferredCommands.removeAll()
            for callback in callbacks { callback(true) }
        case let .openedWithDecodeFailure(openedHandle, error):
            installOpenedSessionHandle(openedHandle)
            recordDecodeFailure(error, traceKind: "snapshot", traceName: "snapshot")
            pendingDeferredCommands.removeAll()
            for callback in callbacks { callback(true) }
        case .openFailed:
            let entry = diagnostics.error(
                category: "session",
                event: "session_create_failed",
                detail: "isolated=\(sessionCredentials?.isolated == true)",
                errorCode: "session_open_failed"
            )
            nativeError = "无法打开工作区，请检查文件夹的访问权限。"
            recordTrace(kind: "snapshot", name: "open", errorDetail: entry.detail)
            pendingDeferredCommands.removeAll()
            for callback in callbacks { callback(false) }
        case .cancelled:
            pendingDeferredCommands.removeAll()
            for callback in callbacks { callback(false) }
        }
    }

    private func finishAsyncRefresh(_ outcome: SnapshotDecodeOutcome, expectedHandle: UInt64) {
        if !decodeQueue.hasActiveRefresh {
            inFlightRefreshMinGeneration = 0
        }
        guard handle != 0, handle == expectedHandle else { return }
        switch outcome {
        case let .decoded(decoded, projectedNowSec):
            let result = decodeAndApplySnapshot(decoded, projectedNowSec: projectedNowSec)
            if result.accepted || result.errorDetail != nil {
                recordTrace(kind: "snapshot", name: "snapshot", errorDetail: result.errorDetail)
            }
            if result.accepted {
                onRuntimeStateMutated?()
            }
        case .nullResponse:
            let entry = diagnostics.error(
                category: "session",
                event: "snapshot_null_response",
                detail: "bridge returned null snapshot",
                errorCode: "ffi_snapshot_null"
            )
            nativeError = "无法读取工作区状态。"
            recordTrace(kind: "snapshot", name: "snapshot", errorDetail: entry.detail)
        case let .decodeFailed(error):
            recordDecodeFailure(error, traceKind: "snapshot", traceName: "snapshot")
        case .cancelled:
            break
        }
    }

    private func finishAsyncDispatch(
        _ outcome: SnapshotDecodeOutcome,
        traceKind: String,
        commandType: String,
        expectedHandle: UInt64
    ) {
        guard handle != 0, handle == expectedHandle else { return }
        switch outcome {
        case let .decoded(decoded, projectedNowSec):
            let result = decodeAndApplySnapshot(decoded, projectedNowSec: projectedNowSec)
            recordTrace(kind: traceKind, name: commandType, errorDetail: result.errorDetail)
            onRuntimeStateMutated?()
        case .nullResponse:
            let entry = diagnostics.error(
                category: "session",
                event: "dispatch_null_response",
                detail: "\(traceKind)=\(commandType) bridge returned null",
                errorCode: "ffi_dispatch_null"
            )
            nativeError = "操作未能完成，请重试。工作区数据仍然保留。"
            recordTrace(kind: traceKind, name: commandType, errorDetail: entry.detail)
        case let .decodeFailed(error):
            recordDecodeFailure(error, traceKind: traceKind, traceName: commandType)
            onRuntimeStateMutated?()
        case .cancelled:
            break
        }
    }

    private func recordDecodeFailure(_ error: any Error, traceKind: String, traceName: String) {
        let entry = diagnostics.error(
            category: "session",
            event: "decode_snapshot_failed",
            error: error
        )
        nativeError = "无法读取数据引擎的回应，请重新打开应用。"
        recordTrace(kind: traceKind, name: traceName, errorDetail: entry.detail)
    }
}
