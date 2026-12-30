package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.semanticcraft.koe.core.BeanCatalogSnapshot
import com.semanticcraft.koe.core.DeviceSnapshot
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeModalSheet
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme

@Composable
internal fun DeviceFilesSection(device: DeviceSnapshot, store: HostSessionStore, onOpenRecord: (String) -> Unit) {
    val colors = KoeTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "离线录音文件 (${device.files.size})",
                color = colors.textPrimary,
                fontSize = KoeFontSizes.xs,
                fontWeight = FontWeight.SemiBold,
            )
            if (device.files.isNotEmpty()) {
                KoePrimaryButton(
                    title = "全部取回",
                    isPrimary = false,
                    enabled = !device.busy,
                    onClick = {
                        store.send(HostCommand.DeviceDownloadAll)
                        store.bridgeActions.flushBleOutbound()
                    },
                )
            }
        }

        if (device.files.isEmpty()) {
            Text(
                text = "设备内暂无待取回的离线文件。",
                color = colors.textMuted,
                fontSize = KoeFontSizes.xs,
            )
        } else {
            device.files.forEach { file ->
                Surface(
                    shape = KoeShapes.control,
                    color = colors.bgSubtle,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = file.title,
                                color = colors.textPrimary,
                                fontSize = KoeFontSizes.xs,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = TimeLabel.duration(file.durationMs),
                                color = colors.textMuted,
                                fontSize = KoeFontSizes.xs,
                                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                            )
                        }
                        if (file.synced) {
                            KoeBadge(text = "已取回", tint = colors.success)
                            file.recordId?.takeIf { it.isNotBlank() }?.let { id ->
                                KoePrimaryButton("查看记录", { onOpenRecord(id) }, Modifier.testTag("device-open-record-$id"), isPrimary = false)
                            }
                        } else {
                            KoePrimaryButton(
                                title = if (file.downloading) "取回中" else "取回",
                                isPrimary = false,
                                enabled = !file.downloading && !device.busy,
                                onClick = {
                                    store.send(HostCommand.DeviceDownload(file.id))
                                    store.bridgeActions.flushBleOutbound()
                                },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
internal fun DeviceHistorySheet(history: BeanCatalogSnapshot, onDismiss: () -> Unit, onOpenRecord: (String) -> Unit) {
    val colors = KoeTheme.colors
    KoeModalSheet(onDismissRequest = onDismiss, scrollContent = false) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            WorkspaceTitle("历史清单 ${history.knownCount} 条", Modifier.weight(1f))
            KoePrimaryButton("返回", onDismiss, isPrimary = false)
        }
        LazyColumn(
            modifier = Modifier.weight(1f, fill = false).fillMaxWidth().testTag("device-history-list"),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item {
                val check = if (history.current) "本次核对" else "上次核对"
                Text("$check · ${TimeLabel.date(history.lastCheckedEpochSec)}", color = colors.textSecondary, fontSize = KoeFontSizes.sm)
                Text(
                    "未列出 ${history.notListedCount} 条，其中 ${history.neverSavedCount} 条未曾保存到本机。未列出不代表录音已删除。",
                    color = colors.textSecondary, fontSize = KoeFontSizes.xs,
                )
            }
            items(history.entries, key = { it.id }) { entry ->
                HorizontalDivider(color = colors.border)
                Row(
                    modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text(
                            "录音 ${entry.id}", color = colors.textPrimary, fontSize = KoeFontSizes.sm,
                            style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                        )
                        Text(entry.status, color = colors.textPrimary, fontSize = KoeFontSizes.sm,
                            fontWeight = if (entry.listed) FontWeight.Normal else FontWeight.SemiBold)
                        Text(
                            "${TimeLabel.duration(entry.durationMs)} · 上次见到 ${TimeLabel.date(entry.lastSeenEpochSec)}",
                            color = colors.textSecondary, fontSize = KoeFontSizes.xs,
                            style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                        )
                    }
                    entry.recordId?.takeIf { it.isNotBlank() }?.let { id ->
                        KoePrimaryButton("查看记录", { onOpenRecord(id) }, isPrimary = false)
                    }
                }
            }
        }
    }
}

internal val DeviceSnapshot.showTransferProgress: Boolean
    get() = connected && ((busy && transferPhase == "pulling_offline") || files.any { it.downloading })

@Composable
internal fun DeviceTransferProgress(device: DeviceSnapshot) {
    val active = device.files.firstOrNull { it.downloading }
    val ratio = device.progress.coerceIn(0.0, 1.0).toFloat()
    val duration = active?.durationMs?.takeIf { it > 0 }?.let { " · ${TimeLabel.duration(it)}" }.orEmpty()
    val colors = KoeTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            Text(
                text = "正在取回录音$duration",
                modifier = Modifier.weight(1f),
                color = colors.textPrimary,
                fontWeight = FontWeight.SemiBold,
                fontSize = KoeFontSizes.sm,
            )
            Text(
                text = if (ratio < .01f) "不足 1%" else "${(ratio * 100).toInt()}%",
                color = colors.textPrimary,
                fontSize = KoeFontSizes.sm,
                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
            )
        }
        DeviceProgress(ratio, "transfer-progress")
        Text("请让录音豆靠近手机。取回后可在「记录」中查看。", color = colors.textSecondary, fontSize = KoeFontSizes.xs)
    }
}

@Composable
internal fun DeviceProgress(ratio: Float, tag: String) {
    val colors = KoeTheme.colors
    LinearProgressIndicator(
        progress = { ratio.coerceIn(0f, 1f) },
        color = colors.brand,
        trackColor = colors.surfaceContainerHigh,
        modifier = Modifier.fillMaxWidth().testTag(tag),
    )
}
