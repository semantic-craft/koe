package com.semanticcraft.koe.ui.screens

import android.content.ActivityNotFoundException
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.mapSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.BuildConfig
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.KoeLogger
import com.semanticcraft.koe.core.ModelSettingsDraft
import com.semanticcraft.koe.core.ProviderSnapshot
import com.semanticcraft.koe.platform.TextInboxSyncBridge
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoeFilterChip
import com.semanticcraft.koe.ui.components.KoeInfoTip
import com.semanticcraft.koe.ui.components.KoeModalSheet
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch

// Only non-secret fields belong in Android saved instance state.
private val settingsDraftSaver = mapSaver(
    save = { draft: ModelSettingsDraft ->
        mapOf(
            "qwenWorkspaceId" to draft.qwenWorkspaceId,
            "customChatEndpoint" to draft.customChatEndpoint,
            "customAsrEndpoint" to draft.customAsrEndpoint,
            "asrProvider" to draft.asrProvider,
            "qwenAsrModel" to draft.qwenAsrModel,
            "doubaoAsrModel" to draft.doubaoAsrModel,
            "llmProvider" to draft.llmProvider,
            "deepseekLlmModel" to draft.deepseekLlmModel,
            "customLlmModel" to draft.customLlmModel,
            "enableThinking" to draft.enableThinking,
        )
    },
    restore = { saved ->
        ModelSettingsDraft(
            qwenWorkspaceId = saved.getValue("qwenWorkspaceId") as String,
            customChatEndpoint = saved.getValue("customChatEndpoint") as String,
            customAsrEndpoint = saved.getValue("customAsrEndpoint") as String,
            asrProvider = saved.getValue("asrProvider") as String,
            qwenAsrModel = saved.getValue("qwenAsrModel") as String,
            doubaoAsrModel = saved["doubaoAsrModel"] as? String ?: ModelSettingsDraft().doubaoAsrModel,
            llmProvider = saved.getValue("llmProvider") as String,
            deepseekLlmModel = saved.getValue("deepseekLlmModel") as String,
            customLlmModel = saved.getValue("customLlmModel") as String,
            enableThinking = saved.getValue("enableThinking") as Boolean,
        )
    },
)

private data class ProviderModelSyncKey(
    val asrProvider: String,
    val asrModel: String,
    val llmProvider: String,
    val model: String,
    val enableThinking: Boolean,
    val qwenWorkspaceId: String,
    val asrEndpoint: String,
    val chatEndpoint: String,
)

private fun ProviderSnapshot.modelSyncKey(): ProviderModelSyncKey = ProviderModelSyncKey(
    asrProvider = asrProvider,
    asrModel = asrModel,
    llmProvider = llmProvider,
    model = model,
    enableThinking = enableThinking,
    qwenWorkspaceId = qwenWorkspaceId,
    asrEndpoint = asrEndpoint,
    chatEndpoint = chatEndpoint,
)

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun SettingsSheet(
    store: HostSessionStore,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val platform by store.platform.collectAsStateWithLifecycle()
    val settings by store.settings.collectAsStateWithLifecycle()
    val navigation by store.navigation.collectAsStateWithLifecycle()
    val provider = settings.provider
    val speech = settings.speech
    val inboxSync = settings.inboxSync
    val backup = settings.libraryBackup
    var showingBackup by rememberSaveable(backup != null) { mutableStateOf(false) }
    val context = LocalContext.current
    val colors = KoeTheme.colors
    val scope = rememberCoroutineScope()
    val pickInboxFolderLauncher = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
        if (uri != null) {
            val persisted = TextInboxSyncBridge.persistSafTreePermission(context, uri)
            store.send(HostCommand.ConfigureInboxSync(enabled = true, inboxDir = persisted))
        }
    }
    fun pickInboxFolder() {
        try {
            pickInboxFolderLauncher.launch(null)
        } catch (error: ActivityNotFoundException) {
            KoeLogger.w("KoeInboxSync", "launch_tree_picker", "no SAF picker", "activity_not_found", error)
            store.reportNativeError("系统未找到可用的目录选择器。")
        }
    }

    var draft by rememberSaveable(stateSaver = settingsDraftSaver) { mutableStateOf(ModelSettingsDraft.from(provider)) }
    val modelSyncKey = provider.modelSyncKey()
    var lastSyncedKey by remember { mutableStateOf(modelSyncKey) }
    var showSavedNotice by remember { mutableStateOf(false) }
    var saving by remember { mutableStateOf(false) }

    LaunchedEffect(modelSyncKey) {
        if (modelSyncKey != lastSyncedKey) {
            draft = draft.syncWith(provider)
            lastSyncedKey = modelSyncKey
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            draft = draft.clearingApiKeyInputs()
        }
    }

    fun updateDraft(next: ModelSettingsDraft) {
        draft = next
        showSavedNotice = false
    }

    fun saveSettings() {
        if (saving) return
        val submittedQwenKey = draft.qwenApiKey
        val submittedDeepseekKey = draft.deepseekApiKey
        val submittedDoubaoKey = draft.doubaoApiKey
        val command = draft.toConfigureProviderCommand()
        saving = true
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                if (store.sendReturningErrorAsync(command) == null) {
                    draft = draft.copy(
                        qwenApiKey = if (draft.qwenApiKey == submittedQwenKey) "" else draft.qwenApiKey,
                        deepseekApiKey = if (draft.deepseekApiKey == submittedDeepseekKey) "" else draft.deepseekApiKey,
                        doubaoApiKey = if (draft.doubaoApiKey == submittedDoubaoKey) "" else draft.doubaoApiKey,
                    )
                    showSavedNotice = true
                } else {
                    showSavedNotice = false
                }
            } finally {
                saving = false
            }
        }
    }

    val catalog = provider.effectiveCatalog
    val matchedPreset = draft.matchedPreset(speech.engine, catalog)
    fun applyPreset(id: String) {
        if (speech.engine != "cloud") store.send(HostCommand.ConfigureSpeech("cloud"))
        updateDraft(draft.applyPreset(id, catalog))
    }

    if (showingBackup && backup != null) {
        LibraryBackupSheet(store, backup, navigation.effectiveError, onDismiss = { showingBackup = false })
        return
    }
    KoeModalSheet(onDismissRequest = onDismiss, modifier = modifier) {
        Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "设置",
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.md,
                    fontWeight = FontWeight.SemiBold,
                )
                Spacer(modifier = Modifier.weight(1f))
                KoePrimaryButton(
                    title = "完成",
                    isPrimary = false,
                    onClick = onDismiss,
                    modifier = Modifier.testTag("settings-sheet-close"),
                )
            }

            navigation.effectiveError?.let { errorMessage ->
                val errorBanner = remember { BringIntoViewRequester() }
                LaunchedEffect(errorMessage) { errorBanner.bringIntoView() }
                Surface(
                    shape = KoeShapes.control,
                    color = colors.danger.copy(alpha = 0.08f),
                    border = BorderStroke(0.5.dp, colors.danger.copy(alpha = 0.35f)),
                    modifier = Modifier.fillMaxWidth().bringIntoViewRequester(errorBanner),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 10.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(Icons.Outlined.WarningAmber, contentDescription = null, tint = colors.danger, modifier = Modifier.size(16.dp))
                        Text(
                            text = errorMessage,
                            color = colors.textPrimary,
                            fontSize = KoeFontSizes.xs,
                            fontWeight = FontWeight.Medium,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            onClick = store::clearError,
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                        ) {
                            Text("知道了", color = colors.danger, fontSize = KoeFontSizes.xs, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
            }

            KoeCard {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "宿主设备配置",
                            color = colors.textPrimary,
                            fontSize = KoeFontSizes.md,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Spacer(modifier = Modifier.weight(1f))
                        KoeBadge(text = platform.hostDisplayName, tint = colors.accent)
                    }

                    SettingsKeyValueRow("平台标识", platform.id)
                    SettingsKeyValueRow("分发渠道", BuildConfig.KOE_DISTRIBUTION)
                    SettingsKeyValueRow("识别引擎", when (speech.engine) {
                        "apple_speech" -> platform.nativeSpeechLabel
                        "cloud" -> "云端识别"
                        "downloaded" -> "下载的本机模型"
                        else -> "未知引擎"
                    })

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(
                            text = "系统音频录制",
                            color = colors.textSecondary,
                            fontSize = KoeFontSizes.xs,
                        )
                        KoeInfoTip(
                            title = "Android 音频限制",
                            message = "Android 端不支持系统音频内录，请使用 Android 麦克风或 Soundcore Work 录音豆采集声音。",
                        )
                        Spacer(modifier = Modifier.weight(1f))
                        Text(
                            text = if (platform.supportsSystemAudio) "可用" else "Android 端不可用",
                            color = colors.textMuted,
                            fontSize = KoeFontSizes.xs,
                            fontWeight = FontWeight.Medium,
                        )
                    }

                    SettingsKeyValueRow(
                        "应用更新通道",
                        if (platform.supportsSelfUpdate) "GitHub 发行版更新" else "Play 商店分发",
                    )
                }
            }

            KoeCard {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(modifier = Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                        Text("本地原声与收件箱同步", color = colors.textPrimary, fontSize = KoeFontSizes.md, fontWeight = FontWeight.SemiBold)
                        Spacer(modifier = Modifier.weight(1f))
                        KoeBadge(if (inboxSync.enabled) "同步已开启" else "仅本机", tint = if (inboxSync.enabled) colors.success else colors.textMuted)
                    }
                    Text("本地原声保留天数", color = colors.textSecondary, fontSize = KoeFontSizes.xs, fontWeight = FontWeight.Medium)
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        RETENTION_DAY_OPTIONS.forEach { (days, label) ->
                            KoeFilterChip(
                                label = label,
                                selected = inboxSync.localAudioRetentionDays == days,
                                onClick = { store.send(HostCommand.SetLocalAudioRetentionDays(days)) },
                                modifier = Modifier.testTag("settings-retention-days-$days"),
                            )
                        }
                    }
                    Text(
                        "仅清理已完成转写的过期本机音频（高亮、已归档、回收站及未完成转写记录自动豁免）；转写原文与纪要永久保留，绝不触碰录音豆 58.2 GB 闪存。",
                        color = colors.textMuted,
                        fontSize = KoeFontSizes.xs,
                    )
                    HorizontalDivider(color = colors.border)
                    Row(modifier = Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("纯文字收件箱同步", color = colors.textPrimary, fontSize = KoeFontSizes.sm, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
                        Switch(
                            checked = inboxSync.enabled,
                            onCheckedChange = { enabled ->
                                val dir = inboxSync.inboxDir ?: TextInboxSyncBridge.readSavedTreeUri(context)
                                if (enabled && dir.isNullOrBlank()) pickInboxFolder()
                                else store.send(HostCommand.ConfigureInboxSync(enabled = enabled, inboxDir = dir))
                            },
                            modifier = Modifier.testTag("settings-inbox-sync-toggle"),
                            colors = SwitchDefaults.colors(
                                checkedThumbColor = Color.White,
                                checkedTrackColor = colors.brand,
                                uncheckedThumbColor = colors.textMuted,
                                uncheckedTrackColor = colors.bgSubtle,
                                uncheckedBorderColor = colors.border,
                            ),
                        )
                    }
                    val configuredDir = inboxSync.inboxDir?.takeIf { it.isNotBlank() }
                    if (configuredDir == null) {
                        Text("未选同步目录（适配 Syncthing / 网盘）；无同步目录时回 Mac 仍可蓝牙直拉录音豆原声。", color = colors.textMuted, fontSize = KoeFontSizes.xs)
                    } else {
                        Text(
                            "同步目录：${summarizeInboxDir(configuredDir)} · 已投递 ${inboxSync.exportedCount} 条",
                            color = colors.textSecondary,
                            fontSize = KoeFontSizes.xs,
                            style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                        )
                    }
                    inboxSync.lastError?.takeIf { it.isNotBlank() }?.let { syncError ->
                        Text(syncError, color = colors.danger, fontSize = KoeFontSizes.xs)
                    }
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        KoePrimaryButton("选择同步目录", ::pickInboxFolder,
                            Modifier.testTag("settings-inbox-pick-folder"), isPrimary = false)
                        if (inboxSync.enabled && configuredDir != null) {
                            KoePrimaryButton("立即同步", { store.send(HostCommand.PollInboxSync) },
                                Modifier.testTag("settings-inbox-sync-now"), isPrimary = false)
                        }
                    }
                }
            }

            if (backup != null) {
                KoePrimaryButton(
                    "整库备份与恢复", { showingBackup = true },
                    Modifier.fillMaxWidth().testTag("settings-library-backup"), isPrimary = false,
                )
            }

            KoeCard {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(modifier = Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                        Text("快捷组合", color = colors.textPrimary, fontSize = KoeFontSizes.md, fontWeight = FontWeight.SemiBold)
                        Spacer(modifier = Modifier.weight(1f))
                        KoeBadge(if (provider.configured) "已配置" else "未配置", tint = if (provider.configured) colors.success else colors.textMuted)
                    }
                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        listOf(
                            "hybrid" to "混合主力",
                            "doubao-hybrid" to "豆包 2.0 语音 + DeepSeek 文本",
                            "deepseek-full" to "纯 DeepSeek",
                        ).forEach { (id, label) ->
                            KoeFilterChip(
                                label = label,
                                selected = matchedPreset == id,
                                onClick = { applyPreset(id) },
                                modifier = Modifier.testTag("settings-preset-$id"),
                            )
                        }
                    }
                    KoePrimaryButton(
                        title = "恢复官方默认",
                        isPrimary = false,
                        enabled = !saving,
                        onClick = {
                            applyPreset("hybrid")
                            updateDraft(draft.copy(qwenWorkspaceId = "", enableThinking = false))
                            saveSettings()
                        },
                        modifier = Modifier.testTag("settings-restore-official-defaults"),
                    )
                }
            }

            SettingsExtrasCards(store, settings.appUpdate, platform.supportsSelfUpdate)

            SettingsCredentialsCard(
                provider = provider,
                draft = draft,
                onDraftChange = ::updateDraft,
                onClearCredential = { slot -> store.send(HostCommand.ClearProviderCredential(slot)) },
                onRetryCredentials = { store.send(HostCommand.RetryProviderCredentials(authorize = true)) },
                onSave = ::saveSettings,
            )

            SettingsAsrCard(
                platform = platform,
                speech = speech,
                provider = provider,
                draft = draft,
                onConfigureSpeech = { engine -> store.send(HostCommand.ConfigureSpeech(engine)) },
                onDraftChange = ::updateDraft,
                onSetMeetingAudioPolicy = { policy -> store.send(HostCommand.SetMeetingAudioPolicy(policy)) },
            )

            SettingsLlmCard(
                provider = provider,
                draft = draft,
                onDraftChange = ::updateDraft,
                onSave = ::saveSettings,
            )

            KoeCard {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    if (showSavedNotice) {
                        Text(
                            text = "已保存模型配置",
                            color = colors.success,
                            fontSize = KoeFontSizes.xs,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                    KoePrimaryButton(
                        title = "保存模型配置",
                        isPrimary = true,
                        enabled = !saving,
                        onClick = ::saveSettings,
                        modifier = Modifier
                            .fillMaxWidth()
                            .testTag("settings-save-button"),
                    )
                }
            }
        }
    }
}

@Composable
internal fun SettingsKeyValueRow(label: String, value: String) {
    val colors = KoeTheme.colors
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(
            text = label,
            color = colors.textSecondary,
            fontSize = KoeFontSizes.xs,
        )
        Spacer(modifier = Modifier.weight(1f))
        Text(
            text = value,
            color = colors.textPrimary,
            fontSize = KoeFontSizes.xs,
            fontWeight = FontWeight.Medium,
            style = TextStyle(fontFeatureSettings = KoeTabularDigits),
            textAlign = TextAlign.End,
        )
    }
}

private val RETENTION_DAY_OPTIONS = listOf(7 to "7 天", 14 to "14 天", 30 to "30 天", 90 to "90 天", 0 to "永久保留")

private fun summarizeInboxDir(rawDir: String): String {
    val decoded = Uri.decode(rawDir)
    return decoded.substringAfterLast("/tree/", decoded).ifBlank { rawDir }
}
