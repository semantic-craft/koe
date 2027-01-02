import AVFAudio
import KoeAppleCore
import os
import XCTest
@testable import KoeiOSApp

final class FakeCaptureEngine: IOSCaptureEngine, @unchecked Sendable {
    private let lock = NSLock()
    let notificationToken = NSObject()
    var notificationObject: AnyObject? { notificationToken }
    var sampleRate: UInt32 = 16_000
    var failStartError: Error?
    var onStartHook: (@Sendable (FakeCaptureEngine) -> Void)?
    private var _isRunning = false
    private var _startCount = 0
    private var _pauseCount = 0
    private var _stopCount = 0
    private var _tapInstallCount = 0
    private var _onBuffer: (@Sendable (CapturedPCM) -> Void)?

    var isRunning: Bool {
        lock.lock()
        defer { lock.unlock() }
        return _isRunning
    }

    var startCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return _startCount
    }

    var pauseCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return _pauseCount
    }

    var stopCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return _stopCount
    }

    var tapInstallCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return _tapInstallCount
    }

    var onBuffer: (@Sendable (CapturedPCM) -> Void)? {
        lock.lock()
        defer { lock.unlock() }
        return _onBuffer
    }

    func setRunning(_ running: Bool) {
        lock.lock()
        _isRunning = running
        lock.unlock()
    }

    func prepareSampleRate(expectedSampleRate: UInt32?) throws -> UInt32 {
        if let expectedSampleRate, expectedSampleRate != sampleRate {
            throw CaptureError("麦克风采样率发生变化，已保留此前收到的音频。")
        }
        return sampleRate
    }

    func installTap(
        sampleRate: UInt32,
        onBuffer: @escaping @Sendable (CapturedPCM) -> Void,
        onError: @escaping @Sendable (String) -> Void
    ) {
        lock.lock()
        _tapInstallCount += 1
        _onBuffer = onBuffer
        lock.unlock()
    }

    func removeTap() {
        lock.lock()
        _onBuffer = nil
        lock.unlock()
    }

    func start() throws {
        let hook: (@Sendable (FakeCaptureEngine) -> Void)?
        lock.lock()
        _startCount += 1
        if let error = failStartError {
            _isRunning = false
            lock.unlock()
            throw error
        }
        _isRunning = true
        hook = onStartHook
        lock.unlock()
        hook?(self)
    }

    func pause() {
        lock.lock()
        _pauseCount += 1
        _isRunning = false
        lock.unlock()
    }

    func stop() {
        lock.lock()
        _stopCount += 1
        _isRunning = false
        lock.unlock()
    }
}

final class FakeCaptureAudioSessionProxy: IOSCaptureAudioSessionProxy, @unchecked Sendable {
    private let lock = NSLock()
    private var _currentUID: String? = "phone"
    private var _availableUIDs: Set<String> = ["phone"]
    private var _preferredUIDs: [String?] = []
    private var _onSetPreferredInput: (@Sendable (String?) -> Void)?

    var notificationObject: AnyObject? { AVAudioSession.sharedInstance() }

    var onSetPreferredInput: (@Sendable (String?) -> Void)? {
        get {
            lock.lock()
            defer { lock.unlock() }
            return _onSetPreferredInput
        }
        set {
            lock.lock()
            _onSetPreferredInput = newValue
            lock.unlock()
        }
    }

    var currentUID: String? {
        get {
            lock.lock()
            defer { lock.unlock() }
            return _currentUID
        }
        set {
            lock.lock()
            _currentUID = newValue
            if let newValue { _availableUIDs.insert(newValue) }
            lock.unlock()
        }
    }

    var availableUIDs: Set<String> {
        get {
            lock.lock()
            defer { lock.unlock() }
            return _availableUIDs
        }
        set {
            lock.lock()
            _availableUIDs = newValue
            lock.unlock()
        }
    }

    var preferredUIDs: [String?] {
        lock.lock()
        defer { lock.unlock() }
        return _preferredUIDs
    }

    func currentInputUID() -> String? { currentUID }

    func setPreferredInput(uid: String?) throws {
        let hook: (@Sendable (String?) -> Void)?
        lock.lock()
        if let uid, !uid.isEmpty, !_availableUIDs.contains(uid) {
            lock.unlock()
            throw CaptureError("所选输入设备已不可用，请重新选择。")
        }
        _preferredUIDs.append(uid)
        if let uid, !uid.isEmpty {
            _currentUID = uid
        } else {
            _currentUID = "phone"
        }
        hook = _onSetPreferredInput
        lock.unlock()
        hook?(uid)
    }
}

final class TestMicrophone: MicrophoneSource, @unchecked Sendable {
    var permission: Bool? = true
    var clockNs: UInt64 = 1_000_000_000
    var inputUID: String {
        get { sessionProxy.currentUID ?? "" }
        set { sessionProxy.currentUID = newValue }
    }
    let center = NotificationCenter()
    let sessionProxy = FakeCaptureAudioSessionProxy()
    let recordedCategoryOptions = OSAllocatedUnfairLock<[(AVAudioSession.Category, AVAudioSession.CategoryOptions)]>(initialState: [])
    let recordedActivations = OSAllocatedUnfairLock<[Bool]>(initialState: [])
    let createdEngines = OSAllocatedUnfairLock<[FakeCaptureEngine]>(initialState: [])
    let failAllStarts = OSAllocatedUnfairLock<Error?>(initialState: nil)
    private let resolveRoute: @Sendable (String) -> IOSMicrophoneRoutePreference
    private var audioSource: IOSAudioSource?

    var activeEngine: FakeCaptureEngine? { createdEngines.withLock { $0.last } }
    var engineNotificationObject: AnyObject? { activeEngine?.notificationObject }
    var captureState: IOSCaptureState { audioSource?.captureState ?? .idle }
    var receive: (@Sendable (CapturedPCM) -> Void)? { activeEngine?.onBuffer }

    init(
        resolveRoute: @escaping @Sendable (String) -> IOSMicrophoneRoutePreference = { inputID in
            inputID.isEmpty ? .builtInDefault : .explicitNonBluetooth(uid: inputID)
        }
    ) {
        self.resolveRoute = resolveRoute
    }

    func requestPermission(_ completion: @escaping @Sendable (Bool) -> Void) {
        if let permission { completion(permission) }
    }

    func start(inputID: String, expectedSampleRate: UInt32?, receive: @escaping @Sendable (CapturedPCM) -> Void,
               failed: @escaping @Sendable (String) -> Void) throws -> UInt32 {
        let session = IOSAudioSession(
            setCategory: { [recordedCategoryOptions] category, _, options in
                recordedCategoryOptions.withLock { $0.append((category, options)) }
            },
            setActive: { [recordedActivations] active in
                recordedActivations.withLock { $0.append(active) }
            }
        )
        let source = IOSAudioSource(
            audioSession: session,
            sessionProxy: sessionProxy,
            center: center,
            makeEngine: { [createdEngines, failAllStarts] in
                let engine = FakeCaptureEngine()
                engine.failStartError = failAllStarts.withLock { $0 }
                createdEngines.withLock { $0.append(engine) }
                return engine
            },
            resolveRoute: resolveRoute,
            nowNanoseconds: { [weak self] in self?.clockNs ?? 0 },
            reportError: { _ in }
        )
        audioSource = source
        return try source.start(
            inputID: inputID,
            expectedSampleRate: expectedSampleRate,
            receive: receive,
            failed: failed
        )
    }

    func stop() {
        audioSource?.stop()
    }
}

@MainActor
final class IOSMicrophoneCaptureTests: XCTestCase {
    private func fixture(recognizer: (any LocalSpeechRecognizer)? = nil, _ body: (HostSessionStore, TestMicrophone, URL) async throws -> Void) async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        addTeardownBlock { try FileManager.default.removeItem(at: root) }
        let store = HostSessionStore(workspacePath: root.path, credentials: NativeCredentialsiOS(forceIsolated: true))
        let source = TestMicrophone()
        let coordinator = IOSHostCoordinator(store: store, actions: HostBridgeActions(),
                                             source: source, allowsCoreBluetooth: false, recognizer: recognizer,
                                             allowsLocalSpeech: recognizer != nil, nowNanoseconds: { source.clockNs })
        coordinator.setScenePhase(.active)
        defer { coordinator.shutdown(); store.shutdown() }
        try await body(store, source, root)
    }

    private func waitFor(_ message: String, file: StaticString = #filePath, line: UInt = #line,
                         _ condition: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while !condition() && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        _ = try XCTUnwrap(condition() ? true : nil, message, file: file, line: line)
    }

    private func start(_ store: HostSessionStore) async throws -> String {
        store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
        try await waitFor("已授权的采集应从 starting 进入 recording") {
            store.snapshot.microphone?.phase == "recording"
        }
        return try XCTUnwrap(store.snapshot.microphone?.recordId)
    }

    private func wav(_ root: URL, _ id: String) throws -> [UInt8] {
        Array(try Data(contentsOf: root.appendingPathComponent("audio/\(id).wav")).dropFirst(44))
    }

    func testCoordinatorPreparesSpeechAndTranscribesQueuedPCM() async throws {
        try await fixture(recognizer: TestRecognizer()) { store, source, _ in
            try await self.waitFor("本机转写就绪") { store.settings.speech.appleState == "ready" }
            let id = try await self.start(store)
            let receive = try XCTUnwrap(source.receive)
            receive(CapturedPCM(samples: [11, 12], capturedStartNs: source.clockNs))
            try await self.waitFor("识别结果写入 Rust 记录") {
                store.records.first(where: { $0.id == id })?.preview.contains("测试转写") == true
            }
            store.performCaptureAction(.end)
            try await self.waitFor("录音已保存") { store.snapshot.microphone == nil }
        }
    }

    func testDeniedPermissionFinishesPendingCaptureAndExplainsFailure() async throws {
        try await fixture { store, source, _ in
            source.permission = false
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            try await self.waitFor("权限拒绝应结束采集并显示麦克风权限提示") {
                store.snapshot.microphone == nil &&
                    [store.navigation.notice, store.navigation.effectiveError].compactMap { $0 }.contains { $0.contains("权限") }
            }
            XCTAssertEqual(store.lifecycle?.keepAwake, false)
            XCTAssertTrue(store.records.isEmpty)
        }
    }

    func testPollDrainsPCMAndResumeSavesBothEpochsInOrder() async throws {
        try await fixture { store, source, root in
            let id = try await self.start(store)
            let firstEpoch = try XCTUnwrap(source.receive)
            firstEpoch(CapturedPCM(samples: [1, 2], capturedStartNs: source.clockNs))
            firstEpoch(CapturedPCM(samples: [3, 4], capturedStartNs: source.clockNs + 125_000))
            try await self.waitFor("轮询应把两个有序 PCM 块送入 Rust") { store.snapshot.microphone?.nextSequence == 2 }
            store.performCaptureAction(.pause)
            try await self.waitFor("暂停应等待采集回调栅栏") { store.snapshot.microphone?.phase == "paused" }
            source.clockNs += 8_000_000_000
            store.performCaptureAction(.resume)
            try await self.waitFor("恢复应创建下一 epoch 并启动输入设备") {
                store.snapshot.microphone?.epoch == 1 && source.receive != nil
            }
            firstEpoch(CapturedPCM(samples: [99], capturedStartNs: source.clockNs))
            source.receive?(CapturedPCM(samples: [5, 6], capturedStartNs: source.clockNs))
            store.performCaptureAction(.end)
            try await self.waitFor("停止后应发布已保存的记录") { store.records.contains { $0.id == id } && store.snapshot.microphone == nil }
            XCTAssertEqual(try self.wav(root, id), [1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0])
        }
    }

    func testInputSwitchFencesProducerAndPreservesAcceptedSamples() async throws {
        try await fixture { store, source, root in
            let id = try await self.start(store)
            let send = try XCTUnwrap(source.receive)
            send(CapturedPCM(samples: [11], capturedStartNs: source.clockNs))
            let route = AVAudioSession.routeChangeNotification
            source.center.post(name: route, object: AVAudioSession.sharedInstance(), userInfo: [
                AVAudioSessionRouteChangeReasonKey: AVAudioSession.RouteChangeReason.newDeviceAvailable.rawValue,
            ])
            try await self.waitFor("输入未切换时应继续录制") { store.snapshot.microphone?.nextSequence == 1 }
            send(CapturedPCM(samples: [12], capturedStartNs: source.clockNs + 62_500))
            source.inputUID = "headset"
            source.center.post(name: route, object: AVAudioSession.sharedInstance(), userInfo: [
                AVAudioSessionRouteChangeReasonKey: AVAudioSession.RouteChangeReason.oldDeviceUnavailable.rawValue,
            ])
            try await self.waitFor("设备切换后应保存已接收的音频并结束采集") { store.snapshot.microphone == nil && store.records.contains { $0.id == id } }
            XCTAssertEqual(try self.wav(root, id), [11, 0, 12, 0])
            store.send(.selectRecord(recordId: id))
            XCTAssertEqual(store.snapshot.detail?.status, "采集不完整")
        }
    }

    func testInterruptionFinishesCaptureAndNextSessionIgnoresOldCallbacks() async throws {
        try await fixture { store, source, root in
            let id = try await self.start(store)
            let old = try XCTUnwrap(source.receive)
            old(CapturedPCM(samples: [7], capturedStartNs: source.clockNs))
            let session = AVAudioSession.sharedInstance()
            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.began.rawValue,
            ])
            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.ended.rawValue,
            ])
            try await self.waitFor("音频中断不可恢复时须收尾已录样本并释放音源") {
                store.snapshot.microphone == nil && source.receive == nil && store.records.contains { $0.id == id }
            }
            XCTAssertEqual(try self.wav(root, id), [7, 0])
            let nextID = try await self.start(store)
            old(CapturedPCM(samples: [99], capturedStartNs: source.clockNs))
            source.receive?(CapturedPCM(samples: [8], capturedStartNs: source.clockNs))
            store.send(.captureAction(action: .end))
            try await self.waitFor("中断后新录音可以独立保存") { store.snapshot.microphone == nil && store.records.contains { $0.id == nextID } }
            XCTAssertEqual(try self.wav(root, nextID), [8, 0])
        }
    }

    func testInterruptionBeganPausesWithoutFailingAndEndedShouldResumeContinuesSameSession() async throws {
        try await fixture { store, source, root in
            let id = try await self.start(store)
            let before = try XCTUnwrap(source.receive)
            let initialEngine = try XCTUnwrap(source.activeEngine)
            before(CapturedPCM(samples: [7, 8], capturedStartNs: source.clockNs))
            try await self.waitFor("中断前 PCM 应写入当前会话") { store.snapshot.microphone?.nextSequence == 1 }

            let session = AVAudioSession.sharedInstance()
            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.began.rawValue,
            ])
            XCTAssertEqual(source.captureState, .interruptedPaused)
            XCTAssertEqual(initialEngine.pauseCount, 1)
            XCTAssertFalse(initialEngine.isRunning)

            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.began.rawValue,
            ])
            XCTAssertEqual(initialEngine.pauseCount, 1)
            before(CapturedPCM(samples: [99], capturedStartNs: source.clockNs + 125_000))
            try await Task.sleep(for: .milliseconds(80))
            XCTAssertEqual(store.snapshot.microphone?.recordId, id, "中断开始不应结束活动录音会话")
            XCTAssertEqual(store.snapshot.microphone?.nextSequence, 1, "中断暂停后旧回调须被栅栏屏蔽")

            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.ended.rawValue,
                AVAudioSessionInterruptionOptionKey: AVAudioSession.InterruptionOptions.shouldResume.rawValue,
            ])
            XCTAssertEqual(source.captureState, .running)
            XCTAssertEqual(initialEngine.startCount, 2)
            XCTAssertTrue(initialEngine.isRunning)
            XCTAssertEqual(source.recordedActivations.withLock { $0 }, [true, true])

            let resumed = try XCTUnwrap(source.receive)
            resumed(CapturedPCM(samples: [9, 10], capturedStartNs: source.clockNs + 60_000_000_000))
            store.performCaptureAction(.end)
            try await self.waitFor("中断恢复后应将前后音频保存在同一记录中") {
                store.snapshot.microphone == nil && store.records.contains { $0.id == id }
            }
            XCTAssertEqual(try self.wav(root, id), [7, 0, 8, 0, 9, 0, 10, 0])
        }
    }

    func testExplicitStopDuringInterruptionCancelsPendingResume() async throws {
        try await fixture { store, source, root in
            let id = try await self.start(store)
            let before = try XCTUnwrap(source.receive)
            let initialEngine = try XCTUnwrap(source.activeEngine)
            before(CapturedPCM(samples: [5, 6], capturedStartNs: source.clockNs))
            try await self.waitFor("中断前 PCM 应写入当前会话") { store.snapshot.microphone?.nextSequence == 1 }

            let session = AVAudioSession.sharedInstance()
            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.began.rawValue,
            ])
            XCTAssertEqual(source.captureState, .interruptedPaused)
            XCTAssertEqual(initialEngine.startCount, 1)

            store.performCaptureAction(.end)
            try await self.waitFor("中断期间手动结束应立即保存并停止采集") {
                store.snapshot.microphone == nil && store.records.contains { $0.id == id }
            }
            XCTAssertEqual(source.captureState, .stopped)
            let activationsAfterStop = source.recordedActivations.withLock { $0 }

            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.ended.rawValue,
                AVAudioSessionInterruptionOptionKey: AVAudioSession.InterruptionOptions.shouldResume.rawValue,
            ])
            XCTAssertEqual(source.captureState, .stopped)
            XCTAssertEqual(initialEngine.startCount, 1, "手动停止后收到 .ended 不得重启采集引擎")
            XCTAssertFalse(initialEngine.isRunning)
            XCTAssertEqual(source.createdEngines.withLock { $0.count }, 1)
            XCTAssertEqual(source.recordedActivations.withLock { $0 }, activationsAfterStop)
            XCTAssertEqual(try self.wav(root, id), [5, 0, 6, 0])
        }
    }

    func testInterruptionEndedWithoutShouldResumeDoesNotRestartEngine() async throws {
        try await fixture { store, source, root in
            let id = try await self.start(store)
            let before = try XCTUnwrap(source.receive)
            let initialEngine = try XCTUnwrap(source.activeEngine)
            before(CapturedPCM(samples: [15], capturedStartNs: source.clockNs))
            try await self.waitFor("中断前 PCM 应写入当前会话") { store.snapshot.microphone?.nextSequence == 1 }

            let session = AVAudioSession.sharedInstance()
            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.began.rawValue,
            ])
            XCTAssertEqual(source.captureState, .interruptedPaused)

            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.ended.rawValue,
                AVAudioSessionInterruptionOptionKey: UInt(0),
            ])
            try await self.waitFor("shouldResume 为 false 时应干净结束录音") {
                store.snapshot.microphone == nil && store.records.contains { $0.id == id }
            }
            XCTAssertEqual(source.captureState, .stopped)
            XCTAssertEqual(initialEngine.startCount, 1)
            XCTAssertFalse(initialEngine.isRunning)
            XCTAssertEqual(try self.wav(root, id), [15, 0])
        }
    }

    func testInterruptionReconfiguresEngineOnConfigurationChangeAndSurfacesRestartFailure() async throws {
        try await fixture { store, source, root in
            let id = try await self.start(store)
            let firstEngine = try XCTUnwrap(source.activeEngine)
            source.receive?(CapturedPCM(samples: [21], capturedStartNs: source.clockNs))
            try await self.waitFor("首块 PCM 应入库") { store.snapshot.microphone?.nextSequence == 1 }

            let session = AVAudioSession.sharedInstance()
            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.began.rawValue,
            ])
            source.center.post(name: .AVAudioEngineConfigurationChange, object: firstEngine.notificationObject)
            XCTAssertEqual(source.captureState, .interruptedPaused)
            XCTAssertEqual(store.snapshot.microphone?.recordId, id)

            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.ended.rawValue,
                AVAudioSessionInterruptionOptionKey: AVAudioSession.InterruptionOptions.shouldResume.rawValue,
            ])
            XCTAssertEqual(source.captureState, .running)
            XCTAssertEqual(source.createdEngines.withLock { $0.count }, 2, "配置变更后恢复须重建采集引擎")
            let rebuiltEngine = try XCTUnwrap(source.activeEngine)
            XCTAssertTrue(rebuiltEngine !== firstEngine)
            XCTAssertTrue(rebuiltEngine.isRunning)
            source.receive?(CapturedPCM(samples: [22], capturedStartNs: source.clockNs + 20_000_000_000))
            try await self.waitFor("重建引擎后的 PCM 应并入同一录音") { store.snapshot.microphone?.nextSequence == 2 }

            source.failAllStarts.withLock { $0 = CaptureError("模拟引擎重启失败") }
            rebuiltEngine.failStartError = CaptureError("模拟引擎重启失败")
            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.began.rawValue,
            ])
            source.center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.ended.rawValue,
                AVAudioSessionInterruptionOptionKey: AVAudioSession.InterruptionOptions.shouldResume.rawValue,
            ])
            try await self.waitFor("引擎恢复失败时应干净保存并结束录音") {
                store.snapshot.microphone == nil && store.records.contains { $0.id == id }
            }
            XCTAssertEqual(source.captureState, .stopped)
            XCTAssertEqual(try self.wav(root, id), [21, 0, 22, 0])
        }
    }

    func testAudioSessionOmitsBluetoothHFPForBuiltInMicAndEnablesOnlyWhenExplicitlySelected() throws {
        let recordedOptions = OSAllocatedUnfairLock<[AVAudioSession.CategoryOptions]>(initialState: [])
        let audioSession = IOSAudioSession(
            setCategory: { _, _, options in
                recordedOptions.withLock { $0.append(options) }
            },
            setActive: { _ in }
        )
        let proxy = FakeCaptureAudioSessionProxy()
        proxy.availableUIDs = ["phone", "airpods-hfp"]
        proxy.currentUID = "phone"
        let center = NotificationCenter()

        let studioWithBuiltIn = CaptureStudioSnapshot(
            selectedSource: "input:phone",
            selectedInputId: "phone",
            selectedLabel: "iPhone 麦克风",
            selectedBadge: "内建",
            selectionMode: "manual",
            activeSource: nil,
            canStart: true,
            inputs: [
                AudioInputSnapshot(id: "phone", name: "iPhone 麦克风", transport: "built_in", isDefault: true),
                AudioInputSnapshot(id: "airpods-hfp", name: "AirPods Pro", transport: "bluetooth", isDefault: false),
            ]
        )
        let studioAutoBluetooth = CaptureStudioSnapshot(
            selectedSource: "input:airpods-hfp",
            selectedInputId: "airpods-hfp",
            selectedLabel: "AirPods Pro",
            selectedBadge: "蓝牙",
            selectionMode: "auto",
            activeSource: nil,
            canStart: true,
            inputs: studioWithBuiltIn.inputs
        )
        let studioManualBluetooth = CaptureStudioSnapshot(
            selectedSource: "input:airpods-hfp",
            selectedInputId: "airpods-hfp",
            selectedLabel: "AirPods Pro",
            selectedBadge: "蓝牙",
            selectionMode: "manual",
            activeSource: nil,
            canStart: true,
            inputs: studioWithBuiltIn.inputs
        )
        XCTAssertEqual(
            IOSHostCoordinator.resolveMicrophoneRoute(inputID: "phone", studio: studioWithBuiltIn),
            .explicitNonBluetooth(uid: "phone")
        )
        XCTAssertEqual(
            IOSHostCoordinator.resolveMicrophoneRoute(inputID: studioAutoBluetooth.selectedInputId, studio: studioAutoBluetooth),
            .builtInDefault
        )
        XCTAssertEqual(
            IOSHostCoordinator.resolveMicrophoneRoute(inputID: studioManualBluetooth.selectedInputId, studio: studioManualBluetooth),
            .explicitBluetoothHFP(uid: "airpods-hfp")
        )

        let activeStudio = OSAllocatedUnfairLock<CaptureStudioSnapshot>(initialState: studioAutoBluetooth)
        let source = IOSAudioSource(
            audioSession: audioSession,
            sessionProxy: proxy,
            center: center,
            makeEngine: { FakeCaptureEngine() },
            resolveRoute: { inputID in
                IOSHostCoordinator.resolveMicrophoneRoute(inputID: inputID, studio: activeStudio.withLock { $0 })
            },
            reportError: { _ in }
        )

        proxy.availableUIDs = ["phone"]
        proxy.currentUID = "phone"
        _ = try source.start(inputID: studioAutoBluetooth.selectedInputId, expectedSampleRate: nil, receive: { _ in }, failed: { _ in })
        let builtInOptions = try XCTUnwrap(recordedOptions.withLock { $0.last })
        XCTAssertTrue(builtInOptions.contains(.defaultToSpeaker))
        XCTAssertTrue(builtInOptions.contains(.allowBluetoothA2DP))
        XCTAssertFalse(builtInOptions.contains(.allowBluetoothHFP))
        XCTAssertNil(proxy.preferredUIDs.last ?? nil)
        source.stop()

        proxy.availableUIDs = ["phone", "airpods-hfp"]
        activeStudio.withLock { $0 = studioManualBluetooth }
        _ = try source.start(inputID: studioManualBluetooth.selectedInputId, expectedSampleRate: nil, receive: { _ in }, failed: { _ in })
        let bluetoothOptions = try XCTUnwrap(recordedOptions.withLock { $0.last })
        XCTAssertTrue(bluetoothOptions.contains(.defaultToSpeaker))
        XCTAssertTrue(bluetoothOptions.contains(.allowBluetoothA2DP))
        XCTAssertTrue(bluetoothOptions.contains(.allowBluetoothHFP))
        XCTAssertEqual(proxy.preferredUIDs.last ?? nil, "airpods-hfp")
        source.stop()

        activeStudio.withLock { $0 = studioWithBuiltIn }
        proxy.availableUIDs = ["phone"]
        proxy.currentUID = "phone"
        _ = try source.start(inputID: "phone", expectedSampleRate: nil, receive: { _ in }, failed: { _ in })
        let revertedOptions = try XCTUnwrap(recordedOptions.withLock { $0.last })
        XCTAssertFalse(revertedOptions.contains(.allowBluetoothHFP))
        XCTAssertTrue(revertedOptions.contains(.allowBluetoothA2DP))
        XCTAssertEqual(proxy.preferredUIDs.last ?? nil, "phone")
        source.stop()
    }

    func testInterruptionResumeHandlesSynchronousRouteAndConfigurationNotificationsWithoutDeadlocking() async throws {
        let recordedActivations = OSAllocatedUnfairLock<[Bool]>(initialState: [])
        let audioSession = IOSAudioSession(
            setCategory: { _, _, _ in },
            setActive: { active in recordedActivations.withLock { $0.append(active) } }
        )
        let proxy = FakeCaptureAudioSessionProxy()
        let center = NotificationCenter()
        let engineBox = OSAllocatedUnfairLock<FakeCaptureEngine?>(initialState: nil)
        let received = OSAllocatedUnfairLock<[CapturedPCM]>(initialState: [])
        let failures = OSAllocatedUnfairLock<[String]>(initialState: [])

        let source = IOSAudioSource(
            audioSession: audioSession,
            sessionProxy: proxy,
            center: center,
            makeEngine: {
                let engine = FakeCaptureEngine()
                engineBox.withLock { $0 = engine }
                return engine
            },
            nowNanoseconds: { 1_000_000_000 },
            reportError: { _ in }
        )

        _ = try source.start(
            inputID: "",
            expectedSampleRate: nil,
            receive: { pcm in received.withLock { $0.append(pcm) } },
            failed: { message in failures.withLock { $0.append(message) } }
        )
        let engine = try XCTUnwrap(engineBox.withLock { $0 })
        engine.onBuffer?(CapturedPCM(samples: [1, 2], capturedStartNs: 1_000_000_000))

        let session = AVAudioSession.sharedInstance()
        center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
            AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.began.rawValue,
        ])
        XCTAssertEqual(source.captureState, .interruptedPaused)

        proxy.onSetPreferredInput = { _ in
            center.post(name: AVAudioSession.routeChangeNotification, object: session)
        }
        engine.onStartHook = { startedEngine in
            center.post(name: .AVAudioEngineConfigurationChange, object: startedEngine.notificationObject)
        }

        let completed = DispatchSemaphore(value: 0)
        DispatchQueue.global(qos: .userInitiated).async {
            center.post(name: AVAudioSession.interruptionNotification, object: session, userInfo: [
                AVAudioSessionInterruptionTypeKey: AVAudioSession.InterruptionType.ended.rawValue,
                AVAudioSessionInterruptionOptionKey: AVAudioSession.InterruptionOptions.shouldResume.rawValue,
            ])
            completed.signal()
        }

        let waitResult = await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                continuation.resume(returning: completed.wait(timeout: .now() + .seconds(2)) == .success)
            }
        }
        XCTAssertTrue(waitResult, "synchronous route/config notifications during resume must not deadlock")
        guard waitResult else { return }

        XCTAssertEqual(source.captureState, .running)
        XCTAssertTrue(failures.withLock { $0.isEmpty })
        engine.onBuffer?(CapturedPCM(samples: [3, 4], capturedStartNs: 10_000_000_000))
        XCTAssertEqual(received.withLock { $0.map(\.samples) }, [[1, 2], [3, 4]])
        source.stop()
    }

    func testStoppedEngineOnUnchangedInputFinishesRecording() async throws {
        try await fixture { store, source, root in
            let id = try await self.start(store)
            source.receive?(CapturedPCM(samples: [13], capturedStartNs: source.clockNs))
            source.activeEngine?.setRunning(false)
            source.center.post(name: .AVAudioEngineConfigurationChange, object: source.engineNotificationObject)
            try await self.waitFor("引擎因硬件格式变化停止后，应保存尾块并结束录音") {
                store.snapshot.microphone == nil && store.records.contains { $0.id == id }
            }
            XCTAssertEqual(try self.wav(root, id), [13, 0])
        }
    }

    func testMonitorPublishesAvailableInputsAndNewDefaultAfterRouteChange() async throws {
        try await fixture { store, _, _ in
            let center = NotificationCenter()
            @MainActor func input(_ id: String, _ port: AVAudioSession.Port, isDefault: Bool = false) -> HostAudioInputDescriptor {
                HostAudioInputDescriptor(id: id, name: id, transport: IOSAudioInputMonitor.transport(for: port), isDefault: isDefault)
            }
            var inputs = [input("phone", .builtInMic, isDefault: true), input("headset", .bluetoothHFP),
                          input("dock", .usbAudio), input("jack", .headsetMic)]
            let monitor = IOSAudioInputMonitor(store: store, center: center, inputs: { inputs })
            monitor.start()
            defer { monitor.stop() }
            try await self.waitFor("启动时应同步四种可用输入") { store.captureStudio.studio.inputs.count == 4 }
            let devices = store.captureStudio.studio.inputs
            XCTAssertEqual(Dictionary(uniqueKeysWithValues: devices.map { ($0.id, $0.transport) }),
                           ["phone": "built_in", "headset": "bluetooth", "dock": "usb", "jack": "external"])
            XCTAssertEqual(devices.filter(\.isDefault).map(\.id), ["phone"])
            inputs = [input("dock", .usbAudio, isDefault: true)]
            center.post(name: AVAudioSession.routeChangeNotification, object: AVAudioSession.sharedInstance())
            try await self.waitFor("移除的设备须消失，当前输入须成为默认") {
                store.captureStudio.studio.inputs.map(\.id) == ["dock"] && store.captureStudio.studio.inputs.first?.isDefault == true
            }
        }
    }

    func testAudioInputMonitorDeinitRemovesObserversAndRepeatedStartIsIdempotent() async throws {
        final class TrackingNotificationCenter: AudioInputNotificationCenter {
            private let backing = NotificationCenter()
            private let lock = OSAllocatedUnfairLock(initialState: (added: 0, removed: 0))
            var addedCount: Int { lock.withLock { $0.added } }
            var removedCount: Int { lock.withLock { $0.removed } }
            var activeCount: Int { lock.withLock { $0.added - $0.removed } }

            func addObserver(
                forName name: NSNotification.Name?,
                object obj: Any?,
                queue: OperationQueue?,
                using block: @escaping @Sendable (Notification) -> Void
            ) -> any NSObjectProtocol {
                lock.withLock { $0.added += 1 }
                return backing.addObserver(forName: name, object: obj, queue: queue, using: block)
            }

            func removeObserver(_ observer: Any) {
                lock.withLock { $0.removed += 1 }
                backing.removeObserver(observer)
            }
        }

        try await fixture { store, _, _ in
            let center = TrackingNotificationCenter()
            var syncCalls = 0
            weak var weakMonitor: IOSAudioInputMonitor?
            do {
                let monitor = IOSAudioInputMonitor(store: store, center: center) {
                    syncCalls += 1
                    return [HostAudioInputDescriptor(id: "phone", name: "phone", transport: "built_in", isDefault: true)]
                }
                weakMonitor = monitor
                monitor.start()
                let perStart = center.activeCount
                XCTAssertGreaterThan(perStart, 0)
                monitor.start()
                XCTAssertEqual(center.activeCount, perStart, "repeated start must not leak observers")
                XCTAssertGreaterThanOrEqual(center.removedCount, perStart, "repeated start must tear down previous observers")
                XCTAssertEqual(syncCalls, 2)
            }
            XCTAssertNil(weakMonitor)
            XCTAssertEqual(center.activeCount, 0, "deinit must remove all NotificationCenter observers")
        }
    }

    func testMonitorNormalizesOver64InputsAndMultiByteUTF8FieldsWithoutRedundantSync() async throws {
        try await fixture { store, _, _ in
            let center = NotificationCenter()
            let longCJK = String(repeating: "麦", count: 100)
            let longEmoji = String(repeating: "👨‍👩‍👧‍👦", count: 20)
            var inputs: [HostAudioInputDescriptor] = [
                HostAudioInputDescriptor(id: "   ", name: "Blank", transport: "usb", isDefault: true),
                HostAudioInputDescriptor(id: longCJK, name: "Overlong ID", transport: "usb", isDefault: true),
                HostAudioInputDescriptor(id: "ios-primary", name: longCJK, transport: "usb", isDefault: false),
                HostAudioInputDescriptor(id: " ios-primary ", name: "Duplicate", transport: "usb", isDefault: false),
                HostAudioInputDescriptor(id: "ios-emoji", name: longEmoji, transport: "external", isDefault: false),
            ] + (2..<65).map { idx in
                HostAudioInputDescriptor(id: "ios-mic-\(idx)", name: "Mic \(idx)", transport: "external", isDefault: false)
            }
            inputs.append(HostAudioInputDescriptor(id: "ios-late-default", name: "Late Default", transport: "built_in", isDefault: true))
            inputs.append(HostAudioInputDescriptor(id: "ios-mic-66", name: "Tail", transport: "external", isDefault: false))
            let monitor = IOSAudioInputMonitor(store: store, center: center, inputs: { inputs })
            monitor.start()
            defer { monitor.stop() }

            try await self.waitFor("应截断到 64 个设备并满足 256 UTF-8 字节上限") {
                store.captureStudio.studio.inputs.count == 64
            }
            XCTAssertNil(store.navigation.effectiveError)
            let primary = try XCTUnwrap(store.captureStudio.studio.inputs.first(where: { $0.id == "ios-primary" }))
            XCTAssertEqual(primary.name, String(repeating: "麦", count: 85))
            XCTAssertLessThanOrEqual(primary.name.utf8.count, 256)
            let emojiMic = try XCTUnwrap(store.captureStudio.studio.inputs.first(where: { $0.id == "ios-emoji" }))
            XCTAssertEqual(emojiMic.name, String(repeating: "👨‍👩‍👧‍👦", count: 10))
            let lateDefault = try XCTUnwrap(store.captureStudio.studio.inputs.first(where: { $0.id == "ios-late-default" }))
            XCTAssertTrue(lateDefault.isDefault)

            let generationAfterFirst = store.snapshot.generation
            inputs[inputs.count - 1] = HostAudioInputDescriptor(id: "ios-mic-66-changed", name: "Ignored", transport: "external", isDefault: false)
            center.post(name: AVAudioSession.routeChangeNotification, object: AVAudioSession.sharedInstance())
            try await Task.sleep(for: .milliseconds(80))
            XCTAssertEqual(store.snapshot.generation, generationAfterFirst)
        }
    }
}

@MainActor
private struct TestRecognizer: LocalSpeechRecognizer {
    func prepare() async throws {}

    func start(locale: String, result: @escaping @MainActor (Result<LocalSpeechResult, Error>) -> Void) async throws -> any LocalSpeechSession {
        XCTAssertEqual(locale, "zh-CN")
        return TestRecognitionSession(result: result)
    }
}

@MainActor
private final class TestRecognitionSession: LocalSpeechSession {
    let result: @MainActor (Result<LocalSpeechResult, Error>) -> Void
    init(result: @escaping @MainActor (Result<LocalSpeechResult, Error>) -> Void) { self.result = result }

    func append(_ samples: [Int16]) throws {
        XCTAssertEqual(samples, [11, 12])
        result(.success(LocalSpeechResult(text: "测试转写", startMs: 0, endMs: 1, isFinal: true)))
    }
    func finish() async throws {}
    func cancel() async {}
}
