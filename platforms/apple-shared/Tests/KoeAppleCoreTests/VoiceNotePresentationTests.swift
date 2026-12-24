import Foundation
import Testing
@testable import KoeAppleCore

private func voiceCard(
    stale: Bool = false, preview: String? = "采购 · 明天订书", gist: String? = "明天订书",
    texts: [String] = ["明天订书。再去取件。"], status: String = "已完成"
) throws -> QuickNoteCardSnapshot {
    var fields: [String: Any] = [
        "id": "note", "title": "手改标题", "createdAtEpochSec": 100, "durationMs": 23000,
        "source": "麦克风", "status": status, "archived": false, "isInbox": true,
        "minutesStale": stale, "canSummarize": true, "topics": [], "nextSteps": [],
        "segments": texts.enumerated().map { index, text -> [String: Any] in
            ["id": "s\(index)", "text": text, "startMs": 0, "endMs": 0, "timed": false]
        },
    ]
    fields["gist"] = gist
    fields["summaryPreview"] = preview
    return try JSONDecoder().decode(QuickNoteCardSnapshot.self, from: JSONSerialization.data(withJSONObject: fields))
}

@Test func voiceCardKeepsSummaryPreviewAlongsideManualTitle() throws {
    let card = try voiceCard()
    let encoded = try JSONSerialization.jsonObject(with: JSONEncoder().encode(card)) as? [String: Any]
    #expect(encoded?["summaryPreview"] as? String == "采购 · 明天订书")
    #expect(card.title == "手改标题")
}

@Test func voiceActionsReplaceEmptyOrIdenticalOverviewAndKeepEachSource() {
    let actions = [
        StructuredPointSnapshot(text: "订书", owner: nil, due: nil, citations: ["s1"]),
        StructuredPointSnapshot(text: "取件", owner: nil, due: nil, citations: ["s2"]),
    ]
    for overview in ["  ", "订书"] {
        let minutes = StructuredMinutesSnapshot(
            title: "购物", overview: overview, chapters: [], topics: [],
            decisions: [], actions: actions, questions: []
        )
        let sections = minutes.sections(recordTitle: "购物")
        #expect(sections.map(\.heading) == ["行动"])
        #expect(sections.first?.points == actions)
    }
}

@Test func voiceCardPreviewsPreferFreshTextAndIdentifyQuotes() throws {
    let card = try voiceCard()
    #expect(card.listPreview == "采购 · 明天订书")
    #expect(card.listTime == "\(TimeLabel.date(100)) · \(TimeLabel.duration(23000))")
    #expect(try voiceCard(preview: nil).listPreview == "明天订书")
    #expect(try voiceCard(stale: true).listPreview == "原话 · 明天订书。")
    #expect(try voiceCard(preview: " ", gist: "\n", texts: [" ", "  先发信！再联系。"]).listPreview == "原话 · 先发信！")
    for status in ["处理中", "转写失败"] {
        let empty = try voiceCard(preview: nil, gist: nil, texts: [], status: status)
        #expect(empty.listPreview == nil)
        #expect(empty.status == status)
    }
}

@Test func voiceRecordListFallsBackToFirstSentence() {
    var record = RecordSnapshot(
        id: "1", title: "手改名", createdAtEpochSec: 10, durationMs: 12000, source: "导入",
        status: "已完成", segmentCount: 2, preview: " 今晚寄出。明天联系。 ", archived: false
    )
    record.summaryPreview = " \n "
    #expect(record.listPreview == "原话 · 今晚寄出。")
    record.summaryPreview = "  寄件安排  "
    #expect(record.listPreview == "寄件安排")
}

@Test func voiceCardSkipsEmptyStaleAndRepeatedAnalysis() throws {
    #expect(try voiceCard(stale: true).hasAnalysis == false)
    #expect(try voiceCard(gist: " ").hasAnalysis == false)
    #expect(try voiceCard(texts: [" 明天订书。 "]).hasAnalysis == false)
    #expect(try voiceCard().hasAnalysis)
}

@Test func voiceShortNoteReadsOriginalWithoutAudioAndRetainsActionLinks() throws {
    var note = RecordDetailSnapshot(
        id: "r1", title: "购物", createdAtEpochSec: 0, durationMs: 0, source: "导入", status: "完成",
        segments: [SegmentSnapshot(id: "s1", text: "订书。", startMs: 0, endMs: 0, timed: false)],
        summary: [], highlights: []
    )
    #expect(note.shortOriginal == "订书。")
    note.structuredMinutes = StructuredMinutesSnapshot(
        title: "购物", overview: "订书", chapters: [], topics: [], decisions: [], actions: [], questions: []
    )
    #expect(note.shortOriginal == "订书。")
    note.structuredMinutes = StructuredMinutesSnapshot(
        title: "购物", overview: "订书", chapters: [], topics: [], decisions: [],
        actions: [StructuredPointSnapshot(text: "订书", owner: nil, due: nil, citations: ["s1"])],
        questions: []
    )
    #expect(note.shortOriginal == nil)
    let citation = try #require(note.currentMinutes?.sections(recordTitle: note.title).first?.points.first?.citations.first)
    #expect(note.transcriptSource(citation)?.quote == "订书。")
}
