import AVFoundation
import KoeAppleCore
import os

enum IOSCaptureState: Equatable, Sendable {
    case idle
    case running
    case interruptedPaused
    case stopped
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
        let inputID: String
        let sampleRate: UInt32
        var currentInputUID: String
        let rebaser: CaptureTimestampRebaser
        let receive: @Sendable (CapturedPCM) -> Void
        let failed: @Sendable (String) -> Void
    }

    private let audioSession: IOSAudioSession
    private let sessionProxy: any IOSCaptureAudioSessionProxy
    private let center: NotificationCenter
    private let makeEngine: @Sendable () -> any IOSCaptureEngine
    private let allowsBluetoothHFP: @Sendable (String) -> Bool
    private let nowNanoseconds: @Sendable () throws -> UInt64
    private let reportError: @Sendable (String) -> Void

    private let lifecycleLock = NSLock()
    private var state: IOSCaptureState = .idle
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
        allowsBluetoothHFP: @escaping @Sendable (String) -> Bool = { _ in false },
        nowNanoseconds: @escaping @Sendable () throws -> UInt64 = { try HostAudioClock.nowNanoseconds() },
        reportError: @escaping @Sendable (String) -> Void
    ) {
        self.audioSession = audioSession
        self.sessionProxy = sessionProxy
        self.center = center
        self.makeEngine = makeEngine
        self.allowsBluetoothHFP = allowsBluetoothHFP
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
        let allowHFP = !inputID.isEmpty && allowsBluetoothHFP(inputID)
        try audioSession.setActive(true, for: .microphone, allowBluetoothHFP: allowHFP)
        do {
            try sessionProxy.setPreferredInput(uid: inputID.isEmpty ? nil : inputID)
            guard let inputUID = sessionProxy.currentInputUID(),
                  inputID.isEmpty || inputUID == inputID else {
                throw CaptureError("所选输入设备未接通，请检查麦克风。")
            }

            lifecycleLock.lock()
            let startedRate: UInt32
            do {
                let newEngine = makeEngine()
                let rate = try newEngine.prepareSampleRate(expectedSampleRate: expectedSampleRate)
                let session = ActiveSession(
                    inputID: inputID,
                    sampleRate: rate,
                    currentInputUID: inputUID,
                    rebaser: CaptureTimestampRebaser(rate: rate),
                    receive: receive,
                    failed: failed
                )
                engine = newEngine
                activeSession = session
                needsEngineReconfigure = false
                try startEngineLocked(newEngine, active: session)
                installSessionObserversLocked()
                observeConfigurationLocked(of: newEngine)
                state = .running
                startedRate = rate
            } catch {
                teardownLocked(nextState: .stopped)
                lifecycleLock.unlock()
                throw error
            }
            lifecycleLock.unlock()
            return startedRate
        } catch {
            HostDiagnosticLog.shared.error(category: "ios_capture", event: "engine_start_failed", error: error)
            stop()
            throw error
        }
    }

    func stop() {
        lifecycleLock.lock()
        teardownLocked(nextState: .stopped)
        lifecycleLock.unlock()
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
        engineToken = center.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: object,
            queue: nil
        ) { [weak self, weak target] _ in
            guard let target else { return }
            self?.handleConfigurationChange(for: target)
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
        guard state == .running, let active = activeSession else {
            lifecycleLock.unlock()
            return
        }
        state = .interruptedPaused
        needsEngineReconfigure = false
        active.rebaser.markInterrupted(at: try? nowNanoseconds())
        fence?.closeAndWait()
        fence = nil
        engine?.pause()
        lifecycleLock.unlock()
        Self.logger.info("Microphone capture paused for audio session interruption")
    }

    private func handleInterruptionEnded(shouldResume: Bool) {
        lifecycleLock.lock()
        guard state == .interruptedPaused, var active = activeSession else {
            lifecycleLock.unlock()
            return
        }
        guard shouldResume else {
            let failed = active.failed
            teardownLocked(nextState: .stopped)
            lifecycleLock.unlock()
            deactivateMicrophoneSession()
            failed("麦克风采集被系统中断，已停止并保留此前收到的音频。")
            return
        }
        do {
            try audioSession.reactivate(for: .microphone)
            try sessionProxy.setPreferredInput(uid: active.inputID.isEmpty ? nil : active.inputID)
            guard let resumedUID = sessionProxy.currentInputUID(),
                  active.inputID.isEmpty || resumedUID == active.inputID else {
                throw CaptureError("所选输入设备未接通，请检查麦克风。")
            }
            active.currentInputUID = resumedUID
            activeSession = active
            try restartEngineLocked(for: active)
            state = .running
            lifecycleLock.unlock()
            Self.logger.info("Microphone capture resumed after audio session interruption")
        } catch {
            HostDiagnosticLog.shared.error(
                category: "ios_capture",
                event: "interruption_resume_failed",
                error: error
            )
            let failed = active.failed
            teardownLocked(nextState: .stopped)
            lifecycleLock.unlock()
            deactivateMicrophoneSession()
            failed("音频中断结束后恢复采集失败：\(error.localizedDescription)")
        }
    }

    private func handleRouteChange() {
        var failure: (@Sendable (String) -> Void, String)?

        lifecycleLock.lock()
        switch state {
        case .interruptedPaused:
            needsEngineReconfigure = true
        case .running:
            if let active = activeSession, sessionProxy.currentInputUID() != active.currentInputUID {
                let failed = active.failed
                teardownLocked(nextState: .stopped)
                failure = (failed, "麦克风输入设备发生变化，已停止并保留此前收到的音频。")
            }
        case .idle, .stopped:
            break
        }
        lifecycleLock.unlock()

        if let (notify, message) = failure {
            deactivateMicrophoneSession()
            notify(message)
        }
    }

    private func handleConfigurationChange(for observedEngine: any IOSCaptureEngine) {
        var failure: (@Sendable (String) -> Void, String)?

        lifecycleLock.lock()
        guard engine === observedEngine else {
            lifecycleLock.unlock()
            return
        }
        switch state {
        case .interruptedPaused:
            needsEngineReconfigure = true
        case .running:
            if !observedEngine.isRunning, let active = activeSession {
                let failed = active.failed
                teardownLocked(nextState: .stopped)
                failure = (failed, "音频硬件配置改变，已停止采集并保留此前收到的音频。")
            }
        case .idle, .stopped:
            break
        }
        lifecycleLock.unlock()

        if let (notify, message) = failure {
            deactivateMicrophoneSession()
            notify(message)
        }
    }

    private func restartEngineLocked(for active: ActiveSession) throws {
        active.rebaser.markResumed()
        if !needsEngineReconfigure, let existing = engine {
            do {
                try startEngineLocked(existing, active: active)
                needsEngineReconfigure = false
                return
            } catch {
                HostDiagnosticLog.shared.warning(
                    category: "ios_capture",
                    event: "engine_resume_rebuild",
                    detail: error.localizedDescription
                )
            }
        }
        let rebuilt = replaceEngineLocked()
        try startEngineLocked(rebuilt, active: active)
        needsEngineReconfigure = false
    }

    private func replaceEngineLocked() -> any IOSCaptureEngine {
        if let token = engineToken {
            center.removeObserver(token)
            engineToken = nil
        }
        fence?.closeAndWait()
        fence = nil
        engine?.stop()
        engine?.removeTap()
        let replacement = makeEngine()
        engine = replacement
        observeConfigurationLocked(of: replacement)
        return replacement
    }

    private func startEngineLocked(_ target: any IOSCaptureEngine, active: ActiveSession) throws {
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
        fence = newFence
        try target.start()
        guard target.isRunning else { throw CaptureError("麦克风采集引擎未能保持运行。") }
    }

    private func teardownLocked(nextState: IOSCaptureState) {
        state = nextState
        activeSession = nil
        needsEngineReconfigure = false
        sessionTokens.forEach(center.removeObserver)
        sessionTokens.removeAll()
        if let token = engineToken {
            center.removeObserver(token)
            engineToken = nil
        }
        fence?.closeAndWait()
        fence = nil
        engine?.stop()
        engine?.removeTap()
        engine = nil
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
