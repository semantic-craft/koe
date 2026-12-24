import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

struct QuickNoteReadingTests {
    private func note(legacy: Bool = false) throws -> QuickNoteCardSnapshot {
        let json = """
        {
          "id":"a","title":"上线安排","createdAtEpochSec":0,"durationMs":130000,"source":"mic","status":"已转写",
          "archived":false,"isInbox":true,"minutesStale":false,"canSummarize":true,"nextSteps":[],
          "inputVersion":42,"gist":"上线时间推迟了两天。",
          "topics":[{"title":"上线日期","summary":"从周三改到周五。","sources":[
            {"recordId":"b","segmentId":"S1","title":"上线安排","quote":"还是改到周五吧。","startMs":105000}
          ]}],
          "segments":[
            {"id":"S1","recordId":"a","segmentId":"S1","text":"我们先定周三。","startMs":0,"endMs":5000},
            {"id":"S2","recordId":"b","segmentId":"S1","text":"还是改到周五吧。",
             "startMs":105000,"endMs":110000,"marksMs":[107000,109000]}
          ]
        }
        """
        let input = legacy ? json.replacingOccurrences(of: #""inputVersion":42,"#, with: "") : json
        return try JSONDecoder().decode(QuickNoteCardSnapshot.self, from: Data(input.utf8))
    }

    @Test func oldCardsKeepTheOriginalSourceCommand() throws {
        let card = try note(legacy: true)
        let reading = QuickNoteReading()
        let source = card.source(for: card.segments[1])
        #expect(reading.open(source, in: card, from: .segment("S2")) == .openSource(recordId: "b", segmentId: "S1"))
    }

    @Test func actionsUseTheSelectedSegmentsOriginalIdentity() throws {
        let card = try note()
        let segment = card.segments[1]
        #expect(card.taskCommand(for: segment) == .createTask(recordId: "b", segmentId: "S1"))
        #expect(card.memoryCommand(for: segment) == .saveMemory(recordId: "b", segmentId: "S1"))
    }

    @Test func returningToASourceKeepsItsTopicAndEachMarkHasItsOwnTime() throws {
        let card = try note()
        let reading = QuickNoteReading()
        reading.expandedTopics.insert(0)
        let citation = card.visibleTopics[0].sources[0]
        let command = reading.open(citation, in: card, from: .topic(0))
        #expect(command == .openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, detailId: "a"))
        #expect(reading.takeOrigin(for: "a") == .topic(0))
        #expect(reading.takeOrigin(for: "a") == nil)
        #expect(reading.expandedTopics == [0])
        for time in card.segments[1].marksMs {
            let jump = reading.open(card.source(for: card.segments[1]), in: card, from: .segment("S2"), markMs: time)
            #expect(jump == .openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, markMs: time, detailId: "a"))
            #expect(reading.takeOrigin(for: "a") == .segment("S2"))
        }
        _ = reading.open(citation, in: card, from: .item("task"))
        #expect(reading.takeOrigin(for: "b") == nil)
        #expect(reading.expandedTopics.isEmpty)
    }
}
