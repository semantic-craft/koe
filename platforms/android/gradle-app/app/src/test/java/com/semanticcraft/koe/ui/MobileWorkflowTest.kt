package com.semanticcraft.koe.ui

import android.Manifest
import android.content.ClipboardManager
import android.content.Intent
import android.graphics.Insets
import android.view.View
import android.view.WindowInsets
import android.provider.Settings
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.foundation.layout.width
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.*
import androidx.compose.ui.unit.dp
import com.semanticcraft.koe.BuildConfig
import com.semanticcraft.koe.core.*
import com.semanticcraft.koe.platform.capture.KoeCaptureForegroundService
import com.semanticcraft.koe.ui.leaves.AndroidActiveCaptureBar
import com.semanticcraft.koe.ui.leaves.WorkspaceCaptureActions
import com.semanticcraft.koe.ui.screens.*
import com.semanticcraft.koe.ui.theme.KoeTheme
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w1024dp-h900dp-mdpi")
class MobileWorkflowTest {
    @get:Rule val ui = createRobolectricComposeRule()
    private val fixture = HostJson.json.decodeFromString<HostSnapshot>(
        checkNotNull(javaClass.getResource("/android-rich-snapshot.json")).readText(),
    )
    private val detail = fixture.detail!!
    private lateinit var bridge: KoeComposeUiTest.FakeUiBridgeClient

    private fun store(snapshot: HostSnapshot = fixture): HostSessionStore {
        bridge = KoeComposeUiTest.FakeUiBridgeClient(snapshot)
        return HostSessionStore("/tmp/koe-mobile-workflow", bridge = bridge)
    }

    private fun click(label: String) = ui.onNodeWithText(label).performSemanticsAction(SemanticsActions.OnClick)
    private fun tap(tag: String) = ui.onNodeWithTag(tag).performSemanticsAction(SemanticsActions.OnClick)
    private fun command(type: String) = bridge.dispatchedCommands.last { it["type"]?.jsonPrimitive?.content == type }
    private fun input(value: String) = ui.onNodeWithTag("editor-value").performTextReplacement(value)

    @Test fun bothCaptureSurfacesMarkOnlyWhileRecording() {
        val active = ActiveCaptureSnapshot(CaptureMode.MEETING, "recording", "麦克风",
            actions = listOf(CaptureAction.PAUSE, CaptureAction.END, CaptureAction.CANCEL))
        bridge = KoeComposeUiTest.FakeUiBridgeClient(fixture.copy(activeCapture = active)) { current, _ ->
            current.copy(generation = current.generation + 1,
                activeCapture = if (bridge.dispatchedCommands.size == 2) active.copy(phase = "paused") else active)
        }
        val store = HostSessionStore("/tmp/koe-mobile-workflow", bridge = bridge)
        ui.setContent {
            KoeTheme {
                androidx.compose.foundation.layout.Column {
                    AndroidActiveCaptureBar(store, Modifier.width(320.dp))
                    WorkspaceCaptureActions(store, active.mode)
                }
            }
        }
        ui.onNodeWithText("正在记录 · 实时纪要").assertIsDisplayed()
        val tags = listOf("capture-action-mark", "workspace-capture-mark")
        tags.forEach { ui.onNodeWithTag(it).assertTextEquals("标记重点").assertIsDisplayed().performClick() }
        assertEquals(listOf("mark_active_capture", "mark_active_capture"),
            bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
        tags.forEach { ui.onNodeWithTag(it).assertDoesNotExist() }
    }

    @Test fun notificationOffersMarkForLiveMicrophoneAndBeanOnly() {
        val service = org.robolectric.Robolectric.buildService(KoeCaptureForegroundService::class.java).create().get()
        with(KoeCaptureForegroundService) {
            for (bean in listOf(false, true)) for (paused in listOf(false, true)) {
                val flags = if (bean) FGS_FLAG_CONNECTED_DEVICE else FGS_FLAG_MICROPHONE
                val intent = Intent(ACTION_SYNC).putExtra(EXTRA_FGS_TYPES, flags)
                    .putExtra(EXTRA_BEAN_CAPTURE, bean).putExtra(EXTRA_PAUSED, paused)
                service.onStartCommand(intent, 0, 1)
                val actions = shadowOf(service).lastForegroundNotification.actions
                val marks = actions.filter { it.title == "标记重点" }
                if (paused) assertTrue(marks.isEmpty()) else {
                    assertEquals("com.semanticcraft.koe.capture.MARK_HIGHLIGHT",
                        shadowOf(marks.single().actionIntent).savedIntent.action)
                }
            }
        }
    }

    @Test fun copyGroundedPointIncludesOnlyItsCitedTranscript() {
        val minutes = StructuredMinutesSnapshot("", "", emptyList(), emptyList(), emptyList(), emptyList(),
            emptyList(), listOf(
                StructuredPointSnapshot("提交", "甲", "周五", listOf("S2")),
                StructuredPointSnapshot("无引文", citations = emptyList()),
                StructuredPointSnapshot("缺段", citations = listOf("S2", "S3")),
            ))
        val meeting = detail.copy(structuredMinutes = minutes, highlights = emptyList(), segments = listOf(
            SegmentSnapshot("S1", "不应复制"), SegmentSnapshot("S2", "周五提交。", originalText = "周四提交。")))
        val store = store(fixture.copy(detail = meeting))
        ui.setContent { KoeTheme { RecordDetailScreen(store, meeting.id) } }
        click("复制带引文的观点")
        val clipboard = ui.activity.getSystemService(ClipboardManager::class.java)
        assertEquals("纪要归纳（非原话）\n提交 · 甲 · 周五\n\n${meeting.id}#S2 · 未知发言人 · 未计时\n原始识别「周四提交。」\n修订文本「周五提交。」",
            clipboard.primaryClip!!.getItemAt(0).text.toString())
    }

    @Test fun speakerSummaryJumpsAndEditorReusesExistingSpeaker() {
        val meeting = detail.copy(highlights = emptyList(), canEditTranscript = true, inputVersion = 42,
            speakers = listOf(SpeakerSummarySnapshot("甲", 1, "S1"), SpeakerSummarySnapshot("乙", 1, "S2")),
            segments = listOf(SegmentSnapshot("S1", "第一句", speaker = "甲"), SegmentSnapshot("S2", "第二句", speaker = "乙")))
        val store = store(fixture.copy(detail = meeting))
        ui.setContent { KoeTheme { RecordDetailScreen(store, meeting.id) } }
        click("原文")
        click("乙 · 1")
        assertEquals("S2", command("open_voice_source")["segmentId"]!!.jsonPrimitive.content)
        ui.onNodeWithTag("segment-speaker-S2").performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
        ui.onNode(hasText("甲") and hasAnyAncestor(isDialog())).performSemanticsAction(SemanticsActions.OnClick)
        click("仅此段")
        assertEquals("甲", command("set_segment_speaker")["speaker"]!!.jsonPrimitive.content)
        ui.onNodeWithTag("segment-speaker-S2").performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
        click("合并到 甲")
        val merge = command("rename_speaker")
        assertEquals("乙", merge["fromSpeaker"]!!.jsonPrimitive.content)
        assertEquals("甲", merge["toSpeaker"]!!.jsonPrimitive.content)
    }

    @Test fun projectBadgeAndSelectAllFollowVisibleFilter() {
        val rows = listOf(RecordSnapshot("a", "项目记录", project = "测试项目"),
            RecordSnapshot("b", "第二条"), RecordSnapshot("c", "第三条", project = " "))
        val store = store(fixture.copy(records = rows))
        var exported = emptyList<String>()
        store.bridgeActions = HostBridgeActions(requestExportRecords = { exported = it })
        ui.setContent { KoeTheme { RecordsScreen(store, {}) } }
        ui.onNodeWithTag("records-row-a").assert(hasText("测试项目"))
        ui.onNodeWithTag("records-row-c").assert(!hasText(" "))
        val toggle = ui.onNodeWithTag("records-batch-select-all")
        toggle.assertDoesNotExist()
        click("全部项目")
        click("未归类")
        click("多选")
        click("第二条")
        toggle.assertTextEquals("全选").performClick()
        ui.onNodeWithText("已选 2").assertExists()
        tap("records-export-batch-button")
        assertEquals(setOf("b", "c"), exported.toSet())
        toggle.assertTextEquals("取消全选").performClick()
        ui.onNodeWithText("已选 0").assertExists()
        ui.onNodeWithTag("records-export-batch-button").assertIsNotEnabled()
    }

    private fun joinedDetail(): RecordDetailSnapshot {
        val first = detail.segments.first().copy(recordId = detail.id, segmentId = "S1")
        val second = detail.segments[1].copy(recordId = "part-b", segmentId = "S1",
            marksMs = listOf(107000L, 109000L), text = "周五再核对报销单。", startMs = 106000, endMs = 110000)
        val source = detail.highlights.single().copy(recordId = detail.id, segmentId = "S1", quote = first.text)
        return detail.copy(
            inputVersion = 42L, segments = listOf(first, second), durationMs = 120000,
            highlights = listOf(source, source.copy(recordId = "part-b", quote = second.text,
                startMs = second.startMs, marksMs = second.marksMs)),
            unalignedMarksMs = listOf(115000L),
        )
    }

    private fun assertSecondPart() {
        val cmd = bridge.dispatchedCommands.last()
        assertEquals("part-b", cmd["recordId"]?.jsonPrimitive?.content)
        assertEquals("S1", cmd["segmentId"]?.jsonPrimitive?.content)
    }

    @Test
    @Config(qualifiers = "w390dp-h860dp-mdpi")
    @org.robolectric.annotation.GraphicsMode(org.robolectric.annotation.GraphicsMode.Mode.NATIVE)
    fun verifiedOverviewAndSupersededCommitmentOpenTheCitedTurn() {
        val minutes = HostJson.json.decodeFromString<StructuredMinutesSnapshot>(
            """{"title":"改期","overview":"我会周五发送通知。方案通过。",
               "overviewPoints":[{"text":"我会周五发送通知。","citations":["S1"]},{"text":"待核 · 方案通过。","citations":[]}],
               "chapters":[],"topics":[],"decisions":[],"actions":[],
               "questions":[{"text":"待核（后文有变更或异议） 发送通知","citations":["S1","S2"]}]}"""
        )
        val meeting = detail.copy(mode = "meeting", inputVersion = 42, structuredMinutes = minutes,
            highlights = emptyList(), segments = listOf(
                SegmentSnapshot("S1", "我会周五发送通知。", speaker = "甲", startMs = 7204000, endMs = 7206000, contentRevision = 42, revision = 1),
                SegmentSnapshot("S2", "改到下周一。", speaker = "甲", startMs = 8100000, endMs = 8102000, contentRevision = 42, revision = 2)
            ))
        val store = store(fixture.copy(detail = meeting, tasks = emptyList(), memories = emptyList()))
        ui.setContent { KoeTheme { RecordDetailScreen(store, meeting.id) } }
        ui.onNodeWithText("•  待核 · 方案通过。").assertIsDisplayed()
        ui.onNodeWithText("•  待核（后文有变更或异议） 发送通知").assertIsDisplayed()
        ui.onNodeWithText("行动").assertDoesNotExist()
        ui.onAllNodesWithText("[S1]").assertCountEquals(2).onFirst().performClick()
        for (id in listOf("S1", "S2")) {
            if (id == "S2") {
                click("纪要")
                click("[S2]")
            }
            val cmd = command("open_voice_source")
            assertEquals(meeting.id, cmd["recordId"]?.jsonPrimitive?.content)
            assertEquals(id, cmd["segmentId"]?.jsonPrimitive?.content)
            assertEquals("42", cmd["inputVersion"]?.jsonPrimitive?.content)
        }
        assertTrue(bridge.dispatchedCommands.all { it["type"]?.jsonPrimitive?.content == "open_voice_source" })
    }

    @Test
    fun rustQuickNoteEmptyOverviewPointsSuppressesDuplicateOverview() {
        val minutes = HostJson.json.decodeFromString<StructuredMinutesSnapshot>(
            """{"title":"随录","overview":"提交发票","overviewPoints":[],"chapters":[],
               "topics":[{"title":"发票","summary":"提交发票","citations":["S1"],"points":[]}],
               "decisions":[],"actions":[],"questions":[]}"""
        )
        val quickNote = detail.copy(
            title = "随录", mode = "quick_note", structuredMinutes = minutes, highlights = emptyList(),
            segments = listOf(SegmentSnapshot("S1", "记得交票。", timed = false)),
        )
        val store = store(fixture.copy(detail = quickNote, tasks = emptyList(), memories = emptyList()))
        ui.setContent { KoeTheme { RecordDetailScreen(store, quickNote.id) } }
        ui.onAllNodesWithText("提交发票").assertCountEquals(1)
        ui.onNodeWithText("待核", substring = true).assertDoesNotExist()
    }

    @Test fun joinedReplayCanStartAnAvailableLaneBeforeWavDecoding() {
        val joined = joinedDetail()
        val player = fixture.playback.copy(recordId = "part-b", lane = "original", asset = null,
            lanes = listOf(PlaybackLaneSnapshot("original", available = true)))
        val store = store(fixture.copy(detail = joined, focusSegmentId = "seg-2", playback = player))
        val voice = HostCommand.OpenVoiceSource("part-b", "S1", 42L, detailId = joined.id)
        store.playRecordIfPaused("part-b", player.requestId, detailId = joined.id, voice = voice)
        assertEquals("true", command("playback")["isPlaying"]!!.jsonPrimitive.content)
    }

    @Test fun joinedReplayChecksCurrentFocusVersionAndPhysicalAsset() {
        val joined = joinedDetail()
        val player = fixture.playback.copy(recordId = "part-b")
        val store = store(fixture.copy(detail = joined, focusSegmentId = "seg-2", playback = player))
        val voice = HostCommand.OpenVoiceSource("part-b", "S1", 42L, detailId = joined.id)
        fun replay(command: HostCommand.OpenVoiceSource, request: Long = player.requestId) =
            store.playRecordIfPaused("part-b", request, detailId = joined.id, voice = command)
        replay(voice.copy(detailId = null))
        replay(voice.copy(detailId = "other"))
        replay(voice.copy(inputVersion = 41L))
        replay(voice.copy(recordId = joined.id))
        replay(voice.copy(segmentId = "S2"))
        replay(voice, player.requestId + 1)
        assertTrue(bridge.dispatchedCommands.isEmpty())
        replay(voice)
        assertEquals("true", command("playback")["isPlaying"]!!.jsonPrimitive.content)
    }

    @Test fun joinedTopicReturnsToReadingPositionAndEditsPhysicalLine() {
        val minutes = checkNotNull(detail.structuredMinutes)
        val earlier = List(9) { index ->
            minutes.topics.first().copy(title = "前文 ${index + 1}", citations = emptyList(), points = emptyList())
        }
        val joined = joinedDetail().copy(structuredMinutes = minutes.copy(topics = earlier + minutes.topics))
        val store = store(fixture.copy(detail = joined))
        ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
        val list = ui.onNode(hasScrollToIndexAction())
        list.performScrollToNode(hasText("[seg-2]"))
        ui.onNodeWithTag("detail-rename").assertDoesNotExist()
        val reference = ui.onAllNodesWithText("[seg-2]").onFirst()
        val top = reference.fetchSemanticsNode().positionInRoot.y
        reference.performClick()
        assertSecondPart()
        assertEquals(joined.id, command("open_voice_source")["detailId"]?.jsonPrimitive?.content)
        assertEquals("42", command("open_voice_source")["inputVersion"]!!.jsonPrimitive.content)
        ui.onNodeWithText(joined.segments.last().text).assertIsDisplayed()
        click("纪要")
        assertEquals(top, reference.fetchSemanticsNode().positionInRoot.y, 1f)
        reference.performClick()
        tap("segment-edit-seg-2")
        input("周四。")
        click("保存")
        assertSecondPart()
        tap("segment-speaker-seg-2")
        ui.onNodeWithText("整条记录").assertDoesNotExist()
        input("小方")
        click("仅此段")
        assertSecondPart()
        tap("segment-highlight-seg-2")
        assertSecondPart()
        for (label in listOf("建待办", "存记忆")) {
            ui.onAllNodesWithText(label).onLast().performClick()
            assertSecondPart()
        }
    }

    @Test
    @Config(qualifiers = "w360dp-h800dp-mdpi")
    @org.robolectric.annotation.GraphicsMode(org.robolectric.annotation.GraphicsMode.Mode.NATIVE)
    fun joinedHighlightsKeepBothMarksAndNeverAutoplay() {
        val joined = joinedDetail()
        val store = store(fixture.copy(detail = joined))
        ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
        click("重点")
        ui.onNodeWithTag("highlight-card-seg-1").assertExists()
        ui.onNodeWithTag("highlight-card-seg-2").assertExists()
        ui.onNodeWithText("01:55", substring = true).assertExists()
        for (ms in listOf(107000L, 109000L)) {
            ui.onNodeWithTag("mark-seg-2-$ms").performClick()
            ui.onNodeWithText(joined.segments.last().text).assertIsDisplayed()
            assertSecondPart()
            assertEquals(ms.toString(), command("open_voice_source")["markMs"]!!.jsonPrimitive.content)
        }
        assertEquals(listOf("open_voice_source", "open_voice_source"),
            bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
    }

    @Test fun originalTextAndSpeakerEditsKeepTheirSegmentIdentity() {
        val seg = detail.segments.first().copy(isEdited = true, originalText = "修改前的句子")
        val store = store(fixture.copy(detail = detail.copy(segments = listOf(seg))))
        ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
        click("原文")
        click("改前原文")
        ui.onNodeWithText("修改前的句子").assertExists()
        click("编辑原文")
        input("修订后的原文")
        click("保存")
        assertEquals(seg.id, command("edit_segment_text")["segmentId"]!!.jsonPrimitive.content)
        assertEquals("修订后的原文", command("edit_segment_text")["text"]!!.jsonPrimitive.content)
        click("说话人")
        input("另一位")
        click("仅此段")
        assertEquals("另一位", command("set_segment_speaker")["speaker"]!!.jsonPrimitive.content)
        click("说话人")
        input("周宁")
        click("整条记录")
        val merge = command("rename_speaker")
        assertEquals(seg.speaker, merge["fromSpeaker"]!!.jsonPrimitive.content)
        assertEquals("周宁", merge["toSpeaker"]!!.jsonPrimitive.content)
        tap("segment-time-" + seg.id)
        assertEquals(seg.startMs.toString(), command("seek")["positionMs"]!!.jsonPrimitive.content)
        assertEquals(listOf("seek", "playback"), bridge.dispatchedCommands.takeLast(2).map { it["type"]!!.jsonPrimitive.content })
        assertEquals("true", command("playback")["isPlaying"]!!.jsonPrimitive.content)
    }

    @Test fun onlyExplicitReplayChipStartsPlaybackWhenOpeningALegacyHighlight() {
        val highlight = detail.highlights.single()
        val marked = detail.copy(highlights = listOf(highlight, highlight))
        val store = store(fixture.copy(detail = marked))
        ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
        assertEquals(3, marked.transcriptItemIndex(highlight.segmentId))
        val chip = "record-detail-highlight-chip-${highlight.segmentId}"
        for (tag in listOf(chip, chip, "highlight-card-${highlight.segmentId}")) {
            if (tag != chip) click("重点")
            val start = bridge.dispatchedCommands.size
            tap(tag)
            ui.waitForIdle()
            val expected = if (tag == chip) listOf("open_source", "playback") else listOf("open_source")
            assertEquals(expected, bridge.dispatchedCommands.drop(start).map { it["type"]!!.jsonPrimitive.content })
            assertEquals(highlight.segmentId, command("open_source")["segmentId"]!!.jsonPrimitive.content)
            assertEquals("true", command("playback")["isPlaying"]!!.jsonPrimitive.content)
            ui.onNodeWithText(detail.segments[1].text).assertIsDisplayed()
        }
    }

    private fun startBlockedPlay(play: Runnable): FutureTask<Unit> {
        val task = FutureTask(play, Unit)
        val worker = thread(name = "highlight-command", isDaemon = true) { task.run() }
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(3)
        while (worker.state != Thread.State.BLOCKED && !task.isDone && System.nanoTime() < deadline) {
            Thread.sleep(1)
        }
        assertEquals("Playback must be waiting for the store lock", Thread.State.BLOCKED, worker.state)
        return task
    }

    @Test fun blockedHighlightPlayRejectsUncommittedImportGeneration() {
        val importLocked = CountDownLatch(1)
        val releaseDispatch = CountDownLatch(1)
        val decoding = CountDownLatch(1)
        val releaseDecode = CountDownLatch(1)
        val pending = ArrayDeque<Runnable>()
        bridge = KoeComposeUiTest.FakeUiBridgeClient(fixture)
        val imported = fixture.copy(
            generation = fixture.generation + 1, selectedRecordId = "B", detail = detail.copy(id = "B"),
            playback = fixture.playback.copy(recordId = "B"),
        )
        val blockingBridge = object : HostBridgeClient by bridge {
            override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String? {
                val response = bridge.sessionDispatchJson(handle, commandJson, nowEpochSec)
                if (bridge.dispatchedCommands.last()["type"]!!.jsonPrimitive.content != "import_file") return response
                importLocked.countDown()
                check(releaseDispatch.await(5, TimeUnit.SECONDS))
                return HostJson.json.encodeToString(HostSnapshot.serializer(), imported)
            }
        }
        val store = HostSessionStore("/tmp/koe-highlight-import", bridge = blockingBridge,
            commandExecutor = { pending.add(it) }, snapshotDecoder = { json ->
                val snapshot = HostJson.json.decodeFromString<HostSnapshot>(json)
                if (snapshot.detail?.id == "B") {
                    decoding.countDown()
                    check(releaseDecode.await(5, TimeUnit.SECONDS))
                }
                snapshot
            })
        val importTask = FutureTask { store.sendReturningError(HostCommand.ImportFile("B.wav")) }
        thread(name = "koe-saf-io", isDaemon = true) { importTask.run() }
        try {
            assertTrue(importLocked.await(3, TimeUnit.SECONDS))
            store.playRecordIfPaused(detail.id, fixture.playback.requestId)
            val play = startBlockedPlay(pending.removeFirst())
            releaseDispatch.countDown()
            assertTrue(decoding.await(3, TimeUnit.SECONDS))
            play.get(3, TimeUnit.SECONDS)
            assertEquals(listOf("import_file"), bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
            assertEquals(imported.generation, blockingBridge.sessionGeneration(store.handle))
            assertEquals(detail.id, store.recordDetail.value.detail?.id)
        } finally {
            releaseDispatch.countDown()
            releaseDecode.countDown()
        }
        assertNull(importTask.get(3, TimeUnit.SECONDS))
        assertEquals("B", store.recordDetail.value.detail?.id)
    }

    @Test fun blockedHighlightPlayExpiresWhenDetailIsDisposed() {
        val pending = ArrayDeque<Runnable>()
        bridge = KoeComposeUiTest.FakeUiBridgeClient(fixture)
        val store = HostSessionStore("/tmp/koe-highlight-dispose", bridge = bridge, commandExecutor = { pending.add(it) })
        val visible = mutableStateOf(true)
        ui.setContent { KoeTheme { if (visible.value) RecordDetailScreen(store, detail.id) } }
        val chip = "record-detail-highlight-chip-seg-2"
        tap(chip)
        ui.runOnIdle { pending.removeFirst().run() }
        ui.waitForIdle()
        val play = synchronized(store.stateLock) {
            val blocked = startBlockedPlay(pending.removeFirst())
            visible.value = false
            ui.onNodeWithTag(chip).assertDoesNotExist()
            blocked
        }
        play.get(3, TimeUnit.SECONDS)
        assertEquals(listOf("open_source"), bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
    }

    @Test fun queuedHighlightPlayCannotOverrideFallbackRecordOrNewSeek() {
        val slot = mutableStateOf<Pair<String, HostSessionStore>?>(null)
        ui.setContent { KoeTheme { slot.value?.let { (id, s) -> key(id) { RecordDetailScreen(s, detail.id) } } } }
        checkQueuedHighlightPlay(slot, "trash_record", "B") { click("移入回收站") }
        checkQueuedHighlightPlay(slot, "seek", detail.id) { it.send(HostCommand.Seek(12000L)) }
    }

    private fun checkQueuedHighlightPlay(
        slot: androidx.compose.runtime.MutableState<Pair<String, HostSessionStore>?>,
        intervening: String,
        nextId: String,
        enqueue: (HostSessionStore) -> Unit,
    ) {
        val pending = ArrayDeque<Runnable>()
        bridge = KoeComposeUiTest.FakeUiBridgeClient(fixture)
        val store = HostSessionStore("/tmp/koe-queued-highlight", bridge = bridge, commandExecutor = { pending.add(it) },
            snapshotDecoder = { json ->
                val snapshot = HostJson.json.decodeFromString<HostSnapshot>(json)
                val command = bridge.dispatchedCommands.lastOrNull()?.get("type")?.jsonPrimitive?.content
                if (command != intervening) snapshot else snapshot.copy(
                    selectedRecordId = nextId, detail = detail.copy(id = nextId),
                    playback = snapshot.playback.copy(recordId = nextId, requestId = fixture.playback.requestId + 1),
                )
            })
        ui.runOnIdle { slot.value = intervening to store }
        tap("record-detail-highlight-chip-seg-2")
        enqueue(store)
        ui.runOnIdle {
            assertEquals(2, pending.size)
            pending.removeFirst().run() // OpenSource, then let the continuation enqueue playback.
        }
        ui.runOnIdle {
            assertEquals(2, pending.size)
            pending.removeFirst().run()
            assertEquals(nextId, store.recordDetail.value.detail?.id)
            assertEquals(nextId, store.playback.value.recordId)
            assertEquals(fixture.playback.requestId + 1, store.playback.value.requestId)
            assertTrue(store.navigation.value.hasPlayableDetailAsset)
            assertFalse(store.playback.value.isPlaying)
            pending.removeFirst().run() // No recomposition between the new snapshot and queued play.
        }
        assertTrue(pending.isEmpty())
        assertEquals(listOf("open_source", intervening), bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
    }

    @Test fun repeatedHighlightTapsOnlyPlayTheLatestRequest() {
        val slot = mutableStateOf<Pair<String, HostSessionStore>?>(null)
        ui.setContent { KoeTheme { slot.value?.let { (id, s) -> key(id) { RecordDetailScreen(s, detail.id) } } } }

        val queuedPending = ArrayDeque<Runnable>()
        bridge = KoeComposeUiTest.FakeUiBridgeClient(fixture)
        val queuedStore = HostSessionStore("/tmp/koe-queued-repeat", bridge = bridge, commandExecutor = { queuedPending.add(it) })
        ui.runOnIdle { slot.value = "after-open" to queuedStore }
        tap("record-detail-highlight-chip-seg-2")
        ui.runOnIdle { queuedPending.removeFirst().run() }
        ui.runOnIdle { assertEquals(1, queuedPending.size) }
        tap("record-detail-highlight-chip-seg-2")
        ui.runOnIdle {
            assertEquals(2, queuedPending.size)
            queuedPending.removeFirst().run()
            assertEquals(1, bridge.dispatchedCommands.size)
            queuedPending.removeFirst().run()
        }
        ui.runOnIdle { queuedPending.removeFirst().run() }
        assertEquals(listOf("open_source", "open_source", "playback"), bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
        assertTrue(queuedPending.isEmpty())

        val rapidPending = ArrayDeque<Runnable>()
        bridge = KoeComposeUiTest.FakeUiBridgeClient(fixture)
        val rapidStore = HostSessionStore("/tmp/koe-highlight-repeat", bridge = bridge, commandExecutor = { rapidPending.add(it) })
        ui.runOnIdle { slot.value = "before-open" to rapidStore }
        repeat(2) { tap("record-detail-highlight-chip-seg-2") }
        ui.runOnIdle { rapidPending.removeFirst().run() }
        ui.runOnIdle {
            assertEquals("Only the second OpenSource should be pending", 1, rapidPending.size)
            rapidPending.removeFirst().run()
        }
        ui.runOnIdle { rapidPending.removeFirst().run() }
        assertEquals(listOf("open_source", "open_source", "playback"), bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
        assertTrue(rapidPending.isEmpty())
    }

    @Test fun pendingHighlightCannotPlayTheNextRecord() {
        val pending = ArrayDeque<Runnable>()
        bridge = KoeComposeUiTest.FakeUiBridgeClient(fixture)
        val store = HostSessionStore("/tmp/koe-highlight-switch", bridge = bridge, commandExecutor = { pending.add(it) })
        val route = mutableStateOf(detail.id)
        ui.setContent { KoeTheme { RecordDetailScreen(store, route.value) } }
        tap("record-detail-highlight-chip-seg-2")
        ui.runOnIdle {
            assertEquals(1, pending.size)
            val next = fixture.copy(
                generation = fixture.generation + 2, selectedRecordId = "B",
                detail = detail.copy(id = "B", highlights = emptyList()),
                playback = fixture.playback.copy(recordId = "B"),
            )
            assertTrue(store.applySnapshotJson(HostJson.json.encodeToString(HostSnapshot.serializer(), next)))
            route.value = "B"
        }
        ui.onNodeWithTag("record-detail-highlight-chip-seg-2").assertDoesNotExist()
        ui.runOnIdle {
            assertTrue(store.navigation.value.hasPlayableDetailAsset)
            assertEquals("B", store.playback.value.recordId)
            pending.removeFirst().run()
        }
        ui.waitForIdle()
        assertEquals(detail.id, command("open_source")["recordId"]!!.jsonPrimitive.content)
        assertEquals("B", store.recordDetail.value.detail?.id)
        assertTrue("A must not enqueue playback for B", pending.isEmpty())
        assertEquals(listOf("open_source"), bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
    }

    @Test fun highlightNoPlayBranchesOnlyOpenSource() {
        val cases = listOf(
            "failed" to fixture.copy(error = "原文不可用"),
            "playing" to fixture.copy(playback = fixture.playback.copy(isPlaying = true)),
            "untimed" to fixture.copy(detail = detail.copy(segments = detail.segments.map { it.copy(timed = false) })),
        )
        val slot = mutableStateOf<Pair<String, HostSessionStore>?>(null)
        ui.setContent { KoeTheme { slot.value?.let { (id, s) -> key(id) { RecordDetailScreen(s, detail.id) } } } }
        for ((name, snapshot) in cases) {
            ui.runOnIdle { slot.value = name to store(snapshot) }
            if (name == "failed") {
                click("重点")
                tap("highlight-card-seg-2")
                ui.onNodeWithTag("highlight-card-seg-2").assertExists()
            } else {
                tap("record-detail-highlight-chip-seg-2")
                if (name == "playing") ui.onNodeWithText(detail.segments[1].text).assertIsDisplayed() else ui.waitForIdle()
            }
            assertEquals("case=$name", "open_source", bridge.dispatchedCommands.last()["type"]!!.jsonPrimitive.content)
        }
    }

    private fun slicedDay(): AllDayWorkspaceSnapshot {
        val event = fixture.workspaces!!.allDay.spans.first { it.kind == "event" }
        return AllDayWorkspaceSnapshot(spans = listOf(event.copy(slices = listOf(
            AllDayEventSliceSnapshot(detail.id, firstSegment = detail.highlights.single()),
            AllDayEventSliceSnapshot("fallback"),
        ))))
    }

    @Test fun slicesOpenTheirOwnSourceOrRecord() {
        val store = store(fixture.copy(workspaces = ModeWorkspacesSnapshot(allDay = slicedDay())))
        var record: String? = null
        var source: SourceSnapshot? = null
        ui.setContent { KoeTheme { AllDayWorkspaceScreen(store, { record = it }, { source = it }, {}) } }
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("切片直达"))
        tap("all-day-slice-chip-fallback")
        assertEquals("fallback", record)
        assertNull(source)
        tap("all-day-slice-chip-${detail.id}")
        assertEquals(detail.highlights.single(), source)
    }

    @Test fun crossRecordSourceWaitsForFocusBeforePushingDetail() {
        val card = ModePickerSnapshot.defaultCards.single { it.mode == CaptureMode.ALL_DAY.rawValue }
        val spaces = ModeWorkspacesSnapshot(picker = ModePickerSnapshot(cards = listOf(card)), allDay = slicedDay())
        bridge = KoeComposeUiTest.FakeUiBridgeClient(HostSnapshot.empty.copy(generation = 1, workspaces = spaces))
        val pending = ArrayDeque<Runnable>()
        val store = HostSessionStore("/tmp/koe-source-order", bridge = bridge, commandExecutor = { pending.add(it) },
            snapshotDecoder = { json ->
                val snapshot = HostJson.json.decodeFromString<HostSnapshot>(json)
                if (bridge.dispatchedCommands.isEmpty()) snapshot else snapshot.copy(
                    detail = detail, selectedRecordId = detail.id, focusSegmentId = "seg-2",
                )
            })
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("进入工作区"))
        click("进入工作区")
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("定位原文"))
        tap("all-day-slice-chip-${detail.id}")
        ui.waitForIdle()
        ui.onNodeWithText("切片直达").assertExists()
        assertEquals(1, pending.size)
        ui.runOnIdle { pending.removeFirst().run() }
        ui.onNodeWithText(detail.segments[1].text).assertIsDisplayed()
        assertEquals("seg-2", command("open_source")["segmentId"]!!.jsonPrimitive.content)
        assertTrue(pending.isEmpty())
    }

    @Test fun rapidSliceTapsOnlyPushTheLatestRecordAndPreserveItsFocus() {
        val card = ModePickerSnapshot.defaultCards.single { it.mode == CaptureMode.ALL_DAY.rawValue }
        val source = detail.highlights.single()
        val slices = listOf("A", "B").map { id ->
            AllDayEventSliceSnapshot(id, firstSegment = source.copy(recordId = id))
        }
        val event = slicedDay().spans.single().copy(slices = slices)
        val spaces = ModeWorkspacesSnapshot(
            picker = ModePickerSnapshot(cards = listOf(card)),
            allDay = AllDayWorkspaceSnapshot(spans = listOf(event)),
        )
        bridge = KoeComposeUiTest.FakeUiBridgeClient(HostSnapshot.empty.copy(generation = 1, workspaces = spaces))
        val pending = ArrayDeque<Runnable>()
        val store = HostSessionStore("/tmp/koe-slice-order", bridge = bridge, commandExecutor = { pending.add(it) },
            snapshotDecoder = { json ->
                val snapshot = HostJson.json.decodeFromString<HostSnapshot>(json)
                val request = bridge.dispatchedCommands.lastOrNull()
                val id = request?.get("recordId")?.jsonPrimitive?.content
                if (id == null) snapshot else snapshot.copy(
                    selectedRecordId = id, focusSegmentId = request["segmentId"]?.jsonPrimitive?.content,
                    detail = detail.copy(id = id, segments = detail.segments.map { it.copy(text = "$id-${it.id}") }),
                )
            })
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("进入工作区"))
        click("进入工作区")
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("切片直达"))
        tap("all-day-slice-chip-A")
        tap("all-day-slice-chip-B")
        ui.runOnIdle {
            assertEquals(2, pending.size)
            pending.removeFirst().run()
        }
        ui.onNodeWithText("切片直达").assertIsDisplayed()
        ui.runOnIdle { pending.removeFirst().run() }
        ui.onNodeWithText("B-seg-2").assertIsDisplayed()
        assertEquals("B", store.recordDetail.value.detail?.id)
        assertEquals("seg-2", store.recordDetail.value.focusSegmentId)
        assertTrue(pending.isEmpty())
        assertEquals(listOf("open_source", "open_source"), bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
    }

    @Test fun chapterAndSourceOffsetsAccountForEveryHeader() {
        val minutes = checkNotNull(detail.structuredMinutes)
        assertEquals(minutes.overview, fixture.records.first().summaryPreview)
        assertEquals("seg-2", minutes.topics.first().points.first().citations.single())
        assertEquals(2, detail.transcriptItemIndex(minutes.chapters.first().segmentId))
        assertEquals(3, detail.transcriptItemIndex("seg-2"))
        assertEquals(2, detail.copy(structuredMinutes = null).transcriptItemIndex("seg-2"))
        assertEquals(1, detail.copy(minutesStale = true).transcriptItemIndex("seg-1"))
        assertNull(detail.transcriptItemIndex("missing"))
    }

    @Test fun structuredCitationAndChapterOpenTheExactSource() {
        val store = store()
        ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
        val list = ui.onNode(hasScrollToIndexAction())
        list.performScrollToNode(hasText("[seg-2]"))
        ui.onAllNodesWithText("[seg-2]").onFirst().performClick()
        assertEquals("seg-2", command("open_source")["segmentId"]!!.jsonPrimitive.content)
        ui.onNodeWithText(detail.segments[1].text).assertIsDisplayed()
        list.performScrollToIndex(0)
        ui.onNodeWithText("00:12   阶段结论").performClick()
        assertEquals("seg-1", command("open_source")["segmentId"]!!.jsonPrimitive.content)
        ui.onNodeWithText(detail.segments[0].text).assertIsDisplayed()
    }

    @Test fun nextStepsPrefillsEmptyDraftAndPreservesUnsentDraftAcrossTabs() {
        val store = store()
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        click("记录")
        ui.onNode(hasText(detail.title) and hasAnyAncestor(hasScrollToIndexAction())).performClick()
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("AI 分析下一步"))
        click("AI 分析下一步")
        ui.onNodeWithTag("ask-question-input").assert(hasText("下一步", substring = true))
        assertEquals(detail.id, command("set_ask_scope")["recordId"]!!.jsonPrimitive.content)
        assertFalse(bridge.dispatchedCommands.any { it["type"]?.jsonPrimitive?.content == "ask" })

        ui.onNodeWithTag("ask-question-input").performTextReplacement("我还没有写完")
        click("记录")
        ui.onNode(hasText(detail.title) and hasAnyAncestor(hasScrollToIndexAction())).performClick()
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("AI 分析下一步"))
        click("AI 分析下一步")
        ui.onNodeWithTag("ask-question-input").assert(hasText("我还没有写完"))
        assertEquals(detail.id, command("set_ask_scope")["recordId"]!!.jsonPrimitive.content)
        assertFalse(bridge.dispatchedCommands.any { it["type"]?.jsonPrimitive?.content == "ask" })
    }

    @Test fun nextStepsOutlineKeepsOnlyIndependentImportedSections() {
        val imported = HostJson.json.decodeFromString<SummarySnapshot>(
            """{"title":"旧版纪要（未验证来源） notes","text":"迁移原稿","sources":[],"imported":true}""",
        )
        val store = store(fixture.copy(detail = detail.copy(summary = listOf(imported, SummarySnapshot("摘要", "重复派生")))))
        ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
        val list = ui.onNode(hasScrollToIndexAction())
        list.performScrollToNode(hasText("[seg-1]"))
        list.performScrollToNode(hasText("迁移原稿"))
        ui.onNodeWithText("迁移原稿").assertIsDisplayed()
        ui.onNodeWithText("重复派生").assertDoesNotExist()
    }

    @Test fun staleSummaryAndSourceLeadBackToTranscript() {
        val store = store(fixture.copy(detail = detail.copy(minutesStale = true)))
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        click("记录")
        ui.onNode(hasText(detail.title) and hasAnyAncestor(hasScrollToIndexAction())).performClick()
        click("重新整理")
        assertEquals(detail.id, command("summarize")["recordId"]!!.jsonPrimitive.content)
        val source = detail.summary.first().sources.first()
        val list = ui.onNode(hasScrollToIndexAction())
        list.performScrollToNode(hasTestTag("summary-source-" + source.id))
        tap("summary-source-" + source.id)
        assertEquals(source.segmentId, command("open_source")["segmentId"]!!.jsonPrimitive.content)
        list.performScrollToNode(hasText(detail.segments.first().text))
        list.performScrollToIndex(0)
        click("重命名")
        input("新会议名")
        click("保存")
        assertEquals("新会议名", command("rename_record")["title"]!!.jsonPrimitive.content)
        click("问这条记录")
        ui.onNodeWithTag("ask-question-input").assertIsDisplayed()
        assertEquals(detail.id, command("set_ask_scope")["recordId"]!!.jsonPrimitive.content)
    }

    @Test fun archivedOrSavingDetailCannotBeTrashed() {
        val saving = MicrophoneSnapshot(detail.id, "s", "microphone", "mic", phase = "saving")
        val slot = mutableStateOf<Pair<String, HostSessionStore>?>(null)
        ui.setContent { KoeTheme { slot.value?.let { (id, s) -> key(id) { RecordDetailScreen(s, detail.id) } } } }
        for ((name, snapshot) in listOf(
            "archived" to fixture.copy(detail = detail.copy(archived = true, canTrash = false)),
            "saving" to fixture.copy(microphone = saving),
        )) {
            ui.runOnIdle { slot.value = name to store(snapshot) }
            ui.onNodeWithText("移入回收站").assertIsNotEnabled()
        }
    }

    @Test fun eligibleDetailReturnsToRecordsAfterTrash() {
        val store = store()
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        click("记录")
        ui.onNode(hasText(detail.title) and hasAnyAncestor(hasScrollToIndexAction())).performClick()
        click("移入回收站")
        assertEquals(detail.id, command("trash_record")["recordId"]!!.jsonPrimitive.content)
        ui.onNodeWithTag("records-search-input").assertExists()
    }

    @Test fun sortingFilteringAndBatchActionsOperateOnVisibleSelection() {
        val rows = listOf(
            RecordSnapshot("a", "第一条", 10, 35, project = "会议"),
            RecordSnapshot("b", "第二条", 20, 10, archived = true),
            RecordSnapshot("c", "第三条", 30, 20),
        )
        val saving = MicrophoneSnapshot("c", "s", "microphone", "mic", phase = "saving")
        val store = store(fixture.copy(records = rows, microphone = saving))
        var exported = emptyList<String>()
        store.bridgeActions = HostBridgeActions(requestExportRecords = { exported = it })
        ui.setContent { KoeTheme { RecordsScreen(store, {}) } }
        fun top(title: String) = ui.onNodeWithText(title).fetchSemanticsNode().boundsInRoot.top
        assertTrue(top("第三条") < top("第一条"))
        click("最新")
        click("最早")
        assertTrue(top("第一条") < top("第三条"))
        click("最早")
        click("最长")
        assertTrue(top("第一条") < top("第三条") && top("第三条") < top("第二条"))
        click("多选")
        rows.forEach { click(it.title) }
        click("批量操作")
        ui.onNode(hasText("移入回收站") and hasAnyAncestor(isPopup())).performClick()
        assertEquals("[\"a\"]", command("batch_trash_records")["recordIds"].toString())
        click("全部项目")
        click("未归类")
        ui.onNodeWithText("已选 2").assertExists()
        tap("records-export-batch-button")
        assertEquals(setOf("b", "c"), exported.toSet())
        click("批量操作")
        click("归档")
        assertEquals("true", command("batch_set_record_archived")["archived"]!!.jsonPrimitive.content)
        click("批量操作")
        click("取消归档")
        assertEquals("false", command("batch_set_record_archived")["archived"]!!.jsonPrimitive.content)
        click("批量操作")
        click("归类到项目")
        ui.onNode(hasText("会议") and hasAnyAncestor(isPopup())).performClick()
        assertEquals("会议", command("batch_set_record_project")["project"]!!.jsonPrimitive.content)
        click("批量操作")
        click("归类到项目")
        click("移回收件箱")
        assertNull(command("batch_set_record_project")["project"])
        click("批量操作")
        click("归类到项目")
        click("新建项目")
        input("研究")
        click("保存")
        assertEquals("研究", command("batch_set_record_project")["project"]!!.jsonPrimitive.content)
    }

    @Test fun dismissedItemsCanBeEditedAndReviewedAgain() {
        val store = store(fixture.copy(tasks = listOf(TaskSnapshot("t", "旧待办", "dismissed")),
            memories = listOf(MemorySnapshot("m", "旧记忆", "dismissed"))))
        ui.setContent { KoeTheme { ActionsScreen(store, {}) } }
        ui.onNodeWithText("旧待办").assertDoesNotExist()
        click("已完成")
        ui.onNodeWithText("旧待办").assertDoesNotExist()
        click("已忽略")
        click("编辑")
        input("新待办")
        ui.onNodeWithTag("editor-due").performTextReplacement("2026-12-01")
        click("保存")
        assertEquals("新待办", command("edit_item")["text"]!!.jsonPrimitive.content)
        assertEquals("2026-12-01", command("edit_item")["due"]!!.jsonPrimitive.content)
        click("重新审核")
        assertEquals("reset", command("review_item")["decision"]!!.jsonPrimitive.content)
        click("记忆")
        click("已忽略")
        click("重新审核")
        assertEquals("m", command("review_item")["itemId"]!!.jsonPrimitive.content)
    }

    @Config(qualifiers = "w1024dp-h460dp-land-mdpi")
    @Test fun askScopesArbitraryRecordCopiesLatestAnswerAndFitsAboveDock() {
        val messages = (1..30).map { AskMessageSnapshot("q" + it, "assistant", "回答" + it) }
        val store = store(fixture.copy(ask = AskSnapshot(messages = messages)))
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        click("问 AI")
        click("选择记录")
        click(fixture.records.last().title)
        assertEquals(fixture.records.last().id, command("set_ask_scope")["recordId"]!!.jsonPrimitive.content)
        ui.onNodeWithText("回答30").assertIsDisplayed()
        tap("copy-q30")
        val clipboard = ui.activity.getSystemService(ClipboardManager::class.java)
        assertEquals("回答30", clipboard.primaryClip!!.getItemAt(0).text.toString())
        val input = ui.onNodeWithTag("ask-question-input")
        input.performTextInput("第一行\n第二行")
        assertTrue(input.fetchSemanticsNode().boundsInRoot.bottom <=
            minOf(ui.onNodeWithTag("active-capture-bar").fetchSemanticsNode().boundsInRoot.top,
                ui.onNodeWithTag("live-caption-bar").fetchSemanticsNode().boundsInRoot.top))
        val width = input.fetchSemanticsNode().boundsInRoot.width
        assertTrue(width < 840 * ui.activity.resources.displayMetrics.density)
    }

    @Config(qualifiers = "w1024dp-h460dp-land-mdpi")
    @Test fun tallLandscapeKeyboardLeavesTheComposerAboveItsTopEdge() {
        val store = store()
        lateinit var hostView: View
        ui.setContent {
            hostView = LocalView.current
            KoeTheme { KoeRootScreen(store) }
        }
        click("问 AI")
        ui.onNodeWithTag("ask-question-input").performTextInput("横屏输入")
        val keyboardTop = with(ui.density) { 72.dp.toPx() }
        ui.runOnIdle {
            val keyboard = WindowInsets.Builder()
                .setInsets(WindowInsets.Type.ime(), Insets.of(0, 0, 0, hostView.height - keyboardTop.toInt()))
                .setVisible(WindowInsets.Type.ime(), true)
                .build()
            hostView.dispatchApplyWindowInsets(keyboard)
        }
        for (tag in listOf("ask-question-input", "ask-question-submit")) {
            val bounds = ui.onNodeWithTag(tag).assertIsDisplayed().fetchSemanticsNode().boundsInRoot
            assertTrue("横屏输入控件应完整位于键盘上方: " + bounds, bounds.height > 0 && bounds.bottom <= keyboardTop)
        }
    }

    @Test fun timestampWithoutAudioShowsErrorInDock() {
        val store = store(fixture.copy(playback = PlaybackSnapshot.empty, detail = detail.copy(audioPath = null)))
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        click("记录")
        ui.onNode(hasText(detail.title) and hasAnyAncestor(hasScrollToIndexAction())).performClick()
        click("原文")
        tap("segment-time-" + detail.segments.first().id)
        ui.onNodeWithText("这条记录没有可播放的音频。").assertIsDisplayed()
    }

    @Test fun detailReviewsTasksAndMemoriesWithTheirSources() {
        val source = detail.summary.first().sources.first()
        val store = store(fixture.copy(detail = detail.copy(summary = emptyList()), tasks = listOf(
            TaskSnapshot("review-task", "待完成的行动", "accepted", sources = listOf(source))),
            memories = listOf(MemorySnapshot("review-memory", "应记住的事实", "accepted", sources = listOf(source)))))
        ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
        val list = ui.onNode(hasScrollToIndexAction())
        list.performScrollToNode(hasText("待完成的行动"))
        ui.onNodeWithContentDescription("标记已完成").performClick()
        assertEquals("true", command("complete_task")["completed"]!!.jsonPrimitive.content)
        list.performScrollToNode(hasText("应记住的事实"))
        click("忽略")
        assertEquals("review-memory", command("review_item")["itemId"]!!.jsonPrimitive.content)
        assertEquals("dismiss", command("review_item")["decision"]!!.jsonPrimitive.content)
    }

    @Test fun settingsRespectDistributionAndLaunchSystemDestinations() {
        val store = store(fixture.copy(platform = fixture.platform.copy(supportsSelfUpdate = BuildConfig.ALLOW_SELF_UPDATE),
            appUpdate = fixture.appUpdate.copy(
                phase = "available",
                latestVersion = "2.8.0",
                releaseNotes = "新增会议编辑",
                message = "发现新版本 v2.8.0",
            ),
            provider = fixture.provider.copy(model = "private-provider-data")))
        val permissionState = shadowOf(ui.activity.application)
        permissionState.grantPermissions(Manifest.permission.RECORD_AUDIO)
        permissionState.denyPermissions(Manifest.permission.BLUETOOTH_SCAN, Manifest.permission.POST_NOTIFICATIONS)
        store.send(HostCommand.ConfigureProvider(model = "private-provider-data", apiKey = "test-only-marker"))
        ui.setContent { KoeTheme { SettingsSheet(store, {}) } }
        ui.onNodeWithTag("settings-preset-doubao-hybrid").assertTextEquals("豆包 2.0 语音 + DeepSeek 文本")
        ui.onAllNodesWithText("已授权").assertCountEquals(1)
        ui.onAllNodesWithText("未授权").assertCountEquals(2)
        ui.onNodeWithText("Koe " + fixture.appUpdate.currentVersion + "（构建 " + fixture.appUpdate.currentBuild + "）").assertExists()
        for (permission in listOf("麦克风", "蓝牙", "通知")) ui.onNodeWithText(permission).assertExists()
        if (BuildConfig.ALLOW_SELF_UPDATE) {
            click("检查更新")
            command("check_app_update")
            ui.onNodeWithText("新增会议编辑").assertExists()
            click("下载更新")
            assertEquals(Intent.ACTION_VIEW, shadowOf(ui.activity).nextStartedActivity.action)
        } else {
            ui.onNodeWithText("由 Google Play 管理更新").assertExists()
            ui.onNodeWithText("检查更新").assertDoesNotExist()
        }
        click("打开系统设置")
        val settings = shadowOf(ui.activity).nextStartedActivity
        assertEquals(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, settings.action)
        assertEquals(ui.activity.packageName, settings.data?.schemeSpecificPart)
        click("分享诊断日志")
        val chooser = shadowOf(ui.activity).nextStartedActivity
        val share = chooser.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)!!
        assertEquals(Intent.ACTION_SEND, share.action)
        val report = share.getStringExtra(Intent.EXTRA_TEXT)!!
        assertTrue(report.contains("generation"))
        assertTrue(report.contains("configure_provider"))
        assertFalse(report.contains("private-provider-data"))
        assertFalse(report.contains("test-only-marker"))

        var bundleRequested = 0
        store.bridgeActions = store.bridgeActions.copy(
            requestExportDiagnosticsBundle = { bundleRequested += 1 },
        )
        click("导出诊断包")
        assertEquals(1, bundleRequested)
    }

    @Test fun settingsExtrasCardsPlayManagedBranchShowsNoticeWithoutUpdateButtons() {
        val availableUpdate = fixture.appUpdate.copy(phase = "available", latestVersion = "2.8.0")
        val store = store(fixture.copy(platform = fixture.platform.copy(supportsSelfUpdate = false), appUpdate = availableUpdate))
        val allowSelfUpdate = mutableStateOf(false)
        ui.setContent {
            KoeTheme {
                key(allowSelfUpdate.value) {
                    SettingsExtrasCards(store, availableUpdate, supportsSelfUpdate = false, allowSelfUpdate = allowSelfUpdate.value)
                }
            }
        }
        ui.onNodeWithText("由 Google Play 管理更新").assertExists()
        ui.onNodeWithText("检查更新").assertDoesNotExist()
        ui.onNodeWithText("下载更新").assertDoesNotExist()

        ui.runOnIdle { allowSelfUpdate.value = true }
        ui.onNodeWithText("由 Google Play 管理更新").assertDoesNotExist()
        ui.onNodeWithText("检查更新").assertDoesNotExist()
        ui.onNodeWithText("下载更新").assertDoesNotExist()
    }

    @Test fun deviceShowsMeasuredProgressAndOpensSyncedRecording() {
        val device = fixture.device.copy(progress = .42, storageUsedRatio = .63, files = listOf(
            DeviceFileSnapshot(1, "已同步", synced = true, recordId = detail.id),
            DeviceFileSnapshot(2, "同步中", downloading = true)))
        val store = store(fixture.copy(device = device))
        ui.setContent { KoeTheme { KoeRootScreen(store) } }
        tap("device-status-pill")
        for ((tag, expected) in listOf("transfer-progress" to .42f, "storage-progress" to .63f)) {
            assertEquals(expected, ui.onNodeWithTag(tag).fetchSemanticsNode()
                .config[SemanticsProperties.ProgressBarRangeInfo].current, .001f)
        }
        ui.onNodeWithText("42%").assertExists()
        click("查看记录")
        ui.onNodeWithText("查看记录").assertDoesNotExist()
        assertEquals(detail.id, command("select_record")["recordId"]!!.jsonPrimitive.content)
        assertTrue(ui.onNodeWithTag("android-player-bar").fetchSemanticsNode().boundsInRoot.bottom <=
            minOf(ui.onNodeWithTag("active-capture-bar").fetchSemanticsNode().boundsInRoot.top,
                ui.onNodeWithTag("live-caption-bar").fetchSemanticsNode().boundsInRoot.top))
    }

    @Test fun meetingUsesTwoIndependentColumnsAtSixHundredDp() {
        val store = store()
        val width = mutableStateOf(600.dp)
        ui.setContent { KoeTheme { LiveMinutesWorkspaceScreen(store, {}, {}, {}, {}, Modifier.width(width.value)) } }
        val left = ui.onNodeWithText("实时覆盖率").fetchSemanticsNode().boundsInRoot
        val right = ui.onNodeWithText("实时原文").fetchSemanticsNode().boundsInRoot
        assertTrue("原文应位于纪要右侧", right.left >= left.right)
        ui.runOnIdle { width.value = 599.dp }
        ui.onNode(hasScrollToIndexAction()).performScrollToNode(hasText("实时原文"))
        assertTrue(ui.onNodeWithText("实时原文").fetchSemanticsNode().boundsInRoot.left < right.left)
    }

    @Test fun duplicateSummarySectionsRenderWithoutKeyCollision() {
        val duplicated = listOf(
            SummarySnapshot("要点", "重复内容"),
            SummarySnapshot("要点", "重复内容"),
            SummarySnapshot("要点", "重复内容#2"),
        )
        val store = store(fixture.copy(detail = detail.copy(summary = duplicated, structuredMinutes = null)))
        ui.setContent { KoeTheme { RecordDetailScreen(store, detail.id) } }
        ui.onAllNodesWithText("重复内容").assertCountEquals(2)
        ui.onNodeWithText("重复内容#2").assertExists()
    }
}
