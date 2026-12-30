package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Checkbox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.OrganizedWritingSnapshot
import com.semanticcraft.koe.core.RecordDetailSnapshot
import com.semanticcraft.koe.core.SummaryChangeSnapshot
import com.semanticcraft.koe.core.WritingParagraphSnapshot
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoeModalSheet
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch

@Composable
internal fun WritingEditor(original: OrganizedWritingSnapshot, store: HostSessionStore, onDismiss: () -> Unit) {
    var error by remember { mutableStateOf<String?>(null) }
    TextEditorDialog(
        title = "编辑整理稿",
        initial = original.text,
        onDismiss = onDismiss,
        document = true,
        error = error,
        onSave = { text ->
            error = store.sendReturningErrorAsync(
                HostCommand.EditOrganizedText(original.recordId, original.inputVersion, original.revision, text),
            )
            error == null
        },
    )
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun WritingCard(
    detail: RecordDetailSnapshot,
    writing: OrganizedWritingSnapshot,
    onEdit: () -> Unit,
    jump: (String) -> Unit,
) {
    val colors = KoeTheme.colors
    val paragraphs = remember(writing) {
        if (writing.edited || writing.paragraphs.isEmpty()) listOf(WritingParagraphSnapshot(writing.text))
        else writing.paragraphs
    }
    val first = paragraphs.first()
    var clipped by remember(first) { mutableStateOf(false) }
    var showingFullText by remember(detail.id) { mutableStateOf(false) }
    KoeCard {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            WorkspaceTitle("整理稿", Modifier.weight(1f).semantics { heading() })
            KoePrimaryButton("编辑整理稿", onEdit, isPrimary = false, enabled = !detail.isProcessing)
        }
        if (writing.edited || writing.stale) {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (writing.edited) KoeBadge("已编辑")
                if (writing.stale) KoeBadge("原文已更新", tint = colors.textSecondary)
            }
        }
        SelectionContainer {
            Text(
                first.text, color = colors.textPrimary, fontSize = KoeFontSizes.sm,
                maxLines = 4, overflow = TextOverflow.Ellipsis, onTextLayout = { clipped = it.hasVisualOverflow },
            )
        }
        if (!writing.stale) Citations(detail, first.text, StableList(first.citations), jump) {}
        if (paragraphs.size > 1 || clipped) {
            KoePrimaryButton("查看全文", { showingFullText = true }, isPrimary = false)
        }
    }
    if (showingFullText) KoeModalSheet(onDismissRequest = { showingFullText = false }, scrollContent = false) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            WorkspaceTitle("整理稿", Modifier.weight(1f).semantics { heading() })
            KoePrimaryButton("关闭", { showingFullText = false }, isPrimary = false)
        }
        LazyColumn(Modifier.weight(1f, fill = false), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            items(paragraphs) { paragraph ->
                WritingParagraph(detail, paragraph, showCitations = !writing.stale) { id ->
                    showingFullText = false
                    jump(id)
                }
            }
        }
    }
}

@Composable
private fun WritingParagraph(
    detail: RecordDetailSnapshot, paragraph: WritingParagraphSnapshot, showCitations: Boolean = true,
    jump: (String) -> Unit,
) {
    SelectionContainer {
        Text(paragraph.text, color = KoeTheme.colors.textPrimary, fontSize = KoeFontSizes.sm)
    }
    if (showCitations) Citations(detail, paragraph.text, StableList(paragraph.citations), jump) {}
}

@Composable
internal fun SummaryReviewSheet(
    preview: RecordDetailSnapshot, store: HostSessionStore, onDismiss: () -> Unit, jump: (String) -> Unit,
) {
    val writing = preview.writing ?: return
    val review = writing.review ?: return
    val colors = KoeTheme.colors
    val scope = rememberCoroutineScope()
    var selected by remember(review.draftId) { mutableStateOf(emptySet<String>()) }
    var submitting by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    fun submit(accept: Boolean) {
        if (submitting) return
        submitting = true
        val ids = if (accept) review.changes.map { it.id }.filter { it in selected } else emptyList()
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                error = store.sendReturningErrorAsync(
                    HostCommand.ReviewSummary(writing.recordId, writing.inputVersion, review.draftId, accept, ids),
                )
                if (error == null) onDismiss()
            } finally {
                submitting = false
            }
        }
    }
    KoeModalSheet(onDismissRequest = onDismiss, scrollContent = false) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            WorkspaceTitle("复核新稿", Modifier.weight(1f).semantics { heading() })
            KoePrimaryButton("稍后再看", onDismiss, isPrimary = false, enabled = !submitting)
        }
        LazyColumn(
            modifier = Modifier.weight(1f, fill = false).fillMaxWidth().testTag("review-list"),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item {
                KoeBadge("原稿", tint = colors.textSecondary)
                WorkspaceTitle(review.oldTitle)
                SelectionContainer {
                    Text(review.oldText, color = colors.textSecondary, fontSize = KoeFontSizes.sm)
                }
            }
            item {
                HorizontalDivider(Modifier.padding(bottom = 8.dp), color = colors.border)
                KoeBadge("新稿")
                WorkspaceTitle(review.newTitle)
            }
            if (review.paragraphs.isEmpty()) item {
                SelectionContainer { Text(review.newText, color = colors.textPrimary, fontSize = KoeFontSizes.sm) }
            } else items(review.paragraphs) { paragraph ->
                WritingParagraph(preview, paragraph, jump = jump)
            }
            if (review.changes.isNotEmpty()) {
                item {
                    HorizontalDivider(Modifier.padding(bottom = 8.dp), color = colors.border)
                    WorkspaceTitle("事项变动", Modifier.semantics { heading() })
                    Text("只应用选中的事项变动，已编辑或确认的事项会保留。", color = colors.textSecondary, fontSize = KoeFontSizes.sm)
                }
                items(review.changes, key = { it.id }) { change ->
                    ReviewChange(change, change.id in selected, enabled = !submitting) { checked ->
                        selected = if (checked) selected + change.id else selected - change.id
                    }
                    Citations(preview, change.after ?: change.before.orEmpty(), StableList(change.citations), jump) {}
                }
            }
        }
        if (writing.edited) Text("采用新稿后，会保留你编辑过的整理稿。", color = colors.textSecondary, fontSize = KoeFontSizes.sm)
        error?.let { Text(it, color = colors.danger, fontSize = KoeFontSizes.sm) }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            KoePrimaryButton("放弃新稿", { submit(false) }, Modifier.weight(1f),
                isPrimary = false, isDestructive = true, enabled = !submitting)
            KoePrimaryButton("采用新稿", { submit(true) }, Modifier.weight(1f), enabled = !submitting)
        }
    }
}

@Composable
private fun ReviewChange(change: SummaryChangeSnapshot, checked: Boolean, enabled: Boolean, onChange: (Boolean) -> Unit) {
    val colors = KoeTheme.colors
    Row(
        Modifier.fillMaxWidth().testTag("review-change-" + change.id)
            .toggleable(checked, enabled = enabled, role = Role.Checkbox, onValueChange = onChange)
            .heightIn(min = 48.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Checkbox(checked, onCheckedChange = null, enabled = enabled)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            val label = when (change.kind) {
                "added" -> "新增"
                "removed" -> "移除"
                "reclassified" -> "分类变化"
                "updated" -> "更新"
                else -> "变动"
            }
            KoeBadge(label)
            change.before?.let {
                Text(if (change.after == null) it else "原来  $it", color = colors.textSecondary, fontSize = KoeFontSizes.sm)
            }
            change.after?.let {
                Text(if (change.before == null) it else "改为  $it", color = colors.textPrimary, fontSize = KoeFontSizes.sm)
            }
        }
    }
}
