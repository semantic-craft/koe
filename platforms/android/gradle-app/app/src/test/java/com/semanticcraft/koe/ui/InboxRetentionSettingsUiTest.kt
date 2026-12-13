package com.semanticcraft.koe.ui

import android.content.Context
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import com.semanticcraft.koe.bridge.KoeNativeBridge
import com.semanticcraft.koe.core.HostBridgeClient
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.InboxSyncSnapshot
import com.semanticcraft.koe.core.PcmIngestReceipt
import com.semanticcraft.koe.core.PcmIngestStatus
import com.semanticcraft.koe.core.PlaybackProgressReceipt
import com.semanticcraft.koe.platform.TextInboxSyncBridge
import com.semanticcraft.koe.ui.screens.SettingsSheet
import com.semanticcraft.koe.ui.theme.KoeTheme
import java.nio.charset.StandardCharsets
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w412dp-h915dp-xhdpi")
class InboxRetentionSettingsUiTest {
    @get:Rule
    val composeRule = createRobolectricComposeRule()

    private class SettingsInboxBridgeClient(
        private var currentSnapshot: HostSnapshot,
    ) : HostBridgeClient {
        val dispatchedCommands = mutableListOf<JsonObject>()

        override fun apiVersion(): Int = 2
        override fun sessionCreate(directory: String): Long = 601L
        override fun sessionCreateWithCredentials(
            directory: String,
            credentialBridge: KoeNativeBridge.CredentialBridge,
            isolated: Boolean,
        ): Long = 601L

        override fun sessionDestroy(handle: Long): Boolean = true
        override fun sessionGeneration(handle: Long): Long = currentSnapshot.generation
        override fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String =
            HostJson.json.encodeToString(HostSnapshot.serializer(), currentSnapshot)

        override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String {
            val obj = HostJson.json.parseToJsonElement(commandJson) as JsonObject
            dispatchedCommands.add(obj)
            val prev = currentSnapshot.inboxSync
            currentSnapshot = when (obj["type"]?.jsonPrimitive?.content) {
                "set_local_audio_retention_days" -> {
                    val days = obj["days"]?.jsonPrimitive?.int ?: prev.localAudioRetentionDays
                    currentSnapshot.copy(
                        generation = currentSnapshot.generation + 1L,
                        inboxSync = prev.copy(localAudioRetentionDays = days),
                    )
                }
                "configure_inbox_sync" -> {
                    val enabled = obj["enabled"]?.jsonPrimitive?.boolean ?: prev.enabled
                    val inboxDir = obj["inboxDir"]?.jsonPrimitive?.content ?: prev.inboxDir
                    currentSnapshot.copy(
                        generation = currentSnapshot.generation + 1L,
                        inboxSync = prev.copy(enabled = enabled, inboxDir = inboxDir),
                    )
                }
                else -> currentSnapshot.copy(generation = currentSnapshot.generation + 1L)
            }
            return sessionSnapshotJson(handle, nowEpochSec)
        }

        override fun sessionIngestBle(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long = currentSnapshot.generation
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
        ): PcmIngestReceipt = PcmIngestReceipt(currentSnapshot.generation, 0L, PcmIngestStatus.REJECTED)

        override fun sessionReportPlaybackProgress(
            handle: Long,
            recordId: String,
            requestId: Long,
            positionMs: Long,
            isPlaying: Boolean,
            lastProjectedNowSec: Long,
            nowEpochSec: Long,
        ): PlaybackProgressReceipt = PlaybackProgressReceipt(
            currentSnapshot.generation,
            currentSnapshot.generation,
            positionMs,
            nowEpochSec,
            isPlaying,
            true,
            false,
        )

        override fun sessionDrainBleTx(handle: Long): ByteArray = ByteArray(0)
        override fun sessionDrainLocalAsr(handle: Long): ByteArray = ByteArray(0)
        override fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long = currentSnapshot.generation
    }

    private fun loadRichFixture(): HostSnapshot {
        val stream = checkNotNull(javaClass.classLoader?.getResourceAsStream("android-rich-snapshot.json"))
        val json = stream.use { String(it.readBytes(), StandardCharsets.UTF_8) }
        return HostJson.json.decodeFromString(HostSnapshot.serializer(), json)
    }

    @Test
    fun richFixtureRendersRetentionChipsAndSafInboxControlsAndDispatchesCommands() {
        val fixture = loadRichFixture()
        assertEquals(7, fixture.inboxSync.localAudioRetentionDays)
        assertTrue(fixture.inboxSync.enabled)
        assertEquals(2L, fixture.inboxSync.exportedCount)

        val bridge = SettingsInboxBridgeClient(fixture)
        val store = HostSessionStore(workspacePath = "/tmp/koe-settings-inbox-ui", bridge = bridge)

        composeRule.setContent {
            KoeTheme {
                SettingsSheet(store = store, onDismiss = {})
            }
        }

        composeRule.onNodeWithText("本地原声与收件箱同步").performScrollTo().assertIsDisplayed()
        composeRule.onNodeWithText("已投递 2 条", substring = true).performScrollTo().assertIsDisplayed()
        composeRule.onNodeWithText("primary:KoeInbox", substring = true).performScrollTo().assertIsDisplayed()
        composeRule.onNodeWithTag("settings-inbox-pick-folder").performScrollTo().assertIsDisplayed()

        composeRule.onNodeWithTag("settings-retention-days-30")
            .performScrollTo()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        composeRule.onNodeWithTag("settings-retention-days-0")
            .performScrollTo()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        val retentionCommands = bridge.dispatchedCommands.filter {
            it["type"]?.jsonPrimitive?.content == "set_local_audio_retention_days"
        }
        assertEquals(listOf(30, 0), retentionCommands.map { it["days"]?.jsonPrimitive?.int })
        assertEquals(0, store.settings.value.inboxSync.localAudioRetentionDays)

        composeRule.onNodeWithTag("settings-inbox-sync-toggle")
            .performScrollTo()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        val toggleCmd = bridge.dispatchedCommands.last {
            it["type"]?.jsonPrimitive?.content == "configure_inbox_sync"
        }
        assertEquals(false, toggleCmd["enabled"]?.jsonPrimitive?.boolean)
        assertEquals(
            "content://com.android.externalstorage.documents/tree/primary%3AKoeInbox",
            toggleCmd["inboxDir"]?.jsonPrimitive?.content,
        )
    }

    @Test
    fun unconfiguredInboxShowsMacBleFallbackNoteAndLastError() {
        val appContext = RuntimeEnvironment.getApplication()
        appContext.getSharedPreferences(TextInboxSyncBridge.PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .clear()
            .commit()
        val snapshot = loadRichFixture().copy(
            inboxSync = InboxSyncSnapshot(
                localAudioRetentionDays = 14,
                enabled = false,
                inboxDir = null,
                exportedCount = 0L,
                lastError = "SAF 目录不可访问",
            ),
        )
        val bridge = SettingsInboxBridgeClient(snapshot)
        val store = HostSessionStore(workspacePath = "/tmp/koe-settings-inbox-fallback", bridge = bridge)

        composeRule.setContent {
            KoeTheme {
                SettingsSheet(store = store, onDismiss = {})
            }
        }

        composeRule.onNodeWithText("未选同步目录（适配 Syncthing / 网盘）；无同步目录时回 Mac 仍可蓝牙直拉录音豆原声。")
            .performScrollTo()
            .assertIsDisplayed()
        composeRule.onNodeWithText("SAF 目录不可访问")
            .performScrollTo()
            .assertIsDisplayed()

        composeRule.onNodeWithTag("settings-inbox-sync-toggle")
            .performScrollTo()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        val toggleCmd = bridge.dispatchedCommands.single {
            it["type"]?.jsonPrimitive?.content == "configure_inbox_sync"
        }
        assertEquals(true, toggleCmd["enabled"]?.jsonPrimitive?.boolean)
    }
}
