package com.semanticcraft.koe.ui

import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import com.semanticcraft.koe.core.DeviceFileSnapshot
import com.semanticcraft.koe.core.DeviceGuideSnapshot
import com.semanticcraft.koe.core.DeviceSnapshot
import com.semanticcraft.koe.core.HostBridgeActions
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.PlaybackLaneSnapshot
import com.semanticcraft.koe.ui.screens.KoeRootScreen
import com.semanticcraft.koe.ui.screens.RecordsScreen
import com.semanticcraft.koe.ui.screens.RecordDetailScreen
import com.semanticcraft.koe.ui.screens.DeviceSheet
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w412dp-h915dp-xhdpi")
class DeviceSheetBleActionsTest {
    @get:Rule
    val composeRule = createRobolectricComposeRule()

    private fun RecordingBridgeClient(initial: HostSnapshot) = KoeComposeUiTest.FakeUiBridgeClient(initial)

    private fun KoeComposeUiTest.FakeUiBridgeClient.dispatchedTypes() =
        dispatchedCommands.mapNotNull { it["type"]?.jsonPrimitive?.content }

    private fun KoeComposeUiTest.FakeUiBridgeClient.selectedLanes() =
        dispatchedCommands.mapNotNull { it["lane"]?.jsonPrimitive?.content }

    @Test
    fun disconnectedShowsOneVisibleConnectActionAndHandoffHelp() {
        val bridge = RecordingBridgeClient(
            HostSnapshot.empty.copy(
                generation = 1L,
                device = DeviceSnapshot.empty.copy(connected = false, busy = false),
            ),
        )
        val store = HostSessionStore(workspacePath = "/tmp/koe-device-sheet-test", bridge = bridge)
        var scanRequests = 0
        store.bridgeActions = HostBridgeActions(requestBleScan = { scanRequests += 1 })

        composeRule.setContent {
            KoeTheme {
                DeviceSheet(store = store, onDismiss = {})
            }
        }

        composeRule.onNodeWithText("当前 Android 连接").assertDoesNotExist()
        composeRule.onNodeWithText("切回手机", substring = true).assertIsDisplayed()
        composeRule.onNodeWithText("附近的设备", substring = true).assertIsDisplayed()
        composeRule.onNodeWithTag("device-rescan-button").assertDoesNotExist()
        composeRule.onNodeWithTag("device-connect-button")
            .assertIsDisplayed()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        assertTrue("device_open_guide" in bridge.dispatchedTypes())
        assertEquals(1, scanRequests)
    }

    @Test
    fun unauthenticatedLinkShowsRuntimeReasonInsteadOfSuccessOrAnotherScan() {
        val device = DeviceSnapshot.empty.copy(
            connected = false, phase = "connected", state = "已连接", statusDetail = "录音豆未完成设备认证",
        )
        val store = HostSessionStore("/tmp/koe-auth", RecordingBridgeClient(
            HostSnapshot.empty.copy(generation = 1, device = device),
        ))
        composeRule.setContent { KoeTheme { KoeRootScreen(store) } }
        composeRule.onNodeWithText("录音豆连接未完成").assertIsDisplayed().performClick()
        composeRule.onNodeWithText(device.statusDetail).assertIsDisplayed()
        composeRule.onNodeWithText("已连接").assertDoesNotExist()
        composeRule.onNodeWithTag("device-connect-button").assertDoesNotExist()
        composeRule.onNodeWithTag("device-control-release").assertIsDisplayed()
    }

    @Test
    fun interruptedDownloadAllowsReconnectButScanningDoesNotStartTwice() {
        val snapshot = HostSnapshot.empty.copy(generation = 1, device = DeviceSnapshot.empty.copy(
            busy = true, transferPhase = "suspended", progress = .35,
        ))
        val store = HostSessionStore("/tmp/koe-reconnect", RecordingBridgeClient(snapshot), allowDebugFixture = true)
        composeRule.setContent { KoeTheme { DeviceSheet(store, {}) } }
        composeRule.onNodeWithText("重新连接").assertIsDisplayed().assertIsEnabled()
        composeRule.onNodeWithTag("transfer-progress").assertDoesNotExist()
        val scanning = snapshot.copy(generation = 2, device = snapshot.device.copy(
            phase = "scanning", state = "正在查找录音豆",
        ))
        composeRule.runOnIdle {
            assertTrue(store.loadDebugSnapshotFixtureJson(HostJson.json.encodeToString(HostSnapshot.serializer(), scanning)))
        }
        composeRule.onNodeWithTag("device-connect-button").assertIsNotEnabled()
        composeRule.onNodeWithText("已连接").assertDoesNotExist()
    }

    @Test
    fun firstTransferReplacesEmptyLibraryHintUntilTheDeviceDisconnects() {
        val snapshot = HostSnapshot.empty.copy(generation = 1, device = DeviceSnapshot.empty.copy(
            connected = true, phase = "connected", busy = true, transferPhase = "pulling_offline",
            progress = .0001,
        ))
        val store = HostSessionStore("/tmp/koe-first-record", RecordingBridgeClient(snapshot), allowDebugFixture = true)
        composeRule.setContent { KoeTheme { RecordsScreen(store, {}) } }
        composeRule.onNodeWithText("不足 1%").assertIsDisplayed()
        composeRule.onNodeWithText("暂无匹配记录").assertDoesNotExist()
        val offline = snapshot.copy(generation = 2, device = snapshot.device.copy(
            connected = false, phase = "disconnected", transferPhase = "suspended",
        ))
        composeRule.runOnIdle {
            assertTrue(store.loadDebugSnapshotFixtureJson(HostJson.json.encodeToString(HostSnapshot.serializer(), offline)))
        }
        composeRule.onNodeWithText("不足 1%").assertDoesNotExist()
        composeRule.onNodeWithText("暂无匹配记录").assertIsDisplayed()
    }

    @Test
    fun connectedWithNoCloudServiceCanOpenSettingsWithoutStartingTranscription() {
        val snapshot = HostSnapshot.empty.copy(
            generation = 1,
            device = DeviceSnapshot.empty.copy(connected = true, phase = "connected", state = "已连接"),
            speech = HostSnapshot.empty.speech.copy(engine = "cloud"),
        )
        val bridge = RecordingBridgeClient(snapshot)
        val store = HostSessionStore("/tmp/koe-bean-service", bridge)
        composeRule.setContent { KoeTheme { KoeRootScreen(store) } }
        composeRule.onNodeWithTag("device-status-pill").performClick()
        composeRule.onNodeWithText("已连接").assertIsDisplayed()
        composeRule.onNodeWithText("云端转写尚未配置", substring = true).assertIsDisplayed()
        composeRule.onNodeWithText("去设置").performSemanticsAction(SemanticsActions.OnClick)
        composeRule.onNodeWithTag("settings-sheet-close").assertIsDisplayed()
        composeRule.onNodeWithTag("settings-speech-cloud").assertExists()
        composeRule.onNodeWithTag("device-sheet-close").assertDoesNotExist()
        assertFalse(bridge.dispatchedTypes().any { it.contains("transcribe") || it.contains("configure") })
    }

    @Test
    fun activeDownloadShowsConnectionAndFileBeforeTheCatalog() {
        val device = DeviceSnapshot.empty.copy(
            connected = true, phase = "connected", state = "已连接", busy = true,
            transferPhase = "pulling_offline", progress = .42,
            files = List(91) { DeviceFileSnapshot(it + 1L, "录音 $it") } +
                DeviceFileSnapshot(92, "末尾的录音", durationMs = 3_548_320, downloading = true),
        )
        val store = HostSessionStore("/tmp/koe-bean-transfer", RecordingBridgeClient(
            HostSnapshot.empty.copy(generation = 1, device = device),
        ))
        composeRule.setContent { KoeTheme { DeviceSheet(store, {}) } }
        composeRule.onNodeWithText("已连接").assertIsDisplayed()
        composeRule.onNodeWithText("正在取回录音 · 59:08").assertIsDisplayed()
        composeRule.onNodeWithText("42%").assertIsDisplayed()
        composeRule.onNodeWithTag("device-connect-button").assertDoesNotExist()
    }

    @Test
    fun connectGuidePrimaryButtonRequestsBleScanInsteadOfOnboardingNext() {
        val connectGuide = DeviceGuideSnapshot(
            mode = "connect_guide",
            step = 0,
            totalSteps = 2,
            title = "连接 Soundcore Work",
            subtitle = "将麦克风放入充电仓，短按充电仓下方按钮完成连接",
            primaryLabel = "开始扫描录音豆",
        )
        val bridge = RecordingBridgeClient(
            HostSnapshot.empty.copy(
                generation = 1L,
                device = DeviceSnapshot.empty.copy(connected = false, guide = connectGuide),
            ),
        )
        val store = HostSessionStore(workspacePath = "/tmp/koe-device-guide-connect", bridge = bridge)
        var scanRequests = 0
        store.bridgeActions = HostBridgeActions(requestBleScan = { scanRequests += 1 })

        composeRule.setContent {
            KoeTheme {
                DeviceSheet(store = store, onDismiss = {})
            }
        }

        composeRule.onNodeWithTag("device-connect-button").assertDoesNotExist()
        composeRule.onNode(hasAnyAncestor(isDialog()) and hasText("开始扫描录音豆"))
            .performScrollTo()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        assertEquals(1, scanRequests)
        assertFalse("device_onboarding_next" in bridge.dispatchedTypes())
    }

    @Test
    fun onboardingGuidePrimaryButtonDispatchesOnboardingNext() {
        val onboardingGuide = DeviceGuideSnapshot(
            mode = "onboarding",
            step = 1,
            totalSteps = 3,
            title = "设备已连接",
            subtitle = "查看使用步骤",
            primaryLabel = "下一步引导",
        )
        val bridge = RecordingBridgeClient(
            HostSnapshot.empty.copy(
                generation = 1L,
                device = DeviceSnapshot.empty.copy(connected = true, guide = onboardingGuide),
            ),
        )
        val store = HostSessionStore(workspacePath = "/tmp/koe-device-guide-onboarding", bridge = bridge)
        var scanRequests = 0
        store.bridgeActions = HostBridgeActions(requestBleScan = { scanRequests += 1 })

        composeRule.setContent {
            KoeTheme {
                DeviceSheet(store = store, onDismiss = {})
            }
        }

        composeRule.onNode(hasText("连接引导  2 / 3")).performScrollTo().assertIsDisplayed()
        composeRule.onNode(hasAnyAncestor(isDialog()) and hasText("下一步引导"))
            .performScrollTo()
            .performSemanticsAction(SemanticsActions.OnClick)
        composeRule.waitForIdle()

        assertEquals(0, scanRequests)
        assertTrue("device_onboarding_next" in bridge.dispatchedTypes())
    }

    @Test
    fun djiPickerIsFoldedUntilRequested() {
        val store = HostSessionStore("/tmp/koe-dji-sheet", RecordingBridgeClient(HostSnapshot.empty.copy(generation = 1)))
        composeRule.setContent { KoeTheme { DeviceSheet(store, {}) } }
        composeRule.onNodeWithTag("dji-select").assertDoesNotExist()
        composeRule.onNodeWithTag("dji-case").performScrollTo().performSemanticsAction(SemanticsActions.OnClick)
        composeRule.onNodeWithTag("dji-select").performScrollTo().assertIsDisplayed()
            .performSemanticsAction(SemanticsActions.OnClick)
        val intent = org.robolectric.Shadows.shadowOf(composeRule.activity).nextStartedActivityForResult.intent
        assertEquals(android.content.Intent.ACTION_OPEN_DOCUMENT_TREE, intent.action)
        assertEquals(0, intent.flags and android.content.Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        assertTrue(intent.flags and android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION != 0)
    }

    @Test
    fun djiDetailButtonsSelectTransmitterAndBackup() {
        val lanes = listOf("dji_tx1", "dji_tx2", "dji_backup_tx1")
        val fixture = HostJson.json.decodeFromString<HostSnapshot>(
            checkNotNull(javaClass.getResource("/android-rich-snapshot.json")).readText(),
        )
        val recordId = requireNotNull(fixture.detail).id
        val playback = fixture.playback.copy(recordId = recordId, lanes = lanes.map { PlaybackLaneSnapshot(it) })
        val bridge = RecordingBridgeClient(fixture.copy(playback = playback))
        val store = HostSessionStore("/tmp/koe-dji-play", bridge)
        composeRule.setContent { KoeTheme { RecordDetailScreen(store, recordId) } }
        for (id in lanes) {
            composeRule.onNodeWithTag("lane-$id").performSemanticsAction(SemanticsActions.OnClick)
        }
        assertEquals(3, bridge.dispatchedTypes().count { it == "select_playback_lane" })
        assertEquals(lanes, bridge.selectedLanes())
    }
}
