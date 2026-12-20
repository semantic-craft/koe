import Foundation
import Testing
import KoeAppleCore

struct OfflineRetrievalTests {
    @Test("Queued files survive decoding and differ from legacy pending files")
    func queuedSnapshot() throws {
        let legacy = #"{"id":7,"title":"会议","durationMs":5000}"#
        let json = #"{"id":7,"title":"会议","durationMs":5000,"queued":true}"#
        let decoder = JSONDecoder()
        let pending = try decoder.decode(DeviceFileSnapshot.self, from: Data(legacy.utf8))
        let file = try decoder.decode(DeviceFileSnapshot.self, from: Data(json.utf8))
        #expect(!pending.queued)
        #expect(file.queued)
        #expect(file != pending)
    }

    @Test("Only pending recordings can be requested during offline transfers")
    func priorityRetrieval() throws {
        let file = DeviceFileSnapshot(id: 7, title: "会议", durationMs: 5000)
        let json = #"{"state":"已连接","connected":true,"busy":true,"transferPhase":"pulling_offline"}"#
        var device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(json.utf8))
        for phase in ["pulling_offline", "reconnecting"] {
            device.transferPhase = phase
            #expect(device.canDownloadOfflineFile(file))
            #expect(device.isSyncingOfflineFiles)
            #expect(!device.canDownloadOfflineFile(.init(id: 1, title: "排队", durationMs: 5000, queued: true)))
            #expect(!device.canDownloadOfflineFile(.init(id: 2, title: "传输", durationMs: 5000, downloading: true)))
            #expect(!device.canDownloadOfflineFile(.init(id: 3, title: "完成", durationMs: 5000, synced: true)))
        }
    }

    @Test("Live capture, stopping and disconnection block offline retrieval", arguments: [
        #""connected":false"#,
        #""connected":true,"recording":true"#,
        #""connected":true,"stopping":true"#,
        #""connected":true,"transferPhase":"streaming_realtime""#
    ])
    func retrievalBlocked(_ fields: String) throws {
        let json = #"{"state":"测试","busy":false,\#(fields)}"#
        let device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(json.utf8))
        let file = DeviceFileSnapshot(id: 7, title: "会议", durationMs: 5000)
        #expect(!device.canDownloadOfflineFile(file))
    }
}
