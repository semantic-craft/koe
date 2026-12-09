import CKoeHostApi
import Dispatch
import os

private final class WakeupCallbackBox: @unchecked Sendable {
    private struct State: Sendable {
        var pending = false
        var active = true
    }

    private let state = OSAllocatedUnfairLock<State>(initialState: State())
    private let onWake: @MainActor () -> Void

    init(onWake: @escaping @MainActor () -> Void) {
        self.onWake = onWake
    }

    func invalidate() {
        state.withLock {
            $0.active = false
            $0.pending = false
        }
    }

    func trigger() {
        let shouldSchedule = state.withLock { current -> Bool in
            guard current.active, !current.pending else { return false }
            current.pending = true
            return true
        }
        guard shouldSchedule else { return }
        DispatchQueue.main.async { [self] in
            let shouldRun = self.state.withLock { current -> Bool in
                current.pending = false
                return current.active
            }
            guard shouldRun else { return }
            MainActor.assumeIsolated {
                self.onWake()
            }
        }
    }

    @MainActor
    func invokeOnMainActor() {
        guard state.withLock({ $0.active }) else { return }
        onWake()
    }
}

private func hostWakeupTrampoline(_ context: UnsafeMutableRawPointer?) {
    guard let context else { return }
    let box = Unmanaged<WakeupCallbackBox>.fromOpaque(context).takeUnretainedValue()
    box.trigger()
}

@MainActor
public final class HostWakeupScheduler {
    private static let maxTimerDelayMs: UInt64 = 365 * 24 * 60 * 60 * 1_000
    private static let streamingPollIntervalMs: UInt64 = 250

    private struct Attachment: @unchecked Sendable {
        var handle: UInt64 = 0
        var box: WakeupCallbackBox?
        var rawContextBits: UInt = 0
        var timer: DispatchSourceTimer?
    }

    private let attachment = OSAllocatedUnfairLock<Attachment>(initialState: Attachment())
    private var timerGeneration: UInt64 = 0
    private var armedDeadlineNs: UInt64?

    public private(set) var isTimerArmed = false
    public private(set) var armedDelayMs: UInt64?

    public init() {}

    deinit {
        Self.releaseAttachment(from: attachment)
    }

    public func attach(handle: UInt64, onWake: @escaping @MainActor () -> Void) {
        cancelTimer()
        Self.releaseAttachment(from: attachment)
        guard handle != 0 else { return }
        let box = WakeupCallbackBox(onWake: onWake)
        let raw = Unmanaged.passRetained(box).toOpaque()
        guard koe_host_session_set_wakeup_callback(handle, hostWakeupTrampoline, raw) else {
            box.invalidate()
            Unmanaged<WakeupCallbackBox>.fromOpaque(raw).release()
            return
        }
        let rawBits = UInt(bitPattern: raw)
        attachment.withLock { state in
            state.handle = handle
            state.box = box
            state.rawContextBits = rawBits
        }
    }

    public func detach(handle: UInt64) {
        let shouldCancelTimer = attachment.withLock { state in
            handle == 0 || state.handle == 0 || state.handle == handle
        }
        if shouldCancelTimer {
            cancelTimer()
        }
        Self.releaseAttachment(from: attachment, expectedHandle: handle)
    }

    public func reschedule(
        handle: UInt64,
        nowEpochSec: UInt64 = 0,
        streamingActive: Bool,
        suspendWhenIdle: Bool = false
    ) {
        guard handle != 0 else {
            cancelTimer()
            return
        }
        let rustDelay = koe_host_session_next_timer_delay_ms(handle, nowEpochSec)
        let targetDelayMs: UInt64?
        if streamingActive {
            targetDelayMs = rustDelay >= 0
                ? min(UInt64(rustDelay), Self.streamingPollIntervalMs)
                : Self.streamingPollIntervalMs
        } else if suspendWhenIdle {
            targetDelayMs = nil
        } else if rustDelay >= 0 {
            targetDelayMs = UInt64(rustDelay)
        } else {
            targetDelayMs = nil
        }

        guard let delayMs = targetDelayMs else {
            cancelTimer()
            return
        }
        if delayMs == 0 {
            cancelTimer()
            attachment.withLock { $0.box }?.trigger()
            return
        }
        armOneShotTimer(delayMs: delayMs)
    }

    private func armOneShotTimer(delayMs: UInt64) {
        let clampedMs = min(delayMs, Self.maxTimerDelayMs)
        let nowNs = DispatchTime.now().uptimeNanoseconds
        let (deltaNs, mulOverflow) = clampedMs.multipliedReportingOverflow(by: 1_000_000)
        let (sumNs, addOverflow) = nowNs.addingReportingOverflow(mulOverflow ? .max : deltaNs)
        let newDeadlineNs = (mulOverflow || addOverflow) ? UInt64.max : sumNs
        if isTimerArmed,
           let existingDeadlineNs = armedDeadlineNs,
           let existingDelayMs = armedDelayMs,
           delayMs <= existingDelayMs,
           newDeadlineNs >= existingDeadlineNs {
            return
        }
        cancelTimer()
        timerGeneration &+= 1
        let expectedGeneration = timerGeneration
        let leeway: DispatchTimeInterval = delayMs >= 1_000 ? .milliseconds(50) : .milliseconds(5)
        let timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(
            deadline: .now() + .milliseconds(Int(clampedMs)),
            repeating: .never,
            leeway: leeway
        )
        timer.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                self?.handleTimerFired(generation: expectedGeneration)
            }
        }
        attachment.withLock { $0.timer = timer }
        isTimerArmed = true
        armedDelayMs = delayMs
        armedDeadlineNs = newDeadlineNs
        timer.resume()
    }

    private func handleTimerFired(generation: UInt64) {
        guard generation == timerGeneration else { return }
        cancelTimer()
        attachment.withLock { $0.box }?.invokeOnMainActor()
    }

    private func cancelTimer() {
        timerGeneration &+= 1
        let existing = attachment.withLock { state -> DispatchSourceTimer? in
            let timer = state.timer
            state.timer = nil
            return timer
        }
        existing?.cancel()
        isTimerArmed = false
        armedDelayMs = nil
        armedDeadlineNs = nil
    }

    nonisolated private static func releaseAttachment(
        from lock: OSAllocatedUnfairLock<Attachment>,
        expectedHandle: UInt64? = nil
    ) {
        let current = lock.withLock { state -> Attachment? in
            if let expectedHandle, expectedHandle != 0, state.handle != expectedHandle {
                return nil
            }
            let taken = state
            state = Attachment()
            return taken
        }
        guard let current else { return }
        current.timer?.cancel()
        if current.handle != 0 {
            // Clear the callback in Rust before releasing `rawContext`: Rust waits for any
            // in-flight callback under write-lock before returning.
            _ = koe_host_session_set_wakeup_callback(current.handle, nil, nil)
        }
        current.box?.invalidate()
        if current.rawContextBits != 0, let raw = UnsafeMutableRawPointer(bitPattern: current.rawContextBits) {
            Unmanaged<WakeupCallbackBox>.fromOpaque(raw).release()
        }
    }

    nonisolated func rawCallbackContextBitsForTesting() -> UInt {
        attachment.withLock { $0.rawContextBits }
    }

    nonisolated static func invokeWakeupTrampolineForTesting(contextBits: UInt) {
        hostWakeupTrampoline(UnsafeMutableRawPointer(bitPattern: contextBits))
    }
}
