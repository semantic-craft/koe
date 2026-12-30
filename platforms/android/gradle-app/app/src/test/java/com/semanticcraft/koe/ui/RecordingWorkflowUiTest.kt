package com.semanticcraft.koe.ui

import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.screens.KoeRootScreen
import com.semanticcraft.koe.ui.theme.KoeTheme
import java.util.concurrent.Executor
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w412dp-h915dp-mdpi")
class RecordingWorkflowUiTest {
    @get:Rule val ui = createRobolectricComposeRule()
    private lateinit var bridge: KoeComposeUiTest.FakeUiBridgeClient
    private lateinit var store: HostSessionStore

    @After fun closeStore() {
        if (::store.isInitialized) store.shutdown()
    }

    private val queue = """
        "totalCount":24,"items":[
            {"recordId":"a","title":"季度复盘","reason":"待转写","action":"transcribe"},
            {"recordId":"b","title":"采购计划","reason":"待整理","action":"summarize"}]
    """
    private val today = """
        {"generation":1,"recordWindow":{"totalLiveCount":75},"reviewCounts":{"proposedActionCount":3},"pendingQueue":{$queue},
         "resumeListening":{"recordId":"c","title":"访谈回顾","positionMs":75000,"durationMs":487000}}
    """

    private fun show(initial: String = today, executor: Executor? = null, response: (String) -> String = { initial }) {
        bridge = KoeComposeUiTest.FakeUiBridgeClient(snapshotJsonOverride = { initial })
        bridge.dispatchHandler = { _, _ -> response(bridge.dispatchedCommands.last().type) }
        store = HostSessionStore("koe-test-workflows", bridge = bridge, commandExecutor = executor)
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
    }

    private val JsonObject.type get() = getValue("type").jsonPrimitive.content
    private fun assertCommands(vararg expected: Pair<String, String?>) {
        assertEquals(expected.toList(), bridge.dispatchedCommands.map { it.type to it["recordId"]?.jsonPrimitive?.content })
    }

    @Test fun pendingNavigationUsesRustDestinationAndReturnsToTodayInOneStep() {
        show { type ->
            when (type) {
                "open_pending" -> """{"generation":2,"selectedRecordId":"a","detail":{"id":"a","title":"季度复盘"},
                    "pendingQueue":{$queue,"currentId":"a","nextId":"b"}}"""
                // The preview changed while the first record was open.
                "next_pending" -> """{"generation":3,"selectedRecordId":"d","detail":{"id":"d","title":"试讲"},
                    "pendingQueue":{"totalCount":0,"items":[],"currentId":"d"}}"""
                "back" -> today.replace("\"generation\":1", "\"generation\":4")
                else -> error(type)
            }
        }
        ui.onNodeWithText("待处理录音 24 条").assertIsDisplayed()
        ui.onNodeWithText("共 75 条记录 · 待确认行动 3 项").assertIsDisplayed()
        ui.onNodeWithText("待整理").assertDoesNotExist()
        ui.onNodeWithText("待转写").assertIsDisplayed().performClick()
        ui.onNodeWithText("转写录音").assertIsDisplayed()
        assertCommands("open_pending" to "a")
        ui.onNodeWithText("下一条").performClick()
        ui.onNodeWithText("下一条").assertDoesNotExist()
        ui.onNodeWithTag("detail-rename").assertExists()
        assertEquals("d", store.recordDetail.value.detail?.id)
        ui.onNodeWithContentDescription("返回").performClick()
        ui.onNodeWithText("待处理录音 24 条").assertIsDisplayed()
        assertCommands("open_pending" to "a", "next_pending" to "a", "back" to null)
    }

    @Test fun doubleTapDoesNotQueueASecondAdvanceWhileRustIsBusy() {
        val jobs = ArrayDeque<Runnable>()
        show(executor = Executor { jobs.add(it) }) { type ->
            when (type) {
                "open_pending" -> """{"generation":2,"detail":{"id":"a","title":"季度复盘"},
                    "pendingQueue":{$queue,"currentId":"a","nextId":"b"}}"""
                "next_pending" -> """{"generation":3,"detail":{"id":"b","title":"采购计划"},
                    "pendingQueue":{$queue,"currentId":"b"}}"""
                else -> error(type)
            }
        }
        ui.onNodeWithText("待转写").performClick()
        ui.runOnIdle { jobs.removeFirst().run() }
        repeat(2) { ui.onNodeWithText("下一条").performClick() }
        ui.runOnIdle { jobs.single().run() }
        ui.onNodeWithText("整理纪要").assertIsDisplayed()
        assertCommands("open_pending" to "a", "next_pending" to "a")
    }

    @Test fun transcribeRequiresATapAndKeepsNextAvailableAfterProcessingStarts() {
        show { type ->
            when (type) {
                "open_pending" -> """{"generation":2,"detail":{"id":"a","title":"季度复盘","canRetranscribe":true},
                    "pendingQueue":{$queue,"currentId":"a","nextId":"b"}}"""
                "transcribe" -> """{"generation":3,"detail":{"id":"a","title":"季度复盘","isProcessing":true},
                    "pendingQueue":{"totalCount":1,"currentId":"a","nextId":"b"}}"""
                else -> error(type)
            }
        }
        ui.onNodeWithText("待转写").performClick()
        ui.onNodeWithText("重新转写").assertDoesNotExist()
        ui.onNodeWithText("转写录音").performClick()
        ui.onNodeWithText("下一条").assertIsDisplayed()
        assertCommands("open_pending" to "a", "transcribe" to "a")
    }

    @Test fun expandedPendingListOpensOneRecordAndWaitsForExplicitProcessing() {
        show {
            """{"generation":2,"selectedRecordId":"b","detail":{"id":"b","title":"采购计划"},
                "pendingQueue":{$queue,"currentId":"b"}}"""
        }
        ui.onNodeWithText("待处理录音 24 条").performClick()
        ui.onNodeWithText("待整理").assertIsDisplayed().performClick()
        assertCommands("open_pending" to "b")
        ui.onNodeWithText("整理纪要").performClick()
        assertCommands("open_pending" to "b", "summarize" to "b")
    }

    @Test fun resumeOpensProjectedRecordWithOneCommandWithoutLocalSeek() {
        show { """{"generation":2,"selectedRecordId":"c","detail":{"id":"c","title":"访谈回顾"}}""" }
        ui.onNodeWithText("继续回听 · 01:15 / 08:07").assertIsDisplayed().performClick()
        ui.onNodeWithTag("detail-rename").assertExists()
        ui.onNodeWithText("下一条").assertDoesNotExist()
        assertCommands("resume_listening" to "c")
    }

    @Test fun pendingReviewShowsComparisonWithoutStartingAnotherSummary() {
        val pending = """
            "totalCount":1,"items":[{"recordId":"a","title":"季度复盘","reason":"新稿待复核","action":"review"}]
        """
        show("""{"generation":1,"pendingQueue":{$pending}}""") {
            """{"generation":2,"selectedRecordId":"a","pendingQueue":{$pending,"currentId":"a"},
                "detail":{"id":"a","title":"季度复盘","writing":{"recordId":"a","inputVersion":8,"revision":1,"text":"旧版",
                  "review":{"draftId":7,"oldTitle":"旧标题","newTitle":"复盘要点","oldText":"旧版","newText":"新版内容"}}}}"""
        }
        ui.onNodeWithText("新稿待复核").performClick()
        ui.onNodeWithText("整理纪要").assertDoesNotExist()
        ui.onNodeWithText("查看新稿").assertIsDisplayed().performClick()
        ui.onNodeWithText("新版内容").assertIsDisplayed()
        ui.onNodeWithText("稍后再看").performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithText("复核新稿").assertDoesNotExist()
        assertCommands("open_pending" to "a")
    }

    @Test fun rejectedOrOutdatedRecordingCommandsDoNotPushDetail() {
        show { type ->
            when (type) {
                "resume_listening" -> """{"generation":0,"detail":{"id":"c","title":"过期记录"}}"""
                "open_pending" -> """{"generation":2,"detail":{"id":"a","title":"过期记录"},"error":"待处理录音已变化"}"""
                else -> error(type)
            }
        }
        ui.onNodeWithText("访谈回顾").performClick()
        assertEquals(1L, store.currentGeneration)
        ui.onNodeWithText("待转写").performClick()
        ui.onNodeWithTag("detail-rename").assertDoesNotExist()
        ui.onNodeWithText("待处理录音 24 条").assertDoesNotExist()
        ui.onNodeWithText("继续回听", substring = true).assertDoesNotExist()
        ui.onNodeWithTag("quick-note-input").assertIsDisplayed()
        assertCommands("resume_listening" to "c", "open_pending" to "a")
    }

    @Test fun searchShowsCategoryAndOpensMatchedSource() {
        val categories = mapOf("title" to "标题", "project" to "项目", "summary" to "纪要",
            "item" to "事项", "mode" to "模式", "transcript" to "原文")
        val hits = categories.keys.joinToString(",") { key ->
            val source = if (key == "transcript") ""","matchedSegmentId":"s","startMs":12000""" else ""
            """{"record":{"id":"$key","title":"研发周会 $key"},"snippet":"周五验收","category":"$key"$source}"""
        }
        show("""{"generation":1,"recordSearch":{"query":"周五","totalHits":6,"hits":[$hits]}}""") {
            """{"generation":2,"selectedRecordId":"transcript","focusSegmentId":"s",
                "detail":{"id":"transcript","title":"研发周会","segments":[{"id":"s","text":"周五验收原话"}]}}"""
        }
        ui.onNodeWithTag("tab-records").performClick()
        val list = ui.onNode(hasScrollToIndexAction())
        categories.forEach { (key, label) ->
            list.performScrollToNode(hasTestTag("records-search-hit-$key") and hasText(label))
        }
        ui.onNodeWithTag("records-search-hit-transcript").performClick()
        ui.onNodeWithText("周五验收原话").assertIsDisplayed()
        assertCommands("open_source" to "transcript")
        assertEquals("s", bridge.dispatchedCommands.single().getValue("segmentId").jsonPrimitive.content)
    }

    @Test fun automaticRetrievalDefaultsOnAndCanChangeWhileDisconnected() {
        show("""{"generation":1,"device":{"autoConnect":false}}""") {
            """{"generation":2,"device":{"autoConnect":false,"autoDownload":false}}"""
        }
        ui.onNodeWithTag("device-status-pill").performClick()
        ui.onNodeWithText("历史清单", substring = true).assertDoesNotExist()
        ui.onNodeWithText("启动时自动连接录音豆").assertIsOff()
        ui.onNodeWithText("自动取回录音").performScrollTo().assertIsOn().performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithText("自动取回录音").assertIsOff()
        ui.onNodeWithText("启动时自动连接录音豆").assertIsOff()
        ui.onNodeWithText("关闭后，正在取回的录音会完成，仍可手动取回。").assertExists()
        assertCommands("set_bean_auto_download" to null)
        assertEquals("false", bridge.dispatchedCommands.single().getValue("enabled").jsonPrimitive.content)
    }

    @Test fun manualSingleAndBatchRetrievalStayAvailableWithAutomaticRetrievalOff() {
        show("""{"generation":1,"device":{"connected":true,"state":"已连接","autoDownload":false,
            "files":[{"id":4000000000,"title":"培训录音","durationMs":6000}]}}""")
        ui.onNodeWithTag("device-status-pill").performClick()
        ui.onNodeWithText("自动取回录音").assertIsOff()
        for (label in listOf("取回", "全部取回")) {
            ui.onNodeWithText(label).performScrollTo().assertIsEnabled().performSemanticsAction(SemanticsActions.OnClick)
        }
        assertCommands("device_download" to null, "device_download_all" to null)
        assertEquals("4000000000", bridge.dispatchedCommands.first().getValue("fileId").jsonPrimitive.content)
    }

    @Test fun disconnectedCatalogKeepsLastCompleteCheckAndOnlyOpensALocalRecord() {
        show("""{"generation":1,"device":{"catalogHistory":{"current":false,"lastCheckedEpochSec":1800000000,
            "knownCount":3,"notListedCount":2,"neverSavedCount":1,
            "entries":[{"id":1799999900,"durationMs":90000,"lastSeenEpochSec":1799999999,"listed":false,
                        "saved":false,"recordId":null,"status":"本次未列出 · 未曾保存到本机"},
                       {"id":1799999800,"durationMs":18000,"lastSeenEpochSec":1799999988,"listed":false,
                        "saved":true,"recordId":"saved","status":"本次未列出 · 已取回"},
                       {"id":1799999700,"durationMs":1200,"lastSeenEpochSec":1799999999,"listed":true,
                        "saved":false,"recordId":null,"status":"尚未取回"}]}}}""") {
            """{"generation":2,"selectedRecordId":"saved","detail":{"id":"saved","title":"本机录音"}}"""
        }
        ui.onNodeWithTag("device-status-pill").performClick()
        ui.onNodeWithText("本次未列出 · 已取回").assertDoesNotExist()
        ui.onNodeWithText("历史清单 3 条").performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithText("上次核对 · " + TimeLabel.date(1800000000), substring = true).assertExists()
        ui.onNodeWithText("未列出不代表录音已删除", substring = true).assertExists()
        ui.onNodeWithText("本次未列出 · 未曾保存到本机").assertExists()
        ui.onNodeWithText("录音 1799999900").assertExists()
        ui.onNodeWithText("录音 1799999800").assertExists()
        ui.onNodeWithText("01:30 · 上次见到 " + TimeLabel.date(1799999999)).assertExists()
        ui.onNodeWithText("取回").assertDoesNotExist()
        ui.onNodeWithText("全部取回").assertDoesNotExist()
        assertCommands()
        ui.onNodeWithText("查看记录").performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithTag("device-sheet-close").assertDoesNotExist()
        ui.onNodeWithTag("detail-rename").assertIsDisplayed()
        assertCommands("select_record" to "saved")
    }

    @Test fun transferredLocalJobShowsNewEngineBeforeSubmitting() {
        val hint = "原来的本机引擎在此设备不可用。重试会上传原音到云端，可能计费。"
        show {
            """{"generation":2,"detail":{"id":"a","title":"季度复盘","status":"处理已中断","source":"录音豆","retryEngineHint":"$hint","canRetranscribe":true},
                "pendingQueue":{$queue,"currentId":"a"}}"""
        }
        ui.onNodeWithText("待转写").performClick()
        ui.onNodeWithText(hint).assertIsDisplayed()
        assertCommands("open_pending" to "a")
        ui.onNodeWithText("转写录音").performClick()
        assertCommands("open_pending" to "a", "transcribe" to "a")
    }

    @Test fun completedChunksExplainRetryWithoutStartingItAutomatically() {
        show {
            """{"generation":2,"detail":{"id":"a","title":"季度复盘","status":"转写失败","source":"录音豆","completedCloudChunks":4,"canRetranscribe":true},
                "pendingQueue":{$queue,"currentId":"a"}}"""
        }
        ui.onNodeWithText("待转写").performClick()
        ui.onNodeWithText("已保存 4 段转写。重试会复用原音和配置仍匹配的片段。其余片段会重新上传，可能再次计费。").assertIsDisplayed()
        assertCommands("open_pending" to "a")
        ui.onNodeWithText("转写录音").performClick()
        assertCommands("open_pending" to "a", "transcribe" to "a")
    }
}
