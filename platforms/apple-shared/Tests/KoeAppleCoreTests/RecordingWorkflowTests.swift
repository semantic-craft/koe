import Foundation
import Testing
@testable import KoeAppleCore

@MainActor
struct RecordingWorkflowTests {
    private func fixture() throws -> [String: Any] {
        let data = try JSONEncoder().encode(HostSnapshot.empty)
        var json = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        json["generation"] = 42
        json["section"] = "detail"
        let item = ["recordId": "clip-A", "title": "周会", "reason": "等待转写", "action": "transcribe"]
        json["pendingQueue"] = ["totalCount": 27, "items": [item], "currentId": "clip-A", "nextId": "clip-B"] as [String: Any]
        json["resumeListening"] = ["recordId": "clip-B", "title": "回访", "positionMs": 61_250, "durationMs": 307_000] as [String: Any]
        let detail = RecordDetailSnapshot(
            id: "clip-A", title: "周会", createdAtEpochSec: 100, durationMs: 100_000, source: "录音",
            status: "待转写", segments: [], summary: [], highlights: []
        )
        json["detail"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(detail))
        return json
    }

    @Test func snapshotRetainsWorkflowAcrossSlicesAndIncrementalUpdates() throws {
        let data = try JSONSerialization.data(withJSONObject: fixture())
        let decoded = try JSONDecoder().decode(HostSnapshot.self, from: data)
        let store = HostSessionStore(workspacePath: URL.temporaryDirectory.path, deferInitialOpen: true)
        defer { store.shutdown() }
        #expect(store.decodeAndApplySnapshot(decoded).accepted)
        #expect(store.today.proposedActionCount == 0)
        #expect(store.today.pendingQueue.totalCount == 27)
        #expect(store.today.resumeListening?.recordId == "clip-B")
        #expect(store.recordDetail.pendingRecording?.reason == "等待转写")
        #expect(store.recordDetail.pendingRecording?.processingAction?.command == .transcribe(recordId: "clip-A"))
        #expect(store.recordDetail.nextPending == .nextPending(recordId: "clip-A"))
        let playing = store.snapshot.updatingPlayback(generation: 43, positionMs: 1_500, isPlaying: true)
        let capturing = playing.updatingMicrophoneProgress(
            generation: 44, lane: "mic", nextSequence: 2, durationMs: 50, level: 0.1, sampleCount: 800
        )
        #expect(capturing.pendingQueue == decoded.pendingQueue)
        #expect(capturing.resumeListening?.positionMs == 61_250)
        store.setUISlicesActive(false)
        #expect(store.decodeAndApplySnapshot(capturing).accepted)
        #expect(!store.decodeAndApplySnapshot(.empty).accepted)
        store.setUISlicesActive(true)
        #expect(store.snapshot.pendingQueue == decoded.pendingQueue)
        #expect(store.snapshot.resumeListening == decoded.resumeListening)
    }

    @Test func currentRecordingMayLeaveQueueButNextRemainsAvailable() throws {
        var snapshot = try JSONDecoder().decode(HostSnapshot.self, from: JSONSerialization.data(withJSONObject: fixture()))
        snapshot.pendingQueue = PendingQueueSnapshot(totalCount: 1, items: [], currentId: "clip-A", nextId: "clip-B")
        let slice = RecordDetailSlice(snapshot: snapshot)
        #expect(slice.pendingRecording == nil)
        #expect(slice.nextPending == .nextPending(recordId: "clip-A"))
        snapshot.pendingQueue = PendingQueueSnapshot(totalCount: 1, items: [], currentId: "clip-A", nextId: nil)
        #expect(RecordDetailSlice(snapshot: snapshot).nextPending == nil)
        snapshot.pendingQueue = PendingQueueSnapshot(totalCount: 2, items: [], currentId: "clip-B", nextId: "clip-C")
        #expect(RecordDetailSlice(snapshot: snapshot).nextPending == nil)
    }

    @Test func wholeNoteShowsItemsSourcedOnlyFromALaterPart() throws {
        var json = try fixture()
        var detail = try #require(json["detail"] as? [String: Any])
        detail["segments"] = [
            ["id": "S2", "recordId": "clip-B", "segmentId": "S1", "text": "发资料", "startMs": 4_000, "endMs": 5_000]
        ]
        json["detail"] = detail
        func item(_ id: String, _ part: String, _ state: String = "proposed") -> [String: Any] {
            let source: [String: Any] = ["recordId": part, "segmentId": "S1", "title": "周会", "quote": "发资料", "startMs": 0]
            return ["id": id, "text": "发资料", "state": state, "completed": false, "sources": [source]]
        }
        let rows = [item("first", "clip-A"), item("last", "clip-B"), item("other", "clip-C"), item("hidden", "clip-B", "dismissed")]
        json["tasks"] = rows
        json["memories"] = rows
        let data = try JSONSerialization.data(withJSONObject: json)
        let slice = RecordDetailSlice(snapshot: try JSONDecoder().decode(HostSnapshot.self, from: data))
        #expect(slice.recordTasks.map(\.id) == ["first", "last"])
        #expect(slice.recordMemories.map(\.id) == ["first", "last"])
        #expect(slice.recordTasks.last?.sources.first?.recordId == "clip-B")
    }

    @Test func workflowCommandPayloadsAreLimitedToRecordIdentity() throws {
        let commands: [(HostCommand, String)] = [
            (.openPending(recordId: "clip-A"), "open_pending"),
            (.nextPending(recordId: "clip-A"), "next_pending"),
            (.resumeListening(recordId: "clip-A"), "resume_listening")
        ]
        for (command, type) in commands {
            let data = try JSONEncoder().encode(command)
            let payload = try #require(JSONSerialization.jsonObject(with: data) as? [String: String])
            #expect(payload == ["type": type, "recordId": "clip-A"])
        }
    }

    @Test func searchLabelsAndLegacySnapshots() throws {
        var json = try fixture()
        json.removeValue(forKey: "pendingQueue")
        json.removeValue(forKey: "resumeListening")
        let record = RecordSnapshot(id: "clip-A", title: "周会", createdAtEpochSec: 0, durationMs: 10_000,
                                    source: "录音", status: "完成", segmentCount: 1, preview: "", archived: false)
        let encoded = try JSONSerialization.jsonObject(with: JSONEncoder().encode(record))
        let categories = ["title", "project", "summary", "item", "transcript", "mode", "future"]
        var hits: [[String: Any]] = categories.map { ["record": encoded, "category": $0] }
        hits.append(["record": encoded, "matchedSegmentId": "seg-1"])
        json["recordSearch"] = ["hits": hits]
        let snapshot = try JSONDecoder().decode(HostSnapshot.self, from: JSONSerialization.data(withJSONObject: json))
        #expect(!TodaySlice(snapshot: snapshot).hasRecordingActions)
        #expect(snapshot.pendingQueue == .empty)
        #expect(snapshot.recordSearch.hits.map(\.categoryLabel) == ["标题", "项目", "纪要", "事项", "原文", "模式", nil, nil])
        #expect(snapshot.recordSearch.hits.last?.matchedSegmentId == "seg-1")
    }
}
