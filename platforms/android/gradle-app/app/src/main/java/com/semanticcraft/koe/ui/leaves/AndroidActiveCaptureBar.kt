package com.semanticcraft.koe.ui.leaves

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.GraphicEq
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.ActiveCaptureSnapshot
import com.semanticcraft.koe.core.CaptureAction
import com.semanticcraft.koe.core.CaptureMode
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map

private data class CaptureBarState(
    val mode: CaptureMode,
    val phase: String,
    val sourceLabel: String,
    val durationSeconds: Long,
    val actions: StableList<CaptureAction>,
    val error: String?,
)

private fun ActiveCaptureSnapshot.barState() =
    CaptureBarState(mode, phase, sourceLabel, durationMs / 1000L, StableList(actions), error)

private data class WorkspaceActionsState(
    val mode: CaptureMode,
    val phase: String,
    val actions: StableList<CaptureAction>,
)

private fun ActiveCaptureSnapshot.actionsState() = WorkspaceActionsState(mode, phase, StableList(actions))

@Composable
fun AndroidActiveCaptureBar(
    store: HostSessionStore,
    modifier: Modifier = Modifier,
    workspaceMode: CaptureMode? = null,
) {
    val states = remember(store) {
        store.activeCapture.map { it?.barState() }.distinctUntilChanged()
    }
    val capture by states.collectAsStateWithLifecycle(
        initialValue = remember(store) { store.activeCapture.value?.barState() },
    )
    val active = capture ?: return
    if (active.mode == workspaceMode) return
    val colors = KoeTheme.colors
    val isLive = active.phase == "recording"

    Surface(
        modifier = modifier
            .fillMaxWidth()
            .testTag("active-capture-bar"),
        shape = KoeShapes.control,
        color = if (isLive) colors.brandSoft else colors.bgSubtle,
        border = BorderStroke(0.5.dp, if (isLive) colors.brand.copy(alpha = 0.35f) else colors.border),
    ) {
        BoxWithConstraints(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 6.dp),
        ) {
            val stacked = maxWidth < 480.dp
            if (stacked) {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    ActiveCaptureStatusRow(active = active, isLive = isLive, modifier = Modifier.fillMaxWidth())
                    ActiveCaptureActionRow(
                        store = store,
                        active = active,
                        isLive = isLive,
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                    )
                }
            } else {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    ActiveCaptureStatusRow(active = active, isLive = isLive, modifier = Modifier.weight(1f))
                    ActiveCaptureActionRow(store = store, active = active, isLive = isLive)
                }
            }
        }
    }
}

@Composable
private fun ActiveCaptureStatusRow(
    active: CaptureBarState,
    isLive: Boolean,
    modifier: Modifier = Modifier,
) {
    val colors = KoeTheme.colors
    Row(
        modifier = modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (isLive) {
            Box(
                modifier = Modifier
                    .size(8.dp)
                    .clip(KoeShapes.pill)
                    .background(colors.brandLive),
            )
        } else {
            Icon(
                imageVector = Icons.Outlined.GraphicEq,
                contentDescription = null,
                tint = colors.textSecondary,
                modifier = Modifier.size(16.dp),
            )
        }
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(1.dp),
        ) {
            Text(
                text = "${capturePhaseLabel(active.phase)} · ${active.mode.title}",
                color = colors.textPrimary,
                fontSize = KoeFontSizes.xs,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = active.error ?: "${TimeLabel.duration(active.durationSeconds * 1000L)} · ${active.sourceLabel}",
                color = if (active.error != null) colors.danger else colors.textSecondary,
                fontSize = KoeFontSizes.xs,
                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun ActiveCaptureActionRow(
    store: HostSessionStore,
    active: CaptureBarState,
    isLive: Boolean,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (isLive) MarkHighlightButton(store, "capture-action-mark")
        active.actions.items.forEach { action ->
            KoePrimaryButton(
                title = captureActionTitle(action),
                isPrimary = action == CaptureAction.END,
                onClick = { store.performCaptureAction(action) },
                modifier = Modifier.testTag("capture-action-${action.name.lowercase()}"),
            )
        }
    }
}

private fun capturePhaseLabel(phase: String): String =
    when (phase) {
        "starting" -> "正在启动"
        "recording" -> "正在记录"
        "pausing" -> "正在暂停"
        "paused" -> "已暂停"
        "cancelling" -> "正在取消"
        else -> "正在保存"
    }

@Composable
internal fun WorkspaceCaptureActions(store: HostSessionStore, mode: CaptureMode) {
    val states = remember(store) {
        store.activeCapture.map { it?.actionsState() }.distinctUntilChanged()
    }
    val capture by states.collectAsStateWithLifecycle(
        initialValue = remember(store) { store.activeCapture.value?.actionsState() },
    )
    val active = capture?.takeIf { it.mode == mode } ?: return
    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (active.phase == "recording") MarkHighlightButton(store, "workspace-capture-mark")
        active.actions.items.forEach { action ->
            KoePrimaryButton(
                title = captureActionTitle(action),
                onClick = { store.performCaptureAction(action) },
                modifier = Modifier.testTag("workspace-capture-" + action.name.lowercase()),
                isPrimary = action == CaptureAction.END,
            )
        }
    }
}

@Composable
private fun MarkHighlightButton(store: HostSessionStore, tag: String) {
    KoePrimaryButton("标记重点", { store.send(HostCommand.MarkActiveCapture) }, Modifier.testTag(tag), isPrimary = false)
}

private fun captureActionTitle(action: CaptureAction): String =
    when (action) {
        CaptureAction.PAUSE -> "暂停"
        CaptureAction.RESUME -> "继续"
        CaptureAction.END -> "结束"
        CaptureAction.RETRY_STOP -> "重试停止"
        CaptureAction.RETRY_SAVE -> "重试保存"
        CaptureAction.CANCEL -> "取消"
    }
