#if canImport(AppKit)
import AppKit
import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Test @MainActor func verifiedMinutesExcerpt() throws {
    let minutes = try JSONDecoder().decode(StructuredMinutesSnapshot.self, from: Data("""
        {"title":"论文讨论","overview":"保留例外。","chapters":[],
         "overviewPoints":[{"text":"保留例外。","citations":["S2"]},{"text":"待核 · 通过预算。","citations":[]}],
         "topics":[{"title":"合理使用","summary":"需区分例外与原则","citations":["S2"],
                    "points":[{"text":"引用作品仍需标明来源","citations":["S2"]}]}],
         "actions":[{"text":"核对法条","owner":"乙","due":"明天","citations":["S3"]}],
         "questions":[{"text":"待核（后文有变更或异议） 提交意见","citations":["S1","S3"]}],"decisions":[]}
        """.utf8))
    var segment = SegmentSnapshot(id: "S2", text: "合理使用", originalText: "合理使拥", isEdited: true,
                                  startMs: 7_204_500, endMs: 7_206_000, speaker: "说话人 1",
                                  recordId: "tail", segmentId: "S1", contentRevision: 7, revision: 3)
    segment.fileStartMs = 4_500
    #expect(segment.citationLabel.contains("02:00:04"))
    let detail = RecordDetailSnapshot(
        id: "head", title: "论文讨论", createdAtEpochSec: 0, durationMs: 8_100_000,
        source: "fixture", status: "ready", mode: "meeting", segments: [
            SegmentSnapshot(id: "S1", text: "无关材料", startMs: 1000, endMs: 1500, speaker: "甲"),
            segment,
            SegmentSnapshot(id: "S3", text: "其他任务", startMs: 8_000_000, endMs: 8_001_000, speaker: "乙")
        ], summary: [], highlights: [], inputVersion: 8)
    let sections = minutes.sections(recordTitle: detail.title)
    #expect(sections.first?.points.first?.citations == ["S2"])
    let point = try #require(minutes.topics.first?.points.first)
    let quote = try #require(detail.excerpt(claim: point.label, citations: point.citations))
    for expected in ["纪要归纳（非原话）", point.text, "tail#S1", "7204500", "4500 ms",
                     "原始识别「合理使拥」", "修订文本「合理使用」", "记录版本 7", "句段版本 3", "说话人 1"] {
        #expect(quote.contains(expected))
    }
    for excluded in ["无关材料", "其他任务", "head#S1", "通过预算", "核对法条"] {
        #expect(!quote.contains(excluded))
    }
    #expect(detail.excerpt(claim: "无据", citations: ["S2", "S99"]) == nil)
    #expect(detail.excerpt(claim: "无据", citations: []) == nil)
    let host = NSHostingView(rootView: ReadingOutline(minutes: minutes, detail: detail) { _, _ in }.frame(width: 620))
    host.frame.size = host.fittingSize
    host.layoutSubtreeIfNeeded()
    #expect(host.fittingSize.height > 0)
}

@Test func rustQuickNoteEmptyOverviewPointsPreservesShortOriginalAndSuppressesDuplicates() throws {
    let shortMinutes = try JSONDecoder().decode(StructuredMinutesSnapshot.self, from: Data("""
        {"title":"购物","overview":"订书","overviewPoints":[],"chapters":[],"topics":[],"decisions":[],"actions":[],"questions":[]}
        """.utf8))
    var shortNote = RecordDetailSnapshot(
        id: "r1", title: "购物", createdAtEpochSec: 0, durationMs: 0, source: "导入", status: "完成",
        mode: "quick_note",
        segments: [SegmentSnapshot(id: "S1", text: "订书。", startMs: 0, endMs: 0, timed: false)],
        summary: [], highlights: []
    )
    shortNote.structuredMinutes = shortMinutes
    #expect(shortNote.shortOriginal == "订书。")

    let actionMinutes = try JSONDecoder().decode(StructuredMinutesSnapshot.self, from: Data("""
        {"title":"购物","overview":"订书","overviewPoints":[],"chapters":[],"topics":[],"decisions":[],
         "actions":[{"text":"订书","citations":["S1"]}],"questions":[]}
        """.utf8))
    #expect(actionMinutes.sections(recordTitle: "购物").map(\.heading) == ["行动"])
}
#endif
