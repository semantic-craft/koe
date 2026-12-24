import KoeAppleCore
import SwiftUI
import ViewInspector
import XCTest
@testable import KoeiOSApp

@MainActor
final class IOSQuickNoteTests: XCTestCase {
    private func note(legacy: Bool = false) throws -> QuickNoteCardSnapshot {
        let json = """
        {
          "id":"a","title":"上线安排","createdAtEpochSec":0,"durationMs":130000,"source":"mic","status":"已转写",
          "archived":false,"isInbox":true,"minutesStale":false,"canSummarize":true,"nextSteps":[
            {"id":"review","kind":"task","text":"周五发布","state":"accepted","completed":false,"sources":[
              {"recordId":"b","segmentId":"S1","title":"确认日期","quote":"还是改到周五吧。","startMs":105000}
            ]}
          ],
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

    func testTranscriptOpensPhysicalSourceWithVersionAndKeepsLegacyRoute() throws {
        for legacy in [false, true] {
            let card = try note(legacy: legacy)
            var commands: [HostCommand] = []
            let view = IOSQuickNoteTranscript(card: card) { recordId, command in
                XCTAssertEqual(recordId, legacy ? "b" : "a")
                commands.append(command)
            }
            try view.inspect().find(button: "还是改到周五吧。").tap()
            XCTAssertEqual(commands, [legacy ? .openSource(recordId: "b", segmentId: "S1")
                : .openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, detailId: "a")])
        }
    }

    func testEachManualMarkOpensItsOwnOffsetOnTheSecondRecording() throws {
        let card = try note()
        var commands: [HostCommand] = []
        let view = IOSQuickNoteTranscript(card: card) { recordId, command in
            XCTAssertEqual(recordId, "a")
            commands.append(command)
        }
        for ms in card.segments[1].marksMs {
            try view.inspect().find(button: "手动标记 \(TimeLabel.duration(ms))").tap()
        }
        XCTAssertEqual(commands, [107000, 109000].map { ms in
            .openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, markMs: ms, detailId: "a")
        })
    }

    func testTopicAndNextStepOpenTheSameRevisionOfTheSecondRecording() throws {
        let directory = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let store = HostSessionStore(workspacePath: directory.path, credentials: NativeCredentialsiOS(forceIsolated: true))
        defer {
            store.shutdown()
            try? FileManager.default.removeItem(at: directory)
        }
        let card = try note()
        var commands: [HostCommand] = []
        let reading = IOSQuickNoteReading(store: store, card: card) { recordId, command in
            XCTAssertEqual(recordId, "a")
            commands.append(command)
        }
        try reading.inspect().find(button: "上线安排").tap()
        try reading.inspect().find(button: "确认日期").tap()
        let command = HostCommand.openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, detailId: "a")
        XCTAssertEqual(commands, [command, command])
        let marks = try reading.inspect().findAll(ViewType.Button.self) { button in
            (try? button.labelView().text().string()) == "手动标记 \(TimeLabel.duration(109000))"
        }
        XCTAssertEqual(marks.count, 2)
        try XCTUnwrap(marks.first).tap()
        XCTAssertEqual(commands.last, .openVoiceSource(recordId: "b", segmentId: "S1", inputVersion: 42, markMs: 109000, detailId: "a"))
    }
}
