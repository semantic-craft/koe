import Foundation
import Testing
@testable import KoeAppleCore

struct BeanRecordingTests {
    @Test func autoDownloadSettingDoesNotChangeConnectionOrBlockManualRetrieval() throws {
        let input = #"""
        {"state":"已连接","connected":true,"busy":false,"autoConnect":true,"autoDownload":false,
         "files":[{"id":42,"title":"样例","durationMs":8000}]}
        """#
        let device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(input.utf8))
        #expect(device.autoConnect)
        #expect(!device.autoDownload)
        let file = try #require(device.files.first)
        #expect(device.canDownloadOfflineFile(file))
        #expect(device.catalogHistory == nil)
        for enabled in [true, false] {
            let encoded = try JSONEncoder().encode(HostCommand.setBeanAutoDownload(enabled: enabled))
            let object = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
            #expect(object.count == 2)
            #expect(object["type"] as? String == "set_bean_auto_download")
            #expect(object["enabled"] as? Bool == enabled)
        }
        let legacy = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(#"{"state":"断开","connected":false,"busy":false,"autoConnect":false}"#.utf8))
        #expect(legacy.autoDownload)
        #expect(!legacy.autoConnect)
        #expect(legacy.catalogHistory == nil)
    }

    @Test func offlineCatalogRetainsHostOrderAndDoesNotCreateDownloadsOrRecordLinks() throws {
        let input = #"""
        {"state":"未连接","connected":false,"busy":false,"autoDownload":false,"files":[],
         "catalogHistory":{"current":false,"lastCheckedEpochSec":1800000000,"knownCount":3,
         "notListedCount":2,"neverSavedCount":1,"entries":[
          {"id":4294967295,"durationMs":93000,"lastSeenEpochSec":1700000000,
           "listed":false,"saved":false,"recordId":null,"status":"上次未列出 · 未曾保存到本机"},
          {"id":17,"durationMs":8000,"lastSeenEpochSec":1750000000,
           "listed":false,"saved":true,"recordId":"rec-A","status":"上次未列出 · 已保存到本机"},
          {"id":12,"durationMs":44000,"lastSeenEpochSec":1800000000,
           "listed":true,"saved":true,"recordId":null,"status":"已保存到本机"}]}}
        """#
        let device = try JSONDecoder().decode(DeviceSnapshot.self, from: Data(input.utf8))
        let history = try #require(device.catalogHistory)
        #expect(!history.current)
        #expect(history.lastCheckedEpochSec == 1_800_000_000)
        #expect(history.knownCount == 3)
        #expect(history.notListedCount == 2)
        #expect(history.neverSavedCount == 1)
        #expect(history.entries.map(\.id) == [UInt32.max, 17, 12])
        #expect(history.entries.map(\.listed) == [false, false, true])
        #expect(history.entries.compactMap(\.recordId) == ["rec-A"])
        #expect(history.entries.first?.status == "上次未列出 · 未曾保存到本机")
        #expect(device.files.isEmpty)
        #expect(!device.isSyncingOfflineFiles)
    }

    @Test func retryHintIsAbsentOnLegacyRecordAndNeverChangesTranscribeCommand() throws {
        let input = #"""
        {"id":"rec-A","title":"讨论","createdAtEpochSec":0,"durationMs":4000,"source":"录音",
         "status":"转写失败","canRetranscribe":true,"isProcessing":false,"segments":[],"summary":[],"highlights":[]}
        """#
        let data = Data(input.utf8)
        let legacy = try JSONDecoder().decode(RecordDetailSnapshot.self, from: data)
        #expect(legacy.completedCloudChunks == 0)
        #expect(legacy.transcriptionRetryHint == nil)
        var object = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        object["completedCloudChunks"] = 5
        let detail = try JSONDecoder().decode(RecordDetailSnapshot.self, from: JSONSerialization.data(withJSONObject: object))
        #expect(detail.transcriptionRetryHint == "已保存 5 段转写。重试会复用原音和配置仍匹配的片段。其余片段会重新上传，可能再次计费。")
        let hint = "原来的本机引擎在此设备不可用。重试会使用所选的本机语音识别。"
        object["retryEngineHint"] = hint
        let moved = try JSONDecoder().decode(RecordDetailSnapshot.self, from: JSONSerialization.data(withJSONObject: object))
        #expect(moved.transcriptionRetryHint == hint)
        let pending = PendingRecordingSnapshot(recordId: detail.id, title: detail.title, reason: detail.status, action: "transcribe")
        #expect(pending.processingAction?.command == .transcribe(recordId: detail.id))
    }
}
