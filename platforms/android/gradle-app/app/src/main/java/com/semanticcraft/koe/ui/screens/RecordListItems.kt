package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.DeleteOutline
import androidx.compose.material3.Checkbox
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.semanticcraft.koe.core.RecordSearchHitSnapshot
import com.semanticcraft.koe.core.RecordSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme
import java.time.ZoneId

@Composable
internal fun RecordRowCard(
    record: RecordSnapshot,
    canTrash: Boolean,
    selected: Boolean?,
    onOpen: () -> Unit,
    onTrash: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = KoeTheme.colors
    KoeCard(modifier = modifier.testTag("records-row-" + record.id).clickable(onClick = onOpen)) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (selected != null) Checkbox(checked = selected, onCheckedChange = null)
                Text(
                    text = record.title,
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.md,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                KoeBadge(text = record.modeLabel, tint = colors.textSecondary)
                IconButton(
                    onClick = onTrash,
                    enabled = canTrash,
                    modifier = Modifier.size(44.dp).testTag("row-trash-" + record.id),
                ) {
                    Icon(
                        imageVector = Icons.Outlined.DeleteOutline,
                        contentDescription = "移入回收站",
                        tint = colors.textMuted,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }

            remember(record.summaryPreview, record.preview) {
                recordPreview(record.summaryPreview, record.preview)
            }?.let { preview ->
                Text(
                    text = preview,
                    color = colors.textSecondary,
                    fontSize = KoeFontSizes.xs,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = recordMetadataLine(record),
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (!record.project.isNullOrBlank()) {
                    KoeBadge(record.project, Modifier.widthIn(max = 128.dp))
                }
                if (record.archived) {
                    KoeBadge(text = "已归档", tint = colors.textMuted)
                }
            }
        }
    }
}

private fun categoryLabel(category: String?): String? = when (category) {
    "title" -> "标题"
    "project" -> "项目"
    "summary" -> "纪要"
    "item" -> "事项"
    "transcript" -> "原文"
    "mode" -> "模式"
    else -> null
}

@Composable
internal fun RecordSearchHitCard(
    hit: RecordSearchHitSnapshot,
    onOpen: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = KoeTheme.colors
    val record = hit.record
    KoeCard(modifier = modifier.testTag("records-search-hit-" + record.id).clickable(onClick = onOpen)) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = record.title,
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.md,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                KoeBadge(text = record.modeLabel, tint = colors.textSecondary)
                hit.startMs?.let { startMs ->
                    KoeBadge(text = TimeLabel.duration(startMs), tint = colors.accent)
                }
            }

            val snippetText = hit.snippet.ifBlank { record.preview }
            val category = categoryLabel(hit.category)
            if (snippetText.isNotBlank() || category != null) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    if (category != null) KoeBadge(category)
                    if (snippetText.isNotBlank()) {
                        Text(
                            text = snippetText,
                            color = colors.textSecondary,
                            fontSize = KoeFontSizes.xs,
                            maxLines = 3,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = recordMetadataLine(record),
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (record.archived) {
                    KoeBadge(text = "已归档", tint = colors.textMuted)
                }
            }
        }
    }
}

@Composable
internal fun RecordWindowFooter(
    windowDays: Int?,
    loadedCount: Int,
    totalLiveCount: Int,
    onLoadOlder: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = KoeTheme.colors
    val summaryText = if (windowDays != null) {
        "已显示最近 $windowDays 天，共 $totalLiveCount 条"
    } else {
        "已显示 $loadedCount 条，共 $totalLiveCount 条"
    }
    KoeCard(modifier = modifier.testTag("records-window-footer")) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                text = summaryText,
                color = colors.textMuted,
                fontSize = KoeFontSizes.xs,
                modifier = Modifier.weight(1f),
            )
            KoePrimaryButton(
                title = "加载更早记录",
                isPrimary = false,
                onClick = onLoadOlder,
                modifier = Modifier.testTag("records-load-older-button"),
            )
        }
    }
}

@Composable
internal fun RecordSwipeTrashBackground(modifier: Modifier = Modifier) {
    val colors = KoeTheme.colors
    Box(
        modifier = modifier
            .fillMaxSize()
            .clip(KoeShapes.card)
            .background(colors.danger.copy(alpha = 0.14f))
            .padding(horizontal = 20.dp),
        contentAlignment = Alignment.CenterEnd,
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                imageVector = Icons.Outlined.DeleteOutline,
                contentDescription = null,
                tint = colors.danger,
                modifier = Modifier.size(18.dp),
            )
            Text(
                text = "移入回收站",
                color = colors.danger,
                fontSize = KoeFontSizes.xs,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}

internal fun recordPreview(summary: String?, transcript: String?): String? {
    summary?.trim()?.takeIf { it.isNotEmpty() }?.let { return it }
    val text = transcript?.trim()?.takeIf { it.isNotEmpty() } ?: return null
    val end = text.indexOfFirst { it in "。！？!?\n\r" }
    val sentence = if (end < 0) text else text.take(end + 1).trimEnd()
    return "原话：$sentence"
}

@Composable
private fun recordMetadataLine(record: RecordSnapshot): String {
    val zone = ZoneId.systemDefault()
    return remember(record, zone) {
        val durationLabel = if (record.durationMs > 0L) {
            TimeLabel.duration(record.durationMs)
        } else {
            "${record.segmentCount} 段"
        }
        "${TimeLabel.date(record.createdAtEpochSec, zone)} · $durationLabel · ${record.status}"
    }
}
