package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.DeleteOutline
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.NavigationChromeSlice
import com.semanticcraft.koe.core.UndoTrashSnapshot
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.leaves.AndroidActiveCaptureBar
import com.semanticcraft.koe.ui.leaves.AndroidLiveCaptionBar
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.coroutines.delay

@Composable
internal fun DeviceStatusPill(
    store: HostSessionStore,
    onClick: () -> Unit,
) {
    val device by store.device.collectAsStateWithLifecycle()
    val today by store.today.collectAsStateWithLifecycle()
    val connected = device.connected
    val phase = device.phase
    val batteryPercent = device.batteryPercent
    val isReleased = today.beanControlState == "released"
    val dji = today.picker?.takeIf {
        !connected && phase == "disconnected" && !isReleased && it.djiState != "disconnected"
    }
    val isBeanBadge = dji == null
    val colors = KoeTheme.colors
    val label = when {
        dji != null -> if (dji.djiBadge.startsWith("DJI")) dji.djiBadge else "DJI ${dji.djiBadge}"
        isReleased -> "录音豆 已让出"
        connected && batteryPercent != null -> "录音豆已连接 · 电量 ${batteryPercent}%"
        connected -> "录音豆已连接"
        phase == "connected" -> "录音豆连接未完成"
        device.transferPhase == "reconnecting" -> "录音豆重连中"
        phase == "scanning" -> "正在查找录音豆"
        phase != "disconnected" -> "录音豆 连接中"
        else -> "连接录音豆"
    }
    val dotColor = when {
        dji != null -> if (dji.djiBadgeTone == "warning") colors.warning else colors.success
        isReleased -> colors.textMuted
        connected -> colors.success
        phase == "disconnected" -> colors.textMuted
        else -> colors.warning
    }
    val content: @Composable () -> Unit = {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Box(modifier = Modifier.size(8.dp).clip(KoeShapes.pill).background(dotColor))
            Text(
                text = label,
                color = colors.textPrimary,
                fontSize = KoeFontSizes.xs,
                fontWeight = FontWeight.SemiBold,
                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                maxLines = 1,
            )
        }
    }

    if (isBeanBadge) {
        Surface(
            onClick = onClick,
            shape = KoeShapes.pill,
            color = colors.bgSubtle,
            border = BorderStroke(0.5.dp, colors.border),
            modifier = Modifier
                .minimumInteractiveComponentSize()
                .heightIn(min = 36.dp)
                .testTag("device-status-pill"),
            content = content,
        )
    } else {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Surface(
                shape = KoeShapes.pill,
                color = colors.bgSubtle,
                border = BorderStroke(0.5.dp, colors.border),
                modifier = Modifier
                    .heightIn(min = 36.dp)
                    .testTag("device-status-pill"),
                content = content,
            )
            Surface(
                onClick = onClick,
                shape = KoeShapes.pill,
                color = colors.bgSubtle,
                border = BorderStroke(0.5.dp, colors.border),
                modifier = Modifier
                    .minimumInteractiveComponentSize()
                    .heightIn(min = 36.dp)
                    .testTag("bean-connect-pill"),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Box(modifier = Modifier.size(8.dp).clip(KoeShapes.pill).background(colors.textMuted))
                    Text(
                        text = "连接录音豆",
                        color = colors.textPrimary,
                        fontSize = KoeFontSizes.xs,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                }
            }
        }
    }
}

@Composable
internal fun DockedBottomChrome(
    store: HostSessionStore,
    navigation: NavigationChromeSlice,
    onOpenRecord: (String) -> Unit,
    workspace: AndroidModeWorkspaceRoute?,
    compact: Boolean = false,
) {
    val colors = KoeTheme.colors
    val showCapture = navigation.activeCaptureMode != null && navigation.activeCaptureMode != workspace?.mode
    val notice = navigation.notice
    var dismissed by rememberSaveable(notice) { mutableStateOf(false) }
    val showNotice = !notice.isNullOrBlank() && !dismissed
    val hasAny = navigation.effectiveError != null || showNotice ||
        navigation.hasLiveCaption || showCapture || navigation.undoTrash != null
    if (!hasAny) return

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(colors.surface0),
    ) {
        HorizontalDivider(thickness = 0.5.dp, color = colors.border)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 4.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            navigation.effectiveError?.let { errorMessage ->
                Surface(
                    shape = KoeShapes.control,
                    color = colors.danger.copy(alpha = 0.08f),
                    border = BorderStroke(0.5.dp, colors.danger.copy(alpha = 0.35f)),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 10.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            Icons.Outlined.WarningAmber,
                            contentDescription = null,
                            tint = colors.danger,
                            modifier = Modifier.size(16.dp),
                        )
                        Text(
                            text = errorMessage,
                            color = colors.textPrimary,
                            fontSize = KoeFontSizes.xs,
                            maxLines = if (compact) 1 else 2,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            onClick = { store.clearError() },
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                        ) {
                            Text(
                                text = "知道了",
                                color = colors.danger,
                                fontSize = KoeFontSizes.xs,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }
                }
            }

            if (showNotice) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = notice.orEmpty(),
                        modifier = Modifier.weight(1f),
                        color = colors.success,
                        fontSize = KoeFontSizes.xs,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    IconButton(onClick = { dismissed = true }) {
                        Icon(Icons.Outlined.Close, contentDescription = "关闭提示", modifier = Modifier.size(18.dp))
                    }
                }
            }

            if (compact && navigation.hasLiveCaption && showCapture) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    AndroidLiveCaptionBar(store, onOpenRecord, Modifier.weight(1f), compact = true)
                    AndroidActiveCaptureBar(store, Modifier.weight(1f), workspace?.mode)
                }
            } else {
                AndroidLiveCaptionBar(store, onOpenRecord, compact = compact)
                AndroidActiveCaptureBar(store, workspaceMode = workspace?.mode)
            }
            UndoTrashBar(store = store, undo = navigation.undoTrash)
        }
    }
}

@Composable
private fun UndoTrashBar(store: HostSessionStore, undo: UndoTrashSnapshot?) {
    if (undo == null) return
    val colors = KoeTheme.colors

    LaunchedEffect(undo.recordId) {
        delay(8_000L)
        if (store.navigation.value.undoTrash?.recordId == undo.recordId) {
            store.send(HostCommand.DismissUndoTrash)
        }
    }

    Surface(
        shape = KoeShapes.control,
        color = colors.bgSubtle,
        border = BorderStroke(0.5.dp, colors.border),
        modifier = Modifier
            .fillMaxWidth()
            .testTag("undo-trash-bar"),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(Icons.Outlined.DeleteOutline, contentDescription = null, tint = colors.textSecondary, modifier = Modifier.size(16.dp))
            Text(
                text = "已移入回收站  ${undo.title}",
                color = colors.textPrimary,
                fontSize = KoeFontSizes.xs,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            KoePrimaryButton(
                title = "撤销",
                modifier = Modifier.testTag("trash-undo"),
                isPrimary = true,
                onClick = {
                    val ids = undo.effectiveRecordIds
                    if (ids.size > 1) store.send(HostCommand.BatchRestoreRecords(ids))
                    else store.send(HostCommand.RestoreRecord(undo.recordId))
                },
            )
        }
    }
}
