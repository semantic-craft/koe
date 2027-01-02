package com.semanticcraft.koe.core

import com.semanticcraft.koe.KoeApplication
import com.semanticcraft.koe.ui.KoeComposeUiTest.FakeUiBridgeClient
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HostSessionStoreTest {
    @Test fun durationPreservesAsciiPaddingAndUnboundedMinutes() {
        for (ms in listOf(Long.MIN_VALUE, -1L, 0L, 9_999L, 60_000L, 5_999_999L, 6_000_000L, Long.MAX_VALUE)) {
            val seconds = ms.coerceAtLeast(0L) / 1000
            assertEquals(String.format(java.util.Locale.US, "%02d:%02d", seconds / 60, seconds % 60), TimeLabel.duration(ms))
        }
    }

    @Test fun meetingProgressScansEachLiveTranscriptOnceAndRefreshesOnReplacement() {
        var reads = 0
        fun meeting(generation: Long, endMs: Long): HostSnapshot {
            val lines = object : AbstractList<SegmentSnapshot>() {
                override val size = 3
                override fun get(index: Int): SegmentSnapshot {
                    reads++
                    return SegmentSnapshot("S$index", "原文", endMs = if (index == 1) endMs else 10L)
                }
            }
            return HostSnapshot(
                generation = generation,
                microphone = MicrophoneSnapshot("r", "s", "mic", "input", lanes = mapOf("mic" to CaptureLaneSnapshot())),
                activeCapture = ActiveCaptureSnapshot(CaptureMode.MEETING, "recording", "mic"),
                workspaces = ModeWorkspacesSnapshot(liveMinutes = LiveMinutesWorkspaceSnapshot(
                    isActive = true, activeRecordId = "r", selectedRecordId = "r",
                    coverage = MeetingCoverageSnapshot(), segments = lines,
                )),
            )
        }
        var snapshot = meeting(1L, 320L)
        val bridge = object : HostBridgeClient by FakeUiBridgeClient() {
            override fun sessionIngestPcm(
                handle: Long, recordId: String, sessionId: String, lane: String, sequence: Long, epoch: Long,
                capturedStartNs: Long?, samples: ShortArray, sampleCount: Int, lastProjectedNowSec: Long, nowEpochSec: Long,
            ) = PcmIngestReceipt(sequence + 1, sequence, sequence + 1, 1000 + sequence * 64, nowEpochSec,
                0.5, PcmIngestStatus.ACCEPTED, false)
        }
        val store = HostSessionStore("/tmp/koe-meeting", bridge = bridge, snapshotDecoder = { snapshot })
        fun tick() = store.ingestMicrophonePcm("r", "s", "mic", store.currentGeneration, 0L, null, shortArrayOf(1))
        reads = 0
        repeat(4) { tick() }
        assertEquals(320L, store.liveMinutesCoverage.value?.transcribedDurationMs)
        assertEquals(3, reads)
        assertEquals(1256L, store.currentMicrophone()?.lanes?.get("mic")?.durationMs)
        snapshot = meeting(6L, 790L)
        store.refreshSnapshot()
        reads = 0
        repeat(3) { tick() }
        assertEquals(790L, store.liveMinutesCoverage.value?.transcribedDurationMs)
        assertEquals(3, reads)
    }

    private fun FakeHostBridgeClient(
        snapshotJson: String? = null,
        outboundBleBytes: ByteArray = ByteArray(0),
    ) = FakeUiBridgeClient(snapshotJsonOverride = { snapshotJson }).also {
        it.outboundBleBytes = outboundBleBytes
    }

    private fun loadRichAndroidSnapshot(): String {
        val stream = checkNotNull(javaClass.classLoader?.getResourceAsStream("android-rich-snapshot.json"))
        return stream.use { String(it.readBytes(), StandardCharsets.UTF_8) }
    }

    @Test
    fun launchDecodesOnlyTheMetadataResponse() {
        val json = loadRichAndroidSnapshot()
        var snapshots = 0
        var decodes = 0
        val bridge = FakeUiBridgeClient(snapshotJsonOverride = {
            snapshots++
            json
        })
        bridge.dispatchHandler = { _, _ -> json }
        val store = HostSessionStore(
            "/tmp/koe-launch", bridge, autoOpen = false,
            snapshotDecoder = {
                decodes++
                HostJson.json.decodeFromString(HostSnapshot.serializer(), it)
            },
        )
        val mutations = mutableListOf<Long>()
        store.onStateMutated = { mutations.add(store.currentGeneration) }

        KoeApplication.openLaunchSession(store)

        assertEquals("sync_app_metadata", bridge.dispatchedCommands.single()["type"]?.jsonPrimitive?.content)
        assertEquals(0, snapshots)
        assertEquals(1, decodes)
        assertEquals(listOf(42L), mutations)
        assertEquals("sync_app_metadata", store.recentTraceEntries().single().name)
    }

    @Test
    fun initialEventRefreshesOnceWhenResponseIsMissingMalformedOrStale() {
        val json = loadRichAndroidSnapshot()
        val stale = json.replace("\"generation\": 42,", "\"generation\": 40,")
        for (response in listOf(null, "{", stale)) {
            val refreshTimes = mutableListOf<Long>()
            val fake = FakeUiBridgeClient()
            fake.dispatchHandler = { _, now ->
                assertEquals(123L, now)
                response
            }
            val bridge = object : HostBridgeClient by fake {
                override fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String {
                    refreshTimes.add(nowEpochSec)
                    return json
                }
            }
            val store = HostSessionStore("/tmp/koe-launch", bridge, autoOpen = false)
            assertTrue(store.openSession(refreshInitialSnapshot = false))
            if (response == stale) {
                assertTrue(store.applySnapshotJson(json.replace("\"generation\": 42,", "\"generation\": 41,")))
            }
            val mutations = mutableListOf<Long>()
            store.onStateMutated = { mutations.add(store.currentGeneration) }
            store.sendInitialEventOrRefreshSync(HostAdapterEvent.SyncAppMetadata("1", "2"), 123L)

            assertEquals(1, fake.dispatchedCommands.size)
            assertEquals(listOf(123L), refreshTimes)
            assertEquals(42L, store.currentGeneration)
            assertEquals(listOf(42L), mutations)
        }
    }

    @Test
    fun failedLaunchPreservesOpenErrorAndSkipsMetadata() {
        for (abiMismatch in listOf(true, false)) {
            val fake = FakeUiBridgeClient(snapshotJsonOverride = { error("unexpected snapshot") })
            val bridge = object : HostBridgeClient by fake {
                override fun apiVersion() = if (abiMismatch) -1 else HostSessionStore.EXPECTED_ABI_VERSION
                override fun sessionCreate(directory: String) = 0L
            }
            val store = HostSessionStore("/tmp/koe-launch", bridge, autoOpen = false)
            var mutations = 0
            store.onStateMutated = { mutations++ }
            KoeApplication.openLaunchSession(store)

            assertEquals(0L, store.handle)
            assertTrue(fake.dispatchedCommands.isEmpty())
            assertEquals(0, mutations)
            assertEquals(
                if (abiMismatch) "应用与数据引擎版本不一致，请重新构建应用。" else "无法打开工作区，请检查文件夹的访问权限。",
                store.nativeError,
            )
        }
    }

    @Test
    fun wholeNoteShowsItemsSourcedOnlyFromALaterPart() {
        val original = HostJson.json.decodeFromString(HostSnapshot.serializer(), loadRichAndroidSnapshot())
        val detail = requireNotNull(original.detail)
        val tail = detail.segments.first().copy(recordId = "tail", segmentId = "S1")
        val task = original.tasks.first()
        val memory = original.memories.first()
        val source = task.sources.first().copy(recordId = "tail")
        val snapshot = original.copy(
            detail = detail.copy(segments = detail.segments + tail),
            tasks = listOf(
                task.copy(id = "first", state = "accepted", sources = listOf(source.copy(recordId = detail.id))),
                task.copy(id = "last", state = "proposed", sources = listOf(source)),
                task.copy(id = "hidden", state = "dismissed", sources = listOf(source)),
                task.copy(id = "other", state = "proposed", sources = listOf(source.copy(recordId = "other"))),
            ),
            memories = listOf(memory.copy(id = "memory", state = "accepted", sources = listOf(source))),
        )
        val slice = RecordDetailSlice.from(snapshot)
        assertEquals(listOf("first", "last"), slice.recordTasks.map { it.id })
        assertEquals(listOf("memory"), slice.recordMemories.map { it.id })
        assertEquals("tail", slice.recordTasks.last().sources.single().recordId)
        assertEquals(listOf("first"), RecordDetailSlice.from(snapshot.copy(detail = detail)).recordTasks.map { it.id })
    }

    @Test
    fun parsesFullV2RustSnapshotAndPopulatesAllSlices() {
        val richJson = loadRichAndroidSnapshot()
        val bridge = FakeHostBridgeClient(snapshotJson = richJson)
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-test-workspace",
            bridge = bridge,
            allowDebugFixture = false,
            clockEpochSec = { 1_800_000_000L },
            clockEpochMs = { 1_800_000_000_000L },
        )

        assertEquals(42L, store.currentGeneration)
        assertEquals("android", store.platform.value.id)
        assertEquals("Android", store.platform.value.hostDisplayName)
        assertFalse(store.platform.value.supportsNativeSpeech)
        assertFalse(store.platform.value.supportsSystemAudio)
        assertFalse(store.platform.value.supportsSelfUpdate)
        assertEquals("Android 本机", store.platform.value.nativeSpeechLabel)

        assertEquals("today", store.navigation.value.section)
        assertEquals("rec-meeting-1", store.navigation.value.selectedRecordId)
        assertTrue(store.navigation.value.hasPlayableDetailAsset)
        assertNull(store.navigation.value.effectiveError)

        assertEquals("this_device", store.today.value.beanControlState)
        assertEquals(2, store.today.value.recordCount)
        assertEquals(1, store.today.value.proposedActionCount)
        assertTrue(store.today.value.deviceConnected)

        assertEquals(1, store.quickNoteWorkspace.value.inboxCount)
        assertEquals("2026-11-20", store.allDayWorkspace.value.selectedDate)
        assertEquals(1, store.allDayWorkspace.value.spans.size)

        // Coverage must be stripped from the low-frequency liveMinutesWorkspace slice.
        assertNull(store.liveMinutesWorkspace.value.coverage)
        assertEquals(98, store.liveMinutesCoverage.value?.transcriptPercent)
        assertEquals("grounded", store.liveMinutesCoverage.value?.consolidationStage)

        assertEquals("rec-meeting-1", store.recordDetail.value.detail?.id)
        assertEquals(1, store.recordDetail.value.recordTasks.size)
        assertEquals(1, store.recordDetail.value.recordMemories.size)
        assertEquals(2, store.records.value.size)
        assertEquals(2, store.tasks.value.size)
        assertEquals(1, store.memories.value.size)
        assertTrue(store.trashRecords.value.isEmpty())
        assertEquals(2, store.ask.value.messages.size)
        assertTrue(store.captureStudio.value.isRecordingLocked)
        assertEquals(85, store.device.value.batteryPercent)
        assertEquals(72, store.device.value.boxBatteryPercent)
        assertEquals("2.10.0", store.settings.value.appUpdate.currentVersion)
        assertEquals(12_000L, store.playback.value.positionMs)
        assertEquals(CaptureMode.MEETING, store.activeCapture.value?.mode)
        assertEquals("实时字幕", store.liveCaption.value?.status)
    }

    @Test
    fun enforcesMonotonicGenerationGateAndRejectsIncompatibleVersion() {
        val richJson = loadRichAndroidSnapshot()
        val bridge = FakeHostBridgeClient(snapshotJson = richJson)
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-test-gen",
            bridge = bridge,
            allowDebugFixture = false,
        )
        assertEquals(42L, store.currentGeneration)

        val staleJson = richJson
            .replace("\"generation\": 42,", "\"generation\": 41,")
            .replace("\"section\": \"today\",", "\"section\": \"records\",")
        assertFalse(store.applySnapshotJson(staleJson))
        assertEquals(42L, store.currentGeneration)
        assertEquals("today", store.navigation.value.section)

        val newerJson = richJson
            .replace("\"generation\": 42,", "\"generation\": 43,")
            .replace("\"section\": \"today\",", "\"section\": \"ask\",")
        assertTrue(store.applySnapshotJson(newerJson))
        assertEquals(43L, store.currentGeneration)
        assertEquals("ask", store.navigation.value.section)

        val wrongVersionJson = richJson
            .replace("\"version\": 2,", "\"version\": 3,")
            .replace("\"generation\": 42,", "\"generation\": 99,")
        assertFalse(store.applySnapshotJson(wrongVersionJson))
        assertEquals(43L, store.currentGeneration)
        assertEquals("数据引擎返回了不兼容的版本。", store.navigation.value.effectiveError)
    }

    @Test
    fun rejectsDebugSnapshotFixtureWhenAllowDebugFixtureIsFalse() {
        val richJson = loadRichAndroidSnapshot()
        val bridge = FakeHostBridgeClient()
        val releaseStore = HostSessionStore(
            workspacePath = "/tmp/koe-release",
            bridge = bridge,
            allowDebugFixture = false,
            autoOpen = false,
        )
        assertFalse(releaseStore.loadDebugSnapshotFixtureJson(richJson))
        assertEquals(0L, releaseStore.currentGeneration)
        assertTrue(releaseStore.records.value.isEmpty())

        val debugStore = HostSessionStore(
            workspacePath = "/tmp/koe-debug",
            bridge = bridge,
            allowDebugFixture = true,
            autoOpen = false,
        )
        assertTrue(debugStore.loadDebugSnapshotFixtureJson(richJson))
        assertEquals(42L, debugStore.currentGeneration)
        assertEquals(2, debugStore.records.value.size)
    }

    @Test
    fun encodesAndroidMetadataAndHostCommandsMatchingRustSchema() {
        val syncEvent = HostAdapterEvent.SyncAppMetadata(
            version = "2.10.0",
            build = "26",
            platform = "android",
            hostDisplayName = "Android",
            supportsSystemAudio = false,
            supportsSelfUpdate = false,
            nativeSpeechLabel = "Android 本机",
        )
        val syncObj = HostJson.json.parseToJsonElement(syncEvent.toJsonString()) as JsonObject
        assertEquals("sync_app_metadata", syncObj["type"]?.jsonPrimitive?.content)
        assertEquals("2.10.0", syncObj["version"]?.jsonPrimitive?.content)
        assertEquals("26", syncObj["build"]?.jsonPrimitive?.content)
        assertEquals("android", syncObj["platform"]?.jsonPrimitive?.content)
        assertEquals("Android", syncObj["hostDisplayName"]?.jsonPrimitive?.content)
        assertEquals(false, syncObj["supportsSystemAudio"]?.jsonPrimitive?.boolean)
        assertEquals(false, syncObj["supportsSelfUpdate"]?.jsonPrimitive?.boolean)
        assertEquals("Android 本机", syncObj["nativeSpeechLabel"]?.jsonPrimitive?.content)
        assertFalse(syncObj.containsKey("eventType"))

        val releaseObj = HostJson.json.parseToJsonElement(HostCommand.DeviceRelease.toJsonString()) as JsonObject
        assertEquals(setOf("type"), releaseObj.keys)
        assertEquals("device_release", releaseObj["type"]?.jsonPrimitive?.content)

        for ((decision, verb) in listOf(
            ReviewDecision.ACCEPT to "accept", ReviewDecision.DISMISS to "dismiss", ReviewDecision.RESET to "reset",
        )) {
            val command = HostCommand.ReviewItem("item", decision)
            val json = HostJson.json.parseToJsonElement(command.toJsonString()) as JsonObject
            assertEquals("review_item", json["type"]?.jsonPrimitive?.content)
            assertEquals("item", json["itemId"]?.jsonPrimitive?.content)
            assertEquals(verb, json["decision"]?.jsonPrimitive?.content)
        }

        val noteCmd = HostCommand.CreateNote(title = "闪记标题", text = "内容正文", stayOnPage = true)
        val noteObj = HostJson.json.parseToJsonElement(noteCmd.toJsonString()) as JsonObject
        assertEquals(setOf("type", "title", "text", "stayOnPage"), noteObj.keys)
        assertEquals("create_note", noteObj["type"]?.jsonPrimitive?.content)
        assertEquals("闪记标题", noteObj["title"]?.jsonPrimitive?.content)
        assertEquals("内容正文", noteObj["text"]?.jsonPrimitive?.content)
        assertEquals(true, noteObj["stayOnPage"]?.jsonPrimitive?.boolean)

        val trashObj = HostJson.json.parseToJsonElement(HostCommand.TrashRecord("rec-1").toJsonString()) as JsonObject
        assertEquals(setOf("type", "recordId"), trashObj.keys)
        assertEquals("trash_record", trashObj["type"]?.jsonPrimitive?.content)
        assertEquals("rec-1", trashObj["recordId"]?.jsonPrimitive?.content)

        val captureObj = HostJson.json.parseToJsonElement(
            HostCommand.StartCaptureMode(mode = CaptureMode.QUICK_NOTE, stayOnPage = true).toJsonString(),
        ) as JsonObject
        assertEquals("start_capture_mode", captureObj["type"]?.jsonPrimitive?.content)
        assertEquals("quick_note", captureObj["mode"]?.jsonPrimitive?.content)
        assertEquals(true, captureObj["stayOnPage"]?.jsonPrimitive?.boolean)

        val actionObj = HostJson.json.parseToJsonElement(
            HostCommand.CaptureActionCommand(action = CaptureAction.RETRY_SAVE).toJsonString(),
        ) as JsonObject
        assertEquals("capture_action", actionObj["type"]?.jsonPrimitive?.content)
        assertEquals("retry_save", actionObj["action"]?.jsonPrimitive?.content)

        assertEquals(0L, HostCommand.DeviceDownload(0L).fileId)
        assertEquals(0xFFFF_FFFFL, HostCommand.DeviceDownload(0xFFFF_FFFFL).fileId)
        for (invalidFileId in listOf(-1L, 0x1_0000_0000L)) {
            var rejected = false
            try {
                HostCommand.DeviceDownload(invalidFileId)
            } catch (_: IllegalArgumentException) {
                rejected = true
            }
            assertTrue("DeviceDownload must reject out-of-range fileId $invalidFileId", rejected)
        }
    }

    @Test
    fun traceRingBufferCapsAt20EntriesAndNeverLeaksSecretsOrTranscripts() {
        val richJson = loadRichAndroidSnapshot()
        val bridge = FakeHostBridgeClient(snapshotJson = richJson)
        var tickMs = 1_800_000_000_000L
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-trace",
            bridge = bridge,
            allowDebugFixture = true,
            clockEpochSec = { 1_800_000_000L },
            clockEpochMs = {
                tickMs += 10L
                tickMs
            },
        )

        val qwenSecret = "sk-qwen-never-leak-123456"
        val deepseekSecret = "sk-deepseek-never-leak-654321"
        val sensitiveTitle = "绝密项目复盘"
        val sensitiveBody = "这是绝密会议逐字稿正文内容"

        repeat(22) { index ->
            store.send(HostCommand.Navigate(if (index % 2 == 0) "today" else "records"))
        }
        store.send(
            HostCommand.ConfigureProvider(
                apiKey = qwenSecret,
                deepseekApiKey = deepseekSecret,
                model = "deepseek-flash",
            ),
        )
        store.send(HostCommand.CreateNote(title = sensitiveTitle, text = sensitiveBody, stayOnPage = true))

        val entries = store.recentTraceEntries()
        assertEquals(20, entries.size)
        assertEquals("configure_provider", entries[entries.size - 2].name)
        assertEquals("create_note", entries.last().name)

        val traceJson = store.exportTraceJson()
        val decoded = HostJson.json.decodeFromString(ListSerializer(HostTraceEntry.serializer()), traceJson)
        assertEquals(20, decoded.size)

        val tempDir = Files.createTempDirectory("koe-trace-test").toFile()
        try {
            val outFile = File(tempDir, "host-trace.json")
            assertTrue(store.writeTraceAtomically(outFile))
            val fileText = outFile.readText(StandardCharsets.UTF_8)
            assertEquals(traceJson, fileText)
            for (forbidden in listOf(
                qwenSecret,
                deepseekSecret,
                sensitiveTitle,
                sensitiveBody,
                "Android 架构同步会",
            )) {
                assertFalse("trace must not contain $forbidden", traceJson.contains(forbidden))
                assertFalse("trace file must not contain $forbidden", fileText.contains(forbidden))
            }
        } finally {
            tempDir.deleteRecursively()
        }
    }

    @Test
    fun drainsLengthPrefixedBleFramesAndFormatsTimeLabels() {
        val frame1 = byteArrayOf(0x01, 0x02, 0x03)
        val frame2 = byteArrayOf(0x0A, 0x0B)
        val packed = ByteBuffer.allocate(4 + frame1.size + 4 + frame2.size)
            .order(ByteOrder.LITTLE_ENDIAN)
            .putInt(frame1.size)
            .put(frame1)
            .putInt(frame2.size)
            .put(frame2)
            .array()

        val bridge = FakeHostBridgeClient(
            snapshotJson = loadRichAndroidSnapshot(),
            outboundBleBytes = packed,
        )
        val store = HostSessionStore(workspacePath = "/tmp/koe-ble", bridge = bridge)
        val drained = store.drainOutboundBleFrames()
        assertEquals(2, drained.size)
        assertNotNull(drained[0])
        assertTrue(frame1.contentEquals(drained[0]))
        assertTrue(frame2.contentEquals(drained[1]))

        assertEquals("00:00", TimeLabel.duration(0L))
        assertEquals("00:42", TimeLabel.duration(42_000L))
        assertEquals("03:05", TimeLabel.duration(185_000L))
    }

    @Test
    fun performCaptureActionRoutesResumeToBridgeAndFlushesBleForOtherActions() {
        val fixture = HostJson.json.decodeFromString(HostSnapshot.serializer(), loadRichAndroidSnapshot())
        val microphoneCapture = fixture.copy(capture = fixture.capture.copy(activeSource = "system_default"))
        val bridge = FakeHostBridgeClient(snapshotJson = HostJson.json.encodeToString(HostSnapshot.serializer(), microphoneCapture))
        val store = HostSessionStore(workspacePath = "/tmp/koe-capture-routing", bridge = bridge)
        var resumeCount = 0
        var flushCount = 0
        store.bridgeActions = HostBridgeActions(
            resumeMicrophone = { resumeCount += 1 },
            flushBleOutbound = { flushCount += 1 },
        )

        store.performCaptureAction(CaptureAction.RESUME)

        assertEquals(1, resumeCount)
        assertEquals(0, flushCount)
        assertTrue(bridge.dispatchedCommands.isEmpty())

        store.performCaptureAction(CaptureAction.PAUSE)
        store.performCaptureAction(CaptureAction.END)
        store.startCapture(CaptureMode.MEETING, stayOnPage = true)
        store.toggleModeSession(
            ModePickerCardSnapshot(
                id = "quick_note",
                mode = "quick_note",
                title = "随心闪记",
                subtitle = "快速留下一段想法",
                isSessionActive = false,
            ),
        )
        store.toggleModeSession(
            ModePickerCardSnapshot(
                id = "quick_note",
                mode = "quick_note",
                title = "随心闪记",
                subtitle = "快速留下一段想法",
                isSessionActive = true,
            ),
        )

        assertEquals(1, resumeCount)
        assertEquals(5, flushCount)
        val parsed = bridge.dispatchedCommands
        assertEquals(5, parsed.size)
        assertEquals("capture_action", parsed[0]["type"]?.jsonPrimitive?.content)
        assertEquals("pause", parsed[0]["action"]?.jsonPrimitive?.content)
        assertEquals("capture_action", parsed[1]["type"]?.jsonPrimitive?.content)
        assertEquals("end", parsed[1]["action"]?.jsonPrimitive?.content)
        assertEquals("start_capture_mode", parsed[2]["type"]?.jsonPrimitive?.content)
        assertEquals("meeting", parsed[2]["mode"]?.jsonPrimitive?.content)
        assertEquals(true, parsed[2]["stayOnPage"]?.jsonPrimitive?.boolean)
        assertEquals("start_capture_mode", parsed[3]["type"]?.jsonPrimitive?.content)
        assertEquals("quick_note", parsed[3]["mode"]?.jsonPrimitive?.content)
        assertEquals("capture_action", parsed[4]["type"]?.jsonPrimitive?.content)
        assertEquals("end", parsed[4]["action"]?.jsonPrimitive?.content)
    }

    @Test
    fun backgroundCommandExecutorRunsOffCallerThreadInFifoOrderWithoutDeadlock() {
        val callerThread = Thread.currentThread()
        val observedThreads = java.util.Collections.synchronizedList(mutableListOf<Thread>())
        val observedSections = java.util.Collections.synchronizedList(mutableListOf<String>())
        var generation = 1L
        val releaseFirst = java.util.concurrent.CountDownLatch(1)
        val allDispatched = java.util.concurrent.CountDownLatch(4)
        val bridge = FakeHostBridgeClient(
            snapshotJson = HostJson.json.encodeToString(HostSnapshot.serializer(), HostSnapshot.empty.copy(generation = 1L)),
        )
        bridge.dispatchHandler = { commandJson, _ ->
            observedThreads.add(Thread.currentThread())
            val obj = HostJson.json.parseToJsonElement(commandJson) as JsonObject
            val section = obj["section"]?.jsonPrimitive?.content ?: "other"
            if (section == "today") {
                releaseFirst.await(2, java.util.concurrent.TimeUnit.SECONDS)
            }
            observedSections.add(section)
            generation += 1L
            allDispatched.countDown()
            HostJson.json.encodeToString(
                HostSnapshot.serializer(),
                HostSnapshot.empty.copy(generation = generation, section = section),
            )
        }
        val executor = java.util.concurrent.Executors.newSingleThreadExecutor { runnable ->
            Thread(runnable, "koe-test-host-session").apply { isDaemon = true }
        }
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-bg-cmd",
            bridge = bridge,
            commandExecutor = executor,
        )
        var triggeredReentrant = false
        store.onSnapshotChanged = { snap ->
            if (snap.section == "records" && !triggeredReentrant) {
                triggeredReentrant = true
                store.send(HostCommand.Navigate("ask"))
            }
        }
        try {
            val asyncError = runBlocking {
                store.send(HostCommand.Navigate("today"))
                store.send(HostCommand.Navigate("records"))
                val tasksError = async(start = CoroutineStart.UNDISPATCHED) {
                    store.sendReturningErrorAsync(HostCommand.Navigate("tasks"))
                }
                releaseFirst.countDown()
                tasksError.await()
            }
            assertNull(asyncError)
            assertTrue("expected all FIFO and re-entrant commands to finish", allDispatched.await(2, java.util.concurrent.TimeUnit.SECONDS))
            assertEquals(listOf("today", "records", "tasks", "ask"), observedSections)
            assertTrue("commands must run off caller thread", observedThreads.all { it !== callerThread })
        } finally {
            releaseFirst.countDown()
            store.shutdown()
            executor.shutdownNow()
        }
    }

    @Test
    fun exportDiagnosticsBundleComposesRustHostLogsAndTraceAndFormatsFilename() {
        KoeLogger.clearForTests()
        val bridge = FakeHostBridgeClient(
            snapshotJson = HostJson.json.encodeToString(HostSnapshot.serializer(), HostSnapshot.empty.copy(generation = 5L)),
        )
        bridge.diagnosticsJson = """{"bundleVersion":1,"doctor":{"runtimeState":{"generation":5}},"flightRecorder":{"entries":[]}}"""
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-diag-compose",
            bridge = bridge,
            clockEpochSec = { 1_800_300_000L },
            clockEpochMs = { 1_800_300_000_000L },
        )
        try {
            KoeLogger.i("KoeSession", "diag_probe", "apiKey=sk-secret-unit-123")
            val json = store.exportDiagnosticsBundleJson(nowEpochSec = 1_800_300_010L)
            assertFalse(json.contains("sk-secret-unit-123"))
            assertEquals("koe-diagnostics-1800300010.json", diagnosticsBundleFilename(1_800_300_010L))

            val parsed = HostJson.json.parseToJsonElement(json) as JsonObject
            val rust = parsed["rust"] as JsonObject
            assertEquals(1, rust["bundleVersion"]?.jsonPrimitive?.content?.toInt())
            assertNotNull(parsed["hostDiagnostics"])
            assertNotNull(parsed["hostTrace"])
            assertEquals(1_800_300_010L, bridge.lastDiagnosticsEpochSec)
        } finally {
            store.shutdown()
            KoeLogger.clearForTests()
        }
    }
}
