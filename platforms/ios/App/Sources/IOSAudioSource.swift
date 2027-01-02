import AVFoundation
import KoeAppleCore
import os

enum IOSCaptureState: Equatable, Sendable {
    case idle
    case running
    case interruptedPaused
    case stopped
}

enum IOSMicrophoneRoutePreference: Equatable, Sendable {
    case builtInDefault
    case explicitNonBluetooth(uid: String)
    case explicitBluetoothHFP(uid: String)

    var allowBluetoothHFP: Bool {
        if case .explicitBluetoothHFP = self { return true }
        return false
    }

    var preferredInputUID: String? {
        switch self {
        case .builtInDefault: nil
        case .explicitNonBluetooth(let uid), .explicitBluetoothHFP(let uid): uid
        }
    }
}

protocol IOSCaptureAudioSessionProxy: Sendable {
    var notificationObject: AnyObject? { get }
    func currentInputUID() -> String?
    func setPreferredInput(uid: String?) throws
}

struct SystemIOSCaptureAudioSessionProxy: IOSCaptureAudioSessionProxy {
    var notificationObject: AnyObject? { AVAudioSession.sharedInstance() }

    func currentInputUID() -> String? {
        AVAudioSession.sharedInstance().currentRoute.inputs.first?.uid
    }

    func setPreferredInput(uid: String?) throws {
        let session = AVAudioSession.sharedInstance()
        guard let uid, !uid.isEmpty else {
            try session.setPreferredInput(nil)
            return
        }
        guard let preferred = session.availableInputs?.first(where: { $0.uid == uid }) else {
            throw CaptureError("所选输入设备已不可用，请重新选择。")
        }
        try session.setPreferredInput(preferred)
    }
}

protocol IOSCaptureEngine: AnyObject {
    var notificationObject: AnyObject? { get }
    var isRunning: Bool { get }
    func prepareSampleRate(expectedSampleRate: UInt32?) throws -> UInt32
    func installTap(
        sampleRate: UInt32,
        onBuffer: @escaping @Sendable (CapturedPCM) -> Void,
        onError: @escaping @Sendable (String) -> Void
    )
    func removeTap()
    func start() throws
    func pause()
    func stop()
}

final class SystemIOSCaptureEngine: IOSCaptureEngine {
    private let engine = AVAudioEngine()
    var notificationObject: AnyObject? { engine }
    var isRunning: Bool { engine.isRunning }

    func prepareSampleRate(expectedSampleRate: UInt32?) throws -> UInt32 {
        let format = engine.inputNode.inputFormat(forBus: 0)
        return try CapturedPCM.sampleRate(for: format, expectedSampleRate: expectedSampleRate)
    }

    func installTap(
        sampleRate: UInt32,
        onBuffer: @escaping @Sendable (CapturedPCM) -> Void,
        onError: @escaping @Sendable (String) -> Void
    ) {
        let node = engine.inputNode
        let format = node.inputFormat(forBus: 0)
        node.removeTap(onBus: 0)
        node.installTap(onBus: 0, bufferSize: 1024, format: format) { buffer, when in
            do {
                onBuffer(try CapturedPCM.capture(buffer, when: when, expectedSampleRate: sampleRate))
            } catch {
                onError(error.localizedDescription)
            }
        }
    }

    func removeTap() {
        engine.inputNode.removeTap(onBus: 0)
    }

    func start() throws {
        try engine.start()
    }

    func pause() {
        engine.pause()
    }

    func stop() {
        engine.stop()
    }
}

// Excludes interrupted wall-clock gaps so resumed PCM stays contiguous on Rust's active-time clock.
private final class CaptureTimestampRebaser: Sendable {
    private struct State: Sendable {
        var lastCapturedEndNs: UInt64?
        var totalInterruptedPauseNs: UInt64 = 0
        var interruptedBeganNs: UInt64?
        var awaitingResumedTimestamp = false
    }

    private let rate: UInt32
    private let state = OSAllocatedUnfairLock<State>(initialState: State())

    init(rate: UInt32) {
        self.rate = rate
    }

    func markInterrupted(at nowNs: UInt64?) {
        state.withLock { state in
            if state.interruptedBeganNs == nil {
                state.interruptedBeganNs = nowNs
            }
        }
    }

    func markResumed() {
        state.withLock { $0.awaitingResumedTimestamp = true }
    }

    func adjust(_ pcm: CapturedPCM) -> CapturedPCM {
        let sampleSpanNs = UInt64(pcm.samples.count) * 1_000_000_000 / UInt64(max(1, rate))
        let adjustedStart = state.withLock { state -> UInt64 in
            if state.awaitingResumedTimestamp {
                state.awaitingResumedTimestamp = false
                if let lastEnd = state.lastCapturedEndNs {
                    if pcm.capturedStartNs > lastEnd {
                        state.totalInterruptedPauseNs = pcm.capturedStartNs - lastEnd
                    }
                } else if let beganNs = state.interruptedBeganNs, pcm.capturedStartNs > beganNs {
                    state.totalInterruptedPauseNs &+= (pcm.capturedStartNs - beganNs)
                }
                state.interruptedBeganNs = nil
            }
            let shifted = pcm.capturedStartNs >= state.totalInterruptedPauseNs
                ? pcm.capturedStartNs - state.totalInterruptedPauseNs
                : (state.lastCapturedEndNs ?? 0)
            state.lastCapturedEndNs = shifted &+ sampleSpanNs
            return shifted
        }
        return CapturedPCM(samples: pcm.samples, capturedStartNs: adjustedStart)
    }
}

final class IOSAudioSource: MicrophoneSource, @unchecked Sendable {
    static let logger = Logger(subsystem: "com.semanticcraft.koe.ios", category: "capture")

    private struct ActiveSession {
        let preferredInputUID: String?
        let sampleRate: UInt32
        var currentInputUID: String
        let rebaser: CaptureTimestampRebaser
        let receive: @Sendable (CapturedPCM) -> Void
        let failed: @Sendable (String) -> Void
    }

    private struct DetachedResources {
        let fence: AudioCallbackFence?
        let engine: (any IOSCaptureEngine)?
    }

    private let audioSession: IOSAudioSession
    private let sessionProxy: any IOSCaptureAudioSessionProxy
    private let center: NotificationCenter
    private let makeEngine: @Sendable () -> any IOSCaptureEngine
    private let resolveRoute: @Sendable (String) -> IOSMicrophoneRoutePreference
    private let nowNanoseconds: @Sendable () throws -> UInt64
    private let reportError: @Sendable (String) -> Void

    // Never hold lifecycleLock across AVAudioSession/AVAudioEngine/callback calls to prevent synchronous notification deadlocks.
    private let lifecycleLock = NSLock()
    private var state: IOSCaptureState = .idle
    private var lifecycleGeneration: UInt64 = 0
    private var isResuming = false
    private var engine: (any IOSCaptureEngine)?
    private var fence: AudioCallbackFence?
    private var activeSession: ActiveSession?
    private var needsEngineReconfigure = false
    private var sessionTokens: [NSObjectProtocol] = []
    private var engineToken: NSObjectProtocol?

    var captureState: IOSCaptureState {
        lifecycleLock.lock()
        defer { lifecycleLock.unlock() }
        return state
    }

    init(
        audioSession: IOSAudioSession,
        sessionProxy: any IOSCaptureAudioSessionProxy = SystemIOSCaptureAudioSessionProxy(),
        center: NotificationCenter = .default,
        makeEngine: @escaping @Sendable () -> any IOSCaptureEngine = { SystemIOSCaptureEngine() },
        resolveRoute: @escaping @Sendable (String) -> IOSMicrophoneRoutePreference = { inputID in
            inputID.isEmpty ? .builtInDefault : .explicitNonBluetooth(uid: inputID)
        },
        nowNanoseconds: @escaping @Sendable () throws -> UInt64 = { try HostAudioClock.nowNanoseconds() },
        reportError: @escaping @Sendable (String) -> Void
    ) {
        self.audioSession = audioSession
        self.sessionProxy = sessionProxy
        self.center = center
        self.makeEngine = makeEngine
        self.resolveRoute = resolveRoute
        self.nowNanoseconds = nowNanoseconds
        self.reportError = reportError
    }

    func requestPermission(_ completion: @escaping @Sendable (Bool) -> Void) {
        AVAudioApplication.requestRecordPermission(completionHandler: completion)
    }

    func start(
        inputID: String,
        expectedSampleRate: UInt32?,
        receive: @escaping @Sendable (CapturedPCM) -> Void,
        failed: @escaping @Sendable (String) -> Void
    ) throws -> UInt32 {
        stop()
        let route = resolveRoute(inputID)
        try audioSession.setActive(true, for: .microphone, allowBluetoothHFP: route.allowBluetoothHFP)
        var startedEngine: (any IOSCaptureEngine)?
        var startedFence: AudioCallbackFence?
        do {
            try sessionProxy.setPreferredInput(uid: route.preferredInputUID)
            guard let inputUID = sessionProxy.currentInputUID(),
                  route.preferredInputUID == nil || inputUID == route.preferredInputUID else {
                throw CaptureError("所选输入设备未接通，请检查麦克风。")
            }

            let newEngine = makeEngine()
            startedEngine = newEngine
            let rate = try newEngine.prepareSampleRate(expectedSampleRate: expectedSampleRate)
            let session = ActiveSession(
                preferredInputUID: route.preferredInputUID,
                sampleRate: rate,
                currentInputUID: inputUID,
                rebaser: CaptureTimestampRebaser(rate: rate),
                receive: receive,
                failed: failed
            )
            let newFence = try startEngine(newEngine, active: session)
            startedFence = newFence

            lifecycleLock.lock()
            lifecycleGeneration &+= 1
            engine = newEngine
            fence = newFence
            activeSession = session
            isResuming = false
            needsEngineReconfigure = false
            installSessionObserversLocked()
            observeConfigurationLocked(of: newEngine)
            state = .running
            lifecycleLock.unlock()
            return rate
        } catch {
            HostDiagnosticLog.shared.error(category: "ios_capture", event: "engine_start_failed", error: error)
            startedFence?.closeAndWait()
            startedEngine?.stop()
            startedEngine?.removeTap()
            stop()
            throw error
        }
    }

    func stop() {
        lifecycleLock.lock()
        let resources = detachStateLocked(nextState: .stopped)
        lifecycleLock.unlock()
        finishTeardown(resources)
        deactivateMicrophoneSession()
    }

    deinit { stop() }

    private func installSessionObserversLocked() {
        sessionTokens.forEach(center.removeObserver)
        sessionTokens.removeAll()
        let object = sessionProxy.notificationObject
        sessionTokens.append(center.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: object,
            queue: nil
        ) { [weak self] notification in
            self?.handleInterruption(notification)
        })
        sessionTokens.append(center.addObserver(
            forName: AVAudioSession.routeChangeNotification,
            object: object,
            queue: nil
        ) { [weak self] _ in
            self?.handleRouteChange()
        })
    }

    private func observeConfigurationLocked(of target: any IOSCaptureEngine) {
        if let token = engineToken {
            center.removeObserver(token)
            engineToken = nil
        }
        guard let object = target.notificationObject else { return }
        let identity = ObjectIdentifier(target)
        engineToken = center.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: object,
            queue: nil
        ) { [weak self] _ in
            self?.handleConfigurationChange(for: identity)
        }
    }

    private func handleInterruption(_ notification: Notification) {
        guard let rawType = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
              let type = AVAudioSession.InterruptionType(rawValue: rawType) else { return }
        switch type {
        case .began:
            handleInterruptionBegan()
        case .ended:
            let rawOptions = notification.userInfo?[AVAudioSessionInterruptionOptionKey] as? UInt ?? 0
            let shouldResume = AVAudioSession.InterruptionOptions(rawValue: rawOptions).contains(.shouldResume)
            handleInterruptionEnded(shouldResume: shouldResume)
        @unknown default:
            break
        }
    }

    private func handleInterruptionBegan() {
        lifecycleLock.lock()
        if isResuming {
            lifecycleGeneration &+= 1
            isResuming = false
            needsEngineReconfigure = false
            activeSession?.rebaser.markInterrupted(at: try? nowNanoseconds())
            lifecycleLock.unlock()
            return
        }
        guard state == .running, let active = activeSession else {
            lifecycleLock.unlock()
            return
        }
        state = .interruptedPaused
        lifecycleGeneration &+= 1
        needsEngineReconfigure = false
        active.rebaser.markInterrupted(at: try? nowNanoseconds())
        let fenceToClose = fence
        fence = nil
        let engineToPause = engine
        lifecycleLock.unlock()

        fenceToClose?.closeAndWait()
        engineToPause?.pause()
        Self.logger.info("Microphone capture paused for audio session interruption")
    }

    private func handleInterruptionEnded(shouldResume: Bool) {
        lifecycleLock.lock()
        guard state == .interruptedPaused, !isResuming, let active = activeSession else {
            lifecycleLock.unlock()
            return
        }
        guard shouldResume else {
            let failed = active.failed
            let resources = detachStateLocked(nextState: .stopped)
            lifecycleLock.unlock()
            finishTeardown(resources)
            deactivateMicrophoneSession()
            failed("麦克风采集被系统中断，已停止并保留此前收到的音频。")
            return
        }
        isResuming = true
        lifecycleGeneration &+= 1
        let resumeGen = lifecycleGeneration
        let existingEngine = needsEngineReconfigure ? nil : engine
        needsEngineReconfigure = false
        lifecycleLock.unlock()

        do {
            try audioSession.reactivate(for: .microphone)
            try sessionProxy.setPreferredInput(uid: active.preferredInputUID)
            guard let resumedUID = sessionProxy.currentInputUID(),
                  active.preferredInputUID == nil || resumedUID == active.preferredInputUID else {
                throw CaptureError("所选输入设备未接通，请检查麦克风。")
            }

            let (startedEngine, startedFence, didRebuild) = try startResumedEngine(
                existingEngine: existingEngine,
                active: active
            )

            lifecycleLock.lock()
            guard lifecycleGeneration == resumeGen, state == .interruptedPaused, isResuming else {
                let keepPaused = (state == .interruptedPaused)
                lifecycleLock.unlock()
                startedFence.closeAndWait()
                if keepPaused {
                    startedEngine.pause()
                } else {
                    startedEngine.stop()
                    startedEngine.removeTap()
                }
                return
            }
            var updatedActive = active
            updatedActive.currentInputUID = resumedUID
            activeSession = updatedActive
            fence = startedFence
            let replacedEngine = didRebuild ? engine : nil
            if didRebuild {
                engine = startedEngine
                observeConfigurationLocked(of: startedEngine)
            }
            state = .running
            isResuming = false
            needsEngineReconfigure = false
            lifecycleLock.unlock()

            if let replacedEngine, replacedEngine !== startedEngine {
                replacedEngine.stop()
                replacedEngine.removeTap()
            }
            Self.logger.info("Microphone capture resumed after audio session interruption")
        } catch {
            HostDiagnosticLog.shared.error(
                category: "ios_capture",
                event: "interruption_resume_failed",
                error: error
            )
            lifecycleLock.lock()
            guard lifecycleGeneration == resumeGen, state == .interruptedPaused, isResuming else {
                lifecycleLock.unlock()
                return
            }
            let failed = active.failed
            let resources = detachStateLocked(nextState: .stopped)
            lifecycleLock.unlock()
            finishTeardown(resources)
            deactivateMicrophoneSession()
            failed("音频中断结束后恢复采集失败：\(error.localizedDescription)")
        }
    }

    private func handleRouteChange() {
        let currentUID = sessionProxy.currentInputUID()
        var failure: (@Sendable (String) -> Void, String)?
        var resources: DetachedResources?

        lifecycleLock.lock()
        switch state {
        case .interruptedPaused:
            if !isResuming {
                needsEngineReconfigure = true
            }
        case .running:
            if let active = activeSession, currentUID != active.currentInputUID {
                let failed = active.failed
                resources = detachStateLocked(nextState: .stopped)
                failure = (failed, "麦克风输入设备发生变化，已停止并保留此前收到的音频。")
            }
        case .idle, .stopped:
            break
        }
        lifecycleLock.unlock()

        if let resources { finishTeardown(resources) }
        if let (notify, message) = failure {
            deactivateMicrophoneSession()
            notify(message)
        }
    }

    private func handleConfigurationChange(for identity: ObjectIdentifier) {
        let current = lifecycleLock.withLock { engine }
        guard let observedEngine = current, ObjectIdentifier(observedEngine) == identity else { return }
        let running = observedEngine.isRunning
        var failure: (@Sendable (String) -> Void, String)?
        var resources: DetachedResources?

        lifecycleLock.lock()
        guard engine === observedEngine else {
            lifecycleLock.unlock()
            return
        }
        switch state {
        case .interruptedPaused:
            if !isResuming {
                needsEngineReconfigure = true
            }
        case .running:
            if !running, let active = activeSession {
                let failed = active.failed
                resources = detachStateLocked(nextState: .stopped)
                failure = (failed, "音频硬件配置改变，已停止采集并保留此前收到的音频。")
            }
        case .idle, .stopped:
            break
        }
        lifecycleLock.unlock()

        if let resources { finishTeardown(resources) }
        if let (notify, message) = failure {
            deactivateMicrophoneSession()
            notify(message)
        }
    }

    private func startResumedEngine(
        existingEngine: (any IOSCaptureEngine)?,
        active: ActiveSession
    ) throws -> (any IOSCaptureEngine, AudioCallbackFence, Bool) {
        active.rebaser.markResumed()
        if let existingEngine {
            do {
                let resumedFence = try startEngine(existingEngine, active: active)
                return (existingEngine, resumedFence, false)
            } catch {
                HostDiagnosticLog.shared.warning(
                    category: "ios_capture",
                    event: "engine_resume_rebuild",
                    detail: error.localizedDescription
                )
            }
        }
        let rebuilt = makeEngine()
        do {
            let rebuiltFence = try startEngine(rebuilt, active: active)
            return (rebuilt, rebuiltFence, true)
        } catch {
            rebuilt.stop()
            rebuilt.removeTap()
            throw error
        }
    }

    private func startEngine(
        _ target: any IOSCaptureEngine,
        active: ActiveSession
    ) throws -> AudioCallbackFence {
        let rate = try target.prepareSampleRate(expectedSampleRate: active.sampleRate)
        let newFence = AudioCallbackFence()
        target.installTap(
            sampleRate: rate,
            onBuffer: { [newFence, rebaser = active.rebaser, receive = active.receive] pcm in
                guard newFence.enter() else { return }
                defer { newFence.leave() }
                receive(rebaser.adjust(pcm))
            },
            onError: { [newFence, failed = active.failed] message in
                guard newFence.enter() else { return }
                defer { newFence.leave() }
                failed(message)
            }
        )
        do {
            try target.start()
            guard target.isRunning else { throw CaptureError("麦克风采集引擎未能保持运行。") }
            return newFence
        } catch {
            newFence.closeAndWait()
            throw error
        }
    }

    private func detachStateLocked(nextState: IOSCaptureState) -> DetachedResources {
        state = nextState
        lifecycleGeneration &+= 1
        isResuming = false
        activeSession = nil
        needsEngineReconfigure = false
        sessionTokens.forEach(center.removeObserver)
        sessionTokens.removeAll()
        if let token = engineToken {
            center.removeObserver(token)
            engineToken = nil
        }
        let detached = DetachedResources(fence: fence, engine: engine)
        fence = nil
        engine = nil
        return detached
    }

    private func finishTeardown(_ resources: DetachedResources) {
        resources.fence?.closeAndWait()
        resources.engine?.stop()
        resources.engine?.removeTap()
    }

    private func deactivateMicrophoneSession() {
        do {
            try audioSession.setActive(false, for: .microphone)
        } catch {
            HostDiagnosticLog.shared.error(category: "ios_capture", event: "session_deactivate_failed", error: error)
            reportError("停用麦克风音频会话失败：\(error.localizedDescription)")
        }
    }
}
