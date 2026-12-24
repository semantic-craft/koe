import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

struct VoiceHighlightTests {
    private let entry = """
    {
      "id":"a","title":"笔记","createdAtEpochSec":0,"durationMs":130000,"source":"mic","status":"ready",
      "archived":false,"isInbox":true,"minutesStale":false,"canSummarize":true,"topics":[],"nextSteps":[],
      "inputVersion":42,"unalignedMarksMs":[81000],"canRetranscribe":false,"isProcessing":false,
      "segments":[
        {"id":"S1","recordId":"a","segmentId":"S1","contentRevision":4,"revision":1,
         "text":"先提议","startMs":0,"endMs":5000},
        {"id":"S2","recordId":"b","segmentId":"S1","contentRevision":7,"revision":3,
         "text":"改口","startMs":105000,"endMs":110000,"marksMs":[107000,109000,109000]}
      ],
      "summary":[],"highlights":[
        {"recordId":"a","segmentId":"S1","title":"笔记","quote":"先提议","startMs":0},
        {"recordId":"b","segmentId":"S1","title":"笔记","quote":"改口","startMs":105000,
         "marksMs":[107000,109000,109000]}
      ]
    }
    """

    @Test func multipleMarksKeepThePhysicalSourceAndEntryScrollTarget() throws {
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(entry.utf8))
        let targets = VoiceHighlight.targets(in: detail)
        #expect(targets.map(\.segmentID) == ["S1", "S2", "S2", "S2"])
        #expect(targets.map(\.markMs) == [nil, 107000, 109000, 109000])
        #expect(Set(targets.map(\.id)).count == 4)
        #expect(targets.map(\.time) == ["00:00", "01:47", "01:49", "01:49"])
        for target in targets.dropFirst() {
            #expect(target.command(in: detail) == .openVoiceSource(
                recordId: "b", segmentId: "S1", inputVersion: 42, markMs: target.markMs, detailId: "a"
            ))
        }
        #expect(!targets.contains { $0.markMs == 81000 })
    }

    @Test func legacyHighlightKeepsTheUnversionedRoute() throws {
        let json = entry.replacingOccurrences(of: "\"inputVersion\":42,", with: "")
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(json.utf8))
        let first = try #require(VoiceHighlight.targets(in: detail).first)
        #expect(first.command(in: detail) == .openSource(recordId: "a", segmentId: "S1"))
    }
}
