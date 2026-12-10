package com.semanticcraft.koe.ui.screens

import android.text.format.Formatter
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.ui.components.KoeModalSheet
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch

@Composable
internal fun CaptureSourceSheet(store: HostSessionStore, onDismiss: () -> Unit) {
    val capture by store.captureStudio.collectAsStateWithLifecycle()
    val today by store.today.collectAsStateWithLifecycle()
    val colors = KoeTheme.colors
    val studio = capture.studio
    val enabled = !capture.isRecordingLocked
    val effective = studio.activeSource ?: studio.selectedSource
    val scope = rememberCoroutineScope()
    var error by remember { mutableStateOf<String?>(null) }
    fun select(key: String) {
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            error = store.sendReturningErrorAsync(HostCommand.SelectCaptureSource(key))
        }
    }

    KoeModalSheet(onDismiss) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            WorkspaceTitle("录音输入源", Modifier.weight(1f))
            KoePrimaryButton("完成", onDismiss, Modifier.testTag("source-sheet-close"), isPrimary = false)
        }
        if (!enabled) {
            Surface(
                shape = KoeShapes.control,
                color = colors.warning.copy(alpha = 0.08f),
                border = BorderStroke(0.5.dp, colors.warning.copy(alpha = 0.35f)),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(Icons.Outlined.WarningAmber, contentDescription = null, tint = colors.warning, modifier = Modifier.size(16.dp))
                    Text("正在录音，请先结束当前录音再切换输入源。", color = colors.warning, fontSize = KoeFontSizes.xs)
                }
            }
        }
        error?.let { Text(it, color = colors.danger, fontSize = KoeFontSizes.xs) }

        Surface(
            shape = KoeShapes.card,
            color = colors.bgSubtle,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(Modifier.selectableGroup()) {
                SourceOption("auto", "自动选择", studio.selectedLabel, studio.selectionMode == "auto", enabled, ::select)
                HorizontalDivider(thickness = 0.5.dp, color = colors.border, modifier = Modifier.padding(horizontal = 14.dp))
                val beanStatus = today.picker?.beanBadge ?: if (today.deviceConnected) "已连接" else "未连接"
                SourceOption("bean", "Soundcore Work 录音豆", beanStatus, studio.selectionMode != "auto" && effective == "bean",
                    enabled, ::select)
                studio.inputs.forEach { input ->
                    HorizontalDivider(thickness = 0.5.dp, color = colors.border, modifier = Modifier.padding(horizontal = 14.dp))
                    val selected = effective == input.sourceKey || (effective == "system_default" && input.isDefault)
                    SourceOption(
                        input.sourceKey,
                        input.name,
                        if (input.isDefault) input.badge + "  |  默认" else input.badge,
                        studio.selectionMode != "auto" && selected,
                        enabled,
                        ::select,
                    )
                }
            }
        }

        Surface(
            shape = KoeShapes.card,
            color = colors.bgSubtle,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(
                modifier = Modifier.fillMaxWidth().padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = "本地音频缓存",
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.sm,
                    fontWeight = FontWeight.SemiBold,
                )
                val storageText = studio.audioStorage?.let { storage ->
                    val size = Formatter.formatFileSize(LocalContext.current, storage.totalBytes)
                    "${storage.fileCount} 个文件 · $size"
                } ?: "暂无音频存储统计"
                Text(
                    text = storageText,
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                )
            }
        }
    }
}

@Composable
private fun SourceOption(
    key: String, title: String, detail: String, selected: Boolean, enabled: Boolean, onSelect: (String) -> Unit,
) {
    val colors = KoeTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .testTag("source-" + key)
            .selectable(selected, enabled, Role.RadioButton) { onSelect(key) }
            .padding(horizontal = 14.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                text = title,
                color = if (enabled) colors.textPrimary else colors.textSecondary,
                fontSize = KoeFontSizes.sm,
                fontWeight = FontWeight.Medium,
            )
            Text(
                text = detail,
                color = colors.textMuted,
                fontSize = KoeFontSizes.xs,
                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
            )
        }
        RadioButton(
            selected = selected,
            onClick = null,
            enabled = enabled,
            colors = RadioButtonDefaults.colors(
                selectedColor = colors.brand,
                unselectedColor = colors.textMuted,
            ),
        )
    }
}
