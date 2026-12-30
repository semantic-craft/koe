import Foundation
import Testing
@testable import KoeAppleCore

struct RecordingWritingTests {
    private func fixture() throws -> RecordDetailSnapshot {
        let input = #"""
        {
          "id":"head", "title":"设计讨论", "createdAtEpochSec":1, "durationMs":3000, "source":"录音",
          "status":"已整理", "canRetranscribe":true, "isProcessing":false, "summary":[], "highlights":[],
          "inputVersion":5, "segments":[
            {"id":"S1","text":"开场","startMs":0,"endMs":1000,"recordId":"head","segmentId":"S1"},
            {"id":"S2","text":"转向交付","startMs":1000,"endMs":2000,"recordId":"tail","segmentId":"S1"},
            {"id":"S3","text":"回到设计","startMs":2000,"endMs":3000,"recordId":"tail","segmentId":"S2"}
          ],
          "structuredMinutes":{"title":"设计讨论","overview":"概述","topics":[],"actions":[],"decisions":[],"questions":[],
            "chapters":[{"title":"设计","startMs":0,"segmentId":"S1"},{"title":"交付","startMs":1000,"segmentId":"S2"},
                        {"title":"设计","startMs":2000,"segmentId":"S3"}]},
          "writing":{"recordId":"head","inputVersion":5,"revision":8,"edited":false,"stale":false,
            "text":"原稿第一段\n\n第二段","paragraphs":[{"text":"原稿第一段","citations":["S2"]}],
            "review":{"draftId":100,"oldTitle":"原题","newTitle":"新题","oldText":"原稿","newText":"修订稿",
              "paragraphs":[{"text":"修订稿","citations":["S3"]}],"changes":[
                {"id":"c1","kind":"added","before":null,"after":"安排访谈","citations":["S1"]},
                {"id":"c2","kind":"removed","before":"周二汇报","after":null,"citations":[]},
                {"id":"c3","kind":"reclassified","before":"待办","after":"记忆","citations":["S2"]},
                {"id":"c4","kind":"updated","before":"交付","after":"周五交付","citations":[]}
              ]}
          }
        }
        """#
        return try JSONDecoder().decode(RecordDetailSnapshot.self, from: Data(input.utf8))
    }

    @Test func preservesChapterOrderAndPhysicalSourceOfCitedParagraphs() throws {
        let detail = try fixture()
        let writing = try #require(detail.writing)
        #expect(detail.visibleChapters.map(\.title) == ["设计", "交付", "设计"])
        #expect(detail.visibleChapters.map(\.segmentId) == ["S1", "S2", "S3"])
        let citation = try #require(writing.visibleParagraphs.first?.citations.first)
        let source = try #require(detail.transcriptSource(citation))
        #expect(detail.openSourceCommand(for: source) == .openVoiceSource(
            recordId: "tail", segmentId: "S1", inputVersion: 5, detailId: "head"
        ))
        #expect(writing.review?.changes.map(\.label) == ["新增", "移除", "分类变化", "更新"])
    }

    @Test func editRetainsWhitespaceAndVersionsButSuppressesUnboundCitations() throws {
        let writing = try #require(fixture().writing)
        #expect(writing.editCommand(" \n\t") == nil)
        let text = " 第一段\n\n  第二段\n"
        let command = try #require(writing.editCommand(text))
        #expect(command == .editOrganizedText(recordId: "head", inputVersion: 5, revision: 8, text: text))
        let data = try JSONEncoder().encode(command)
        let body = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        #expect(body["type"] as? String == "edit_organized_text")
        #expect(body["revision"] as? Int == 8)
        #expect(body["text"] as? String == text)
        let object = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(writing)) as? [String: Any])
        for key in ["edited", "stale"] {
            var changed = object
            changed[key] = true
            let decoded = try JSONDecoder().decode(RecordingWritingSnapshot.self, from: JSONSerialization.data(withJSONObject: changed))
            #expect(decoded.visibleParagraphs.isEmpty)
            #expect(decoded.text == writing.text)
        }
    }

    @Test func reviewFreezesDraftAndCanAdoptBodyAlone() throws {
        var detail = try fixture()
        let pending = PendingRecordingSnapshot(recordId: detail.id, title: detail.title, reason: "新稿待复核", action: "review")
        #expect(pending.processingAction == nil)
        let preview = try #require(RecordingReviewPreview(detail))
        let encoded = try JSONEncoder().encode(preview.writing)
        var writing = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        var review = try #require(writing["review"] as? [String: Any])
        review["changes"] = []
        review["draftId"] = 107
        writing["review"] = review
        detail.writing = try JSONDecoder().decode(RecordingWritingSnapshot.self, from: JSONSerialization.data(withJSONObject: writing))
        let fresh = try #require(RecordingReviewPreview(detail))
        #expect(fresh.writing.reviewCommand(accept: true, selection: ["c1"]) == .reviewSummary(
            recordId: "head", inputVersion: 5, draftId: 107, accept: true, acceptedChangeIds: []
        ))
        #expect(preview.writing.reviewCommand(accept: true, selection: ["c1"]) == .reviewSummary(
            recordId: "head", inputVersion: 5, draftId: 100, accept: true, acceptedChangeIds: ["c1"]
        ))
        writing.removeValue(forKey: "review")
        detail.writing = try JSONDecoder().decode(RecordingWritingSnapshot.self, from: JSONSerialization.data(withJSONObject: writing))
        #expect(RecordingReviewPreview(detail) == nil)
        #expect(detail.writing?.reviewCommand(accept: false, selection: []) == nil)
        detail.writing = nil
        let legacy = try JSONDecoder().decode(RecordDetailSnapshot.self, from: JSONEncoder().encode(detail))
        #expect(legacy.writing == nil)
        #expect(legacy.visibleChapters.count == 3)
    }

    @Test func reviewAcceptsOnlyChosenChangesFromBoundDraftAndDiscardSendsNone() throws {
        let writing = try #require(fixture().writing)
        for (accept, selected, expected) in [
            (true, Set<String>(), []),
            (true, Set(["c3", "c1", "other"]), ["c1", "c3"]),
            (false, Set(["c2"]), [])
        ] {
            let command = try #require(writing.reviewCommand(accept: accept, selection: selected))
            let data = try JSONEncoder().encode(command)
            let body = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
            #expect(body["type"] as? String == "review_summary")
            #expect(body["recordId"] as? String == "head")
            #expect(body["inputVersion"] as? Int == 5)
            #expect(body["draftId"] as? Int == 100)
            #expect(body["accept"] as? Bool == accept)
            #expect(body["acceptedChangeIds"] as? [String] == expected)
        }
    }
}
