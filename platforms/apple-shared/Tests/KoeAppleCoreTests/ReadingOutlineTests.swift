import Foundation
import Testing
@testable import KoeAppleCore

@Test func timedTranscriptRetainsPerFileAudioAvailability() throws {
    let json = #"[{"id":"S1","text":"可回听","startMs":0,"endMs":1120,"timed":true,"audioAvailable":true},{"id":"S2","text":"只读","startMs":8000,"endMs":9200,"timed":true,"audioAvailable":false},{"id":"S3","text":"旧快照","startMs":9300,"endMs":9400}]"#
    let lines = try JSONDecoder().decode([SegmentSnapshot].self, from: Data(json.utf8))
    #expect(lines[1].timed == true)
    #expect(lines[1].startMs == 8000)
    #expect(lines.map(\.canReplay) == [true, false, true])
    let encoded = try JSONEncoder().encode(lines)
    let data = try #require(JSONSerialization.jsonObject(with: encoded) as? [[String: Any]])
    #expect(data[0]["audioAvailable"] as? Bool == true)
    #expect(data[1]["audioAvailable"] as? Bool == false)
    #expect(data[2]["audioAvailable"] == nil)
}

@Test func chaptersResolveStableTranscriptIDsRegardlessOfHeaderCount() throws {
    let platforms = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().deletingLastPathComponent()
    let data = try Data(contentsOf: platforms.appendingPathComponent("ios/Tests/Fixtures/ios-rich-snapshot.json"))
    let snapshot = try JSONDecoder().decode(HostSnapshot.self, from: data)
    let detail = try #require(snapshot.detail)
    let first = try #require(detail.transcriptSource(detail.segments[0].id))
    let second = try #require(detail.transcriptSource(detail.segments[1].id))
    #expect(RecordDetailSnapshot.deduplicatedHighlights([second, first, second]) == [second, first])
    #expect(RecordDetailSnapshot.highlightPreviewQuote(" \n ") == "重点段落")
    #expect(RecordDetailSnapshot.highlightPreviewQuote(" 一\n 二 三", maxCharacters: 3) == "一 二…")
    let minutes = try #require(detail.currentMinutes)
    #expect(snapshot.records.first?.summaryPreview == minutes.overview)
    #expect(minutes.sections(recordTitle: detail.title).map { $0.heading } == ["总览", "1  阶段结论", "行动"])
    let chapter = try #require(minutes.chapters.first)
    #expect(detail.transcriptSource(chapter.segmentId)?.startMs == 12_000)
    let point = try #require(minutes.topics.first?.points.first?.citations.first)
    #expect(detail.transcriptSource(point)?.segmentId == detail.segments[1].id)
    #expect(detail.transcriptSource("missing") == nil)
}

@Test @MainActor func nextStepsPreservesDraftAndScopesTheQuestionWithoutSubmitting() throws {
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: directory) }
    let store = HostSessionStore(workspacePath: directory.path)
    defer { store.shutdown() }
    store.send(.createNote(title: "读书笔记", text: "先读目录。再梳理各章论据。"))
    let id = try #require(store.recordDetail.detail?.id)
    store.askDraft = "  尚未发送的提问  "
    #expect(store.prepareNextSteps(recordId: id))
    #expect(store.askDraft == "  尚未发送的提问  ")
    #expect(store.ask.recordId == id)
    #expect(store.ask.messages.isEmpty)
    store.askDraft = ""
    #expect(store.prepareNextSteps(recordId: id))
    #expect(store.askDraft == StructuredMinutesSnapshot.nextStepsQuestion)
    #expect(store.ask.messages.isEmpty)
}

@Test func importedSectionsRemainAlongsideTheOutlineWithoutRepeatingDerivedText() throws {
    let platforms = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().deletingLastPathComponent()
    let data = try Data(contentsOf: platforms.appendingPathComponent("ios/Tests/Fixtures/ios-rich-snapshot.json"))
    let snapshot = try JSONDecoder().decode(HostSnapshot.self, from: data)
    let detail = try #require(snapshot.detail)
    var payload = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(detail)) as? [String: Any])
    payload["summary"] = [
        ["title": "旧版纪要（未验证来源） notes", "text": "迁移原稿", "sources": [], "imported": true],
        ["title": "摘要", "text": "派生概述", "sources": []]
    ]
    let mixed = try JSONDecoder().decode(RecordDetailSnapshot.self, from: JSONSerialization.data(withJSONObject: payload))
    #expect(mixed.currentMinutes != nil)
    #expect(mixed.visibleSummary.map { $0.text } == ["迁移原稿"])
    payload["minutesStale"] = true
    let stale = try JSONDecoder().decode(RecordDetailSnapshot.self, from: JSONSerialization.data(withJSONObject: payload))
    #expect(stale.currentMinutes == nil)
    #expect(stale.summary == mixed.summary)
    #expect(stale.visibleSummary.map { $0.text } == ["迁移原稿"])

    var freshWithoutOutline = mixed
    freshWithoutOutline.structuredMinutes = nil
    #expect(freshWithoutOutline.visibleSummary.map { $0.text } == ["迁移原稿", "派生概述"])
}
