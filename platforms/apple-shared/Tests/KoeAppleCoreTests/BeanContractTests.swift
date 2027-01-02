import XCTest
import KoeAppleCore

final class BeanContractTests: XCTestCase {
    func testLegacyAndIOSFields() throws {
        let decoder = JSONDecoder()
        func patch<T: Codable>(_ source: T, _ fields: [String: Any]) throws -> T {
            let data = try JSONEncoder().encode(source)
            var object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            for (key, value) in fields { object[key] = value }
            return try decoder.decode(T.self, from: JSONSerialization.data(withJSONObject: object))
        }
        XCTAssertNil(try patch(ProviderSnapshot.empty, [:]).textSummaryConsent)
        XCTAssertEqual(try patch(ProviderSnapshot.empty, ["textSummaryConsent": "ask"]).textSummaryConsent, "ask")
        XCTAssertFalse(try patch(DeviceSnapshot.empty, [:]).catalogLoading)
        XCTAssertTrue(try patch(DeviceSnapshot.empty, ["catalogLoading": true]).catalogLoading)
        let legacy = try decoder.decode(DeviceFileSnapshot.self, from: Data(#"{"id":1,"title":"x","durationMs":800}"#.utf8))
        XCTAssertFalse(legacy.queuedForTranscribe)
        let file = try patch(legacy, ["displayTitle": "date", "createdAtEpochSec": 1800000000, "queuedForTranscribe": true,
                                      "entryRecordId": "a", "recordStage": "ready", "recordTitle": "new"])
        XCTAssertEqual(file.displayTitle, "date")
        XCTAssertEqual(file.createdAtEpochSec, 1800000000)
        XCTAssertTrue(file.queuedForTranscribe)
        XCTAssertEqual(file.entryRecordId, "a")
        XCTAssertEqual(file.recordStage, "ready")
        XCTAssertEqual(file.recordTitle, "new")
        let old = try decoder.decode(SpeechSnapshot.self, from: Data(#"{"engine":"cloud","models":[],"appleState":"ready"}"#.utf8))
        XCTAssertEqual(old.prepareRequestSeq, 0)
        XCTAssertNil(old.supportsDownloadedModels)
        let speech = try patch(old, ["blocker": "apple_preparing", "prepareRequestSeq": 2, "pendingRetryRecordId": "a",
                                     "supportsDownloadedModels": false])
        XCTAssertEqual(speech.blocker, "apple_preparing")
        XCTAssertEqual(speech.prepareRequestSeq, 2)
        XCTAssertEqual(speech.pendingRetryRecordId, "a")
        XCTAssertEqual(speech.supportsDownloadedModels, false)
        let data = Data(#"{"id":"a","title":"x","createdAtEpochSec":1,"durationMs":2,"status":"","source":"","segmentCount":0,"preview":"","segments":[],"summary":[],"highlights":[],"canRetranscribe":false,"isProcessing":false}"#.utf8)
        let fields: [String: Any] = ["displayTitle": "date", "recordStage": "needs_consent",
                                     "beanOfflineNote": true, "needsTextSummaryConsent": true]
        let row = try patch(decoder.decode(RecordSnapshot.self, from: data), fields)
        let detail = try decoder.decode(RecordDetailSnapshot.self, from: data)
        XCTAssertFalse(detail.needsTextSummaryConsent)
        let updated = try patch(detail, fields)
        XCTAssertTrue(updated.needsTextSummaryConsent)
        XCTAssertEqual(row.beanOfflineNote, true)
        XCTAssertEqual(row.recordStage, "needs_consent")
        XCTAssertEqual(row.displayTitle, "date")
        XCTAssertEqual(updated.beanOfflineNote, row.beanOfflineNote)
        XCTAssertEqual(updated.recordStage, row.recordStage)
        XCTAssertEqual(updated.displayTitle, row.displayTitle)
    }

    func testCommandPayloads() throws {
        let cases: [(HostCommand, NSDictionary)] = [
            (.queueBeanRecording(fileId: 11, prioritize: false), ["type": "queue_bean_recording", "fileId": 11, "prioritize": false]),
            (.requestLocalSpeechPrepare(recordId: nil), ["type": "request_local_speech_prepare"]),
            (.resolveSpeechAndTranscribe(engine: "cloud", recordId: "a", allowCloudAudio: true),
             ["type": "resolve_speech_and_transcribe", "engine": "cloud", "recordId": "a", "allowCloudAudio": true]),
            (.setTextSummaryConsent(consent: "allowed", recordId: "a", remember: false),
             ["type": "set_text_summary_consent", "consent": "allowed", "recordId": "a", "remember": false])
        ]
        for (command, expected) in cases {
            XCTAssertEqual(try JSONSerialization.jsonObject(with: JSONEncoder().encode(command)) as? NSDictionary, expected)
        }
    }
}
