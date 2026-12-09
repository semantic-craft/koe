import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("Record window pagination and full-history FTS5 search")
struct RecordWindowAndSearchTests {
    private func encodeObject(_ command: HostCommand) throws -> [String: Any] {
        let data = try JSONEncoder().encode(command)
        return try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    @Test("HostCommand encodes set_record_window and search_records with exact field names")
    func hostCommandEncoding() throws {
        let window30 = try encodeObject(.setRecordWindow(windowDays: 30))
        #expect(window30["type"] as? String == "set_record_window")
        #expect(window30["windowDays"] as? UInt32 == 30)
        #expect(window30.count == 2)

        let windowAll = try encodeObject(.setRecordWindow(windowDays: nil))
        #expect(windowAll["type"] as? String == "set_record_window")
        #expect(windowAll["windowDays"] == nil)
        #expect(windowAll.count == 1)

        let searchWithLimit = try encodeObject(.searchRecords(query: "预算", limit: 40))
        #expect(searchWithLimit["type"] as? String == "search_records")
        #expect(searchWithLimit["query"] as? String == "预算")
        #expect(searchWithLimit["limit"] as? UInt32 == 40)
        #expect(searchWithLimit.count == 3)

        let searchDefaultLimit = try encodeObject(.searchRecords(query: "架构"))
        #expect(searchDefaultLimit["type"] as? String == "search_records")
        #expect(searchDefaultLimit["query"] as? String == "架构")
        #expect(searchDefaultLimit["limit"] == nil)
        #expect(searchDefaultLimit.count == 2)
    }

    @Test("HostSnapshot decodes legacy fixtures without recordWindow or recordSearch and binds sidebar/today totals")
    func legacySnapshotDefaultsAndWindowedBadgeTotals() throws {
        let legacyJSON = """
        {
          "version": 2,
          "generation": 4,
          "section": "records",
          "canGoBack": false,
          "selectedRecordId": null,
          "focusSegmentId": null,
          "records": [
            {
              "id": "rec-1",
              "title": "旧快照",
              "createdAtEpochSec": 1700000100,
              "durationMs": 5000,
              "source": "随手记",
              "status": "已有文字",
              "segmentCount": 1,
              "preview": "兼容缺省窗口"
            }
          ],
          "tasks": [],
          "memories": [],
          "ask": { "scope": "all", "recordId": null, "phase": "idle", "messages": [] },
          "device": { "state": "未连接", "connected": false, "busy": false, "files": [], "progress": 0.0 },
          "provider": { "configured": false, "model": "deepseek-flash" },
          "playback": { "recordId": null, "positionMs": 0, "isPlaying": false },
          "error": null,
          "notice": null
        }
        """
        let legacy = try JSONDecoder().decode(HostSnapshot.self, from: Data(legacyJSON.utf8))
        let legacyWindow = try #require(legacy.recordWindow)
        #expect(legacyWindow.windowDays == nil)
        #expect(legacyWindow.loadedCount == 1)
        #expect(legacyWindow.totalLiveCount == 1)
        #expect(legacyWindow.hasMore == false)
        #expect(legacyWindow.distinctProjects.isEmpty)
        #expect(legacy.recordSearch == .empty)
        #expect(SidebarSlice(snapshot: legacy).recordCount == 1)
        #expect(TodaySlice(snapshot: legacy).recordCount == 1)

        let windowedJSON = """
        {
          "version": 2,
          "generation": 5,
          "section": "records",
          "canGoBack": false,
          "selectedRecordId": null,
          "focusSegmentId": null,
          "records": [
            {
              "id": "rec-recent",
              "title": "近期记录",
              "createdAtEpochSec": 1800000000,
              "durationMs": 8000,
              "source": "随手记",
              "status": "已有文字",
              "segmentCount": 1,
              "preview": "摘要",
              "project": "新项目"
            }
          ],
          "recordWindow": {
            "windowDays": 7,
            "loadedCount": 26,
            "totalLiveCount": 3000,
            "hasMore": true,
            "oldestLoadedEpochSec": 1799400000,
            "distinctProjects": ["旧项目", "新项目"]
          },
          "recordSearch": {
            "query": "预算",
            "totalHits": 1,
            "hits": [
              {
                "record": {
                  "id": "rec-old",
                  "title": "半年前评审",
                  "createdAtEpochSec": 1784000000,
                  "durationMs": 12000,
                  "source": "随手记",
                  "status": "已有文字",
                  "segmentCount": 2,
                  "preview": "年度预算讨论"
                },
                "matchedSegmentId": "S1",
                "snippet": "详细讨论了年度预算分配方案",
                "startMs": 12000
              }
            ]
          },
          "tasks": [],
          "memories": [],
          "ask": { "scope": "all", "recordId": null, "phase": "idle", "messages": [] },
          "device": { "state": "未连接", "connected": false, "busy": false, "files": [], "progress": 0.0 },
          "provider": { "configured": false, "model": "deepseek-flash" },
          "playback": { "recordId": null, "positionMs": 0, "isPlaying": false },
          "error": null,
          "notice": null
        }
        """
        let windowed = try JSONDecoder().decode(HostSnapshot.self, from: Data(windowedJSON.utf8))
        #expect(SidebarSlice(snapshot: windowed).recordCount == 3000)
        #expect(TodaySlice(snapshot: windowed).recordCount == 3000)
        #expect(RecordWindowSnapshot.nextWindowDays(after: 7) == 30)
        #expect(RecordWindowSnapshot.nextWindowDays(after: 30) == 90)
        #expect(RecordWindowSnapshot.nextWindowDays(after: 90) == nil)
        #expect(RecordWindowSnapshot.nextWindowDays(after: nil) == nil)

        let window = try #require(windowed.recordWindow)
        #expect(RecordListFormatting.windowFooterSummary(window) == "已显示最近 7 天，共 3000 条")
        let allWindow = RecordWindowSnapshot(windowDays: nil, loadedCount: 50, totalLiveCount: 100, hasMore: true)
        #expect(RecordListFormatting.windowFooterSummary(allWindow) == "已加载 50 / 100 条")
        #expect(
            RecordListFormatting.mergedDistinctProjects(windowProjects: window.distinctProjects, records: windowed.records)
                == ["旧项目", "新项目"]
        )
        #expect(
            RecordListFormatting.mergedDistinctProjects(windowProjects: [], records: windowed.records)
                == ["新项目"]
        )
        #expect(windowed.recordSearch.query == "预算")
        #expect(windowed.recordSearch.totalHits == 1)
        #expect(windowed.recordSearch.hits.first?.matchedSegmentId == "S1")
        #expect(windowed.recordSearch.hits.first?.startMs == 12_000)
    }

    @Test("Live Rust FTS5 searchRecords and setRecordWindow round-trip across 6-month history via HostSessionStore")
    @MainActor
    func liveRustFts5SearchAndWindowRoundTrip() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let now: UInt64 = 1_800_000_000
        let day: UInt64 = 86_400
        let old180Epoch = now - 180 * day
        let old120Epoch = now - 120 * day
        let old45Epoch = now - 45 * day
        let old15Epoch = now - 15 * day

        store.send(
            .createNote(
                title: "季度复盘",
                text: "今天详细讨论了明年季度预算分配方案与交付节奏。",
                stayOnPage: true
            ),
            nowEpochSec: old180Epoch
        )
        let oldId = try #require(store.records.first?.id)
        store.send(.setRecordProject(recordId: oldId, project: "旧年度项目"), nowEpochSec: old180Epoch + 1)

        store.send(
            .createNote(title: "四月归档", text: "一百二十天前的项目评审内容。", stayOnPage: true),
            nowEpochSec: old120Epoch
        )
        let old120Id = try #require(store.records.first(where: { $0.title == "四月归档" })?.id)

        store.send(
            .createNote(title: "月度里程碑", text: "四十五天前的交付节奏检查。", stayOnPage: true),
            nowEpochSec: old45Epoch
        )
        let old45Id = try #require(store.records.first(where: { $0.title == "月度里程碑" })?.id)

        store.send(
            .createNote(title: "两周前例会", text: "十五天前的周会纪要内容。", stayOnPage: true),
            nowEpochSec: old15Epoch
        )
        let old15Id = try #require(store.records.first(where: { $0.title == "两周前例会" })?.id)

        for index in 0..<25 {
            store.send(
                .createNote(
                    title: "近期记录 \(index)",
                    text: "日常例会普通纪要内容 \(index)",
                    stayOnPage: true
                ),
                nowEpochSec: now - UInt64(index) * 300
            )
        }
        if let recentId = store.records.first(where: { $0.title == "近期记录 0" })?.id {
            store.send(.setRecordProject(recordId: recentId, project: "近期项目"), nowEpochSec: now)
        }

        store.refreshSnapshot(nowEpochSec: now)
        #expect(store.recordWindow.windowDays == 7)
        #expect(store.recordWindow.totalLiveCount == 29)
        #expect(store.recordWindow.loadedCount == 25)
        #expect(store.recordWindow.hasMore == true)
        #expect(store.records.count == 25)
        #expect(!store.records.contains(where: { $0.id == oldId }))
        #expect(store.sidebar.recordCount == 29)
        #expect(store.today.recordCount == 29)
        #expect(store.recordWindow.distinctProjects.contains("旧年度项目"))
        #expect(store.recordWindow.distinctProjects.contains("近期项目"))

        store.searchRecords("预算", nowEpochSec: now)
        #expect(store.recordSearch.query == "预算")
        #expect(store.recordSearch.totalHits == 1)
        let hit = try #require(store.recordSearch.hits.first)
        #expect(hit.record.id == oldId)
        #expect(hit.matchedSegmentId == "S1")
        #expect(hit.snippet.contains("预算"))

        store.send(.openSource(recordId: hit.record.id, segmentId: try #require(hit.matchedSegmentId)), nowEpochSec: now)
        #expect(store.recordDetail.detail?.id == oldId)
        #expect(store.recordDetail.focusSegmentId == "S1")
        #expect(store.records.contains(where: { $0.id == oldId }))

        store.send(.setAskScope(scope: "record", recordId: oldId), nowEpochSec: now)
        store.send(.navigate(section: "ask"), nowEpochSec: now)
        #expect(store.records.contains(where: { $0.id == oldId }))
        _ = AskView(store: store).body
        _ = RecordListView(store: store).body

        store.searchRecords("", nowEpochSec: now)
        #expect(store.recordSearch.query.isEmpty)
        #expect(store.recordSearch.hits.isEmpty)

        store.send(.setAskScope(scope: "all", recordId: nil), nowEpochSec: now)
        store.send(.navigate(section: "records"), nowEpochSec: now)
        #expect(store.recordWindow.windowDays == 7)
        #expect(store.recordWindow.hasMore == true)
        #expect(!store.records.contains(where: { $0.id == old15Id }))

        store.loadOlderRecords(nowEpochSec: now)
        #expect(store.recordWindow.windowDays == 30)
        #expect(store.recordWindow.hasMore == true)
        #expect(store.records.contains(where: { $0.id == old15Id }))
        #expect(!store.records.contains(where: { $0.id == old45Id }))

        store.loadOlderRecords(nowEpochSec: now)
        #expect(store.recordWindow.windowDays == 90)
        #expect(store.recordWindow.hasMore == true)
        #expect(store.records.contains(where: { $0.id == old45Id }))
        #expect(!store.records.contains(where: { $0.id == old120Id }))

        store.loadOlderRecords(nowEpochSec: now)
        #expect(store.recordWindow.windowDays == nil)
        #expect(store.recordWindow.loadedCount == 29)
        #expect(store.recordWindow.hasMore == false)
        #expect(store.records.contains(where: { $0.id == old120Id }))
        #expect(store.records.contains(where: { $0.id == oldId }))

        store.setRecordWindow(0, nowEpochSec: now)
        #expect(store.navigation.effectiveError != nil)
        #expect(store.recordWindow.windowDays == nil)
        store.clearError()
        #expect(store.navigation.effectiveError == nil)
    }

    @Test("normalizedSearchQuery caps 300-scalar Chinese and ASCII queries to 256 scalars matching Rust recordSearch.query")
    @MainActor
    func normalizedSearchQueryMatchesRust256ScalarCap() {
        #expect(RecordListFormatting.normalizedSearchQuery("   \n\t  ").isEmpty)

        let rawChinese = "  " + String(repeating: "预", count: 300) + "  "
        let normalizedChinese = RecordListFormatting.normalizedSearchQuery(rawChinese)
        #expect(normalizedChinese.unicodeScalars.count == 256)
        #expect(normalizedChinese == String(repeating: "预", count: 256))

        let rawAscii = " " + String(repeating: "a", count: 300) + "\n"
        let normalizedAscii = RecordListFormatting.normalizedSearchQuery(rawAscii)
        #expect(normalizedAscii.unicodeScalars.count == 256)
        #expect(normalizedAscii == String(repeating: "a", count: 256))

        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let now: UInt64 = 1_800_000_000
        store.searchRecords(rawChinese, nowEpochSec: now)
        #expect(store.recordSearch.query == normalizedChinese)
        #expect(store.recordSearch.query.unicodeScalars.count == 256)

        store.searchRecords(rawAscii, nowEpochSec: now)
        #expect(store.recordSearch.query == normalizedAscii)
        #expect(store.recordSearch.query.unicodeScalars.count == 256)
    }
}
