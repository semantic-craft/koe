import Foundation
import Testing
@testable import KoeAppleCore

struct VoiceSourceTests {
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

    private func navigation(
        recordId: String = "b", focus: String? = "S2", audio: Bool = true, reading: String? = nil,
        selectedLaneAvailable: Bool? = nil
    ) throws -> NavigationChromeSlice {
        let base = try JSONEncoder().encode(HostSnapshot.empty)
        var json = try #require(JSONSerialization.jsonObject(with: base) as? [String: Any])
        json["detail"] = try JSONSerialization.jsonObject(with: Data((reading ?? entry).utf8))
        json["section"] = "detail"
        json["selectedRecordId"] = "a"
        json["focusSegmentId"] = focus
        var playback: [String: Any] = ["recordId": recordId, "positionMs": 5000, "isPlaying": false]
        if audio {
            playback["asset"] = ["audioPath": "piece.wav", "durationNs": 30000000000, "segments": []]
        }
        if let selectedLaneAvailable {
            playback["lane"] = "original"
            playback["lanes"] = [["id": "original", "available": selectedLaneAvailable]]
        }
        json["playback"] = playback
        let snapshot = try JSONDecoder().decode(HostSnapshot.self, from: JSONSerialization.data(withJSONObject: json))
        return NavigationChromeSlice(snapshot: snapshot, nativeError: nil)
    }

    @Test func focusedSecondFileHasOnePausedPlayerOnItsOwnClock() throws {
        let nav = try navigation()
        #expect(nav.hasPlayableDetailAsset)
        #expect(nav.detailDurationMs == 30000)
        #expect(nav.miniPlayerRecordId(visibleRecordId: "a") == nil)
        #expect(nav.miniPlayerRecordId(visibleRecordId: "b") == nil)
        #expect(nav.miniPlayerRecordId(visibleRecordId: "other") == "b")
        #expect(nav.miniPlayerRecordId(visibleRecordId: nil) == "b")
    }

    @Test func onlyAnAvailableSelectedLaneCanPlayBeforeWavDecoding() throws {
        #expect(try navigation(audio: false, selectedLaneAvailable: true).hasPlayableDetailAsset)
        #expect(try !navigation(audio: false, selectedLaneAvailable: false).hasPlayableDetailAsset)
        #expect(try !navigation(focus: "S1", audio: false, selectedLaneAvailable: true).hasPlayableDetailAsset)
    }

    @Test func unrelatedOrUnresolvedAudioCannotDriveTheDetailPlayer() throws {
        let unrelated = try navigation(recordId: "other")
        #expect(!unrelated.hasPlayableDetailAsset)
        #expect(unrelated.miniPlayerRecordId(visibleRecordId: "a") == "other")
        let silent = try navigation(audio: false)
        #expect(!silent.hasPlayableDetailAsset)
        #expect(silent.miniPlayerRecordId(visibleRecordId: nil) == nil)
        for focus in [nil, "S1", "stale"] {
            #expect(try !navigation(focus: focus).hasPlayableDetailAsset)
        }
        let unversioned = entry.replacingOccurrences(of: #""inputVersion":42,"#, with: "")
        let untimed = entry.replacingOccurrences(of: #""endMs":110000"#, with: #""endMs":105000"#)
        #expect(try !navigation(reading: unversioned).hasPlayableDetailAsset)
        #expect(try !navigation(reading: untimed).hasPlayableDetailAsset)
        #expect(try navigation(recordId: "a", focus: nil).hasPlayableDetailAsset)
    }

    @Test func resolvesBothPhysicalFirstSentencesWithoutAudio() throws {
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(entry.utf8))
        #expect(detail.audioPath == nil)
        #expect(detail.transcriptSource("S2") == detail.highlights[1])
        #expect(RecordDetailSnapshot.deduplicatedHighlights(detail.highlights) == detail.highlights)
    }

    @Test func physicalSourceDrivesFocusAndSentenceEdits() throws {
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(entry.utf8))
        let segment = detail.segments[1]
        let source = detail.source(for: segment)
        #expect(segment.contentRevision == 7)
        #expect(segment.revision == 3)
        #expect(detail.segment(for: source)?.id == "S2")
        #expect(detail.segment(for: detail.highlights[0])?.id == "S1")
        #expect(detail.transcriptSource("S3") == nil)
        let edit = HostCommand.editSegmentText(recordId: source.recordId, segmentId: source.segmentId, text: "修正")
        #expect(edit == .editSegmentText(recordId: "b", segmentId: "S1", text: "修正"))
        #expect(detail.openSourceCommand(for: source) ==
            .openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, detailId: "a"))
        let roundTrip = try JSONDecoder().decode(RecordDetailSnapshot.self, from: JSONEncoder().encode(detail))
        #expect(roundTrip == detail)
    }

    @Test func preservesEveryBookmarkAndOnlySendsTheSelectedTime() throws {
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(entry.utf8))
        let source = detail.highlights[1]
        #expect(source.marksMs == [107000, 109000, 109000])
        #expect(detail.unalignedMarksMs == [81000])
        let jumps = detail.segments[1].marksMs.map { detail.openSourceCommand(for: detail.segments[1], markMs: $0) }
        #expect(jumps == source.marksMs.map { detail.openSourceCommand(for: source, markMs: $0) })
        let jump = try #require(jumps.first)
        #expect(jumps.last == .openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, markMs: 109000, detailId: "a"))
        let json = try JSONSerialization.jsonObject(with: JSONEncoder().encode(jump)) as? NSDictionary
        #expect(json == ["type": "open_voice_source", "recordId": "b", "segmentId": "S1",
                         "inputVersion": 42, "markMs": 107000, "detailId": "a"] as NSDictionary)
        let unmarked = detail.openSourceCommand(for: source)
        let bare = try JSONSerialization.jsonObject(with: JSONEncoder().encode(unmarked)) as? NSDictionary
        #expect(bare?["markMs"] == nil)
        #expect(bare?["detailId"] as? String == "a")
    }

    @Test func opensTheFirstRecordingAndDirectLinksWithoutAnExtraRoute() throws {
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(entry.utf8))
        let first = detail.openSourceCommand(for: detail.segments[0])
        #expect(first == .openVoiceSource(recordId: "a", segmentId: "S1", inputVersion: 42))
        let direct = HostCommand.openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42)
        for command in [first, direct] {
            let json = try JSONSerialization.jsonObject(with: JSONEncoder().encode(command)) as? NSDictionary
            #expect(json?["detailId"] == nil)
        }
    }

    @Test func quickNoteCitesPhysicalSourceWithTheWholeEntryVersion() throws {
        let card = try JSONDecoder().decode(QuickNoteCardSnapshot.self, from: Data(entry.utf8))
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(entry.utf8))
        let source = detail.highlights[1]
        #expect(card.openSourceCommand(for: source) == detail.openSourceCommand(for: source))
        #expect(card.openSourceCommand(for: card.segments[1], markMs: 107000) ==
            .openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, markMs: 107000, detailId: "a"))
    }

    @Test func legacyAndSingleRecordingUseTheirOwnCoordinates() throws {
        let old = """
        {
          "id":"old","title":"旧录音","createdAtEpochSec":0,"durationMs":9000,"source":"mic","status":"ready",
          "canRetranscribe":false,"isProcessing":false,"summary":[],
          "segments":[{"id":"S1","text":"原话","startMs":0,"endMs":8000}],
          "highlights":[{"recordId":"old","segmentId":"S1","title":"旧录音","quote":"原话","startMs":0}]
        }
        """
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(old.utf8))
        #expect(detail.inputVersion == nil)
        #expect(detail.unalignedMarksMs.isEmpty)
        #expect(detail.highlights[0].marksMs.isEmpty)
        #expect(detail.segments[0].marksMs.isEmpty)
        #expect(detail.openSourceCommand(for: detail.segments[0]) == .openSource(recordId: "old", segmentId: "S1"))
        let other = SourceSnapshot(recordId: "different", segmentId: "S1", title: "", quote: "", startMs: 0)
        #expect(detail.segment(for: other) == nil)
        #expect(detail.openSourceCommand(for: other) == .openSource(recordId: "different", segmentId: "S1"))
        let marked = old.replacingOccurrences(of: #""id":"old""#, with: #""id":"old","inputVersion":12"#)
            .replacingOccurrences(of: #""endMs":8000"#, with: #""endMs":8000,"marksMs":[1100]"#)
        let single = try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(marked.utf8))
        #expect(single.openSourceCommand(for: single.segments[0], markMs: 1100) ==
            .openVoiceSource(recordId: "old", segmentId: "S1", inputVersion: 12, markMs: 1100))
    }
}
