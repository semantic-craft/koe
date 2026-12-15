import AppKit
import CryptoKit
import Foundation
@testable import Koe
@testable import KoeAppleCore
import Testing

private final class WakeupTestMicrophone: MicrophoneSource, @unchecked Sendable {
    var receive: (@Sendable (CapturedPCM) -> Void)?

    func requestPermission(_ completion: @escaping @Sendable (Bool) -> Void) {
        completion(true)
    }

    func start(
        inputID: String,
        expectedSampleRate: UInt32?,
        receive: @escaping @Sendable (CapturedPCM) -> Void,
        failed: @escaping @Sendable (String) -> Void
    ) throws -> UInt32 {
        self.receive = receive
        return expectedSampleRate ?? 16_000
    }

    func stop() {
        receive = nil
    }
}

@MainActor
private final class WakeupTestSpeechSession: LocalSpeechSession {
    var finishWaiter: CheckedContinuation<Void, Never>?
    var cancelled = false

    func append(_ samples: [Int16]) throws {}

    func finish() async throws {
        await withCheckedContinuation { finishWaiter = $0 }
        if cancelled { throw CancellationError() }
    }

    func cancel() async {
        cancelled = true
        finishWaiter?.resume()
        finishWaiter = nil
    }
}

@MainActor
private final class WakeupTestSpeechRecognizer: LocalSpeechRecognizer {
    var startCount = 0
    var activeSession: WakeupTestSpeechSession?

    func prepare() async throws {}

    func start(
        locale: String,
        result: @escaping @MainActor (Result<LocalSpeechResult, Error>) -> Void
    ) async throws -> any LocalSpeechSession {
        startCount += 1
        let session = WakeupTestSpeechSession()
        activeSession = session
        return session
    }
}

private func makeMinimalPcm16Wav(sampleCount: Int = 1_600) -> Data {
    let dataSize = UInt32(sampleCount * 2)
    let riffSize = UInt32(36) + dataSize
    var wav = Data()
    wav.append(contentsOf: "RIFF".utf8)
    withUnsafeBytes(of: riffSize.littleEndian) { wav.append(contentsOf: $0) }
    wav.append(contentsOf: "WAVEfmt ".utf8)
    withUnsafeBytes(of: UInt32(16).littleEndian) { wav.append(contentsOf: $0) }
    withUnsafeBytes(of: UInt16(1).littleEndian) { wav.append(contentsOf: $0) }
    withUnsafeBytes(of: UInt16(1).littleEndian) { wav.append(contentsOf: $0) }
    withUnsafeBytes(of: UInt32(16_000).littleEndian) { wav.append(contentsOf: $0) }
    withUnsafeBytes(of: UInt32(32_000).littleEndian) { wav.append(contentsOf: $0) }
    withUnsafeBytes(of: UInt16(2).littleEndian) { wav.append(contentsOf: $0) }
    withUnsafeBytes(of: UInt16(16).littleEndian) { wav.append(contentsOf: $0) }
    wav.append(contentsOf: "data".utf8)
    withUnsafeBytes(of: dataSize.littleEndian) { wav.append(contentsOf: $0) }
    wav.append(Data(count: Int(dataSize)))
    return wav
}

extension SerializedMacHostSuites {
@Suite("macOS HostWakeupScheduler delegate lifecycle and calendar rollover", .serialized)
@MainActor
struct WakeupSchedulerHostTests {
    @Test("KoeAppDelegate stays disarmed when idle, arms on trash/capture, and disarms after completion")
    func delegateIdleTrashAndCaptureScheduling() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-mac-wakeup-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let store = HostSessionStore(workspacePath: dir.path)
        let mic = WakeupTestMicrophone()
        let capture = NativeCapture(source: mic)
        let dayCenter = NotificationCenter()
        let delegate = KoeAppDelegate(
            playback: NativePlayback(),
            capture: capture,
            defaultInputsProvider: { [] },
            defaultNotificationCenter: dayCenter,
            makeDefaultStore: { store }
        )
        defer {
            delegate.stopWakeupScheduler()
            delegate.store = nil
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        delegate.store = store
        delegate.startWakeupScheduler()
        #expect(!delegate.wakeupScheduler.isTimerArmed)
        #expect(delegate.wakeupScheduler.armedDelayMs == nil)

        store.send(.createNote(title: "测试笔记", text: "正文"))
        let recordId = try #require(store.snapshot.records.first?.id)
        store.send(.trashRecord(recordId: recordId))
        #expect(delegate.wakeupScheduler.isTimerArmed)
        let trashDelay = try #require(delegate.wakeupScheduler.armedDelayMs)
        #expect(trashDelay > 0 && trashDelay <= 8_000)

        store.send(.emptyTrash)
        #expect(!delegate.wakeupScheduler.isTimerArmed)
        #expect(delegate.wakeupScheduler.armedDelayMs == nil)

        store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
        let deadline = ContinuousClock.now + .seconds(2)
        while store.snapshot.microphone?.phase != "recording", ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        #expect(store.snapshot.microphone?.phase == "recording")
        #expect(delegate.wakeupScheduler.isTimerArmed)
        #expect(delegate.wakeupScheduler.armedDelayMs == 250)

        store.send(.captureAction(action: .end))
        let endDeadline = ContinuousClock.now + .seconds(2)
        while store.snapshot.microphone != nil, ContinuousClock.now < endDeadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        #expect(store.snapshot.microphone == nil)
        #expect(!delegate.wakeupScheduler.isTimerArmed)
        #expect(delegate.wakeupScheduler.armedDelayMs == nil)
    }

    @Test("NSCalendarDayChanged ticks idle macOS delegate and removes observer on terminate and deinit")
    func calendarDayChangedTicksAndCleansUpObservers() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-mac-daychange-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let store = HostSessionStore(workspacePath: dir.path)
        let dayCenter = NotificationCenter()
        let delegate = KoeAppDelegate(
            playback: NativePlayback(),
            defaultInputsProvider: { [] },
            defaultNotificationCenter: dayCenter,
            makeDefaultStore: { store }
        )
        defer {
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        delegate.store = store
        delegate.startWakeupScheduler()

        let expiredEpoch = UInt64(Date().timeIntervalSince1970) - 31 * 86_400
        store.send(.createNote(title: "过期记录", text: "正文"), nowEpochSec: expiredEpoch)
        let expiredId = try #require(store.snapshot.records.first?.id)
        store.send(.trashRecord(recordId: expiredId), nowEpochSec: expiredEpoch)
        #expect(store.snapshot.trashRecords.map(\.id) == [expiredId])

        dayCenter.post(name: .NSCalendarDayChanged, object: nil)
        let expireDeadline = ContinuousClock.now + .seconds(2)
        while !store.snapshot.trashRecords.isEmpty, ContinuousClock.now < expireDeadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        #expect(store.snapshot.trashRecords.isEmpty)
        #expect(!delegate.wakeupScheduler.isTimerArmed)

        delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
        #expect(!delegate.wakeupScheduler.isTimerArmed)
        #expect(store.handle == 0)

        let dir2 = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-mac-daychange-2-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir2, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir2) }
        let store2 = HostSessionStore(workspacePath: dir2.path)
        defer { store2.shutdown() }
        weak var weakDelegate: KoeAppDelegate?
        do {
            let transient = KoeAppDelegate(
                playback: NativePlayback(),
                defaultInputsProvider: { [] },
                defaultNotificationCenter: dayCenter,
                makeDefaultStore: { store2 }
            )
            weakDelegate = transient
            transient.store = store2
            transient.startWakeupScheduler()
            transient.store = nil
        }
        #expect(weakDelegate == nil)
        dayCenter.post(name: .NSCalendarDayChanged, object: nil)
    }

    @Test("Long idle gap does not let first wake immediately expire fresh 8s undoTrash")
    func staleLastTickAfterLongIdleDoesNotExpireFreshUndoTrash() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-mac-stale-tick-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let store = HostSessionStore(workspacePath: dir.path)
        let delegate = KoeAppDelegate(
            playback: NativePlayback(),
            defaultInputsProvider: { [] },
            makeDefaultStore: { store }
        )
        defer {
            delegate.stopWakeupScheduler()
            delegate.store = nil
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        delegate.store = store
        delegate.startWakeupScheduler()
        #expect(!delegate.wakeupScheduler.isTimerArmed)

        store.send(.createNote(title: "第一条", text: "正文"))
        let firstId = try #require(store.snapshot.records.first?.id)
        store.send(.trashRecord(recordId: firstId))
        store.pollTimers(elapsedMs: 8_000)
        #expect(store.navigation.undoTrash == nil)
        let longDelay = try #require(delegate.wakeupScheduler.armedDelayMs)
        #expect(longDelay >= 60_000)

        delegate.lastTick = ProcessInfo.processInfo.systemUptime - 20
        delegate.rescheduleWakeup()

        store.send(.createNote(title: "第二条", text: "正文"))
        let secondId = try #require(store.snapshot.records.first?.id)
        store.send(.trashRecord(recordId: secondId))
        #expect(store.navigation.undoTrash?.recordId == secondId)

        delegate.tick()
        #expect(store.navigation.undoTrash?.recordId == secondId)
        let remainingDelay = try #require(delegate.wakeupScheduler.armedDelayMs)
        #expect(remainingDelay > 7_000 && remainingDelay <= 8_000)
    }

    @Test("Snapshot update claims AppleSpeech local transcription immediately and keeps scheduler armed")
    func snapshotUpdateClaimsAppleSpeechLocalTranscriptionImmediately() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-mac-local-asr-wakeup-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let wavURL = dir.appendingPathComponent("sample.wav")
        try makeMinimalPcm16Wav().write(to: wavURL)

        let store = HostSessionStore(workspacePath: dir.path)
        let recognizer = WakeupTestSpeechRecognizer()
        let localTranscription = NativeLocalTranscription(recognizer: recognizer)
        let delegate = KoeAppDelegate(
            playback: NativePlayback(),
            localTranscription: localTranscription,
            defaultInputsProvider: { [] },
            makeDefaultStore: { store }
        )
        defer {
            recognizer.activeSession?.finishWaiter?.resume()
            recognizer.activeSession?.finishWaiter = nil
            delegate.stopWakeupScheduler()
            localTranscription.shutdown()
            delegate.store = nil
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }

        delegate.store = store
        delegate.startWakeupScheduler()

        let readyDeadline = ContinuousClock.now + .seconds(2)
        while store.snapshot.speech.appleState != "ready", ContinuousClock.now < readyDeadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        #expect(store.snapshot.speech.appleState == "ready")
        store.send(.configureSpeech(engine: "apple_speech"))
        store.send(.importFile(path: wavURL.path))
        let recordId = try #require(store.snapshot.records.first?.id)
        #expect(!delegate.wakeupScheduler.isTimerArmed)

        store.send(.transcribe(recordId: recordId))
        #expect(delegate.localTranscription.isActive)
        #expect(delegate.wakeupScheduler.isTimerArmed)
        #expect(delegate.wakeupScheduler.armedDelayMs == 250)

        let startDeadline = ContinuousClock.now + .seconds(2)
        while recognizer.startCount == 0, ContinuousClock.now < startDeadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        #expect(recognizer.startCount == 1)
    }

    @Test("KoeAppDelegate arms 250ms wakeup during active BLE pull and stops spinning when suspended")
    func delegateArmsStreamingPollForActiveBeanPullAndDisarmsWhenSuspended() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-mac-bean-wakeup-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let store = HostSessionStore(workspacePath: dir.path)
        let delegate = KoeAppDelegate(
            playback: NativePlayback(),
            defaultInputsProvider: { [] },
            makeDefaultStore: { store }
        )
        defer {
            delegate.stopWakeupScheduler()
            delegate.store = nil
            store.shutdown()
            try? FileManager.default.removeItem(at: dir)
        }
        delegate.store = store
        delegate.startWakeupScheduler()

        func rx(_ group: UInt8, _ command: UInt8, _ payload: [UInt8]) -> Data {
            var bytes: [UInt8] = [9, 0xFF, 0, 0, 1, group, command, UInt8(payload.count + 10), 0]
            bytes.append(contentsOf: payload)
            bytes.append(bytes.reduce(0, &+))
            return Data(bytes)
        }

        store.send(.deviceEvent(event: "connecting", connectionId: "bean", deviceName: "soundcore Work"))
        store.send(.deviceEvent(event: "ready", connectionId: "bean"))
        let exchange = try #require(store.drainOutboundBleFrames().first { $0.count >= 75 && $0[5] == 0x2E && $0[6] == 1 })
        let hostKey = try P256.KeyAgreement.PublicKey(x963Representation: exchange[9..<74])
        let bean = P256.KeyAgreement.PrivateKey()
        let secret = try bean.sharedSecretFromKeyAgreement(with: hostKey)
        let reply = bean.publicKey.x963Representation + secret.withUnsafeBytes { Data($0) }
        var telemetry = [UInt8](repeating: 0, count: 40)
        telemetry[1] = 8
        store.ingestBleChunk(rx(0x01, 0x01, telemetry))
        store.ingestBleChunk(rx(0x2E, 0x01, Array(reply)))
        #expect(store.snapshot.device.connected)
        #expect(!delegate.isHostStreamingActive)

        // Catalog with one sealed 10s offline file triggers auto-pull (`pulling_offline`).
        var catalog: [UInt8] = [1, 0]
        let fileId: UInt32 = 1_797_300_001
        let endId: UInt32 = fileId + 10
        let durationMs: UInt32 = 10_000
        withUnsafeBytes(of: fileId.littleEndian) { catalog.append(contentsOf: $0) }
        withUnsafeBytes(of: endId.littleEndian) { catalog.append(contentsOf: $0) }
        withUnsafeBytes(of: durationMs.littleEndian) { catalog.append(contentsOf: $0) }
        store.ingestBleChunk(rx(0x1B, 0x0E, catalog))
        #expect(store.snapshot.device.transferPhase == "pulling_offline")
        #expect(delegate.isHostStreamingActive)
        #expect(delegate.wakeupScheduler.armedDelayMs == 250)

        // Unexpected BLE drop transitions to `suspended` (`busy == true`); must NOT spin at 250ms.
        store.send(.deviceEvent(event: "disconnected", connectionId: "bean"))
        #expect(store.snapshot.device.transferPhase == "suspended")
        #expect(store.snapshot.device.busy)
        #expect(!store.snapshot.device.isActivelyStreaming)
        #expect(!delegate.isHostStreamingActive)
        #expect(delegate.wakeupScheduler.armedDelayMs != 250)
    }
}
}
