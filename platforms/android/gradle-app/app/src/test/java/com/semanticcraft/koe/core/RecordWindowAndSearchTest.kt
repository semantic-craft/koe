package com.semanticcraft.koe.core

import com.semanticcraft.koe.bridge.KoeNativeBridge
import java.nio.charset.StandardCharsets
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RecordWindowAndSearchTest {
    private class StatefulWindowBridgeClient(
        private var current: HostSnapshot,
    ) : HostBridgeClient {
        val dispatchedCommands = mutableListOf<JsonObject>()

        override fun apiVersion(): Int = 2

        override fun sessionCreate(directory: String): Long = 2001L

        override fun sessionCreateWithCredentials(
            directory: String,
            credentialBridge: KoeNativeBridge.CredentialBridge,
            isolated: Boolean,
        ): Long = 2001L

        override fun sessionDestroy(handle: Long): Boolean = true

        override fun sessionGeneration(handle: Long): Long = current.generation

        override fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String =
            HostJson.json.encodeToString(HostSnapshot.serializer(), current)

        override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String {
            val obj = HostJson.json.parseToJsonElement(commandJson) as JsonObject
            dispatchedCommands.add(obj)
            current = when (obj["type"]?.jsonPrimitive?.content) {
                "set_record_window" -> {
                    val nextDays = obj["windowDays"]?.jsonPrimitive?.intOrNull
                    val prevWindow = current.resolvedRecordWindow
                    current.copy(
                        generation = current.generation + 1L,
                        recordWindow = prevWindow.copy(
                            windowDays = nextDays,
                            hasMore = nextDays != null,
                        ),
                    )
                }
                "search_records" -> {
                    val query = obj["query"]?.jsonPrimitive?.content.orEmpty()
                    current.copy(
                        generation = current.generation + 1L,
                        recordSearch = RecordSearchSnapshot(query = query),
                    )
                }
                else -> current.copy(generation = current.generation + 1L)
            }
            return sessionSnapshotJson(handle, nowEpochSec)
        }

        override fun sessionIngestBle(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long = current.generation

        override fun sessionIngestPcm(
            handle: Long,
            recordId: String,
            sessionId: String,
            lane: String,
            sequence: Long,
            epoch: Long,
            capturedStartNs: Long?,
            samples: ShortArray,
            sampleCount: Int,
            lastProjectedNowSec: Long,
            nowEpochSec: Long,
        ): PcmIngestReceipt = PcmIngestReceipt(current.generation, sequence + 1L, PcmIngestStatus.ACCEPTED)

        override fun sessionReportPlaybackProgress(
            handle: Long,
            recordId: String,
            requestId: Long,
            positionMs: Long,
            isPlaying: Boolean,
            lastProjectedNowSec: Long,
            nowEpochSec: Long,
        ): PlaybackProgressReceipt = PlaybackProgressReceipt(
            generation = current.generation,
            prevGeneration = current.generation,
            positionMs = positionMs,
            nowEpochSec = nowEpochSec,
            isPlaying = isPlaying,
            applied = true,
            needsFullSnapshot = false,
        )

        override fun sessionDrainBleTx(handle: Long): ByteArray = ByteArray(0)

        override fun sessionDrainLocalAsr(handle: Long): ByteArray = ByteArray(0)

        override fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long = current.generation
    }

    @Test
    fun encodesSetRecordWindowAndSearchRecordsOmittingNullFields() {
        val window30 = HostCommand.SetRecordWindow(windowDays = 30)
        assertEquals("set_record_window", window30.commandType)
        val window30Obj = HostJson.json.parseToJsonElement(window30.toJsonString()) as JsonObject
        assertEquals(setOf("type", "windowDays"), window30Obj.keys)
        assertEquals("set_record_window", window30Obj["type"]?.jsonPrimitive?.content)
        assertEquals(30, window30Obj["windowDays"]?.jsonPrimitive?.int)

        val windowAll = HostCommand.SetRecordWindow(windowDays = null)
        assertEquals("set_record_window", windowAll.commandType)
        val windowAllObj = HostJson.json.parseToJsonElement(windowAll.toJsonString()) as JsonObject
        assertEquals(setOf("type"), windowAllObj.keys)
        assertEquals("set_record_window", windowAllObj["type"]?.jsonPrimitive?.content)
        assertFalse(windowAllObj.containsKey("windowDays"))

        val searchWithLimit = HostCommand.SearchRecords(query = "预算", limit = 40)
        assertEquals("search_records", searchWithLimit.commandType)
        val searchWithLimitObj = HostJson.json.parseToJsonElement(searchWithLimit.toJsonString()) as JsonObject
        assertEquals(setOf("type", "query", "limit"), searchWithLimitObj.keys)
        assertEquals("search_records", searchWithLimitObj["type"]?.jsonPrimitive?.content)
        assertEquals("预算", searchWithLimitObj["query"]?.jsonPrimitive?.content)
        assertEquals(40, searchWithLimitObj["limit"]?.jsonPrimitive?.int)

        val searchDefaultLimit = HostCommand.SearchRecords(query = "预算")
        val searchDefaultObj = HostJson.json.parseToJsonElement(searchDefaultLimit.toJsonString()) as JsonObject
        assertEquals(setOf("type", "query"), searchDefaultObj.keys)
        assertEquals("预算", searchDefaultObj["query"]?.jsonPrimitive?.content)
        assertFalse(searchDefaultObj.containsKey("limit"))

        val clearSearchObj = HostJson.json.parseToJsonElement(HostCommand.SearchRecords(query = "").toJsonString()) as JsonObject
        assertEquals(setOf("type", "query"), clearSearchObj.keys)
        assertEquals("", clearSearchObj["query"]?.jsonPrimitive?.content)
    }

    @Test
    fun decodesRecordWindowAndRecordSearchAndPreservesLegacyCompatibility() {
        val modernJson = """
            {
              "version": 2,
              "generation": 12,
              "section": "records",
              "records": [
                {
                  "id": "rec-new",
                  "title": "近期同步会",
                  "createdAtEpochSec": 1763596800,
                  "durationMs": 42000,
                  "source": "本机麦克风",
                  "status": "已整理",
                  "segmentCount": 2,
                  "preview": "近期纪要",
                  "archived": false,
                  "mode": "meeting",
                  "project": "产品规划"
                }
              ],
              "recordWindow": {
                "windowDays": 7,
                "loadedCount": 1,
                "totalLiveCount": 100,
                "hasMore": true,
                "oldestLoadedEpochSec": 1763596800,
                "distinctProjects": ["产品规划", "历史归档"]
              },
              "recordSearch": {
                "query": "预算",
                "totalHits": 2,
                "hits": [
                  {
                    "record": {
                      "id": "rec-old-1",
                      "title": "季度预算会",
                      "createdAtEpochSec": 1750000000,
                      "durationMs": 120000,
                      "source": "本机麦克风",
                      "status": "已整理",
                      "segmentCount": 5,
                      "preview": "讨论季度预算安排",
                      "archived": false,
                      "mode": "meeting",
                      "project": "历史归档"
                    },
                    "matchedSegmentId": "S1",
                    "snippet": "第三季度预算控制在两百万以内",
                    "startMs": 18500
                  },
                  {
                    "record": {
                      "id": "rec-old-2",
                      "title": "预算复盘笔记",
                      "createdAtEpochSec": 1749000000,
                      "durationMs": 0,
                      "source": "文本输入",
                      "status": "已保存",
                      "segmentCount": 1,
                      "preview": "补充预算复盘",
                      "archived": false,
                      "mode": "quick_note",
                      "project": null
                    },
                    "matchedSegmentId": null,
                    "snippet": "补充预算复盘",
                    "startMs": null
                  }
                ]
              }
            }
        """.trimIndent()

        val decoded = HostJson.json.decodeFromString(HostSnapshot.serializer(), modernJson)
        val window = decoded.recordWindow
        assertNotNull(window)
        assertEquals(7, window!!.windowDays)
        assertEquals(1, window.loadedCount)
        assertEquals(100, window.totalLiveCount)
        assertTrue(window.hasMore)
        assertEquals(1763596800L, window.oldestLoadedEpochSec)
        assertEquals(listOf("产品规划", "历史归档"), window.distinctProjects)

        assertEquals("预算", decoded.recordSearch.query)
        assertEquals(2, decoded.recordSearch.totalHits)
        assertEquals(2, decoded.recordSearch.hits.size)
        assertEquals("rec-old-1", decoded.recordSearch.hits[0].record.id)
        assertEquals("S1", decoded.recordSearch.hits[0].matchedSegmentId)
        assertEquals("第三季度预算控制在两百万以内", decoded.recordSearch.hits[0].snippet)
        assertEquals(18500L, decoded.recordSearch.hits[0].startMs)
        assertNull(decoded.recordSearch.hits[1].matchedSegmentId)
        assertNull(decoded.recordSearch.hits[1].startMs)

        val legacyStream = checkNotNull(javaClass.classLoader?.getResourceAsStream("android-rich-snapshot.json"))
        val legacyJson = legacyStream.use { String(it.readBytes(), StandardCharsets.UTF_8) }
        val legacy = HostJson.json.decodeFromString(HostSnapshot.serializer(), legacyJson)
        assertNull(legacy.recordWindow)
        assertEquals(RecordSearchSnapshot.empty, legacy.recordSearch)
        assertEquals(2, legacy.resolvedRecordWindow.loadedCount)
        assertEquals(2, legacy.resolvedRecordWindow.totalLiveCount)
        assertFalse(legacy.resolvedRecordWindow.hasMore)
        assertEquals(listOf("Koe Android"), legacy.resolvedRecordWindow.distinctProjects)
        assertEquals(2, TodaySlice.from(legacy).recordCount)
    }

    @Test
    fun todaySliceUsesTotalLiveCountAndWindowHelpersAdvanceLadder() {
        val loadedRows = (1..20).map { index ->
            RecordSnapshot(
                id = "rec-$index",
                title = "记录 $index",
                createdAtEpochSec = 1_763_500_000L + index * 60L,
                project = if (index == 1) "研发" else null,
            )
        }
        val windowedSnapshot = HostSnapshot.empty.copy(
            generation = 5L,
            records = loadedRows,
            recordWindow = RecordWindowSnapshot(
                windowDays = 7,
                loadedCount = 20,
                totalLiveCount = 100,
                hasMore = true,
                oldestLoadedEpochSec = loadedRows.first().createdAtEpochSec,
                distinctProjects = listOf("产品", "研发"),
            ),
        )

        assertEquals(100, TodaySlice.from(windowedSnapshot).recordCount)
        assertEquals(30, nextRecordWindowDays(7))
        assertEquals(90, nextRecordWindowDays(30))
        assertNull(nextRecordWindowDays(90))
        assertNull(nextRecordWindowDays(null))

        val bridge = StatefulWindowBridgeClient(windowedSnapshot)
        val store = HostSessionStore(workspacePath = "/tmp/koe-window-test", bridge = bridge)
        try {
            assertEquals(100, store.today.value.recordCount)
            assertEquals(20, store.records.value.size)
            assertEquals(100, store.recordsSlice.value.recordWindow.totalLiveCount)
            assertEquals(listOf("产品", "研发"), store.recordWindow.value.distinctProjects)

            store.loadOlderRecords()
            assertEquals(30, bridge.dispatchedCommands.last()["windowDays"]?.jsonPrimitive?.int)
            assertEquals(30, store.recordWindow.value.windowDays)

            store.loadOlderRecords()
            assertEquals(90, bridge.dispatchedCommands.last()["windowDays"]?.jsonPrimitive?.int)
            assertEquals(90, store.recordWindow.value.windowDays)

            store.loadOlderRecords()
            assertFalse(bridge.dispatchedCommands.last().containsKey("windowDays"))
            assertNull(store.recordWindow.value.windowDays)
            assertFalse(store.recordWindow.value.hasMore)

            store.setRecordWindow(7)
            assertEquals(7, bridge.dispatchedCommands.last()["windowDays"]?.jsonPrimitive?.int)

            store.searchRecords(" 预算 ")
            val searchCmd = bridge.dispatchedCommands.last()
            assertEquals("search_records", searchCmd["type"]?.jsonPrimitive?.content)
            assertEquals("预算", searchCmd["query"]?.jsonPrimitive?.content)
            assertEquals(40, searchCmd["limit"]?.jsonPrimitive?.int)
            assertEquals("预算", store.recordSearch.value.query)

            store.searchRecords("   ")
            val clearCmd = bridge.dispatchedCommands.last()
            assertEquals("search_records", clearCmd["type"]?.jsonPrimitive?.content)
            assertEquals("", clearCmd["query"]?.jsonPrimitive?.content)
            assertFalse(clearCmd.containsKey("limit"))
            assertEquals("", store.recordSearch.value.query)
        } finally {
            store.shutdown()
        }
    }
}
