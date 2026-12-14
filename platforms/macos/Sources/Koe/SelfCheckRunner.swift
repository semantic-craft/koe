import AppKit
import Foundation
import KoeMacUI
import os
import UniformTypeIdentifiers

private final class SmokeBluetoothDefaultsStore: BluetoothDefaultsStore {
    private let storage = OSAllocatedUnfairLock<[String: String]>(initialState: [:])

    func string(forKey defaultName: String) -> String? {
        storage.withLock { $0[defaultName] }
    }

    func set(_ value: String, forKey defaultName: String) {
        storage.withLock { $0[defaultName] = value }
    }

    func removeObject(forKey defaultName: String) {
        storage.withLock { _ = $0.removeValue(forKey: defaultName) }
    }
}

private final class SmokeCoreAudioPropertyListener: CoreAudioPropertyListening {
    private let active = OSAllocatedUnfairLock(initialState: false)

    func startListening(queue: DispatchQueue, onPropertyChanged: @escaping @Sendable () -> Void) {
        active.withLock { $0 = true }
    }

    func stopListening(queue: DispatchQueue) {
        active.withLock { $0 = false }
    }

    var isActive: Bool { active.withLock { $0 } }
}

@MainActor
private final class SmokeFilePanelPresenter: FilePanelPresenting {
    let exportURL: URL

    init(exportURL: URL) {
        self.exportURL = exportURL
    }

    func chooseImportURL(allowedContentTypes: [UTType]) -> URL? { nil }

    func chooseExportFileURL(title: String, suggestedFilename: String, allowedContentTypes: [UTType]) -> URL? {
        exportURL
    }

    func chooseExportDirectoryURL(title: String, message: String) -> URL? { nil }
}

public enum KoeSelfCheckRunner {
    @MainActor
    public static func runVerifySelf() -> Int32 {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("koe-verify-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        guard store.handle != 0, store.snapshot.records.isEmpty else { return fail("initial workspace") }
        guard !store.snapshot.appUpdate.currentVersion.isEmpty,
              !store.snapshot.appUpdate.currentBuild.isEmpty,
              store.snapshot.appUpdate.phase == "idle" else { return fail("initial app version metadata") }
        guard store.snapshot.device.autoConnect == true else { return fail("initial device state") }
        store.send(.deviceRelease)
        guard store.snapshot.device.autoConnect == false else { return fail("device release") }
        store.send(.setBleAutoConnect(enabled: true))
        guard store.snapshot.device.autoConnect == true else { return fail("restore device autoConnect") }
        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "built-in-mic", name: "MacBook Pro 麦克风", transport: "built_in", isDefault: true),
            HostAudioInputDescriptor(id: "bt-airpods", name: "AirPods Pro", transport: "bluetooth", isDefault: false)
        ]))
        guard store.snapshot.capture.selectedSource == "input:bt-airpods",
              store.snapshot.capture.selectedBadge == "Mac 蓝牙",
              store.snapshot.capture.inputs.first?.id == "bt-airpods" else { return fail("sync audio inputs bluetooth priority") }
        store.send(.selectCaptureSource(source: "input:built-in-mic"))
        guard store.snapshot.capture.selectedSource == "input:built-in-mic",
              store.snapshot.capture.selectionMode == "manual" else { return fail("select capture source") }
        store.send(.navigate(section: "capture"))
        guard store.snapshot.section == "capture", store.snapshot.canGoBack == true else { return fail("navigate capture") }
        store.send(.back)
        guard store.snapshot.section == "today" else { return fail("navigate back from capture") }
        guard store.snapshot.workspaces != nil else { return fail("mode workspaces projection") }
        for modeSection in ["notes", "all_day", "live_minutes", "today"] {
            store.send(.navigate(section: modeSection))
            guard store.snapshot.section == modeSection,
                  store.snapshot.activeCapture == nil else {
                return fail("pure navigation \(modeSection)")
            }
        }
        store.send(.createNote(
            title: "Architecture review",
            text: "Keep recording ownership in Rust. The native host renders snapshots.\nVerify speaker merge and reversible inline edits."
        ))
        guard let first = store.snapshot.detail, first.segments.count == 2 else { return fail("create note") }
        let segment = first.segments[0]
        let secondSegment = first.segments[1]
        store.send(.createTask(recordId: first.id, segmentId: segment.id))
        guard let task = store.snapshot.tasks.first else { return fail("create task") }
        store.send(.reviewItem(itemId: task.id, decision: .accept))
        store.send(.createNote(title: "Independent discussion", text: "The blue notebook is on the shelf. 讨论季度预算安排。"))
        guard let second = store.snapshot.detail, store.snapshot.records.count == 2 else { return fail("record isolation") }
        store.send(.selectRecord(recordId: first.id))
        guard store.snapshot.detail?.segments == first.segments else { return fail("select record") }
        store.send(.setSegmentSpeaker(recordId: first.id, segmentId: segment.id, speaker: "发言人 1："))
        store.send(.setSegmentSpeaker(recordId: first.id, segmentId: secondSegment.id, speaker: "林工"))
        guard store.snapshot.detail?.speakers.first?.name == "发言人 1",
              store.snapshot.detail?.speakers.count == 2 else { return fail("set segment speaker") }
        store.send(.editSegmentText(
            recordId: first.id,
            segmentId: segment.id,
            text: "Keep recording ownership strictly in Rust. The native host renders snapshots."
        ))
        guard let editedSeg = store.snapshot.detail?.segments.first(where: { $0.id == segment.id }),
              editedSeg.isEdited == true,
              editedSeg.originalText == segment.text else { return fail("edit segment text") }
        store.send(.renameSpeaker(recordId: first.id, fromSpeaker: "发言人 1", toSpeaker: "林工"))
        guard store.snapshot.detail?.speakers == [
            SpeakerSummarySnapshot(name: "林工", segmentCount: 2, firstSegmentId: segment.id)
        ] else { return fail("rename speaker merge") }
        store.send(.editSegmentText(recordId: first.id, segmentId: segment.id, text: segment.text))
        guard let revertedSeg = store.snapshot.detail?.segments.first(where: { $0.id == segment.id }),
              revertedSeg.isEdited == false,
              revertedSeg.originalText == nil else { return fail("revert segment text") }
        store.send(.ask(question: "recording ownership", scope: "record", recordId: first.id))
        guard let answer = store.snapshot.ask.messages.last,
              answer.role == "assistant", !answer.sources.isEmpty,
              answer.sources.allSatisfy({ $0.recordId == first.id }) else { return fail("scoped source retrieval") }
        let source = answer.sources[0]
        store.send(.openSource(recordId: source.recordId, segmentId: source.segmentId))
        guard store.snapshot.selectedRecordId == first.id, store.snapshot.focusSegmentId == segment.id else {
            return fail("source navigation")
        }
        store.searchRecords("预算")
        guard store.recordSearch.query == "预算",
              let searchHit = store.recordSearch.hits.first(where: { $0.record.id == second.id }),
              searchHit.matchedSegmentId != nil,
              !searchHit.snippet.isEmpty else {
            return fail("search records fts5")
        }
        store.searchRecords("")
        guard store.recordSearch.query.isEmpty,
              store.recordSearch.hits.isEmpty else {
            return fail("clear search records")
        }
        store.setRecordWindow(30)
        guard store.recordWindow.windowDays == 30 else { return fail("set record window 30") }
        store.setRecordWindow(nil)
        guard store.recordWindow.windowDays == nil else { return fail("set record window all") }
        store.send(.setRecordArchived(recordId: second.id, archived: true), nowEpochSec: 1_800_000_000)
        guard store.snapshot.records.first(where: { $0.id == second.id })?.archived == true else {
            return fail("archive lock")
        }
        store.send(.trashRecord(recordId: second.id), nowEpochSec: 1_800_000_005)
        guard store.snapshot.error != nil,
              store.snapshot.trashRecords.isEmpty,
              store.snapshot.records.contains(where: { $0.id == second.id }) else {
            return fail("archive blocks trash")
        }
        store.clearError()
        store.send(.setRecordArchived(recordId: second.id, archived: false), nowEpochSec: 1_800_000_010)
        store.send(.trashRecord(recordId: second.id), nowEpochSec: 1_800_000_015)
        guard !store.snapshot.records.contains(where: { $0.id == second.id }),
              store.snapshot.trashRecords.contains(where: { $0.id == second.id }),
              store.snapshot.undoTrash?.recordId == second.id else {
            return fail("trash record")
        }
        store.send(.restoreRecord(recordId: second.id), nowEpochSec: 1_800_000_020)
        guard store.snapshot.records.contains(where: { $0.id == second.id }),
              store.snapshot.trashRecords.isEmpty,
              store.snapshot.undoTrash == nil else {
            return fail("restore record")
        }
        store.send(.trashRecord(recordId: second.id), nowEpochSec: 1_800_000_025)
        store.send(.purgeRecord(recordId: second.id), nowEpochSec: 1_800_000_030)
        guard !store.snapshot.records.contains(where: { $0.id == second.id }),
              store.snapshot.trashRecords.isEmpty,
              store.snapshot.undoTrash == nil else {
            return fail("purge record")
        }
        guard store.snapshot.error == nil, store.nativeError == nil else { return fail("unexpected error") }
        if let dualFailure = verifyDualLaneRoundTrip(baseDirectory: directory) {
            return fail(dualFailure)
        }
        if let squeezeFailure = verifySilenceSqueezeImportRoundTrip(baseDirectory: directory) {
            return fail(squeezeFailure)
        }
        if let ftsFailure = verifyFts5RecallAndFilterRoundTrip(baseDirectory: directory) {
            return fail(ftsFailure)
        }
        if let allDayFailure = verifyAllDayRollupAndSubSliceRoundTrip(baseDirectory: directory) {
            return fail(allDayFailure)
        }
        print("koe-verify-self: PASS (version=2, records=1, scoped_sources=\(answer.sources.count), dual_lane=ok, silence_squeeze=ok, fts5_recall=ok, all_day_rollup=ok)")
        return 0
    }

    @MainActor
    private static func verifyDualLaneRoundTrip(baseDirectory: URL) -> String? {
        let dir = baseDirectory.appendingPathComponent("dual-lane")
        let store = HostSessionStore(workspacePath: dir.path)
        defer { store.shutdown() }
        let baseNow: UInt64 = 1_800_100_000
        store.send(.configureSpeech(engine: "apple_speech"), nowEpochSec: baseNow)
        store.send(.localAsrReadiness(state: "unavailable", message: "deferred-for-batch"), nowEpochSec: baseNow)
        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "built-in-mic", name: "MacBook Pro 麦克风", transport: "built_in", isDefault: true)
        ]), nowEpochSec: baseNow)
        store.send(.startSystemAudioMeeting, nowEpochSec: baseNow)
        guard let mic = store.snapshot.microphone, mic.includeSystem else {
            return "dual-lane start system audio meeting"
        }
        let recId = mic.recordId
        let sesId = mic.sessionId
        let epoch = mic.epoch
        store.send(.microphonePrepared(recordId: recId, sessionId: sesId, epoch: epoch, clockNs: 0), nowEpochSec: baseNow)
        store.send(.microphoneStarted(recordId: recId, sessionId: sesId, lane: "microphone", sampleRate: 16_000), nowEpochSec: baseNow)
        store.send(.microphoneStarted(recordId: recId, sessionId: sesId, lane: "system", sampleRate: 16_000), nowEpochSec: baseNow)

        var micSeq: UInt64 = 0
        var sysSeq: UInt64 = 0
        guard ingestChunkedSamples(store: store, recordId: recId, sessionId: sesId, lane: "microphone", epoch: epoch, sequence: &micSeq, startNs: 0, sampleCount: 16_000, amplitude: 2_000, now: baseNow + 1),
              ingestChunkedSamples(store: store, recordId: recId, sessionId: sesId, lane: "system", epoch: epoch, sequence: &sysSeq, startNs: 0, sampleCount: 16_000, amplitude: 8_000, now: baseNow + 1),
              ingestChunkedSamples(store: store, recordId: recId, sessionId: sesId, lane: "microphone", epoch: epoch, sequence: &micSeq, startNs: 1_000_000_000, sampleCount: 16_000, amplitude: 7_500, now: baseNow + 2),
              ingestChunkedSamples(store: store, recordId: recId, sessionId: sesId, lane: "system", epoch: epoch, sequence: &sysSeq, startNs: 1_000_000_000, sampleCount: 16_000, amplitude: 0, now: baseNow + 2) else {
            return "dual-lane ingest pcm"
        }

        store.send(.captureAction(action: .end, clockNs: 2_000_000_000), nowEpochSec: baseNow + 2)
        store.send(.microphoneStopped(recordId: recId, sessionId: sesId, lane: "microphone", sequence: micSeq, epoch: epoch), nowEpochSec: baseNow + 2)
        store.send(.microphoneStopped(recordId: recId, sessionId: sesId, lane: "system", sequence: sysSeq, epoch: epoch), nowEpochSec: baseNow + 2)
        store.send(.selectRecord(recordId: recId), nowEpochSec: baseNow + 3)
        guard let detail = store.snapshot.detail,
              detail.captureLanes.contains(where: { $0.lane == "microphone" }),
              detail.captureLanes.contains(where: { $0.lane == "system" }) else {
            return "dual-lane capture lanes persisted"
        }
        store.send(.localAsrReadiness(state: "ready", message: "self-check"), nowEpochSec: baseNow + 3)
        store.send(.transcribe(recordId: recId), nowEpochSec: baseNow + 3)
        guard let track1Op = firstStartOpId(from: store.drainLocalASREffectsData()) else {
            return "dual-lane batch track 1 start"
        }
        store.send(.localAsrResult(operationId: track1Op, text: "对方泄露回声", startMs: 100, endMs: 900, isFinal: true), nowEpochSec: baseNow + 3)
        store.send(.localAsrResult(operationId: track1Op, text: "我方独立发言", startMs: 1_100, endMs: 1_900, isFinal: true), nowEpochSec: baseNow + 3)
        store.send(.localAsrFinished(operationId: track1Op), nowEpochSec: baseNow + 3)
        guard let track2Op = firstStartOpId(from: store.drainLocalASREffectsData()) else {
            return "dual-lane batch track 2 start"
        }
        store.send(.localAsrResult(operationId: track2Op, text: "对方清晰发言", startMs: 100, endMs: 900, isFinal: true), nowEpochSec: baseNow + 4)
        store.send(.localAsrFinished(operationId: track2Op), nowEpochSec: baseNow + 4)
        let segs = store.snapshot.detail?.segments ?? []
        guard segs.count == 2,
              segs[0].speaker == "对方", segs[0].text == "对方清晰发言",
              segs[1].speaker == "我", segs[1].text == "我方独立发言" else {
            return "dual-lane timeline merge and 6dB bleed suppression"
        }
        return nil
    }

    @MainActor
    private static func verifySilenceSqueezeImportRoundTrip(baseDirectory: URL) -> String? {
        let dir = baseDirectory.appendingPathComponent("silence-squeeze")
        let store = HostSessionStore(workspacePath: dir.path)
        defer { store.shutdown() }
        let baseNow: UInt64 = 1_800_100_500
        store.send(.configureSpeech(engine: "apple_speech"), nowEpochSec: baseNow)
        store.send(.localAsrReadiness(state: "ready", message: "self-check"), nowEpochSec: baseNow)

        var samples = [Int16]()
        samples.reserveCapacity(80_000)
        let toneSec: [Int16] = (0..<16_000).map { i in
            Int16(6_000.0 * sin(2.0 * Double.pi * 440.0 * Double(i) / 16_000.0))
        }
        samples.append(contentsOf: toneSec)
        samples.append(contentsOf: [Int16](repeating: 0, count: 48_000))
        samples.append(contentsOf: toneSec)
        let wavURL = baseDirectory.appendingPathComponent("squeeze-probe.wav")
        do {
            try buildWav16kMono(samples: samples).write(to: wavURL)
        } catch {
            return "silence-squeeze write wav fixture"
        }

        store.send(.importFile(path: wavURL.path), nowEpochSec: baseNow)
        guard let importedId = store.snapshot.detail?.id else { return "silence-squeeze import wav" }
        store.send(.transcribe(recordId: importedId), nowEpochSec: baseNow + 1)
        let firstData = store.drainLocalASREffectsData()
        guard let firstEffects = try? LocalSpeechEffect.decodeBinary(firstData),
              let op1 = firstStartOpId(from: firstData) else {
            return "silence-squeeze track 1 start"
        }
        var totalSqueezedSamples = firstEffects.reduce(0) { acc, effect in
            if case let .audio(id, chunk) = effect, id == op1 { return acc + chunk.count }
            return acc
        }
        store.send(.localAsrResult(operationId: op1, text: "首段内容", startMs: 100, endMs: 800, isFinal: true), nowEpochSec: baseNow + 2)
        store.send(.localAsrFinished(operationId: op1), nowEpochSec: baseNow + 2)

        let secondData = store.drainLocalASREffectsData()
        guard let secondEffects = try? LocalSpeechEffect.decodeBinary(secondData),
              let op2 = firstStartOpId(from: secondData) else {
            return "silence-squeeze track 2 start"
        }
        totalSqueezedSamples += secondEffects.reduce(0) { acc, effect in
            if case let .audio(id, chunk) = effect, id == op2 { return acc + chunk.count }
            return acc
        }
        guard totalSqueezedSamples > 0, totalSqueezedSamples < samples.count else {
            return "silence-squeeze reduced sample count"
        }
        store.send(.localAsrResult(operationId: op2, text: "尾段内容", startMs: 250, endMs: 900, isFinal: true), nowEpochSec: baseNow + 3)
        store.send(.localAsrFinished(operationId: op2), nowEpochSec: baseNow + 3)

        let segs = store.snapshot.detail?.segments ?? []
        guard segs.count == 2, segs[1].startMs >= 3_500 else {
            return "silence-squeeze timestamp remap preservation"
        }
        return nil
    }

    @MainActor
    private static func verifyFts5RecallAndFilterRoundTrip(baseDirectory: URL) -> String? {
        let dir = baseDirectory.appendingPathComponent("fts5-recall")
        let store = HostSessionStore(workspacePath: dir.path)
        defer { store.shutdown() }
        let baseNow: UInt64 = 1_800_200_000
        store.send(.createNote(
            title: "早期星云复盘",
            text: "星云内核 星云内核 星云内核 关键架构决议",
            stayOnPage: true
        ), nowEpochSec: baseNow)
        guard let earlyId = store.snapshot.records.first?.id else { return "fts5 seed early record" }
        store.send(.setSegmentSpeaker(recordId: earlyId, segmentId: "S1", speaker: "林工"), nowEpochSec: baseNow)
        for idx in 1...520 {
            store.send(.createNote(
                title: "日常同步 \(idx)",
                text: "星云常规同步条目 \(idx)",
                stayOnPage: true
            ), nowEpochSec: baseNow + UInt64(idx))
        }

        store.searchRecords("星云")
        guard store.recordSearch.hits.contains(where: { $0.record.id == earlyId }) else {
            return "fts5 historical recall beyond 512 hits"
        }
        store.searchRecords("speaker:林工 mode:quick_note 星云")
        guard store.recordSearch.hits.count == 1,
              store.recordSearch.hits.first?.record.id == earlyId else {
            return "fts5 structured speaker and mode filter"
        }
        return nil
    }

    @MainActor
    private static func verifyAllDayRollupAndSubSliceRoundTrip(baseDirectory: URL) -> String? {
        let dir = baseDirectory.appendingPathComponent("all-day-rollup")
        let store = HostSessionStore(workspacePath: dir.path)
        defer { store.shutdown() }
        let baseNow: UInt64 = 1_800_300_000
        store.send(.configureSpeech(engine: "apple_speech"), nowEpochSec: baseNow)
        store.send(.localAsrReadiness(state: "ready", message: "self-check"), nowEpochSec: baseNow)
        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "built-in-mic", name: "MacBook Pro 麦克风", transport: "built_in", isDefault: true)
        ]), nowEpochSec: baseNow)

        func recordAllDaySlice(at ts: UInt64, text: String) -> String? {
            store.send(.localAsrReadiness(state: "unavailable", message: "deferred"), nowEpochSec: ts)
            store.send(.startCaptureMode(mode: .allDay, stayOnPage: true), nowEpochSec: ts)
            guard let mic = store.snapshot.microphone else { return nil }
            let recId = mic.recordId
            store.send(.microphonePrepared(recordId: recId, sessionId: mic.sessionId, epoch: mic.epoch, clockNs: 0), nowEpochSec: ts)
            store.send(.microphoneStarted(recordId: recId, sessionId: mic.sessionId, lane: "microphone", sampleRate: 16_000), nowEpochSec: ts)
            var seq: UInt64 = 0
            guard ingestChunkedSamples(store: store, recordId: recId, sessionId: mic.sessionId, lane: "microphone", epoch: mic.epoch, sequence: &seq, startNs: 0, sampleCount: 16_000, amplitude: 5_000, now: ts + 1) else {
                return nil
            }
            store.send(.captureAction(action: .end, clockNs: 1_000_000_000), nowEpochSec: ts + 2)
            store.send(.microphoneStopped(recordId: recId, sessionId: mic.sessionId, lane: "microphone", sequence: seq, epoch: mic.epoch), nowEpochSec: ts + 2)
            store.send(.localAsrReadiness(state: "ready", message: "self-check"), nowEpochSec: ts + 2)
            store.send(.transcribe(recordId: recId), nowEpochSec: ts + 2)
            guard let opId = firstStartOpId(from: store.drainLocalASREffectsData()) else { return nil }
            store.send(.localAsrResult(operationId: opId, text: text, startMs: 0, endMs: 1_000, isFinal: true), nowEpochSec: ts + 2)
            store.send(.localAsrFinished(operationId: opId), nowEpochSec: ts + 2)
            return recId
        }

        guard let slice1 = recordAllDaySlice(at: baseNow, text: "上午第一段全天切片讨论架构边界") else {
            return "all-day slice 1 capture"
        }
        guard let slice2 = recordAllDaySlice(at: baseNow + 10, text: "上午第二段全天切片确认每日回顾") else {
            return "all-day slice 2 capture"
        }
        store.send(.navigate(section: "all_day"), nowEpochSec: baseNow + 20)
        let allDay = store.allDayWorkspace
        let allSlices = allDay.spans.flatMap(\.slices)
        guard allSlices.contains(where: { $0.recordId == slice1 }),
              allSlices.contains(where: { $0.recordId == slice2 }),
              allDay.canGenerateDailyRollup else {
            return "all-day sub-slice projection and rollup readiness"
        }
        if let targetSlice = allSlices.first(where: { $0.recordId == slice2 }) {
            store.send(targetSlice.jumpCommand, nowEpochSec: baseNow + 21)
            guard store.snapshot.selectedRecordId == slice2 else {
                return "all-day sub-slice direct jump"
            }
        }
        store.send(.generateDailyRollup(date: allDay.selectedDate), nowEpochSec: baseNow + 22)
        guard store.snapshot.error != nil, store.allDayWorkspace.dailyReview?.mode != "ai" else {
            return "all-day offline rollup refusal without fake prose"
        }
        return nil
    }

    @MainActor
    private static func ingestChunkedSamples(
        store: HostSessionStore,
        recordId: String,
        sessionId: String,
        lane: String,
        epoch: UInt64,
        sequence: inout UInt64,
        startNs: UInt64,
        sampleCount: Int,
        amplitude: Int16,
        now: UInt64
    ) -> Bool {
        let chunkSize = 4_000
        var offset = 0
        while offset < sampleCount {
            let count = min(chunkSize, sampleCount - offset)
            let chunkNs = startNs + UInt64(offset) * 1_000_000_000 / 16_000
            let samples = [Int16](repeating: amplitude, count: count)
            let receipt = store.ingestMicrophonePCM(
                recordId: recordId,
                sessionId: sessionId,
                lane: lane,
                sequence: sequence,
                epoch: epoch,
                capturedStartNs: chunkNs,
                samples: samples,
                nowEpochSec: now
            )
            guard receipt.status == .accepted else { return false }
            sequence = receipt.nextSequence
            offset += count
        }
        return true
    }

    private static func firstStartOpId(from effectsData: Data) -> UInt64? {
        guard let effects = try? LocalSpeechEffect.decodeBinary(effectsData) else { return nil }
        for effect in effects {
            if case let .start(opId, _) = effect {
                return opId
            }
        }
        return nil
    }

    private static func buildWav16kMono(samples: [Int16]) -> Data {
        let dataBytes = UInt32(samples.count * 2)
        let riffSize = dataBytes + 36
        var wav = Data(capacity: Int(riffSize + 8))
        wav.append(contentsOf: [0x52, 0x49, 0x46, 0x46])
        withUnsafeBytes(of: riffSize.littleEndian) { wav.append(contentsOf: $0) }
        wav.append(contentsOf: [0x57, 0x41, 0x56, 0x45, 0x66, 0x6D, 0x74, 0x20])
        withUnsafeBytes(of: UInt32(16).littleEndian) { wav.append(contentsOf: $0) }
        withUnsafeBytes(of: UInt16(1).littleEndian) { wav.append(contentsOf: $0) }
        withUnsafeBytes(of: UInt16(1).littleEndian) { wav.append(contentsOf: $0) }
        withUnsafeBytes(of: UInt32(16_000).littleEndian) { wav.append(contentsOf: $0) }
        withUnsafeBytes(of: UInt32(32_000).littleEndian) { wav.append(contentsOf: $0) }
        withUnsafeBytes(of: UInt16(2).littleEndian) { wav.append(contentsOf: $0) }
        withUnsafeBytes(of: UInt16(16).littleEndian) { wav.append(contentsOf: $0) }
        wav.append(contentsOf: [0x64, 0x61, 0x74, 0x61])
        withUnsafeBytes(of: dataBytes.littleEndian) { wav.append(contentsOf: $0) }
        for sample in samples {
            withUnsafeBytes(of: sample.littleEndian) { wav.append(contentsOf: $0) }
        }
        return wav
    }

    @MainActor
    public static func runSmokeTest() -> Int32 {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("koe-smoke-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        store.send(.createNote(title: "Persistence check", text: "Use a durable recording identifier for every saved item."))
        guard let detail = store.snapshot.detail, let segment = detail.segments.first else {
            store.shutdown()
            return fail("create persistence fixture")
        }
        store.send(.saveMemory(recordId: detail.id, segmentId: segment.id))
        guard let memory = store.snapshot.memories.first else { store.shutdown(); return fail("save memory") }
        store.send(.reviewItem(itemId: memory.id, decision: .accept))
        store.send(.setRecordProject(recordId: detail.id, project: "自检项目"))
        guard store.snapshot.workspaces?.quickNote.inboxCount == 0 else {
            store.shutdown()
            return fail("set record project inbox count")
        }
        store.send(.setBleAutoConnect(enabled: false))
        store.shutdown()
        let restored = HostSessionStore(workspacePath: directory.path)
        defer { restored.shutdown() }
        restored.send(.selectRecord(recordId: detail.id))
        guard restored.snapshot.records.count == 1,
              restored.snapshot.records.first?.project == "自检项目",
              restored.snapshot.detail?.segments == detail.segments,
              restored.snapshot.memories.contains(where: { $0.id == memory.id && $0.state == "accepted" }),
              restored.snapshot.device.autoConnect == false,
              restored.snapshot.error == nil, restored.nativeError == nil else { return fail("restore saved state") }
        restored.shutdown()

        if let wiringFailure = runHostDelegateSmokeWiring(workspaceDirectory: directory, recordId: detail.id) {
            return fail(wiringFailure)
        }
        print("koe-smoke-test: PASS (version=2, persisted_record=1, accepted_memory=1, host_wiring=ok)")
        return 0
    }

    @MainActor
    private static func runHostDelegateSmokeWiring(workspaceDirectory: URL, recordId: String) -> String? {
        let diagnostics = HostDiagnosticLog()
        let bleDefaults = SmokeBluetoothDefaultsStore()
        let audioListener = SmokeCoreAudioPropertyListener()
        let exportFileURL = workspaceDirectory.appendingPathComponent("smoke-export.md")
        let panelPresenter = SmokeFilePanelPresenter(exportURL: exportFileURL)
        let smokeInputs = [
            MicrophoneInput(id: "smoke-mic", name: "Smoke Mic", transport: "built_in", isDefault: true)
        ]

        let delegate = KoeAppDelegate(
            playback: NativePlayback(),
            bluetoothBridge: BluetoothBridge(defaultsStore: bleDefaults),
            files: NativeFileActions(panelPresenter: panelPresenter),
            audioInputMonitor: CoreAudioInputMonitor(listener: audioListener),
            defaultInputsProvider: { smokeInputs },
            makeDefaultStore: {
                HostSessionStore(
                    workspacePath: workspaceDirectory.path,
                    credentials: NativeCredentials(workspaceOverride: true),
                    diagnostics: diagnostics
                )
            }
        )

        let store = delegate.ensureSessionStore()
        guard store.handle != 0 else { return "host delegate ensureSessionStore" }

        let metadata: [String: Any]
        if let bundleInfo = Bundle.main.infoDictionary,
           let version = bundleInfo["CFBundleShortVersionString"] as? String,
           !version.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            metadata = bundleInfo
        } else {
            metadata = [
                "CFBundleShortVersionString": AppUpdateSnapshot.defaultVersion,
                "CFBundleVersion": AppUpdateSnapshot.defaultBuild
            ]
        }
        delegate.syncAppMetadataIfNeeded(infoDictionary: metadata)
        delegate.syncAudioInputsIfNeeded(force: true, inputsProvider: { smokeInputs })
        guard store.snapshot.capture.inputs.contains(where: { $0.id == "smoke-mic" }) else {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            return "host delegate syncAudioInputsIfNeeded"
        }

        let menu = delegate.buildStatusMenu()
        guard menu.items.count >= HostSection.menuSections.count else {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            return "host delegate buildStatusMenu"
        }

        delegate.bluetoothBridge.activateHost(allowsCoreBluetooth: false)
        guard delegate.bluetoothBridge.isHostActivated else {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            return "host delegate bluetooth activateHost"
        }

        delegate.files.exportRecord(recordId)
        guard FileManager.default.fileExists(atPath: exportFileURL.path) else {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            return "host delegate file export"
        }

        delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
        guard store.handle == 0,
              !delegate.bluetoothBridge.isHostActivated,
              !audioListener.isActive,
              store.snapshot.error == nil,
              store.nativeError == nil,
              diagnostics.recentEntries().filter({ $0.level == "error" }).isEmpty else {
            return "host delegate clean teardown"
        }
        return nil
    }

    private static func fail(_ stage: String) -> Int32 {
        fputs("Koe self-check failed: \(stage)\n", stderr)
        return 1
    }
}
