import Foundation
import KoeMacUI
import SQLite3
import XCTest
@testable import Koe

struct SavedCapture {
    struct Metadata: Decodable {
        let captureLanes: [Record.Lane]
    }
    struct Record {
        struct Lane: Decodable {
            struct Span: Decodable {
                let epoch: UInt64
                let startNs: UInt64
                let sampleCount: UInt64
            }
            let sampleRate: UInt32?
            let interruption: String?
            let timeline: [Span]
        }
        let durationMs: UInt64
        let captureLanes: [Lane]
    }
    static func read(_ root: URL) throws -> Record {
        let dbPath = root.appendingPathComponent("workspace.db").path
        var db: OpaquePointer?
        guard sqlite3_open_v2(dbPath, &db, SQLITE_OPEN_READONLY, nil) == SQLITE_OK, let db else {
            let msg = db.flatMap { String(cString: sqlite3_errmsg($0)) } ?? "open failed"
            sqlite3_close(db)
            throw NSError(domain: "SavedCapture", code: 1, userInfo: [NSLocalizedDescriptionKey: msg])
        }
        defer { sqlite3_close(db) }
        var stmt: OpaquePointer?
        let sql = "SELECT duration_ms, metadata_json FROM records ORDER BY rowid ASC LIMIT 1"
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else {
            let msg = String(cString: sqlite3_errmsg(db))
            throw NSError(domain: "SavedCapture", code: 2, userInfo: [NSLocalizedDescriptionKey: msg])
        }
        defer { sqlite3_finalize(stmt) }
        guard sqlite3_step(stmt) == SQLITE_ROW else {
            throw NSError(domain: "SavedCapture", code: 3, userInfo: [NSLocalizedDescriptionKey: "no record row"])
        }
        let durationMs = UInt64(bitPattern: sqlite3_column_int64(stmt, 0))
        let metadataText = String(cString: sqlite3_column_text(stmt, 1))
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let meta = try decoder.decode(Metadata.self, from: Data(metadataText.utf8))
        return Record(durationMs: durationMs, captureLanes: meta.captureLanes)
    }
}

extension NativeCaptureIntegrationTests {
    func testAuthorizationDelayAndDeliveryDelayDoNotMoveCapturedSamples() async throws {
        try await fixture { store, source, capture, root in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            XCTAssertEqual(store.snapshot.microphone?.phase, "starting")
            XCTAssertNil(store.snapshot.microphone?.clockNs)
            source.clockNs = 30_000_000_000
            source.firstOffsetNs = 10_000_000
            source.permission?(true)
            await self.awaitRecording(store)
            XCTAssertEqual(store.snapshot.microphone?.clockNs, 30_000_000_000)
            source.receive?(Array(repeating: 5, count: 1600))
            source.clockNs = 90_000_000_000
            capture.apply()
            store.send(.captureAction(action: .end))
            XCTAssertNil(store.snapshot.microphone)
            let record = try SavedCapture.read(root)
            XCTAssertEqual(record.durationMs, 110)
            XCTAssertEqual(record.captureLanes[0].timeline[0].startNs, 10_000_000)
            XCTAssertEqual(record.captureLanes[0].timeline[0].sampleCount, 1600)
        }
    }

    func testResumeWaitsForPermissionAndKeepsSequenceWhileIgnoringOldCallbacks() async throws {
        try await fixture { store, source, capture, root in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            source.permission?(true)
            await self.awaitRecording(store)
            let oldReceive = source.emit
            let oldFailure = source.failure
            source.receive?(Array(repeating: 1, count: 160))
            source.tail = Array(repeating: 2, count: 160)
            store.send(.captureAction(action: .pause))
            XCTAssertEqual(store.snapshot.microphone?.phase, "paused")
            XCTAssertEqual(store.snapshot.microphone?.nextSequence, 2)
            capture.resume()
            capture.resume()
            XCTAssertEqual(source.permissionRequests, 2)
            source.clockNs = 60_000_000_000
            XCTAssertEqual(store.snapshot.microphone?.phase, "paused")
            XCTAssertEqual(source.starts, 1)
            source.permission?(true)
            await self.awaitState { store.snapshot.microphone?.epoch == 1 && source.starts == 2 }
            oldReceive?(CapturedPCM(samples: [99], capturedStartNs: 60_000_000_000))
            oldFailure?("late source failure")
            source.receive?(Array(repeating: 3, count: 320))
            capture.apply()
            XCTAssertEqual(store.snapshot.microphone?.phase, "recording")
            XCTAssertEqual(store.snapshot.microphone?.nextSequence, 3)
            store.send(.captureAction(action: .end))
            let record = try SavedCapture.read(root)
            XCTAssertEqual(record.durationMs, 40)
            XCTAssertNil(record.captureLanes[0].interruption)
            XCTAssertEqual(record.captureLanes[0].timeline.map(\.epoch), [0, 1])
            XCTAssertEqual(record.captureLanes[0].timeline.map(\.startNs), [0, 20_000_000])
            XCTAssertEqual(record.captureLanes[0].timeline.map(\.sampleCount), [320, 320])
        }
    }

    func testResumePermissionDenialPreservesAudioAndEndsQuit() async throws {
        try await fixture { store, source, capture, root in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            source.permission?(true)
            await self.awaitRecording(store)
            source.receive?([1, 2])
            store.send(.captureAction(action: .pause))
            capture.resume()
            source.permission?(false)
            await self.awaitState { store.snapshot.microphone == nil }
            XCTAssertEqual(source.starts, 1)
            XCTAssertNotNil(try SavedCapture.read(root).captureLanes[0].interruption)
            store.send(.requestQuit)
            XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready")
        }
    }

    func testResumeStartFailureAfterCallbacksDiscardsOnlyTheNewEpoch() async throws {
        try await resumeFailure(changedRate: false)
    }

    func testResumeChangedRateCannotMixSamplesIntoExistingWav() async throws {
        try await resumeFailure(changedRate: true)
    }

    private func resumeFailure(changedRate: Bool) async throws {
        try await fixture { store, source, capture, root in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            source.permission?(true)
            await self.awaitRecording(store)
            let id = try XCTUnwrap(store.snapshot.microphone?.recordId)
            source.receive?([1, 2])
            store.send(.captureAction(action: .pause))
            source.clockNs = 30_000_000_000
            source.startSamples = [7, 8]
            source.tail = [9, 10]
            source.sampleRate = changedRate ? 48_000 : 16_000
            source.throwAfterStartSamples = !changedRate
            capture.resume()
            source.permission?(true)
            await self.awaitState { store.snapshot.microphone == nil }
            XCTAssertEqual(source.starts, 2)
            store.send(.requestQuit)
            XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready")
            let data = try Data(contentsOf: root.appendingPathComponent("audio/\(id).wav"))
            XCTAssertEqual(Array(data.dropFirst(44)), [1, 0, 2, 0])
            let lane = try SavedCapture.read(root).captureLanes[0]
            XCTAssertEqual(lane.sampleRate, 16000)
            XCTAssertNotNil(lane.interruption)
            XCTAssertEqual(lane.timeline.map(\.epoch), [0])
        }
    }

    func testLateResumePermissionAfterQuitCannotStartTheNextSession() async throws {
        try await fixture { store, source, capture, _ in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            source.permission?(true)
            await self.awaitRecording(store)
            source.receive?([1, 2])
            store.send(.captureAction(action: .pause))
            capture.resume()
            let oldPermission = source.permission
            store.send(.requestQuit)
            XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready")
            store.send(.cancelQuit)
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            oldPermission?(true)
            source.permission?(true)
            await self.awaitRecording(store)
            XCTAssertEqual(source.starts, 2)
            XCTAssertEqual(store.snapshot.microphone?.epoch, 0)
        }
    }

    func testStartedWithoutAnyCallbackCanCancelOrQuit() async throws {
        for isQuit in [false, true] {
            try await fixture { store, source, _, _ in
                store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
                source.permission?(true)
                await self.awaitRecording(store)
                if isQuit { store.send(.requestQuit) } else { store.send(.captureAction(action: .cancel)) }
                XCTAssertNil(store.snapshot.microphone)
                XCTAssertTrue(store.snapshot.records.isEmpty)
                XCTAssertEqual(store.snapshot.lifecycle?.keepAwake, false)
                if isQuit { XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready") }
            }
        }
    }

    func testRejectedFirstSampleBeforeClockStopsAndDoesNotStrandQuit() async throws {
        try await fixture { store, source, capture, _ in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            source.permission?(true)
            await self.awaitRecording(store)
            source.emit?(CapturedPCM(samples: [7, 8], capturedStartNs: source.clockNs - 1))
            capture.apply()
            XCTAssertNil(store.snapshot.microphone)
            XCTAssertTrue(store.snapshot.records.isEmpty)
            XCTAssertTrue(store.snapshot.notice?.contains("时钟") == true)
            store.send(.requestQuit)
            XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready")
        }
    }

    func testExcessiveGapPreservesOnlyAcceptedAudioAndAllowsQuit() async throws {
        try await fixture { store, source, capture, root in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            source.permission?(true)
            await self.awaitRecording(store)
            let id = try XCTUnwrap(store.snapshot.microphone?.recordId)
            source.receive?([1, 2]); capture.apply()
            source.emit?(CapturedPCM(samples: [7, 8], capturedStartNs: 20_000_000_000))
            source.tail = [9, 10]
            store.send(.requestQuit)
            XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready")
            XCTAssertNil(store.snapshot.microphone)
            let data = try Data(contentsOf: root.appendingPathComponent("audio/\(id).wav"))
            XCTAssertEqual(Array(data.dropFirst(44)), [1, 0, 2, 0])
            XCTAssertNotNil(try SavedCapture.read(root).captureLanes[0].interruption)
        }
    }

    func testQueueOverflowSavesAllAcceptedBlocksWithInterruption() async throws {
        try await fixture { store, source, capture, root in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            source.permission?(true)
            await self.awaitRecording(store)
            let id = try XCTUnwrap(store.snapshot.microphone?.recordId)
            for value in 1...65 { source.receive?([Int16(value)]) }
            capture.apply()
            XCTAssertNil(store.snapshot.microphone)
            let data = try Data(contentsOf: root.appendingPathComponent("audio/\(id).wav"))
            XCTAssertEqual(Array(data.dropFirst(44)), (1...64).flatMap { [UInt8($0), 0] })
            XCTAssertNotNil(try SavedCapture.read(root).captureLanes[0].interruption)
            store.send(.requestQuit)
            XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready")
        }
    }
}

extension NativeCaptureIntegrationTests {
    func testFailureDuringPauseFenceSavesTailAndCannotBecomePaused() async throws {
        try await fixture { store, source, _, root in
            store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            source.permission?(true)
            await self.awaitRecording(store)
            let id = try XCTUnwrap(store.snapshot.microphone?.recordId)
            source.receive?([1, 2])
            source.tail = [3, 4]
            source.stopFailure = "input changed during final callback"
            store.send(.captureAction(action: .pause))
            XCTAssertNil(store.snapshot.microphone)
            let data = try Data(contentsOf: root.appendingPathComponent("audio/\(id).wav"))
            XCTAssertEqual(Array(data.dropFirst(44)), [1, 0, 2, 0, 3, 0, 4, 0])
            XCTAssertNotNil(try SavedCapture.read(root).captureLanes[0].interruption)
            store.send(.requestQuit)
            XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready")
        }
    }
}

extension NativeCaptureIntegrationTests {
    func testDualLaneStaggeredRatesSurvivePauseResumeQuitDrainAndReopen() async throws {
        try await dualFixture { store, microphone, system, capture, root in
            store.send(.setCaptureSystemAudio(enabled: true)); store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
            microphone.permission?(true)
            await Task.yield()
            XCTAssertEqual(store.snapshot.microphone?.phase, "starting")
            XCTAssertEqual(microphone.starts, 0, "audio must wait until every requested lane answered")
            system.firstOffsetNs = 5_000_000
            system.authorization?(.authorized)
            await self.awaitRecording(store)
            let id = try XCTUnwrap(store.snapshot.microphone?.recordId)
            system.receive(Array(repeating: 2, count: 480))
            microphone.receive?(Array(repeating: 1, count: 160))
            capture.apply()
            microphone.tail = Array(repeating: 3, count: 160)
            system.tail = Array(repeating: 4, count: 480)
            store.send(.captureAction(action: .pause))
            XCTAssertEqual(store.snapshot.microphone?.phase, "paused")
            XCTAssertEqual(store.snapshot.microphone?.lanes["microphone"]?.nextSequence, 2)
            XCTAssertEqual(store.snapshot.microphone?.lanes["system"]?.nextSequence, 2)
            microphone.clockNs = 9_000_000_000
            system.firstOffsetNs = 0
            capture.resume()
            XCTAssertEqual(system.authorizations, 2)
            microphone.permission?(true)
            system.authorization?(.authorized)
            await self.awaitState { store.snapshot.microphone?.epoch == 1 && system.starts == 2 && microphone.starts == 2 }
            microphone.receive?(Array(repeating: 5, count: 160))
            system.receive(Array(repeating: 6, count: 480))
            microphone.tail = Array(repeating: 7, count: 160)
            system.tail = Array(repeating: 8, count: 480)
            store.send(.requestQuit)
            XCTAssertEqual(store.snapshot.lifecycle?.quitPhase, "ready")
            XCTAssertNil(store.snapshot.microphone)
            store.shutdown()

            let reopened = HostSessionStore(workspacePath: root.path)
            defer { reopened.shutdown() }
            XCTAssertEqual(reopened.snapshot.records.map(\.id), [id])
            func values(_ asset: String) throws -> [Int16] {
                let bytes = try self.pcm(root, asset)
                return stride(from: 0, to: bytes.count, by: 2).map { Int16(bytes[$0]) | Int16(bytes[$0 + 1]) << 8 }
            }
            XCTAssertEqual(try values(id), [1, 3, 5, 7].flatMap { Array(repeating: Int16($0), count: 160) })
            XCTAssertEqual(try values("\(id)-system"), [2, 4, 6, 8].flatMap { Array(repeating: Int16($0), count: 480) })
            let record = try SavedCapture.read(root)
            XCTAssertEqual(record.captureLanes.map(\.sampleRate), [16_000, 48_000])
            XCTAssertTrue(record.captureLanes.allSatisfy { $0.interruption == nil })
            XCTAssertEqual(record.captureLanes.map { $0.timeline.map(\.epoch) }, [[0, 1], [0, 1]])
            XCTAssertEqual(record.captureLanes[1].timeline[0].startNs, 5_000_000)
            XCTAssertEqual(record.captureLanes[0].timeline[1].startNs, record.captureLanes[1].timeline[1].startNs)
        }
    }
}
