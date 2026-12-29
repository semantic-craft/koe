package com.semanticcraft.koe.ui

import android.content.Context
import android.content.Intent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.InboxSyncSnapshot
import com.semanticcraft.koe.platform.TextInboxSyncBridge
import com.semanticcraft.koe.ui.screens.SettingsSheet
import com.semanticcraft.koe.ui.theme.KoeTheme
import java.nio.charset.StandardCharsets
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
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w412dp-h915dp-xhdpi")
class InboxRetentionSettingsUiTest {
    @get:Rule
    val composeRule = createRobolectricComposeRule()

    private fun settingsInboxBridge(initial: HostSnapshot) = KoeComposeUiTest.FakeUiBridgeClient(initial) { current, obj ->
        val prev = current.inboxSync
        when (obj["type"]?.jsonPrimitive?.content) {
            "set_local_audio_retention_days" -> current.copy(
                generation = current.generation + 1L,
                inboxSync = prev.copy(localAudioRetentionDays = obj["days"]?.jsonPrimitive?.int ?: prev.localAudioRetentionDays),
            )
            "configure_inbox_sync" -> current.copy(
                generation = current.generation + 1L,
                inboxSync = prev.copy(
                    enabled = obj["enabled"]?.jsonPrimitive?.boolean ?: prev.enabled,
                    inboxDir = obj["inboxDir"]?.jsonPrimitive?.content ?: prev.inboxDir,
                ),
            )
            else -> current.copy(generation = current.generation + 1L)
        }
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

        val bridge = settingsInboxBridge(fixture)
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
    fun syncNowPollsConfiguredInboxAndRestoreSavesCloudHybridDefaults() {
        val fixture = loadRichFixture()
        val bridge = settingsInboxBridge(fixture.copy(
            speech = fixture.speech.copy(engine = "native"),
            provider = fixture.provider.copy(asrProvider = "doubao", qwenWorkspaceId = "custom", enableThinking = true),
        ))
        val store = HostSessionStore("/tmp/koe-settings-inbox-ui", bridge = bridge)
        composeRule.setContent { KoeTheme { SettingsSheet(store, {}) } }
        fun tap(tag: String) {
            composeRule.onNodeWithTag(tag).performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
            composeRule.waitForIdle()
        }
        tap("settings-inbox-sync-now")
        tap("settings-restore-official-defaults")
        assertEquals(listOf("poll_inbox_sync", "configure_speech", "configure_provider"),
            bridge.dispatchedCommands.map { it["type"]!!.jsonPrimitive.content })
        assertEquals("cloud", bridge.dispatchedCommands[1]["engine"]!!.jsonPrimitive.content)
        val saved = bridge.dispatchedCommands.last()
        assertEquals("qwen", saved["asrProvider"]!!.jsonPrimitive.content)
        assertEquals("deepseek", saved["llmProvider"]!!.jsonPrimitive.content)
        assertEquals(fixture.provider.effectiveCatalog.defaultQwenAsrModel, saved["asrModel"]!!.jsonPrimitive.content)
        assertEquals(fixture.provider.effectiveCatalog.defaultDeepseekLlmModel, saved["model"]!!.jsonPrimitive.content)
        assertEquals("", saved["qwenWorkspaceId"]!!.jsonPrimitive.content)
        assertEquals(false, saved["enableThinking"]!!.jsonPrimitive.boolean)
        tap("settings-inbox-sync-toggle")
        composeRule.onNodeWithTag("settings-inbox-sync-now").assertDoesNotExist()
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
        val bridge = settingsInboxBridge(snapshot)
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

        assertTrue(bridge.dispatchedCommands.none {
            it["type"]?.jsonPrimitive?.content == "configure_inbox_sync"
        })
        assertEquals(Intent.ACTION_OPEN_DOCUMENT_TREE, shadowOf(composeRule.activity).nextStartedActivity.action)
        composeRule.onNodeWithTag("settings-inbox-sync-now").assertDoesNotExist()
    }
}
