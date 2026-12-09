package com.semanticcraft.koe.ui

import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isPopup
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import com.semanticcraft.koe.bridge.KoeNativeBridge
import com.semanticcraft.koe.core.HostBridgeClient
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.PcmIngestReceipt
import com.semanticcraft.koe.core.PcmIngestStatus
import com.semanticcraft.koe.core.PlaybackProgressReceipt
import com.semanticcraft.koe.core.RecordSearchHitSnapshot
import com.semanticcraft.koe.core.RecordSearchSnapshot
import com.semanticcraft.koe.core.RecordSnapshot
import com.semanticcraft.koe.core.RecordWindowSnapshot
import com.semanticcraft.koe.core.SourceSnapshot
import com.semanticcraft.koe.ui.screens.RecordsScreen
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w1024dp-h900dp-mdpi")
class RecordsWindowAndSearchUiTest {
    @get:Rule
    val ui = createRobolectricComposeRule()

    private class FakeRecordsBridge(
        private var current: HostSnapshot,
        private val searchResults: List<RecordSearchHitSnapshot> = emptyList(),
    ) : HostBridgeClient {
        val dispatchedCommands = mutableListOf<JsonObject>()

        override fun apiVersion(): Int = 2

        override fun sessionCreate(directory: String): Long = 404L

        override fun sessionCreateWithCredentials(
            directory: String,
            credentialBridge: KoeNativeBridge.CredentialBridge,
            isolated: Boolean,
        ): Long = 404L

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
                    current.copy(
                        generation = current.generation + 1L,
                        recordWindow = current.resolvedRecordWindow.copy(
                            windowDays = nextDays,
                            hasMore = nextDays != null,
                        ),
                    )
                }
                "search_records" -> {
                    val query = obj["query"]?.jsonPrimitive?.content.orEmpty()
                    current.copy(
                        generation = current.generation + 1L,
                        recordSearch = if (query.isEmpty()) {
                            RecordSearchSnapshot.empty
                        } else {
                            RecordSearchSnapshot(
                                query = query,
                                totalHits = searchResults.size,
                                hits = searchResults,
                            )
                        },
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
        ): PcmIngestReceipt = PcmIngestReceipt(current.generation, 0L, PcmIngestStatus.REJECTED)

        override fun sessionReportPlaybackProgress(
            handle: Long,
            recordId: String,
            requestId: Long,
            positionMs: Long,
            isPlaying: Boolean,
            lastProjectedNowSec: Long,
            nowEpochSec: Long,
        ): PlaybackProgressReceipt = PlaybackProgressReceipt(
            current.generation, current.generation, positionMs, nowEpochSec, isPlaying, true, false,
        )

        override fun sessionDrainBleTx(handle: Long): ByteArray = ByteArray(0)

        override fun sessionDrainLocalAsr(handle: Long): ByteArray = ByteArray(0)

        override fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long = current.generation
    }

    @Test
    fun windowFooterShowsRecentDaysUsesDistinctProjectsAndLoadsOlderRecords() {
        val loaded = listOf(
            RecordSnapshot("rec-1", "近期会议", 1_763_596_800L, 42_000L, status = "已整理", mode = "meeting", project = "研发同步"),
            RecordSnapshot("rec-2", "近期闪记", 1_763_593_200L, 0L, status = "已保存", mode = "quick_note"),
        )
        val snapshot = HostSnapshot.empty.copy(
            generation = 1L,
            records = loaded,
            recordWindow = RecordWindowSnapshot(
                windowDays = 7,
                loadedCount = 2,
                totalLiveCount = 100,
                hasMore = true,
                oldestLoadedEpochSec = 1_763_593_200L,
                distinctProjects = listOf("季度规划", "研发同步"),
            ),
        )
        val bridge = FakeRecordsBridge(snapshot)
        val store = HostSessionStore("/tmp/koe-records-window-ui", bridge = bridge)
        try {
            ui.setContent { KoeTheme { RecordsScreen(store = store, onSelectRecord = {}) } }

            ui.onNodeWithText("全部项目").performSemanticsAction(SemanticsActions.OnClick)
            ui.onNode(hasText("季度规划") and hasAnyAncestor(isPopup())).assertExists()
            ui.onNode(hasText("全部项目") and hasAnyAncestor(isPopup())).performClick()

            ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasTestTag("records-window-footer"))
            ui.onNodeWithText("已显示最近 7 天，共 100 条").assertIsDisplayed()
            ui.onNodeWithTag("records-load-older-button").performSemanticsAction(SemanticsActions.OnClick)
            ui.waitForIdle()

            val firstCmd = bridge.dispatchedCommands.last { it["type"]?.jsonPrimitive?.content == "set_record_window" }
            assertEquals(30, firstCmd["windowDays"]?.jsonPrimitive?.intOrNull)
            ui.onNodeWithText("已显示最近 30 天，共 100 条").assertIsDisplayed()

            ui.onNodeWithTag("records-load-older-button").performSemanticsAction(SemanticsActions.OnClick)
            ui.waitForIdle()
            val secondCmd = bridge.dispatchedCommands.last { it["type"]?.jsonPrimitive?.content == "set_record_window" }
            assertEquals(90, secondCmd["windowDays"]?.jsonPrimitive?.intOrNull)

            ui.onNodeWithTag("records-load-older-button").performSemanticsAction(SemanticsActions.OnClick)
            ui.waitForIdle()
            val thirdCmd = bridge.dispatchedCommands.last { it["type"]?.jsonPrimitive?.content == "set_record_window" }
            assertNull(thirdCmd["windowDays"])
            ui.onNodeWithTag("records-window-footer").assertDoesNotExist()
        } finally {
            store.shutdown()
        }
    }

    @Test
    fun searchFieldDebouncesFullHistorySearchAndRoutesHitClicks() {
        val segmentHitRecord = RecordSnapshot("rec-old-1", "去年预算会", 1_730_000_000L, 90_000L, status = "已整理", mode = "meeting")
        val titleHitRecord = RecordSnapshot("rec-old-2", "预算清单", 1_729_000_000L, 0L, status = "已保存", mode = "quick_note")
        val hits = listOf(
            RecordSearchHitSnapshot(
                record = segmentHitRecord,
                matchedSegmentId = "S1",
                snippet = "第三季度预算评审结论",
                startMs = 65_000L,
            ),
            RecordSearchHitSnapshot(
                record = titleHitRecord,
                matchedSegmentId = null,
                snippet = "预算汇总标题匹配",
                startMs = null,
            ),
        )
        val snapshot = HostSnapshot.empty.copy(
            generation = 1L,
            records = listOf(RecordSnapshot("rec-new", "今日会议", 1_763_596_800L, status = "已整理", mode = "meeting")),
            recordWindow = RecordWindowSnapshot(
                windowDays = 7,
                loadedCount = 1,
                totalLiveCount = 50,
                hasMore = true,
            ),
        )
        val bridge = FakeRecordsBridge(snapshot, searchResults = hits)
        val store = HostSessionStore("/tmp/koe-records-search-ui", bridge = bridge)
        val selectedRecordIds = mutableListOf<String>()
        val openedSources = mutableListOf<SourceSnapshot>()
        try {
            ui.setContent {
                KoeTheme {
                    RecordsScreen(
                        store = store,
                        onSelectRecord = { selectedRecordIds.add(it) },
                        onOpenSource = { openedSources.add(it) },
                    )
                }
            }

            ui.onNodeWithTag("records-search-input").performTextInput("预算")
            ui.mainClock.advanceTimeBy(250L)
            ui.waitForIdle()

            val searchCmd = bridge.dispatchedCommands.last { it["type"]?.jsonPrimitive?.content == "search_records" }
            assertEquals("预算", searchCmd["query"]?.jsonPrimitive?.content)
            assertEquals(40, searchCmd["limit"]?.jsonPrimitive?.intOrNull)

            ui.onNodeWithText("第三季度预算评审结论").assertIsDisplayed()
            ui.onNodeWithText("预算汇总标题匹配").assertIsDisplayed()
            ui.onNodeWithTag("records-window-footer").assertDoesNotExist()

            ui.onNodeWithTag("records-search-hit-rec-old-1").performSemanticsAction(SemanticsActions.OnClick)
            assertEquals(1, openedSources.size)
            assertEquals("rec-old-1", openedSources.single().recordId)
            assertEquals("S1", openedSources.single().segmentId)
            assertEquals(65_000L, openedSources.single().startMs)

            ui.onNodeWithTag("records-search-hit-rec-old-2").performSemanticsAction(SemanticsActions.OnClick)
            assertEquals(listOf("rec-old-2"), selectedRecordIds)

            ui.onNodeWithTag("records-search-clear").performSemanticsAction(SemanticsActions.OnClick)
            ui.waitForIdle()
            val clearCmd = bridge.dispatchedCommands.last { it["type"]?.jsonPrimitive?.content == "search_records" }
            assertEquals("", clearCmd["query"]?.jsonPrimitive?.content)
            assertFalse(clearCmd.containsKey("limit"))
            ui.onNodeWithTag("records-window-footer").assertExists()
        } finally {
            store.shutdown()
        }
    }

    @Test
    fun standaloneRecordsScreenDispatchesOpenSourceWhenHitHasMatchedSegment() {
        val hit = RecordSearchHitSnapshot(
            record = RecordSnapshot("rec-old-9", "历史复盘", 1_730_000_000L, 45_000L, status = "已整理", mode = "meeting"),
            matchedSegmentId = "S3",
            snippet = "预算审批通过",
            startMs = 22_000L,
        )
        val snapshot = HostSnapshot.empty.copy(
            generation = 1L,
            recordSearch = RecordSearchSnapshot(query = "预算", totalHits = 1, hits = listOf(hit)),
        )
        val bridge = FakeRecordsBridge(snapshot, searchResults = listOf(hit))
        val store = HostSessionStore("/tmp/koe-records-standalone-open", bridge = bridge)
        try {
            ui.setContent { KoeTheme { RecordsScreen(store = store, onSelectRecord = {}) } }
            ui.onNodeWithTag("records-search-hit-rec-old-9").performSemanticsAction(SemanticsActions.OnClick)
            ui.waitForIdle()
            val openCmd = bridge.dispatchedCommands.last { it["type"]?.jsonPrimitive?.content == "open_source" }
            assertEquals("rec-old-9", openCmd["recordId"]?.jsonPrimitive?.content)
            assertEquals("S3", openCmd["segmentId"]?.jsonPrimitive?.content)
        } finally {
            store.shutdown()
        }
    }
}
