package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.Checkbox
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.CaptureMode
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.QuickNoteCardSnapshot
import com.semanticcraft.koe.core.QuickNoteFilterSelection
import com.semanticcraft.koe.core.QuickNoteProjectCountSnapshot
import com.semanticcraft.koe.core.SourceSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.core.voiceSource
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoeFilterChip
import com.semanticcraft.koe.ui.components.KoeModalSheet
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme

private val quickNoteFilterSaver = listSaver<QuickNoteFilterSelection, String>(
    save = {
        when (it) {
            QuickNoteFilterSelection.All -> listOf("all")
            QuickNoteFilterSelection.Inbox -> listOf("inbox")
            is QuickNoteFilterSelection.Project -> listOf("project", it.name)
        }
    },
    restore = {
        when (it.first()) {
            "inbox" -> QuickNoteFilterSelection.Inbox
            "project" -> QuickNoteFilterSelection.Project(it.last())
            else -> QuickNoteFilterSelection.All
        }
    },
)

@Composable
internal fun QuickNoteWorkspaceScreen(
    store: HostSessionStore, onSelectRecord: (String) -> Unit, onOpenSource: (SourceSnapshot) -> Unit,
    onOpenCaptureSource: () -> Unit, modifier: Modifier = Modifier,
    onOpenVoiceSource: (String, HostCommand.OpenVoiceSource) -> Unit = { _, command -> store.send(command) },
) {
    val workspace by store.quickNoteWorkspace.collectAsStateWithLifecycle()
    val scope = rememberCoroutineScope()
    var filter by rememberSaveable(stateSaver = quickNoteFilterSaver) {
        mutableStateOf<QuickNoteFilterSelection>(QuickNoteFilterSelection.All)
    }
    var selection by remember(filter) { mutableStateOf<Set<String>?>(null) }
    var assignIds by remember(filter) { mutableStateOf<List<String>?>(null) }
    val cards = remember(workspace.cards, filter) { workspace.filteredCards(filter) }
    val inspected = remember(cards, workspace.selectedRecordId) {
        workspace.selectedRecordId?.let { id -> cards.firstOrNull { it.id == id } } ?: cards.firstOrNull()
    }
    val selectedIds = remember(cards, selection) {
        val ids = selection
        if (ids.isNullOrEmpty()) emptyList() else cards.mapNotNull { it.id.takeIf(ids::contains) }
    }
    LaunchedEffect(workspace.projects) {
        val project = filter as? QuickNoteFilterSelection.Project
        if (project != null && workspace.projects.none { it.name == project.name }) filter = QuickNoteFilterSelection.All
    }
    WorkspaceList(modifier) {
        item {
            WorkspaceHeader(store, CaptureMode.QUICK_NOTE, "收件箱 ${workspace.inboxCount}  |  共 ${workspace.totalCount} 条",
                workspace.sourceLabel, if (workspace.isActive) "记录中" else "就绪",
                workspace.isActive, workspace.canStart, onOpenCaptureSource)
        }
        item { QuickNoteComposer(store) }
        item {
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                KoeFilterChip("全部", filter == QuickNoteFilterSelection.All, { filter = QuickNoteFilterSelection.All })
                KoeFilterChip("收件箱 (${workspace.inboxCount})", filter == QuickNoteFilterSelection.Inbox,
                    { filter = QuickNoteFilterSelection.Inbox })
                workspace.projects.forEach { project ->
                    val target = QuickNoteFilterSelection.Project(project.name)
                    KoeFilterChip("${project.name} (${project.count})", filter == target, { filter = target })
                }
            }
        }
        item {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                KoePrimaryButton(if (selection == null) "批量归类" else "取消多选", {
                    selection = if (selection == null) emptySet() else null
                }, isPrimary = false)
                if (selection != null) KoePrimaryButton("归类所选", { assignIds = selectedIds }, enabled = selectedIds.isNotEmpty())
            }
        }
        if (cards.isEmpty()) item { Text("此分类暂无闪记", color = KoeTheme.colors.textMuted, fontSize = KoeFontSizes.sm) }
        cards.forEach { card ->
            val expanded = selection == null && inspected?.id == card.id
            item(key = "card-" + card.id) {
                KoeCard {
                    Row(Modifier.fillMaxWidth().clickable {
                        val ids = selection
                        if (ids == null) store.send(HostCommand.SelectQuickNoteRecord(card.id))
                        else selection = if (card.id in ids) ids - card.id else ids + card.id
                    }.padding(vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            WorkspaceTitle(card.title)
                            val excerpt = card.segments.firstOrNull { it.text.isNotBlank() }?.text
                            recordPreview(card.previewSummary, excerpt)?.let {
                                Text(it, color = KoeTheme.colors.textSecondary, fontSize = KoeFontSizes.xs,
                                    maxLines = if (expanded) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis)
                            }
                            Text(
                                text = listOfNotNull(
                                    TimeLabel.date(card.createdAtEpochSec),
                                    card.durationMs.takeIf { it > 0L }?.let { TimeLabel.duration(it) },
                                    card.project ?: "收件箱", card.status,
                                ).filter { it.isNotBlank() }.joinToString(" · "),
                                color = KoeTheme.colors.textMuted,
                                fontSize = KoeFontSizes.xs,
                                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                            )
                        }
                        selection?.let { Checkbox(card.id in it, onCheckedChange = null) }
                    }
                    if (selection == null) KoePrimaryButton("项目归类", { assignIds = listOf(card.id) },
                        Modifier.testTag("assign-" + card.id), isPrimary = false)
                }
            }
            if (expanded) quickNoteDetail(card, store, onSelectRecord, onOpenSource, onOpenVoiceSource)
        }
    }
    assignIds?.let { targets ->
        ProjectSheet(StableList(workspace.projects), onDismiss = { assignIds = null }) { project ->
            val ids = cards.map { it.id }.filter { it in targets }
            if (ids.isNotEmpty()) {
                val command = if (selection == null) HostCommand.SetRecordProject(ids.single(), project)
                    else HostCommand.BatchSetRecordProject(ids, project)
                scope.launch(start = CoroutineStart.UNDISPATCHED) {
                    if (store.sendReturningErrorAsync(command) == null) selection = null
                }
            }
            assignIds = null
        }
    }
}

private val QuickNoteCardSnapshot.previewSummary: String?
    get() {
        if (minutesStale) return null
        return summaryPreview?.takeIf { it.isNotBlank() } ?: gist?.trim()?.takeUnless { it == title.trim() }
    }

private fun LazyListScope.quickNoteDetail(
    card: QuickNoteCardSnapshot, store: HostSessionStore, onSelectRecord: (String) -> Unit,
    onOpenSource: (SourceSnapshot) -> Unit,
    onOpenVoiceSource: (String, HostCommand.OpenVoiceSource) -> Unit,
) {
    fun follow(source: SourceSnapshot) {
        when (val command = card.voiceSource(source)?.open()) {
            is HostCommand.OpenVoiceSource -> onOpenVoiceSource(card.id, command)
            is HostCommand.OpenSource -> onOpenSource(source)
            else -> Unit
        }
    }

    if (!card.minutesStale) {
        val heading = card.title.trim()
        val preview = card.previewSummary?.trim().orEmpty()
        val gist = card.gist?.trim().orEmpty()
        if (gist.isNotEmpty() && !preview.endsWith(gist) && gist != heading &&
            card.topics.none { it.summary.trim() == gist } && card.segments.none { it.text.trim() == gist }
        ) {
            item { Text(gist, color = KoeTheme.colors.textPrimary, fontSize = KoeFontSizes.sm) }
        }
        for (topic in card.topics) {
            val title = topic.title.trim().takeUnless { it == heading || it == preview }.orEmpty()
            val summary = topic.summary.trim().takeUnless { it == heading || it == title || it == preview }.orEmpty()
            if (title.isEmpty() && summary.isEmpty() && topic.sources.isEmpty()) continue
            item {
                KoeCard {
                    if (title.isNotEmpty()) WorkspaceTitle(title)
                    if (summary.isNotEmpty()) Text(summary, color = KoeTheme.colors.textSecondary, fontSize = KoeFontSizes.sm)
                    WorkspaceSources(StableList(topic.sources), ::follow, "topic")
                }
            }
        }
    }
    // Rust removes stale generated suggestions while retaining user-reviewed items.
    if (card.nextSteps.isNotEmpty()) item { WorkspaceTitle("下一步") }
    items(card.nextSteps, key = { "step-" + it.id }) { WorkspaceReviewRow(store, it, ::follow) }
    item {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            if (card.minutesStale) Text("原文已有更新，分析需要重新整理。", color = KoeTheme.colors.warning, fontSize = KoeFontSizes.xs)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (card.canSummarize) KoePrimaryButton("重新整理", { store.send(HostCommand.Summarize(card.id)) })
                KoePrimaryButton("打开详情", { onSelectRecord(card.id) }, isPrimary = false)
            }
        }
    }
    if (card.segments.isNotEmpty()) {
        item { WorkspaceTitle("原文") }
        items(card.segments, key = { "segment-${card.id}-${it.id}" }) { segment ->
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                TranscriptSegment(segment)
                if (segment.marksMs.isNotEmpty()) {
                    val line = card.voiceSource(segment.id)
                    ManualMarks(line, StableList(segment.marksMs)) { ms ->
                        val command = line?.open(ms) as? HostCommand.OpenVoiceSource
                        if (command != null) onOpenVoiceSource(card.id, command)
                    }
                }
            }
        }
    }
    item(key = "export-" + card.id) {
        WorkspaceExport(store, card.id, null, "${card.title}.md", "导出闪记 Markdown", "note-export-button")
    }
}

@Composable
private fun ProjectSheet(projects: StableList<QuickNoteProjectCountSnapshot>, onDismiss: () -> Unit, assign: (String?) -> Unit) {
    var name by rememberSaveable { mutableStateOf("") }
    KoeModalSheet(onDismiss) {
        WorkspaceTitle("项目归类")
        TextButton({ assign(null) }) { Text("移回收件箱") }
        projects.items.forEach { project ->
            TextButton({ assign(project.name) }) { Text(project.name) }
        }
        OutlinedTextField(name, { name = it }, label = { Text("新项目名称") }, singleLine = true,
            modifier = Modifier.fillMaxWidth().testTag("project-name"))
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            KoePrimaryButton("使用新项目", { assign(name.trim()) }, Modifier.testTag("project-confirm"), enabled = name.isNotBlank())
            KoePrimaryButton("取消", onDismiss, isPrimary = false)
        }
    }
}
