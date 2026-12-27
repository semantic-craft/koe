package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.BluetoothSearching
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.outlined.Mic
import androidx.compose.material.icons.outlined.Refresh
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoeModalSheet
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme

@Composable
fun DeviceSheet(
    store: HostSessionStore,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
    onOpenRecord: (String) -> Unit = {},
    onOpenSettings: () -> Unit = {},
) {
    val device by store.device.collectAsStateWithLifecycle()
    val navigation by store.navigation.collectAsStateWithLifecycle()
    val today by store.today.collectAsStateWithLifecycle()
    val colors = KoeTheme.colors
    val isReleased = today.beanControlState == "released"
    // A BLE link can exist before the recorder accepts device authentication.
    val unauthenticated = device.phase == "connected" && !device.connected

    KoeModalSheet(onDismissRequest = onDismiss, modifier = modifier) {
        Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Icon(
                        imageVector = Icons.Outlined.Mic,
                        contentDescription = null,
                        tint = colors.accent,
                        modifier = Modifier.size(18.dp),
                    )
                    Text(
                        text = device.deviceName,
                        color = colors.textPrimary,
                        fontSize = KoeFontSizes.md,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    KoeBadge(
                        text = when {
                            isReleased -> "已让出"
                            unauthenticated -> "连接未完成"
                            else -> device.state
                        },
                        modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                        tint = when {
                            isReleased -> colors.textMuted
                            device.connected -> colors.success
                            else -> colors.warning
                        },
                    )
                }
                KoePrimaryButton(
                    title = "完成",
                    isPrimary = false,
                    onClick = onDismiss,
                    modifier = Modifier.testTag("device-sheet-close"),
                )
            }

            navigation.effectiveError?.let { message ->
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
                            imageVector = Icons.Outlined.WarningAmber,
                            contentDescription = null,
                            tint = colors.danger,
                            modifier = Modifier.size(16.dp),
                        )
                        Text(
                            text = message,
                            color = colors.textPrimary,
                            fontSize = KoeFontSizes.xs,
                            modifier = Modifier.weight(1f).testTag("device-error"),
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

            val guide = device.guide
            if (unauthenticated && !isReleased) {
                Text(
                    text = device.statusDetail,
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.sm,
                )
            } else if (!device.connected) {
                val scanGuide = guide?.takeIf { it.mode == "connect_guide" }
                val searching = device.phase != "disconnected" || device.transferPhase == "reconnecting"
                val interrupted = device.transferPhase == "suspended"
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(
                        text = "把录音豆放入充电仓，靠近手机。",
                        color = colors.textPrimary,
                        fontSize = KoeFontSizes.sm,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = "打开蓝牙，允许 Koe 访问「附近的设备」。看到「已连接」后，就能取回录音。",
                        color = colors.textSecondary,
                        fontSize = KoeFontSizes.xs,
                    )
                    KoePrimaryButton(
                        title = when {
                            device.transferPhase == "reconnecting" -> "正在重新连接"
                            searching -> device.state
                            isReleased -> "用本机连接"
                            interrupted -> "重新连接"
                            else -> scanGuide?.primaryLabel?.takeIf { it.isNotBlank() } ?: "连接录音豆"
                        },
                        icon = Icons.AutoMirrored.Outlined.BluetoothSearching,
                        enabled = !searching && (!device.busy || interrupted),
                        modifier = Modifier.fillMaxWidth().testTag(
                            if (scanGuide == null) "device-connect-button" else "device-guide-next",
                        ),
                        onClick = {
                            if (scanGuide == null || isReleased) store.send(HostCommand.DeviceOpenGuide)
                            store.bridgeActions.requestBleScan()
                        },
                    )
                    Text(
                        text = "找不到录音豆？短按充电仓下方的按钮。若已连到 Mac，请在 Koe 的「录音豆」菜单选「切回手机」。若连到了其他手机，请在那台手机上点「让出控制权」。",
                        color = colors.textSecondary,
                        fontSize = KoeFontSizes.xs,
                    )
                }
            } else {
                if (device.showTransferProgress) DeviceTransferProgress(device)
                val settings by store.settings.collectAsStateWithLifecycle()
                val provider = settings.provider
                val setupHint = when {
                    settings.speech.engine == "cloud" && !provider.asrConfigured ->
                        "云端转写尚未配置，仍可取回录音。"
                    !provider.configured -> "文字整理尚未配置，仍可取回录音。"
                    else -> null
                }
                if (setupHint != null) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = setupHint,
                            color = colors.textPrimary,
                            fontSize = KoeFontSizes.xs,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(onClick = onOpenSettings) { Text("去设置") }
                    }
                }
                Text(
                    text = device.statusDetail,
                    color = colors.textSecondary,
                    fontSize = KoeFontSizes.xs,
                )
            }

            if (guide?.mode == "onboarding" && device.connected) {
                KoeCard {
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "连接引导  ${guide.step + 1} / ${maxOf(guide.totalSteps, 1)}",
                                color = colors.textMuted,
                                fontSize = KoeFontSizes.xs,
                                fontWeight = FontWeight.SemiBold,
                            )
                            KoePrimaryButton(
                                title = "关闭引导",
                                modifier = Modifier.testTag("device-guide-close"),
                                isPrimary = false,
                                onClick = { store.send(HostCommand.DeviceCloseGuide) },
                            )
                        }
                        Text(
                            text = guide.title,
                            color = colors.textPrimary,
                            fontSize = KoeFontSizes.sm,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = guide.subtitle,
                            color = colors.textSecondary,
                            fontSize = KoeFontSizes.xs,
                        )
                        if (guide.primaryLabel.isNotBlank()) {
                            KoePrimaryButton(
                                title = guide.primaryLabel,
                                modifier = Modifier.testTag("device-guide-next"),
                                isPrimary = true,
                                onClick = { store.send(HostCommand.DeviceOnboardingNext) },
                            )
                        }
                    }
                }
            }

            if (device.connected) {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(IntrinsicSize.Min),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        DeviceTelemetryTile(
                            label = "录音豆电量",
                            value = device.batteryPercent?.let {
                                if (device.charging) "$it% 充电中" else "$it%"
                            } ?: "-",
                            modifier = Modifier.weight(1f).fillMaxHeight(),
                        )
                        DeviceTelemetryTile(
                            label = "充电仓电量",
                            value = device.boxBatteryPercent?.let {
                                if (device.boxCharging) "$it% 充电中" else "$it%"
                            } ?: "-",
                            modifier = Modifier.weight(1f).fillMaxHeight(),
                        )
                    }

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(IntrinsicSize.Min),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        DeviceTelemetryTile(
                            label = "固件版本",
                            value = device.firmwareVersion.ifBlank { "-" },
                            modifier = Modifier.weight(1f).fillMaxHeight(),
                        )
                        DeviceTelemetryTile(
                            label = "设备存储",
                            value = device.storageLabel,
                            ratio = device.storageUsedRatio,
                            modifier = Modifier.weight(1f).fillMaxHeight(),
                        )
                    }
                }
            }

            if (device.connected || (unauthenticated && !isReleased)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "换设备时让出连接，本机将停止自动重连。",
                        color = colors.textSecondary,
                        fontSize = KoeFontSizes.xs,
                        modifier = Modifier.weight(1f),
                    )
                    KoePrimaryButton(
                        title = "让出控制权",
                        isPrimary = false,
                        enabled = store.canReleaseToPhone,
                        onClick = {
                            store.send(HostCommand.DeviceRelease)
                            store.bridgeActions.flushBleOutbound()
                        },
                        modifier = Modifier.testTag("device-control-release"),
                    )
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "启动时自动连接录音豆",
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.xs,
                    fontWeight = FontWeight.Medium,
                )
                Switch(
                    checked = device.autoConnect,
                    onCheckedChange = { enabled -> store.send(HostCommand.SetBleAutoConnect(enabled)) },
                    colors = SwitchDefaults.colors(
                        checkedThumbColor = Color.White,
                        checkedTrackColor = colors.brand,
                        uncheckedThumbColor = colors.textMuted,
                        uncheckedTrackColor = colors.bgSubtle,
                        uncheckedBorderColor = colors.border,
                    ),
                )
            }

            if (device.connected) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    KoePrimaryButton(
                        title = "刷新状态",
                        icon = Icons.Outlined.Refresh,
                        isPrimary = false,
                        enabled = !device.busy,
                        onClick = {
                            store.send(HostCommand.DeviceRefresh)
                            store.bridgeActions.flushBleOutbound()
                        },
                    )
                    KoePrimaryButton(
                        title = "连接引导",
                        modifier = Modifier.testTag("device-guide-open"),
                        icon = Icons.AutoMirrored.Outlined.HelpOutline,
                        isPrimary = false,
                        onClick = { store.send(HostCommand.DeviceOpenGuide) },
                    )
                }
            }
            DjiImportCard()
            if (device.connected || device.files.isNotEmpty()) {
                DeviceFilesSection(device, store) { id ->
                    onDismiss()
                    onOpenRecord(id)
                }
            }

        }
    }
}

@Composable
private fun DeviceTelemetryTile(
    label: String,
    value: String,
    modifier: Modifier = Modifier,
    ratio: Double? = null,
) {
    val colors = KoeTheme.colors
    Surface(
        modifier = modifier,
        shape = KoeShapes.control,
        color = colors.bgSubtle,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(
                text = label,
                color = colors.textMuted,
                fontSize = KoeFontSizes.xs,
            )
            Text(
                text = value,
                color = colors.textPrimary,
                fontSize = KoeFontSizes.sm,
                fontWeight = FontWeight.SemiBold,
                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            ratio?.let { DeviceProgress(it.toFloat(), "storage-progress") }
        }
    }
}
