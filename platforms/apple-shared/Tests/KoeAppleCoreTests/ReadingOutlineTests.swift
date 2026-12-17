import Foundation
import Testing
@testable import KoeAppleCore

@Test func chaptersResolveStableTranscriptIDsRegardlessOfHeaderCount() throws {
    let platforms = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().deletingLastPathComponent()
    let data = try Data(contentsOf: platforms.appendingPathComponent("ios/Tests/Fixtures/ios-rich-snapshot.json"))
    let snapshot = try JSONDecoder().decode(HostSnapshot.self, from: data)
    let detail = try #require(snapshot.detail)
    let minutes = try #require(detail.currentMinutes)
    #expect(snapshot.records.first?.summaryPreview == minutes.overview)
    #expect(minutes.sections(recordTitle: detail.title).map { $0.heading } == ["总览", "1  阶段结论", "行动"])
    let chapter = try #require(minutes.chapters.first)
    #expect(detail.transcriptSource(chapter.segmentId)?.startMs == 12_000)
    let point = try #require(minutes.topics.first?.points.first?.citations.first)
    #expect(detail.transcriptSource(point)?.segmentId == detail.segments[1].id)
    #expect(detail.transcriptSource("missing") == nil)
}
