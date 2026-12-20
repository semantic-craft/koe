package com.semanticcraft.koe.ui

import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import com.semanticcraft.koe.core.AllDayWorkspaceSnapshot
import com.semanticcraft.koe.core.HostBridgeActions
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.ModeWorkspacesSnapshot
import com.semanticcraft.koe.core.RecordDetailSnapshot
import com.semanticcraft.koe.core.RecordSnapshot
import com.semanticcraft.koe.ui.screens.AndroidModeWorkspaceRoute
import com.semanticcraft.koe.ui.screens.ModeWorkspacesScreen
import com.semanticcraft.koe.ui.screens.RecordDetailScreen
import com.semanticcraft.koe.ui.screens.RecordsScreen
import com.semanticcraft.koe.ui.theme.KoeTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w412dp-h915dp-xhdpi")
class FileActionsUiTest {
    @get:Rule
    val composeRule = createRobolectricComposeRule()

    private fun store(snapshot: HostSnapshot) = HostSessionStore(
        workspacePath = "/tmp/koe-ui-file-actions",
        bridge = KoeComposeUiTest.FakeUiBridgeClient(snapshot),
    )

    private fun HostSessionStore.push(snapshot: HostSnapshot) =
        applySnapshotJson(HostJson.json.encodeToString(HostSnapshot.serializer(), snapshot))

    @Test
    fun recordsScreenImportAndBatchExportButtonsInvokeBridgeActions() {
        val records = listOf(
            RecordSnapshot(
                id = "rec-1",
                title = "周会纪要",
                createdAtEpochSec = 1763596800L,
                status = "已完成",
                mode = "meeting",
            ),
            RecordSnapshot(
                id = "rec-2",
                title = "灵感闪记",
                createdAtEpochSec = 1763597800L,
                status = "已保存",
                mode = "quick_note",
            ),
        )
        val store = store(HostSnapshot.empty.copy(generation = 1L, records = emptyList()))
        var importCalls = 0
        val exportedBatches = mutableListOf<List<String>>()
        store.bridgeActions = HostBridgeActions(
            requestImportFile = { importCalls += 1 },
            requestExportRecords = { ids -> exportedBatches.add(ids) },
        )

        composeRule.setContent {
            KoeTheme {
                RecordsScreen(store = store, onSelectRecord = {})
            }
        }

        composeRule.onNodeWithTag("records-import-button").assertIsDisplayed()
        composeRule.onNodeWithTag("records-export-batch-button").assertDoesNotExist()

        composeRule.runOnIdle { store.push(HostSnapshot.empty.copy(generation = 2L, records = records)) }
        composeRule.onNodeWithTag("records-import-button")
            .assertIsDisplayed()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.onNodeWithTag("records-export-batch-button")
            .assertIsDisplayed()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        assertEquals(1, importCalls)
        assertEquals(listOf(listOf("rec-1", "rec-2")), exportedBatches)
    }

    @Test
    fun recordDetailScreenExportButtonInvokesWorkspaceExport() {
        val detail = RecordDetailSnapshot(
            id = "rec-42",
            title = "季度复盘",
            createdAtEpochSec = 1763596800L,
            durationMs = 120_000L,
            source = "本机麦克风",
            status = "已完成",
            mode = "meeting",
        )
        val store = store(HostSnapshot.empty.copy(generation = 1L, detail = detail))
        val calls = mutableListOf<Triple<String?, String?, String>>()
        store.bridgeActions = HostBridgeActions(
            requestExportWorkspace = { recordId, date, filename, _ ->
                calls.add(Triple(recordId, date, filename))
            },
        )

        composeRule.setContent {
            KoeTheme {
                RecordDetailScreen(store = store, recordId = "rec-42")
            }
        }

        composeRule.onNodeWithTag("detail-export-button")
            .performScrollTo()
            .assertIsDisplayed()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        assertEquals(listOf(Triple("rec-42", null, "季度复盘.md")), calls)
    }

    @Test
    fun allDayWorkspaceExportButtonInvokesDateExportAndHidesWhenDateBlank() {
        val blank = HostSnapshot.empty.copy(
            generation = 1L,
            workspaces = ModeWorkspacesSnapshot.empty.copy(
                allDay = AllDayWorkspaceSnapshot(selectedDate = "   "),
            ),
        )
        val dated = blank.copy(
            generation = 2L,
            workspaces = ModeWorkspacesSnapshot.empty.copy(
                allDay = AllDayWorkspaceSnapshot(selectedDate = "2026-11-20", eventCount = 2),
            ),
        )
        val store = store(blank)
        val calls = mutableListOf<Triple<String?, String?, String>>()
        store.bridgeActions = HostBridgeActions(
            requestExportWorkspace = { recordId, date, filename, _ ->
                calls.add(Triple(recordId, date, filename))
            },
        )

        composeRule.setContent {
            KoeTheme {
                ModeWorkspacesScreen(
                    store = store,
                    route = AndroidModeWorkspaceRoute.ALL_DAY,
                    onSelectRecord = {},
                )
            }
        }

        composeRule.onNodeWithTag("all-day-export-button").assertDoesNotExist()
        composeRule.runOnIdle { store.push(dated) }
        composeRule.onNodeWithTag("all-day-export-button")
            .assertIsDisplayed()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        assertEquals(listOf(Triple(null, "2026-11-20", "Koe-2026-11-20.md")), calls)
    }
}
