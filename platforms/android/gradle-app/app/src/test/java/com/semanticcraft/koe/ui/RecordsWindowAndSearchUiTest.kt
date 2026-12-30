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
import androidx.compose.ui.text.TextLayoutResult
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.ModeWorkspacesSnapshot
import com.semanticcraft.koe.core.QuickNoteWorkspaceSnapshot
import com.semanticcraft.koe.core.RecordDetailSnapshot
import com.semanticcraft.koe.core.SegmentSnapshot
import com.semanticcraft.koe.core.StructuredMinutesSnapshot
import com.semanticcraft.koe.core.StructuredTopicSnapshot
import com.semanticcraft.koe.core.SummaryChapterSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.screens.QuickNoteWorkspaceScreen
import com.semanticcraft.koe.ui.screens.RecordDetailScreen
import com.semanticcraft.koe.ui.screens.transcriptItemIndex
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.RecordSearchHitSnapshot
import com.semanticcraft.koe.core.RecordSearchSnapshot
import com.semanticcraft.koe.core.RecordSnapshot
import com.semanticcraft.koe.core.RecordWindowSnapshot
import com.semanticcraft.koe.core.SourceSnapshot
import com.semanticcraft.koe.ui.screens.RecordsScreen
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w1024dp-h900dp-mdpi")
class RecordsWindowAndSearchUiTest {
    @get:Rule
    val ui = createRobolectricComposeRule()

    @Test
    fun transcriptKeepsTextAndTimeButOnlyOffersReplayForTheAvailablePart() {
        val detail = HostJson.json.decodeFromString(RecordDetailSnapshot.serializer(), """
            {"id":"head","title":"跨段回听","inputVersion":7,"durationMs":19000,
             "segments":[
                {"id":"S1","text":"第一段有原音。","startMs":0,"endMs":8000,"timed":true,
                 "recordId":"head","segmentId":"S1","audioAvailable":true},
                {"id":"S2","text":"第二段只有文字。","startMs":8000,"endMs":19000,"timed":true,
                 "recordId":"tail","segmentId":"S1","audioAvailable":false}
             ]}
        """.trimIndent())
        val bridge = fakeRecordsBridge(HostSnapshot.empty.copy(generation = 1L, detail = detail))
        val store = HostSessionStore("/tmp/koe-partial-media", bridge = bridge)
        try {
            ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
            ui.onNodeWithText("原文").performClick()
            ui.onNodeWithText("第二段只有文字。").assertIsDisplayed()
            ui.onNodeWithTag("segment-time-S1").assertIsDisplayed()
            ui.onNodeWithTag("segment-time-S2").assertDoesNotExist()
            ui.onNodeWithText("回听 00:08").assertDoesNotExist()
            ui.onNodeWithText("00:08", substring = true).assertIsDisplayed()
            ui.onNodeWithText("这段原音不可用", substring = true).assertIsDisplayed()
            assertFalse(bridge.dispatchedCommands.any { it["type"]?.jsonPrimitive?.content in setOf("playback", "seek") })
        } finally {
            store.shutdown()
        }
    }

    private fun fakeRecordsBridge(
        initial: HostSnapshot,
        searchResults: List<RecordSearchHitSnapshot> = emptyList(),
    ) = KoeComposeUiTest.FakeUiBridgeClient(initial) { current, obj ->
        when (obj["type"]?.jsonPrimitive?.content) {
            "select_quick_note_record" -> {
                val workspaces = requireNotNull(current.workspaces)
                current.copy(
                    generation = current.generation + 1L,
                    workspaces = workspaces.copy(quickNote = workspaces.quickNote.copy(
                        selectedRecordId = obj["recordId"]?.jsonPrimitive?.content,
                    )),
                )
            }
            "set_record_window" -> {
                val nextDays = obj["windowDays"]?.jsonPrimitive?.intOrNull
                current.copy(
                    generation = current.generation + 1L,
                    recordWindow = current.resolvedRecordWindow.copy(windowDays = nextDays, hasMore = nextDays != null),
                )
            }
            "search_records" -> {
                val query = obj["query"]?.jsonPrimitive?.content.orEmpty()
                current.copy(
                    generation = current.generation + 1L,
                    recordSearch = if (query.isEmpty()) RecordSearchSnapshot.empty
                    else RecordSearchSnapshot(query = query, totalHits = searchResults.size, hits = searchResults),
                )
            }
            else -> current.copy(generation = current.generation + 1L)
        }
    }

    @Test
    fun blankSummaryFallsBackToFirstQuotedSentenceInRecordList() {
        val snapshot = HostSnapshot.empty.copy(generation = 1L, records = listOf(
            RecordSnapshot("r", "随录", 1763596800L, 4500L, status = "整理失败",
                preview = " 先去取票。再去车站。", summaryPreview = "   "),
            RecordSnapshot("b", "清单", status = "整理中", preview = "  "),
        ))
        val store = HostSessionStore("/tmp/koe-records-preview", bridge = fakeRecordsBridge(snapshot))
        try {
            ui.setContent { KoeTheme { RecordsScreen(store = store, onSelectRecord = {}) } }
            ui.onNodeWithText("原话：先去取票。").assertExists()
            ui.onNodeWithText("整理失败", substring = true).assertExists()
            ui.onNodeWithText("整理中", substring = true).assertExists()
        } finally {
            store.shutdown()
        }
    }

    @Test
    fun quickNotesShowPreviewOrLegacyGistAndHideStaleGeneratedText() {
        val workspace = HostJson.json.decodeFromString(QuickNoteWorkspaceSnapshot.serializer(), """
            {"selectedRecordId":"c","cards":[
              {"id":"a","title":"随录","durationMs":4500,"createdAtEpochSec":1763596800,
               "summaryPreview":"发票 · 周五提交","gist":"周五提交"},
              {"id":"b","title":"清单","gist":"  先取票  "},
              {"id":"c","title":"安排","minutesStale":true,"status":"整理失败",
               "summaryPreview":"旧摘要","gist":"旧概览","topics":[{"title":"旧主题","summary":"旧主题文字"}],
               "segments":[{"id":"s","text":"先去车站。再取票。","timed":false}]}
            ]}
        """)
        val snapshot = HostSnapshot.empty.copy(generation = 1L, workspaces = ModeWorkspacesSnapshot(quickNote = workspace))
        val store = HostSessionStore("/tmp/koe-quick-preview", bridge = fakeRecordsBridge(snapshot))
        try {
            ui.setContent { KoeTheme { QuickNoteWorkspaceScreen(store, {}, {}, {}) } }
            val list = ui.onNode(hasScrollToIndexAction())
            list.performScrollToNode(hasText("发票 · 周五提交"))
            ui.onNodeWithText(TimeLabel.duration(4500L), substring = true).assertExists()
            list.performScrollToNode(hasText("先取票"))
            list.performScrollToNode(hasText("原话：先去车站。"))
            list.performScrollToNode(hasText("打开详情"))
            ui.onNodeWithText("先去车站。再取票。").assertExists()
            ui.onNodeWithText("AI 分析").assertDoesNotExist()
            ui.onNodeWithText("旧", substring = true).assertDoesNotExist()
            ui.onNodeWithText(TimeLabel.duration(0L)).assertDoesNotExist()
        } finally {
            store.shutdown()
        }
    }

    @Test
    @Config(qualifiers = "w320dp-h800dp-mdpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun quickNoteExpansionShowsTheEntirePreviewOnceOnNarrowScreens() {
        val gist = "先向财务确认上月出差的住宿发票是否已经收齐，缺少的发票联系酒店补开。" +
            "周四再核对一次报销清单，最后改为周五上午提交。"
        val preview = "报销 · $gist"
        val workspace = HostJson.json.decodeFromString(QuickNoteWorkspaceSnapshot.serializer(), """
            {"selectedRecordId":"short","inboxCount":2,"totalCount":2,"cards":[
              {"id":"long","title":"出差报销","summaryPreview":"$preview","gist":"$gist"},
              {"id":"short","title":"取票","summaryPreview":"先去车站。","gist":"先去车站。"}
            ]}
        """)
        val bridge = fakeRecordsBridge(HostSnapshot.empty.copy(generation = 1L,
            workspaces = ModeWorkspacesSnapshot(quickNote = workspace)))
        val store = HostSessionStore("/tmp/koe-quick-expand", bridge = bridge)
        try {
            ui.setContent { KoeTheme { QuickNoteWorkspaceScreen(store, {}, {}, {}) } }
            val list = ui.onNode(hasScrollToIndexAction())
            fun previewLayout(): TextLayoutResult {
                list.performScrollToNode(hasText(preview))
                val layouts = mutableListOf<TextLayoutResult>()
                ui.onNodeWithText(preview, useUnmergedTree = true)
                    .performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
                return layouts.single()
            }
            fun assertCollapsed() {
                val layout = previewLayout()
                assertEquals(2, layout.lineCount)
                assertTrue(layout.isLineEllipsized(1))
            }
            assertCollapsed()
            ui.onNodeWithText("出差报销").performClick()
            val expanded = previewLayout()
            assertTrue(expanded.lineCount > 2)
            assertFalse(expanded.hasVisualOverflow)
            assertEquals(preview.length, expanded.getLineEnd(expanded.lineCount - 1, visibleEnd = true))
            ui.onNodeWithText(gist, substring = true, useUnmergedTree = true).assertExists()
            list.performScrollToNode(hasText("取票"))
            ui.onNodeWithText("取票").performClick()
            assertCollapsed()
            ui.onNodeWithText("先去车站。").assertExists()
        } finally {
            store.shutdown()
        }
    }

    @Test
    fun staleQuickNoteStillOffersProjectedTasksAndMemories() {
        val workspace = HostJson.json.decodeFromString(QuickNoteWorkspaceSnapshot.serializer(), """
            {"selectedRecordId":"c","cards":[
              {"id":"c","title":"安排","minutesStale":true,"canSummarize":true,
               "summaryPreview":"旧摘要","gist":"旧概览","topics":[{"title":"旧主题","summary":"旧内容"}],
               "segments":[{"id":"s","text":"更新后的原话。","timed":false}],
               "nextSteps":[{"id":"confirmed","kind":"task","state":"accepted","text":"已确认事项"},
                            {"id":"manual","kind":"task","state":"proposed","text":"手填事项"},
                            {"id":"memo","kind":"memory","state":"accepted","text":"保留的记忆"}]}
            ]}
        """)
        val bridge = fakeRecordsBridge(HostSnapshot.empty.copy(generation = 1L,
            workspaces = ModeWorkspacesSnapshot(quickNote = workspace)))
        val store = HostSessionStore("/tmp/koe-quick-stale", bridge = bridge)
        try {
            ui.setContent { KoeTheme { QuickNoteWorkspaceScreen(store, {}, {}, {}) } }
            val list = ui.onNode(hasScrollToIndexAction())
            list.performScrollToNode(hasText("原话：更新后的原话。"))
            list.performScrollToNode(hasText("更新后的原话。"))
            ui.onNodeWithText("旧", substring = true).assertDoesNotExist()
            list.performScrollToNode(hasText("下一步"))
            list.performScrollToNode(hasText("已确认事项"))
            list.performScrollToNode(hasTestTag("complete-confirmed"))
            ui.onNodeWithTag("complete-confirmed").performClick()
            val command = bridge.dispatchedCommands.last { it["type"]?.jsonPrimitive?.content == "complete_task" }
            assertEquals("confirmed", command["itemId"]?.jsonPrimitive?.content)
            list.performScrollToNode(hasText("手填事项"))
            list.performScrollToNode(hasText("保留的记忆"))
            list.performScrollToNode(hasText("重新整理"))
            list.performScrollToNode(hasText("打开详情"))
        } finally {
            store.shutdown()
        }
    }

    @Test
    fun quickNoteWithTitleOnlySummaryShowsOriginalInsteadOfRepeatingTitle() {
        val workspace = HostJson.json.decodeFromString(QuickNoteWorkspaceSnapshot.serializer(), """
            {"selectedRecordId":"c","cards":[
              {"id":"c","title":"提交发票","summaryPreview":null,"gist":"提交发票",
               "topics":[{"title":"提交发票","summary":"提交发票"}],
               "segments":[{"id":"s","text":"周五提交。","timed":false}]}
            ]}
        """)
        val bridge = fakeRecordsBridge(HostSnapshot.empty.copy(generation = 1L,
            workspaces = ModeWorkspacesSnapshot(quickNote = workspace)))
        val store = HostSessionStore("/tmp/koe-quick-title", bridge = bridge)
        try {
            ui.setContent { KoeTheme { QuickNoteWorkspaceScreen(store, {}, {}, {}) } }
            ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("原话：周五提交。"))
            ui.onNodeWithText("提交发票").assertExists()
            ui.onNodeWithText("周五提交。").assertExists()
        } finally {
            store.shutdown()
        }
    }

    @Test
    fun singleChapterRemainsNavigableForMultipleSegmentsOrTopicsAndOtherModes() {
        val topic = StructuredTopicSnapshot("发票", "提交发票", listOf("s"), emptyList())
        val minutes = StructuredMinutesSnapshot("随录", "提交发票", listOf(SummaryChapterSnapshot("唯一章", 0L, "s")),
            listOf(topic), emptyList(), emptyList(), emptyList())
        val detail = RecordDetailSnapshot("r", "随录", mode = "quick_note",
            segments = listOf(SegmentSnapshot("s", "记得交票。", timed = false)), structuredMinutes = minutes)
        val longer = detail.copy(segments = detail.segments + SegmentSnapshot("t", "第二段。", timed = false))
        assertEquals(2, longer.transcriptItemIndex("s"))
        assertEquals(3, longer.transcriptItemIndex("t"))
        assertEquals(2, detail.copy(structuredMinutes = minutes.copy(topics = listOf(topic, topic.copy(title = "税务"))))
            .transcriptItemIndex("s"))
        assertEquals(2, detail.copy(mode = "all_day").transcriptItemIndex("s"))
        assertEquals(2, detail.copy(mode = null).transcriptItemIndex("s"))
        assertEquals(1, detail.copy(structuredMinutes = minutes.copy(topics = emptyList())).transcriptItemIndex("s"))
        val bridge = fakeRecordsBridge(HostSnapshot.empty.copy(generation = 1L, detail = longer))
        val store = HostSessionStore("/tmp/koe-single-chapter", bridge = bridge)
        try {
            ui.setContent { KoeTheme { RecordDetailScreen(store, longer.id) } }
            ui.onNodeWithText("原文").performClick()
            ui.onNodeWithText("唯一章", substring = true).performClick()
            ui.onNodeWithText("记得交票。").assertIsDisplayed()
        } finally {
            store.shutdown()
        }
    }

    @Test
    fun oneTopicHasNoRepeatedOverviewOrSingleChapterAndCanJumpWithoutAudio() {
        val minutes = StructuredMinutesSnapshot("随录", "提交发票", listOf(SummaryChapterSnapshot("唯一章", 0L, "s")),
            listOf(StructuredTopicSnapshot("发票", "提交发票", listOf("s"), emptyList())),
            emptyList(), emptyList(), emptyList())
        val detail = RecordDetailSnapshot("r", "随录", mode = "quick_note", segments = listOf(SegmentSnapshot("s", "记得交票。", timed = false)),
            structuredMinutes = minutes)
        val bridge = fakeRecordsBridge(HostSnapshot.empty.copy(generation = 1L, detail = detail))
        val store = HostSessionStore("/tmp/koe-short-detail", bridge = bridge)
        try {
            ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
            ui.onNodeWithText("提交发票").assertExists()
            ui.onNodeWithText("总览").assertDoesNotExist()
            ui.onNodeWithText("[s]").performClick()
            ui.onNodeWithText("记得交票。").assertExists()
            ui.onNodeWithText("章节").assertDoesNotExist()
            ui.onNodeWithTag("segment-time-s").assertDoesNotExist()
            assertEquals(1, detail.transcriptItemIndex("s"))
            ui.onNodeWithText("纪要").performSemanticsAction(SemanticsActions.OnClick)
            ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("提交发票"))
            ui.onNodeWithText("提交发票").assertExists()
            assertFalse(bridge.dispatchedCommands.any { it["type"]?.jsonPrimitive?.content in setOf("playback", "seek") })
        } finally {
            store.shutdown()
        }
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
        val bridge = fakeRecordsBridge(snapshot)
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
        val bridge = fakeRecordsBridge(snapshot, searchResults = hits)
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
        val bridge = fakeRecordsBridge(snapshot, searchResults = listOf(hit))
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
