import CKoeHostApi
import Foundation

extension HostSessionStore {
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
        guard currentHandle != 0 else { return }
        let commandType = command.commandType
        let encodedJSON: String
        do {
            let data = try Self.encoder.encode(command)
            guard let utf8 = String(bytes: data, encoding: .utf8) else {
                let entry = diagnostics.error(
                    category: "session",
                    event: "command_utf8_failed",
                    detail: "command=\(commandType) invalid UTF-8 payload",
                    errorCode: "utf8_decode_failed"
                )
                nativeError = "操作未能完成，请重试。工作区数据仍然保留。"
                recordTrace(kind: "command", name: commandType, errorDetail: entry.detail)
                return
            }
            encodedJSON = utf8
        } catch {
            let entry = diagnostics.error(
                category: "session",
                event: "encode_command_failed",
                detailPrefix: "command=\(commandType) ",
                error: error
            )
            nativeError = "无法发送这次操作，请重试。"
            recordTrace(kind: "command", name: commandType, errorDetail: entry.detail)
            return
        }
        prepareDispatch(traceKind: "command", commandType: commandType)
        let effectiveNow = nowEpochSec > 0 ? nowEpochSec : UInt64(Date().timeIntervalSince1970)
        decodeQueue.enqueueDispatch(
            handle: currentHandle,
            encodedJSON: encodedJSON,
            nowEpochSec: effectiveNow
        ) { [weak self] outcome in
            self?.finishAsyncCommand(outcome, commandType: commandType, expectedHandle: currentHandle)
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

    private func finishAsyncCommand(
        _ outcome: SnapshotDecodeOutcome,
        commandType: String,
        expectedHandle: UInt64
    ) {
        guard handle != 0, handle == expectedHandle else { return }
        switch outcome {
        case let .decoded(decoded, projectedNowSec):
            let result = decodeAndApplySnapshot(decoded, projectedNowSec: projectedNowSec)
            recordTrace(kind: "command", name: commandType, errorDetail: result.errorDetail)
            onRuntimeStateMutated?()
        case .nullResponse:
            let entry = diagnostics.error(
                category: "session",
                event: "dispatch_null_response",
                detail: "command=\(commandType) bridge returned null",
                errorCode: "ffi_dispatch_null"
            )
            nativeError = "操作未能完成，请重试。工作区数据仍然保留。"
            recordTrace(kind: "command", name: commandType, errorDetail: entry.detail)
        case let .decodeFailed(error):
            recordDecodeFailure(error, traceKind: "command", traceName: commandType)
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
