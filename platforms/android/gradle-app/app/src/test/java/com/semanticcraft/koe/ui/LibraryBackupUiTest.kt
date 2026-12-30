package com.semanticcraft.koe.ui

import android.content.Intent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.ui.screens.SettingsSheet
import com.semanticcraft.koe.ui.theme.KoeTheme
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w412dp-h915dp-mdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class LibraryBackupUiTest {
    @get:Rule val ui = createRobolectricComposeRule()
    private lateinit var bridge: KoeComposeUiTest.FakeUiBridgeClient
    private lateinit var store: HostSessionStore
    private val id = "koe-1800000000-a1b2c3.koebackup"
    private val path = "/fixture/library-backups/$id"

    @After fun closeStore() {
        if (::store.isInitialized) store.shutdown()
    }

    private fun snapshot(
        generation: Int = 1,
        busy: Boolean = false,
        interval: Int = 0,
        keep: Int = 3,
        audio: Boolean = true,
        token: String? = null,
    ): String {
        val preview = if (token == null) "null" else """
            {"token":"$token","createdEpochSec":1800000000,"recordCount":12,"audioCount":0,
             "includeAudio":false,"currentRecordCount":10}
        """
        return """{"generation":$generation,"libraryBackup":{"intervalDays":$interval,"keepCount":$keep,
            "includeAudio":$audio,"busy":$busy,"status":"${if (busy) "正在校验备份" else "备份完成"}",
            "lastSuccessEpochSec":1800000000,
            "entries":[{"id":"$id","path":"$path","createdEpochSec":1800000000,"byteCount":5200000000,
                        "recordCount":12,"audioCount":9,"includeAudio":true,"scheduled":false}],
            "preview":$preview}}"""
    }

    private fun show(initial: String = snapshot(), response: (Int) -> String = { initial }) {
        bridge = KoeComposeUiTest.FakeUiBridgeClient(snapshotJsonOverride = { initial })
        bridge.dispatchHandler = { _, _ -> response(bridge.dispatchedCommands.size) }
        store = HostSessionStore("koe-test-library", bridge = bridge)
        ui.setContent { KoeTheme { SettingsSheet(store, onDismiss = {}) } }
    }

    private fun openBackup() {
        ui.onNodeWithText("整库备份与恢复").performScrollTo().assertIsDisplayed().performSemanticsAction(SemanticsActions.OnClick)
    }

    private fun tap(label: String) = ui.onNodeWithText(label).performSemanticsAction(SemanticsActions.OnClick)
    private fun tapTag(tag: String) {
        ui.onNodeWithTag("backup-list").performScrollToNode(hasTestTag(tag))
        ui.onNodeWithTag(tag).assertIsDisplayed().performSemanticsAction(SemanticsActions.OnClick)
    }

    private fun assertCommands(vararg expected: String) {
        assertEquals(expected.map { HostJson.json.parseToJsonElement(it) }, bridge.dispatchedCommands)
    }

    @Test fun olderEngineHidesLibraryBackup() {
        show("""{"generation":1}""")
        ui.onNodeWithText("整库备份与恢复").assertDoesNotExist()
    }

    @Test fun controlsAlwaysSendAllThreeProjectedSettingsAndRespectLimits() {
        show(snapshot(keep = 1)) { n ->
            when (n) {
                1 -> snapshot(2, interval = 7, keep = 1)
                2 -> snapshot(3, interval = 7, keep = 2)
                3 -> snapshot(4, interval = 7, keep = 2, audio = false)
                else -> snapshot(5, interval = 7, keep = 30, audio = false)
            }
        }
        openBackup()
        ui.onNodeWithTag("backup-fewer").assertIsNotEnabled()
        ui.onNodeWithText("关闭").assertIsSelected()
        tap("每 7 天")
        ui.onNodeWithText("每 7 天").assertIsSelected()
        tapTag("backup-more")
        tap("包含本机音频")
        ui.onNodeWithText("包含本机音频").assertIsOff()
        tap("立即备份")
        ui.onNodeWithTag("backup-more").assertIsNotEnabled()
        assertCommands(
            """{"type":"configure_library_backup","intervalDays":7,"keepCount":1,"includeAudio":true}""",
            """{"type":"configure_library_backup","intervalDays":7,"keepCount":2,"includeAudio":true}""",
            """{"type":"configure_library_backup","intervalDays":7,"keepCount":2,"includeAudio":false}""",
            """{"type":"create_library_backup"}""",
        )
    }

    @Test fun busyShowsEngineStatusAndStopsConflictingActions() {
        show(snapshot(busy = true))
        openBackup()
        ui.onNodeWithText("正在校验备份").assertIsDisplayed()
        for (text in listOf("立即备份", "选择备份文件", "包含本机音频", "每天")) {
            ui.onNodeWithText(text).assertIsNotEnabled()
        }
        for (tag in listOf("backup-preview-$id", "backup-export-$id", "backup-delete-$id")) {
            ui.onNodeWithTag("backup-list").performScrollToNode(hasTestTag(tag))
            ui.onNodeWithTag(tag).assertIsNotEnabled()
        }
        assertCommands()
    }

    @Test fun localPreviewNeverCommitsAndRestoreNeedsASecondConfirmation() {
        show { n -> if (n == 1) snapshot(2, token = "first") else snapshot(3) }
        openBackup()
        ui.onNodeWithText("恢复并替换").assertDoesNotExist()
        ui.onNodeWithTag("backup-list").performScrollToNode(hasTestTag("backup-preview-$id"))
        ui.onNodeWithText("12 条记录 · 9 个音频文件", substring = true).assertIsDisplayed()
        tapTag("backup-preview-$id")
        ui.onNodeWithText("将替换当前 10 条记录和本机音频", substring = true).assertIsDisplayed()
        ui.onNodeWithText("12 条记录 · 0 个音频文件", substring = true).assertIsDisplayed()
        ui.onNodeWithText("备份不含音频", substring = true).assertExists()
        tap("恢复备份")
        assertCommands("""{"type":"preview_library_restore","path":"$path"}""")
        tap("恢复并替换")
        assertCommands("""{"type":"preview_library_restore","path":"$path"}""",
            """{"type":"confirm_library_restore","token":"first"}""")
    }

    @Test fun changedPreviewInvalidatesOpenConfirmationAndCancelSendsOnlyCancel() {
        show(snapshot(token = "old"))
        openBackup()
        tap("恢复备份")
        ui.onNodeWithText("恢复并替换").assertIsDisplayed()
        ui.runOnIdle { assertTrue(store.applySnapshotJson(snapshot(2, token = "new"))) }
        ui.onNodeWithText("恢复并替换").assertDoesNotExist()
        tap("取消恢复")
        assertCommands("""{"type":"cancel_library_restore"}""")
    }

    @Test fun removingAnEntryRequiresExplicitConfirmationForItsId() {
        show()
        openBackup()
        tapTag("backup-delete-$id")
        ui.onNodeWithText("只删除这份备份", substring = true).assertIsDisplayed()
            .assertTextContains("2027年", substring = true)
        tap("取消")
        assertCommands()
        tapTag("backup-delete-$id")
        tap("确认删除")
        assertCommands("""{"type":"delete_library_backup","id":"$id"}""")
    }

    @Test fun saveAsUsesSystemFilePickerWithAnUnchangedBackupExtension() {
        show()
        openBackup()
        tapTag("backup-export-$id")
        val intent = shadowOf(ui.activity).nextStartedActivityForResult.intent
        assertEquals(Intent.ACTION_CREATE_DOCUMENT, intent.action)
        assertEquals(id, intent.getStringExtra(Intent.EXTRA_TITLE))
        assertEquals("application/octet-stream", intent.type)
        assertCommands()
    }

    @Test fun selectingAnExternalBackupDoesNotStartRestore() {
        show()
        openBackup()
        tap("选择备份文件")
        val intent = shadowOf(ui.activity).nextStartedActivityForResult.intent
        assertEquals(Intent.ACTION_OPEN_DOCUMENT, intent.action)
        assertCommands()
    }
}
