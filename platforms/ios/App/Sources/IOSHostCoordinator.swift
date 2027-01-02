import AVFoundation
import KoeAppleCore
import os
import SwiftUI
import UIKit

@MainActor
final class IOSHostCoordinator {
    private let store: HostSessionStore
    private let capture: NativeCapture
    private let localTranscription: NativeLocalTranscription
    private let nowPlaying: IOSNowPlayingController
    private let playback: NativePlayback
    let bluetoothBridge: BluetoothBridge
    let djiVolumeImporter: DjiStagedVolumeImporter
    let inboxSyncBridge: TextInboxSyncBridge
    var currentPlaybackItem: AVPlayerItem? { playback.currentItem }
    typealias BeginBackgroundTask = @MainActor (String, @escaping @MainActor @Sendable () -> Void) -> UIBackgroundTaskIdentifier
    private let beginBackgroundTask: BeginBackgroundTask
    typealias EndBackgroundTask = @MainActor (UIBackgroundTaskIdentifier) -> Void
    private let endBackgroundTask: EndBackgroundTask
    private var backgroundTask: UIBackgroundTaskIdentifier = .invalid
    private var backgroundInterval: UUID?
    let wakeupScheduler = HostWakeupScheduler()
    private var interruptionObserver: NotificationToken?
    private var dayChangedObserver: NotificationToken?
    private let idleCaptureStudio = OSAllocatedUnfairLock<CaptureStudioSnapshot>(initialState: .empty)
    private static let shortTimerThresholdMs: UInt64 = 60_000
    private var scenePhase: ScenePhase = .background
    private var lastTick: TimeInterval?
    private var isTicking = false

    init(
        store: HostSessionStore,
        actions: HostBridgeActions,
        source: MicrophoneSource? = nil,
        audioSession: IOSAudioSession = IOSAudioSession(),
        allowsCoreBluetooth: Bool = true,
        bluetoothBridge: BluetoothBridge? = nil,
        restoreIdentifiers: [String] = [],
        mediaCenter: (any IOSMediaCenter)? = nil,
        recognizer: (any LocalSpeechRecognizer)? = nil,
        allowsLocalSpeech: Bool = true,
        beginBackgroundTask: @escaping BeginBackgroundTask = { name, expire in
            UIApplication.shared.beginBackgroundTask(withName: name, expirationHandler: expire)
        },
        endBackgroundTask: @escaping EndBackgroundTask = { UIApplication.shared.endBackgroundTask($0) },
        nowNanoseconds: @escaping () throws -> UInt64 = HostAudioClock.nowNanoseconds,
        inboxBookmarkDefaults: UserDefaults = .standard,
        stagingRoot: URL? = nil,
        djiBookmarkDefaults: UserDefaults = .standard
    ) {
        self.beginBackgroundTask = beginBackgroundTask
        self.endBackgroundTask = endBackgroundTask
        self.inboxSyncBridge = TextInboxSyncBridge(defaults: inboxBookmarkDefaults)
        self.store = store
        djiVolumeImporter = DjiStagedVolumeImporter(store: store, stagingRoot: stagingRoot, defaults: djiBookmarkDefaults)
        localTranscription = NativeLocalTranscription(recognizer: recognizer)
        let bridge = bluetoothBridge ?? BluetoothBridge(store: store)
        bridge.store = store
        self.bluetoothBridge = bridge
        let idleCaptureStudio = self.idleCaptureStudio
        let initialStudio = store.snapshot.capture
        idleCaptureStudio.withLock { $0 = initialStudio }
        let microphone = source ?? IOSAudioSource(
            audioSession: audioSession,
            resolveRoute: { inputID in
                Self.resolveMicrophoneRoute(inputID: inputID, studio: idleCaptureStudio.withLock { $0 })
            }
        ) { [weak store] message in
            Task { @MainActor in store?.reportNativeError(message) }
        }
        capture = NativeCapture(source: microphone, logger: IOSAudioSource.logger,
                                nowNanoseconds: nowNanoseconds)
        capture.store = store
        playback = NativePlayback(logger: IOSAudioSession.playbackLogger, setSessionActive: {
            try audioSession.setActive($0, for: .playback)
        })
        playback.store = store
        nowPlaying = IOSNowPlayingController(center: mediaCenter ?? IOSSystemMediaCenter(), refreshPosition: { [weak playback] in
            playback?.tick()
        }) { [weak store, weak playback] command in
            store?.send(command)
            playback?.tick()
        }
        interruptionObserver = NotificationToken(
            token: NotificationCenter.default.addObserver(
                forName: AVAudioSession.interruptionNotification, object: AVAudioSession.sharedInstance(), queue: .main
            ) { [weak playback] notification in
                guard notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt ==
                    AVAudioSession.InterruptionType.began.rawValue else { return }
                MainActor.assumeIsolated { playback?.interrupt() }
            }
        )
        dayChangedObserver = NotificationToken(
            token: NotificationCenter.default.addObserver(
                forName: .NSCalendarDayChanged, object: nil, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.handleCalendarDayChanged() }
            }
        )
        store.bridgeActions = actions
        store.bridgeActions.resumeMicrophone = { [weak capture] in capture?.resume() }
        store.bridgeActions.requestBleScan = { [weak bridge] in bridge?.requestScan() }
        store.bridgeActions.flushBleOutbound = { [weak bridge] in bridge?.flushOutboundFrames() }
        store.bridgeActions.flushInboxOutbox = { [weak self] in self?.flushInboxOutboxNow() }
        store.onBeforeDestroySession = { [weak self] handle in
            self?.wakeupScheduler.detach(handle: handle)
        }
        store.onRuntimeStateMutated = { [weak self] in
            self?.handleRuntimeStateMutated()
        }
        store.onSnapshotChanged = { [weak self] snapshot in
            guard let self else { return }
            if snapshot.capture.selectionMode != "active" {
                let nextStudio = snapshot.capture
                self.idleCaptureStudio.withLock { $0 = nextStudio }
            }
            nowPlaying.sync(snapshot)
            self.bluetoothBridge.syncWithRuntimeDevice(snapshot.device)
            self.bluetoothBridge.flushOutboundFrames()
            self.localTranscription.apply(prepareRequestSeq: snapshot.speech.prepareRequestSeq)
            self.flushPendingInboxOutboxIfNeeded(snapshot.inboxSync)
            self.djiVolumeImporter.onSnapshotChanged(snapshot)
            guard !self.isTicking else { return }
            rescheduleWakeup()
        }
        if allowsLocalSpeech { localTranscription.store = store }
        nowPlaying.sync(store.snapshot)
        flushPendingInboxOutboxIfNeeded(store.snapshot.inboxSync)
        bridge.setSceneInBackground(scenePhase != .active)
        if allowsCoreBluetooth {
            bridge.restoreCentralIfNeeded(restoreIdentifiers: restoreIdentifiers)
        }
        bridge.activateHost(allowsCoreBluetooth: allowsCoreBluetooth)
        wakeupScheduler.attach(handle: store.handle) { [weak self] in
            self?.tick()
        }
        rescheduleWakeup()
    }

    func setScenePhase(_ phase: ScenePhase) {
        scenePhase = phase
        bluetoothBridge.setSceneInBackground(phase != .active)
        store.setUISlicesActive(phase == .active)
        playback.tick()
        if phase == .active {
            flushPendingInboxOutboxIfNeeded(store.snapshot.inboxSync, ignoreBackoff: true)
        }
        rescheduleWakeup()
    }

    nonisolated static func resolveMicrophoneRoute(
        inputID: String,
        studio: CaptureStudioSnapshot
    ) -> IOSMicrophoneRoutePreference {
        guard !inputID.isEmpty else { return .builtInDefault }
        if studio.inputs.first(where: { $0.id == inputID })?.transport == "bluetooth" {
            if studio.selectionMode == "manual", studio.selectedInputId == inputID {
                return .explicitBluetoothHFP(uid: inputID)
            }
            return .builtInDefault
        }
        return .explicitNonBluetooth(uid: inputID)
    }

    private var isHostStreamingActive: Bool {
        capture.isActive
            || playback.isActive
            || localTranscription.isActive
            || store.snapshot.device.isActivelyStreaming
    }

    private func handleRuntimeStateMutated() {
        guard !isTicking else { return }
        rescheduleWakeup()
    }

    private func flushInboxOutboxNow() {
        flushPendingInboxOutboxIfNeeded(store.snapshot.inboxSync, ignoreBackoff: true)
    }

    private func flushPendingInboxOutboxIfNeeded(_ inboxSync: InboxSyncSnapshot, ignoreBackoff: Bool = false) {
        guard inboxSync.enabled, !inboxSync.outboxPendingFiles.isEmpty else {
            inboxSyncBridge.clearSettledOutboxState()
            return
        }
        inboxSyncBridge.flushPendingOutboxInBackground(
            snapshot: inboxSync,
            store: store,
            invalidTaskID: UIBackgroundTaskIdentifier.invalid,
            beginBackgroundTask: beginBackgroundTask,
            endBackgroundTask: endBackgroundTask,
            ignoreBackoff: ignoreBackoff
        )
    }

    private func handleCalendarDayChanged() {
        guard scenePhase == .active || store.lifecycle?.keepAwake == true else { return }
        tick()
    }

    private func rescheduleWakeup() {
        let keepAwake = store.lifecycle?.keepAwake == true
        let saving = store.snapshot.activeCapture?.phase == "saving"
        updateBackgroundTask(needed: saving || (scenePhase != .active && keepAwake))
        if UIApplication.shared.isIdleTimerDisabled != keepAwake {
            UIApplication.shared.isIdleTimerDisabled = keepAwake
        }
        let suspendWhenIdle = scenePhase != .active && !keepAwake
        let streamingActive = !suspendWhenIdle && isHostStreamingActive
        wakeupScheduler.reschedule(
            handle: store.handle,
            streamingActive: streamingActive,
            suspendWhenIdle: suspendWhenIdle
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

    private func tick() {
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
        store.pollTimersAsync(elapsedMs: elapsed)
        capture.apply()
        localTranscription.apply()
        playback.tick()
        store.bridgeActions.flushBleOutbound()
    }

    private func updateBackgroundTask(needed: Bool) {
        guard needed else {
            backgroundInterval = nil
            finishBackgroundTask()
            return
        }
        guard backgroundInterval == nil else { return }
        let interval = UUID()
        backgroundInterval = interval
        backgroundTask = beginBackgroundTask("KoeSaveRecording") { [weak self] in
            guard let self, self.backgroundInterval == interval else { return }
            self.store.diagnostics.warning(
                category: "ios_host",
                event: "background_task_expired",
                detail: "background save task expired before completion",
                errorCode: "background_task_expired"
            )
            self.finishBackgroundTask()
        }
        if backgroundTask == .invalid {
            store.diagnostics.warning(
                category: "ios_host",
                event: "background_task_denied",
                detail: "system denied KoeSaveRecording background task grant",
                errorCode: "background_task_denied"
            )
        }
    }

    private func finishBackgroundTask() {
        guard backgroundTask != .invalid else { return }
        let task = backgroundTask
        backgroundTask = .invalid
        endBackgroundTask(task)
    }

    func shutdown() {
        lastTick = nil
        djiVolumeImporter.interrupt()
        inboxSyncBridge.stop()
        updateBackgroundTask(needed: false)
        wakeupScheduler.detach(handle: store.handle)
        store.onRuntimeStateMutated = nil
        store.onBeforeDestroySession = nil
        store.onSnapshotChanged = nil
        dayChangedObserver = nil
        nowPlaying.shutdown()
        bluetoothBridge.shutdown()
        interruptionObserver = nil
        playback.stop()
        localTranscription.shutdown()
        capture.shutdown()
        store.bridgeActions = HostBridgeActions()
        UIApplication.shared.isIdleTimerDisabled = false
    }
}
