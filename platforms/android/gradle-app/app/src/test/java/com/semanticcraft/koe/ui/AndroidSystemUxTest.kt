package com.semanticcraft.koe.ui

import androidx.compose.runtime.Recomposer
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.StateRestorationTester
import com.semanticcraft.koe.core.*
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.leaves.WaveformSeek
import com.semanticcraft.koe.ui.leaves.AndroidPlayerBar
import com.semanticcraft.koe.ui.leaves.WorkspaceCaptureActions
import com.semanticcraft.koe.ui.screens.*
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w412dp-h915dp-xhdpi")
class AndroidSystemUxTest {
    @get:Rule val ui = createRobolectricComposeRule()
    private val fixture: HostSnapshot get() {
        val json = checkNotNull(javaClass.getResource("/android-rich-snapshot.json")).readText()
        return HostJson.json.decodeFromString(HostSnapshot.serializer(), json)
    }

    private lateinit var bridge: KoeComposeUiTest.FakeUiBridgeClient
    private fun store(snapshot: HostSnapshot = fixture): HostSessionStore {
        bridge = KoeComposeUiTest.FakeUiBridgeClient(snapshot)
        return HostSessionStore("/tmp/koe-system-ux", bridge = bridge)
    }
    private fun commands(type: String) = bridge.dispatchedCommands.filter { it["type"]?.jsonPrimitive?.content == type }

    @Test fun systemBackPopsRestoredDetailStack() {
        val store = store()
        val state = StateRestorationTester(ui)
        state.setContent { KoeTheme { KoeRootScreen(store) } }
        ui.onNodeWithText("记录").performClick()
        ui.onNode(hasText("Android 架构同步会") and hasClickAction() and hasAnyAncestor(hasScrollAction()))
            .performClick()
        ui.onNodeWithContentDescription("返回").assertExists()
        state.emulateSavedInstanceStateRestore()
        ui.onNodeWithContentDescription("返回").assertExists()
        ui.runOnIdle { ui.activity.onBackPressedDispatcher.onBackPressed() }
        ui.onNodeWithTag("records-search-input").assertIsDisplayed()
        assertFalse(ui.activity.isFinishing)
    }

    @Test fun noticeCanCloseAndMiniPlayerOpensItsRecord() {
        val store = store(fixture.copy(notice = "保存成功"))
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        ui.onNodeWithText("保存成功").assertIsDisplayed()
        ui.onNodeWithContentDescription("关闭提示").performClick()
        ui.onNodeWithText("保存成功").assertDoesNotExist()
        ui.onNodeWithContentDescription("开始播放").performClick()
        assertEquals(1, commands("playback").size)
        ui.onNodeWithTag("mini-player-bar").performClick()
        ui.onNodeWithTag("android-player-bar").assertIsDisplayed()
        ui.onNodeWithTag("mini-player-bar").assertDoesNotExist()
    }

    @Test fun confirmationCancelsOrPurgesOnlyAfterConfirming() {
        val store = store(fixture.copy(trashRecords = listOf(TrashRecordSnapshot("old", "旧录音"))))
        ui.setContent { KoeTheme { RecordsScreen(store, {}) } }
        ui.onNodeWithTag("records-trash-button").performClick()
        for ((action, command) in listOf("彻底删除" to "purge_record", "清空" to "empty_trash")) {
            ui.onNodeWithText(action).performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
            assertTrue(commands(command).isEmpty())
            ui.onNodeWithText("取消").performSemanticsAction(SemanticsActions.OnClick)
            ui.onNodeWithText("旧录音").assertExists()
            ui.onNodeWithText(action).performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
            ui.onNodeWithText("确认删除").performSemanticsAction(SemanticsActions.OnClick)
            assertEquals(1, commands(command).size)
        }
    }

    @Test fun protectedRowsCannotSwipeToTrash() {
        val records = listOf(RecordSnapshot("archive", "归档条目", archived = true),
            RecordSnapshot("saving", "保存条目"), RecordSnapshot("busy", "整理条目", status = "整理中", canTrash = false))
        val snapshot = fixture.copy(records = records, microphone = MicrophoneSnapshot("saving", "session", "microphone", "input", phase = "saving"))
        val store = store(snapshot)
        ui.setContent { KoeTheme { RecordsScreen(store, {}) } }
        for (record in records) {
            ui.onNodeWithText(record.title).performTouchInput { swipeLeft() }
            ui.waitForIdle()
            assertTrue(commands("trash_record").isEmpty())
            ui.onNodeWithText(record.title).assertIsDisplayed()
        }
    }

    @Test fun speedCyclesAndSkipButtonsSeekFromPlaybackPosition() {
        bridge = KoeComposeUiTest.FakeUiBridgeClient(fixture) { current, cmd ->
            if (cmd["type"]?.jsonPrimitive?.content == "set_playback_rate") {
                val rate = cmd["rate"]?.jsonPrimitive?.content?.toFloatOrNull() ?: 1f
                current.copy(generation = current.generation + 1L, playback = current.playback.copy(rate = rate))
            } else {
                current
            }
        }
        val store = HostSessionStore("/tmp/koe-system-ux", bridge = bridge)
        ui.setContent { KoeTheme { AndroidPlayerBar(store) } }
        val speed = ui.onNodeWithTag("player-speed-button")
        for (label in listOf("1x", "1.25x", "1.5x", "2x")) {
            speed.assertIsDisplayed().assertTextEquals(label).performClick()
        }
        speed.assertTextEquals("1x")
        assertEquals(listOf("1.25", "1.5", "2.0", "1.0"), commands("set_playback_rate").map { it["rate"]!!.jsonPrimitive.content })
        ui.onNodeWithTag("player-skip-backward").assertIsDisplayed().performClick()
        ui.onNodeWithTag("player-skip-forward").assertIsDisplayed().performClick()
        assertEquals(listOf("0", "27000"), commands("seek").map { it["positionMs"]!!.jsonPrimitive.content })
    }

    @Test fun waveformTapsAndDragsSeekAcrossTheFullWidth() {
        val base = fixture
        val peaks = List(80) { (it * 23) % 97 }
        val playback = base.playback.copy(asset = base.playback.asset!!.copy(waveformPeaks = peaks))
        val store = store(base.copy(playback = playback))
        ui.setContent { KoeTheme { AndroidPlayerBar(store) } }
        val waveform = ui.onNodeWithTag("player-seek").assertIsDisplayed()
        waveform.performTouchInput { click(Offset(width * 0.25f, centerY)) }
        assertEquals("10500", commands("seek").single()["positionMs"]!!.jsonPrimitive.content)
        waveform.performTouchInput {
            down(center)
            moveTo(Offset(width * 0.75f, centerY))
        }
        ui.onNodeWithTag("player-position-label").assertTextEquals("00:31 / 00:42")
        assertEquals(1, commands("seek").size)
        waveform.performTouchInput { up() }
        assertEquals(listOf("10500", "31500"), commands("seek").map { it["positionMs"]!!.jsonPrimitive.content })
        waveform.performSemanticsAction(SemanticsActions.SetProgress) { it(19_000f) }
        assertEquals("19000", commands("seek").last()["positionMs"]!!.jsonPrimitive.content)
    }

    @Test fun waveformKeepsPreviewAndUsesLatestFinishCallbackAcrossPlaybackTicks() {
        var position by mutableStateOf(0L)
        var preview: Long? = null
        val seeks = mutableListOf<Pair<Long, Long?>>()
        val peaks = StableList(listOf(10, 50, 70))
        ui.setContent {
            val tick = position
            KoeTheme {
                WaveformSeek(
                    peaks = peaks, position = tick, duration = 42_000L,
                    onPreview = { preview = it },
                    onFinish = { seeks.add(tick to preview) },
                    modifier = Modifier.fillMaxWidth().testTag("wave"),
                )
            }
        }
        val wave = ui.onNodeWithTag("wave")
        wave.performTouchInput {
            down(center)
            moveTo(Offset(width * 0.75f, centerY))
        }
        repeat(4) {
            ui.mainClock.advanceTimeBy(250)
            ui.runOnIdle { position += 250L }
            ui.runOnIdle {
                assertEquals(31_500L, preview)
                assertTrue(seeks.isEmpty())
            }
        }
        wave.performTouchInput { up() }
        ui.runOnIdle {
            assertEquals(listOf(1000L to 31_500L), seeks)
            assertNull(preview)
        }
    }

    @Test fun waveformDragSurvivesQuarterSecondTicksAndSeeksOnceOnRelease() {
        val base = fixture
        val playback = base.playback.copy(isPlaying = true,
            asset = base.playback.asset!!.copy(waveformPeaks = List(80) { it + 1 }))
        val store = store(base.copy(playback = playback))
        ui.setContent { KoeTheme { AndroidPlayerBar(store) } }
        val wave = ui.onNodeWithTag("player-seek")
        wave.performTouchInput {
            down(center)
            moveTo(Offset(width * 0.75f, centerY))
        }
        for (tick in 1..4) {
            ui.mainClock.advanceTimeBy(250)
            ui.runOnIdle { store.slices.updatePlayback(playback.copy(positionMs = playback.positionMs + tick * 250L)) }
            ui.onNodeWithTag("player-position-label").assertTextEquals("00:31 / 00:42")
            assertTrue(commands("seek").isEmpty())
        }
        wave.performTouchInput { up() }
        assertEquals(listOf("31500"), commands("seek").map { it["positionMs"]!!.jsonPrimitive.content })
    }

    @Test fun switchingRecordWithIdenticalWaveformCancelsPendingSeek() {
        val base = fixture
        val playback = base.playback.copy(asset = base.playback.asset!!.copy(waveformPeaks = listOf(1, 2, 3)))
        val store = store(base.copy(playback = playback))
        ui.setContent { KoeTheme { AndroidPlayerBar(store) } }
        val wave = ui.onNodeWithTag("player-seek")
        wave.performTouchInput { down(center) }
        ui.onNodeWithTag("player-position-label").assertTextEquals("00:21 / 00:42")
        ui.runOnIdle {
            store.slices.reconcile(base.copy(detail = base.detail!!.copy(id = "next"),
                playback = playback.copy(recordId = "next", positionMs = 0)), null)
        }
        ui.onNodeWithTag("player-position-label").assertTextEquals("00:00 / 00:42")
        wave.performTouchInput { up() }
        assertTrue(commands("seek").isEmpty())
    }

    @Test fun workspaceActionsIgnoreLevelAndDurationButRespondToPause() {
        val capture = ActiveCaptureSnapshot(CaptureMode.MEETING, "recording", "mic", actions = listOf(CaptureAction.PAUSE))
        val store = store(fixture.copy(activeCapture = capture))
        ui.setContent { KoeTheme { WorkspaceCaptureActions(store, CaptureMode.MEETING) } }
        ui.onNodeWithTag("workspace-capture-pause").assertExists()
        val recomposer = ui.runOnIdle { Recomposer.runningRecomposers.value.single() }
        val before = recomposer.changeCount
        for (tick in 1..5) {
            ui.runOnIdle { store.slices.updateMicrophoneProgress(capture.copy(durationMs = tick * 350L, level = tick * 0.1), null) }
            ui.waitForIdle()
        }
        assertEquals(before, recomposer.changeCount)
        ui.runOnIdle {
            store.slices.updateMicrophoneProgress(capture.copy(phase = "paused", actions = listOf(CaptureAction.RESUME)), null)
        }
        ui.onNodeWithTag("workspace-capture-resume").assertExists()
        assertTrue(recomposer.changeCount > before)
    }

    @Test fun loadedDetailDoesNotLookUpFallbackWhenOtherRecordsChange() {
        val base = fixture
        val store = store(base)
        val id = requireNotNull(base.detail).id
        ui.setContent { KoeTheme { RecordDetailScreen(store, id) } }
        var reads = 0
        val records = object : AbstractList<RecordSnapshot>() {
            override val size = 1
            override fun get(index: Int): RecordSnapshot {
                reads++
                return RecordSnapshot("other", "后台记录")
            }
        }
        ui.runOnIdle {
            store.slices.reconcile(base.copy(records = records), null)
            reads = 0
        }
        ui.waitForIdle()
        assertEquals(0, reads)
    }

    @Test fun draggingPreviewsBeforeDispatchingOneSeekOnRelease() {
        val store = store()
        ui.setContent { KoeTheme { AndroidPlayerBar(store) } }
        val slider = ui.onNodeWithContentDescription("播放进度")
        slider.performTouchInput {
            down(Offset(width * 0.25f, centerY))
            for (i in 1..20) moveTo(Offset(width * (0.25f + i * 0.025f), centerY))
        }
        assertTrue(commands("seek").isEmpty())
        slider.performTouchInput { up() }
        assertEquals(1, commands("seek").size)
        val position = commands("seek").single()["positionMs"]!!.jsonPrimitive.content.toLong()
        assertTrue(position in 29000..35000)
    }

    @Test fun rotationRetainsSettingsDraftAndDiscardsTypedKey() {
        val store = store()
        val state = StateRestorationTester(ui)
        state.setContent { KoeTheme { SettingsSheet(store, {}) } }
        ui.onNodeWithTag("settings-qwen-workspace-input").performScrollTo().performTextInput("qa-space")
        ui.onNodeWithTag("settings-deepseek-key-input").performScrollTo().performTextInput("test-key")
        state.emulateSavedInstanceStateRestore()
        ui.onNodeWithTag("settings-save-button").performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
        val saved = commands("configure_provider").single()
        assertTrue(saved["qwenWorkspaceId"]!!.jsonPrimitive.content.contains("qa-space"))
        assertFalse(saved.containsKey("deepseekApiKey"))
    }

    @Test fun oldNativeErrorDoesNotKeepSubmittedQuestion() {
        val store = store()
        // A platform adapter can republish an unrelated error while the ask result is delivered.
        store.onSnapshotChanged = { store.reportNativeError("蓝牙连接中断") }
        ui.setContent { KoeTheme { AskScreen(store, {}) } }
        ui.onNodeWithTag("ask-question-input").performTextInput("现在的问题")
        ui.onNodeWithTag("ask-question-submit").performClick()
        assertEquals(1, commands("ask").size)
        ui.onNodeWithTag("ask-question-input").assert(
            SemanticsMatcher.expectValue(androidx.compose.ui.semantics.SemanticsProperties.EditableText,
                androidx.compose.ui.text.AnnotatedString("")),
        )
    }

    @Test fun sourceChipOpensAndScrollsToDistantTranscriptSegment() {
        val base = fixture
        val segments = (1..40).map { SegmentSnapshot("earlier-$it", "先前段落 $it") } + base.detail!!.segments
        val store = store(base.copy(detail = base.detail.copy(segments = segments), focusSegmentId = "seg-1"))
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        ui.onNodeWithText("问 AI").performClick()
        ui.onNodeWithTag("ask-source-chip-1").performClick()
        assertEquals("seg-1", commands("open_source").single()["segmentId"]?.jsonPrimitive?.content)
        ui.onNodeWithText("定位段落").assertIsDisplayed()
        ui.onNodeWithText(segments[40].text).assertIsDisplayed()
    }

    @Config(qualifiers = "w900dp-h412dp-land-mdpi")
    @Test fun wideViewportUsesLeadingNavigationRailAndKeepsCaptureBarUncramped() {
        val store = store()
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        val todayTab = ui.onNodeWithTag("tab-today").fetchSemanticsNode().boundsInRoot
        val recordsTab = ui.onNodeWithTag("tab-records").fetchSemanticsNode().boundsInRoot
        val captureBar = ui.onNodeWithTag("active-capture-bar").fetchSemanticsNode().boundsInRoot
        assertTrue("NavigationRail tabs should stack vertically: $todayTab vs $recordsTab", recordsTab.top >= todayTab.bottom - 1f)
        assertTrue("NavigationRail should sit left of docked capture bar: $todayTab vs $captureBar", todayTab.right <= captureBar.left + 1f)
    }

    @Test fun deviceSheetTelemetryRowTwoTilesShareEqualHeight() {
        val store = store()
        ui.setContent { KoeTheme { DeviceSheet(store, onDismiss = {}) } }
        val firmware = ui.onNodeWithText("固件版本").fetchSemanticsNode().boundsInRoot
        val storage = ui.onNodeWithText("设备存储").fetchSemanticsNode().boundsInRoot
        assertEquals(firmware.top, storage.top, 2f)
        val firmwareTile = ui.onNodeWithText("v1.4.2").fetchSemanticsNode().layoutInfo.parentInfo?.parentInfo
        val storageTile = ui.onNodeWithTag("storage-progress").fetchSemanticsNode().layoutInfo.parentInfo?.parentInfo
        assertNotNull(firmwareTile)
        assertNotNull(storageTile)
        assertEquals(firmwareTile!!.height, storageTile!!.height)
    }
}
