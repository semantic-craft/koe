package com.semanticcraft.koe.ui

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextReplacement
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.ui.screens.RecordDetailScreen
import com.semanticcraft.koe.ui.theme.KoeTheme
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w412dp-h915dp-mdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class OrganizedWritingUiTest {
    @get:Rule val ui = createRobolectricComposeRule()
    private lateinit var bridge: KoeComposeUiTest.FakeUiBridgeClient
    private lateinit var store: HostSessionStore

    @After fun closeStore() {
        if (::store.isInitialized) store.shutdown()
    }

    private val changes = """
        {"id":"a","kind":"added","before":null,"after":"待办 · 发邮件","citations":["S1"]},
        {"id":"b","kind":"removed","before":"待办 · 旧计划","after":null,"citations":[]},
        {"id":"c","kind":"reclassified","before":"待办 · 地址","after":"记忆 · 地址","citations":["S3"]},
        {"id":"d","kind":"updated","before":"待办 · 周二","after":"待办 · 周三","citations":[]}
    """

    private fun snapshot(
        generation: Int = 1,
        revision: Int = 8,
        edited: Boolean = false,
        stale: Boolean = false,
        draft: Long? = null,
        items: String = changes,
        error: String? = null,
        detailId: String = "head",
    ): String {
        val review = if (draft == null) "null" else """
            {"draftId":$draft,"oldTitle":"旧标题","newTitle":"新标题","oldText":"旧稿内容","newText":"新稿段落",
             "paragraphs":[{"text":"新稿段落","citations":["S2"]}],"changes":[$items]}
        """
        val paragraphs = if (edited) "[]" else """[{"text":"整理的一段","citations":["S2"]}]"""
        return """{"generation":$generation,"selectedRecordId":"$detailId","error":${error?.let { "\"$it\"" }},
            "detail":{"id":"$detailId","title":"复盘会","mode":"meeting","status":"已整理","source":"本机导入","inputVersion":5,"minutesStale":$stale,
                "segments":[{"id":"S1","recordId":"head","segmentId":"l1","text":"原话甲"},
                            {"id":"S2","recordId":"tail","segmentId":"l1","text":"原话乙","startMs":30000},
                            {"id":"S3","recordId":"tail","segmentId":"l2","text":"原话丙","startMs":75000}],
                "structuredMinutes":{"title":"复盘会","overview":"仍可阅读的纪要","topics":[],"decisions":[],"actions":[],"questions":[],
                    "chapters":[{"title":"预算","startMs":0,"segmentId":"S1"},
                                {"title":"采购","startMs":30000,"segmentId":"S2"},
                                {"title":"预算","startMs":75000,"segmentId":"S3"}]},
                "writing":{"recordId":"head","inputVersion":5,"revision":$revision,"text":"整理的一段\n\n第 $revision 版",
                    "edited":$edited,"stale":$stale,"paragraphs":$paragraphs,"review":$review}
            }}"""
    }

    private fun show(initial: String, response: String = initial, detailId: String = "head") {
        bridge = KoeComposeUiTest.FakeUiBridgeClient(snapshotJsonOverride = { initial })
        bridge.dispatchHandler = { _, _ -> response }
        store = HostSessionStore("koe-test-writing", bridge = bridge)
        ui.setContent { KoeTheme { RecordDetailScreen(store, detailId) } }
    }

    private fun assertCommand(expected: String) {
        assertEquals(HostJson.json.parseToJsonElement(expected), bridge.dispatchedCommands.single())
    }

    @Test fun editingKeepsOriginalRevisionAndUntrimmedTextOnConflict() {
        show(snapshot(), snapshot(generation = 3, revision = 10, error = "整理稿已更新"))
        ui.onNodeWithText("编辑整理稿").performSemanticsAction(SemanticsActions.OnClick)
        val input = ui.onNodeWithTag("editor-value")
        input.assertTextContains("整理的一段\n\n第 8 版")
        ui.onNodeWithTag("editor-save").assertIsNotEnabled()
        input.performTextReplacement(" \n ")
        ui.onNodeWithTag("editor-save").assertIsNotEnabled()
        val value = "  调整第一段\n\n  第二段\n"
        input.performTextReplacement(value)
        ui.runOnIdle { store.applySnapshotJson(snapshot(generation = 2, revision = 9)) }
        input.assertTextContains(value)
        ui.onNodeWithTag("editor-save").performSemanticsAction(SemanticsActions.OnClick)
        input.assertTextContains(value)
        ui.onNodeWithText("整理稿已更新").assertIsDisplayed()
        assertCommand("""{"type":"edit_organized_text","recordId":"head","inputVersion":5,"revision":8,
            "text":"  调整第一段\n\n  第二段\n"}""")
    }

    @Test fun successfulEditClosesAndShowsHandwrittenTextWithoutModelCitations() {
        show(snapshot(), snapshot(generation = 2, revision = 9, edited = true))
        ui.onNodeWithText("编辑整理稿").performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithTag("editor-value").performTextReplacement("整理的一段\n\n第 9 版")
        ui.onNodeWithTag("editor-save").performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithTag("editor-value").assertDoesNotExist()
        ui.onNodeWithText("已编辑").assertIsDisplayed()
        ui.onNodeWithText("整理的一段\n\n第 9 版").assertIsDisplayed()
        ui.onNodeWithText("[S2]").assertDoesNotExist()
        ui.onNodeWithText("仍可阅读的纪要").assertIsDisplayed()
    }

    @Test fun reviewStartsUnselectedAndAppliesOnlyChosenChangesFromOriginalPreview() {
        show(snapshot(draft = 4_000_000_000, edited = true), snapshot(generation = 3))
        ui.onNodeWithText("整理纪要").assertDoesNotExist()
        ui.onNodeWithText("查看新稿").performClick()
        for (label in listOf("旧标题", "新标题", "旧稿内容", "新稿段落", "新增", "移除", "分类变化", "更新")) {
            ui.onNodeWithTag("review-list").performScrollToNode(hasText(label))
        }
        for (id in listOf("a", "b", "c", "d")) {
            val change = ui.onNodeWithTag("review-change-$id").performScrollTo().assertIsOff()
            if (id == "b" || id == "d") change.performSemanticsAction(SemanticsActions.OnClick).assertIsOn()
        }
        ui.runOnIdle { store.applySnapshotJson(snapshot(generation = 2, draft = 123)) }
        ui.onNodeWithText("采用新稿").performSemanticsAction(SemanticsActions.OnClick)
        assertCommand("""{"type":"review_summary","recordId":"head","inputVersion":5,
            "draftId":4000000000,"accept":true,"acceptedChangeIds":["b","d"]}""")
    }

    @Test fun leavingReviewSendsNothingAndRejectionDropsEverySelection() {
        show(snapshot(draft = 21, stale = true), snapshot(generation = 2))
        ui.onNodeWithText("原文已更新").assertIsDisplayed()
        ui.onNodeWithText("重新整理").assertDoesNotExist()
        ui.onNodeWithText("查看新稿").performClick()
        ui.onNodeWithText("稍后再看").performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithText("复核新稿").assertDoesNotExist()
        assertTrue(bridge.dispatchedCommands.isEmpty())
        ui.onNodeWithText("查看新稿").performClick()
        ui.onNodeWithTag("review-change-a").performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithText("放弃新稿").performSemanticsAction(SemanticsActions.OnClick)
        assertCommand("""{"type":"review_summary","recordId":"head","inputVersion":5,
            "draftId":21,"accept":false,"acceptedChangeIds":[]}""")
    }

    @Test fun tailKeepsWholeNoteWritingAndReviewsTheOwningEntry() {
        show(
            snapshot(detailId = "tail", draft = 11, items = "", edited = true),
            snapshot(detailId = "tail", generation = 2, edited = true),
            detailId = "tail",
        )
        ui.onNodeWithText("已编辑").assertIsDisplayed()
        ui.onNodeWithText("整理纪要").assertDoesNotExist()
        ui.onNodeWithText("查看新稿").performClick()
        ui.onNodeWithText("采用新稿").performSemanticsAction(SemanticsActions.OnClick)
        assertCommand("""{"type":"review_summary","recordId":"head","inputVersion":5,
            "draftId":11,"accept":true,"acceptedChangeIds":[]}""")
    }

    @Test fun reviewWithNoItemChangesCanApplyBodyOnly() {
        show(snapshot(draft = 11, items = ""), snapshot(generation = 2))
        ui.onNodeWithText("查看新稿").performClick()
        ui.onNodeWithText("采用新稿").performSemanticsAction(SemanticsActions.OnClick)
        assertCommand("""{"type":"review_summary","recordId":"head","inputVersion":5,
            "draftId":11,"accept":true,"acceptedChangeIds":[]}""")
    }

    @Test fun writingCitationMapsJoinedTranscriptToItsPhysicalSource() {
        show(snapshot())
        ui.onNodeWithText("[S2]").performClick()
        ui.onNodeWithText("原话乙").assertIsDisplayed()
        assertCommand("""{"type":"open_voice_source","recordId":"tail","segmentId":"l1","inputVersion":5,"detailId":"head"}""")
    }

    @Test fun reviewCitationOpensPhysicalSegmentWithoutApplyingTheDraft() {
        show(snapshot(draft = 10))
        ui.onNodeWithText("查看新稿").performClick()
        ui.onNode(hasText("[S2]") and hasAnyAncestor(hasTestTag("review-list"))).performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithText("复核新稿").assertDoesNotExist()
        ui.onNodeWithText("原话乙").assertIsDisplayed()
        assertCommand("""{"type":"open_voice_source","recordId":"tail","segmentId":"l1","inputVersion":5,"detailId":"head"}""")
    }

    @Test fun reviewErrorRetainsSelectionAndThePreview() {
        show(snapshot(draft = 10), snapshot(generation = 2, draft = 13, error = "新稿已过期"))
        ui.onNodeWithText("查看新稿").performClick()
        ui.onNodeWithTag("review-change-a").performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithText("采用新稿").performSemanticsAction(SemanticsActions.OnClick)
        ui.onNodeWithText("新稿已过期").assertIsDisplayed()
        ui.onNodeWithTag("review-change-a").assertIsOn()
        assertCommand("""{"type":"review_summary","recordId":"head","inputVersion":5,
            "draftId":10,"accept":true,"acceptedChangeIds":["a"]}""")
    }

    @Test fun chapterTimelineKeepsRecurringTopicInSpeechOrderAndOpensLastPart() {
        show(snapshot())
        ui.onNodeWithText("原文").performClick()
        val chapterTops = listOf("00:00   预算", "00:30   采购", "01:15   预算").map {
            ui.onNodeWithText(it).assertIsDisplayed().fetchSemanticsNode().boundsInRoot.top
        }
        assertTrue(chapterTops.zipWithNext().all { (a, b) -> a < b })
        ui.onNodeWithText("01:15   预算").performClick()
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("原话丙"))
        assertCommand("""{"type":"open_voice_source","recordId":"tail","segmentId":"l2","inputVersion":5,"detailId":"head"}""")
    }
}
