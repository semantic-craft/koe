package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material3.Checkbox
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.semanticcraft.koe.core.CaptureMode
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.SegmentSnapshot
import com.semanticcraft.koe.core.SourceSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.core.WorkspaceExportOptions
import com.semanticcraft.koe.core.WorkspaceSourcedItemSnapshot
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.leaves.WorkspaceCaptureActions
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme

@Composable
internal fun WorkspaceList(modifier: Modifier = Modifier, content: LazyListScope.() -> Unit) {
    LazyColumn(
        modifier = modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
        content = content,
    )
}

@Composable
internal fun WorkspaceTitle(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier, color = KoeTheme.colors.textPrimary, fontSize = KoeFontSizes.md, fontWeight = FontWeight.SemiBold)
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun WorkspaceHeader(
    store: HostSessionStore, mode: CaptureMode, title: String, source: String, status: String,
    isActive: Boolean, canStart: Boolean, onOpenCaptureSource: () -> Unit,
) {
    val colors = KoeTheme.colors
    KoeCard(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            WorkspaceTitle(title, Modifier.weight(1f))
            KoeBadge(status, tint = if (isActive) colors.brand else colors.textSecondary)
        }
        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
            itemVerticalAlignment = Alignment.CenterVertically,
        ) {
            KoePrimaryButton(
                title = source,
                onClick = onOpenCaptureSource,
                modifier = Modifier.testTag("workspace-source-button"),
                icon = Icons.Outlined.KeyboardArrowDown,
                isPrimary = false,
            )
            if (isActive) {
                WorkspaceCaptureActions(store, mode)
            } else {
                KoePrimaryButton(
                    title = "开始" + mode.title,
                    onClick = { store.startCapture(mode, stayOnPage = true) },
                    enabled = canStart,
                )
            }
        }
    }
}

@Composable
internal fun WorkspaceExport(
    store: HostSessionStore, recordId: String?, date: String?, filename: String, title: String, tag: String,
) {
    var analysis by rememberSaveable(recordId, date) { mutableStateOf(true) }
    var sources by rememberSaveable(recordId, date) { mutableStateOf(true) }
    KoeCard(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        WorkspaceSwitch("附带 AI 分析", analysis) { analysis = it }
        WorkspaceSwitch("附带来源引用", sources) { sources = it }
        KoePrimaryButton(title, {
            store.bridgeActions.requestExportWorkspace(recordId, date, filename, WorkspaceExportOptions(analysis, sources))
        }, Modifier.testTag(tag), isPrimary = false)
    }
}

@Composable
internal fun WorkspaceSwitch(
    title: String, checked: Boolean, description: String? = null, enabled: Boolean = true, onChange: (Boolean) -> Unit,
) {
    val colors = KoeTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .toggleable(checked, enabled = enabled, role = Role.Switch, onValueChange = onChange)
            .heightIn(min = 48.dp)
            .padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(title, color = if (enabled) colors.textPrimary else colors.textMuted, fontSize = KoeFontSizes.sm)
            if (description != null) Text(description, color = colors.textSecondary, fontSize = KoeFontSizes.xs)
        }
        Switch(
            checked = checked,
            enabled = enabled,
            onCheckedChange = null,
            colors = SwitchDefaults.colors(
                checkedThumbColor = Color.White,
                checkedTrackColor = colors.brand,
                uncheckedThumbColor = colors.textMuted,
                uncheckedTrackColor = colors.bgSubtle,
                uncheckedBorderColor = colors.border,
            ),
        )
    }
}

@Composable
internal fun WorkspaceSources(sources: StableList<SourceSnapshot>, onOpenSource: (SourceSnapshot) -> Unit, tag: String = "item") {
    ReviewSources(sources, onOpenSource, tag)
}

@Composable
internal fun WorkspaceReviewRow(store: HostSessionStore, item: WorkspaceSourcedItemSnapshot, onOpenSource: (SourceSnapshot) -> Unit) {
    val colors = KoeTheme.colors
    KoeCard(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        ReviewStateBadge(
            state = item.state,
            accepted = if (item.completed) "已完成" else "已采纳",
            prefix = if (item.kind == "task") "待办" else "记忆",
        )
        Text(item.text, color = colors.textPrimary, fontSize = KoeFontSizes.sm)
        item.due?.let { Text(it, color = colors.textMuted, fontSize = KoeFontSizes.xs) }
        ReviewSources(StableList(item.sources), onOpenSource, tag = "item")
        if (item.kind == "task" && item.state == "accepted") {
            Row(
                Modifier
                    .testTag("complete-" + item.id)
                    .toggleable(item.completed, role = Role.Checkbox) {
                        store.send(HostCommand.CompleteTask(item.id, it))
                    }
                    .padding(vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Checkbox(item.completed, onCheckedChange = null)
                Text("已完成", color = colors.textPrimary, fontSize = KoeFontSizes.sm, modifier = Modifier.padding(start = 8.dp))
            }
        }
        ReviewActionButtons(store = store, id = item.id, state = item.state, acceptLabel = "采纳")
    }
}

@Composable
internal fun TranscriptSegment(segment: SegmentSnapshot) {
    val colors = KoeTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        val time = if (segment.timed != false) TimeLabel.duration(segment.startMs) else null
        val metadata = listOfNotNull(segment.speaker, time).joinToString(" · ")
        if (metadata.isNotBlank()) Text(
            text = metadata,
            color = colors.textMuted,
            fontSize = KoeFontSizes.xs,
            style = TextStyle(fontFeatureSettings = KoeTabularDigits),
        )
        Text(segment.text, color = colors.textPrimary, fontSize = KoeFontSizes.sm)
    }
}
