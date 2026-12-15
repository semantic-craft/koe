import Foundation
import KoeMacUI

extension KoeAppDelegate {
    private static let shortTimerThresholdMs: UInt64 = 60_000

    var isHostStreamingActive: Bool {
        capture.isActive
            || playback.isActive
            || localTranscription.isActive
            || (store?.snapshot.device.isActivelyStreaming ?? false)
    }

    func startWakeupScheduler() {
        isWakeupSchedulerActive = true
        lastTick = nil
        if let store {
            attachWakeupScheduler(to: store)
        }
    }

    func stopWakeupScheduler() {
        isWakeupSchedulerActive = false
        lastTick = nil
        store?.onRuntimeStateMutated = nil
        store?.onBeforeDestroySession = nil
        wakeupScheduler.detach(handle: store?.handle ?? 0)
    }

    func attachWakeupScheduler(to store: HostSessionStore) {
        store.onBeforeDestroySession = { [weak self] handle in
            self?.wakeupScheduler.detach(handle: handle)
        }
        store.onRuntimeStateMutated = { [weak self] in
            guard let self, self.isWakeupSchedulerActive, !self.isTicking else { return }
            self.rescheduleWakeup()
        }
        wakeupScheduler.attach(handle: store.handle) { [weak self] in
            self?.tick()
        }
        rescheduleWakeup()
    }

    func rescheduleWakeup(nowEpochSec: UInt64 = 0) {
        guard isWakeupSchedulerActive, let store, store.handle != 0 else {
            lastTick = nil
            wakeupScheduler.detach(handle: 0)
            return
        }
        wakeupScheduler.reschedule(
            handle: store.handle,
            nowEpochSec: nowEpochSec,
            streamingActive: isHostStreamingActive
        )
        if wakeupScheduler.isTimerArmed,
           let armedDelayMs = wakeupScheduler.armedDelayMs,
           armedDelayMs < Self.shortTimerThresholdMs {
            if lastTick == nil {
                lastTick = ProcessInfo.processInfo.systemUptime
            }
        } else {
            lastTick = nil
        }
    }

    func tick() {
        guard !isTicking else { return }
        isTicking = true
        defer {
            isTicking = false
            rescheduleWakeup()
        }
        let now = ProcessInfo.processInfo.systemUptime
        let elapsed: UInt64
        if let previous = lastTick {
            elapsed = UInt64(max(0, now - previous) * 1000)
        } else {
            elapsed = 0
        }
        lastTick = now
        store?.pollTimersAsync(elapsedMs: elapsed)
        bluetoothBridge.flushOutboundFrames()
        playback.tick()
        capture.apply()
        localTranscription.apply()
    }

    func startObservingCalendarDayChanged() {
        let token = defaultNotificationCenter.addObserver(
            forName: .NSCalendarDayChanged,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let delegate = self else { return }
            Self.runOnMainActor { delegate.handleCalendarDayChanged() }
        }
        dayChangedObserverBox.withLockUnchecked { $0 = [token] }
    }

    func handleCalendarDayChanged() {
        guard store != nil else { return }
        syncStatusItemIconFromStore()
        if isWakeupSchedulerActive {
            tick()
        } else {
            store?.pollTimersAsync(elapsedMs: 0)
        }
    }
}
