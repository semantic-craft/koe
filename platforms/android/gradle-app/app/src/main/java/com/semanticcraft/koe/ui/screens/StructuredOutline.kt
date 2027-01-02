package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.semanticcraft.koe.core.RecordDetailSnapshot
import com.semanticcraft.koe.core.SegmentSnapshot
import com.semanticcraft.koe.core.StructuredMinutesSnapshot
import com.semanticcraft.koe.core.StructuredPointSnapshot
import com.semanticcraft.koe.core.StructuredTermSnapshot
import com.semanticcraft.koe.core.SummaryChapterSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoeFilterChip
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTheme
import java.util.Locale

internal fun RecordDetailSnapshot.excerpt(claim: String, citations: List<String>): String? {
    if (minutesStale || claim.isBlank() || citations.isEmpty()) return null
    val selected = citations.toSet().map { id ->
        val index = segmentIndex.uniqueIndexByGlobalId(id)
        if (index < 0) return null
        index
    }.sorted()
    return buildString {
        append("纪要归纳（非原话）\n").append(claim)
        selected.forEach { append("\n\n").append(segments[it].quotation(id)) }
    }
}

private fun SegmentSnapshot.quotation(record: String): String = buildString {
    append("${recordId ?: record}#${segmentId ?: id} · ${speaker ?: "未知发言人"}")
    if (endMs > startMs) {
        val seconds = startMs / 1000
        val clock = String.format(Locale.ROOT, "%02d:%02d:%02d", seconds / 3600, seconds / 60 % 60, seconds % 60)
        append(" · 时间轴 $clock · $startMs–$endMs ms")
    } else {
        append(" · 未计时")
    }
    contentRevision?.let { append(" · 记录版本 $it") }
    revision?.let { append(" · 句段版本 $it") }
    originalText?.let { append("\n原始识别「$it」") }
    append(if (originalText != null || isEdited) "\n修订文本" else "\n原文转写")
    append("「$text」")
}

internal val RecordDetailSnapshot.visibleChapters: List<SummaryChapterSnapshot>
    get() {
        val minutes = structuredMinutes?.takeUnless { minutesStale } ?: return emptyList()
        return minutes.chapters.takeUnless {
            mode == "quick_note" && segments.size == 1 && it.size == 1 && minutes.topics.size <= 1
        }.orEmpty()
    }

internal fun RecordDetailSnapshot.transcriptItemIndex(segmentId: String?): Int? {
    if (segmentId == null) return null
    val segment = segmentIndex.firstIndexByGlobalId(segmentId)
    if (segment < 0) return null
    val headerItems = if (visibleChapters.isEmpty()) 1 else 2
    return headerItems + segment
}

internal fun LazyListScope.structuredOutline(
    minutes: StructuredMinutesSnapshot,
    recordTitle: String,
    onAdoptTerm: ((String) -> Unit)? = null,
    isBusy: Boolean = false,
    citations: @Composable (String, StableList<String>) -> Unit,
) {
    val topics = minutes.topics.filter {
        it.title.isNotBlank() || it.summary.isNotBlank() || it.citations.isNotEmpty() || it.points.isNotEmpty()
    }
    val overview = minutes.overview.trim()
    val title = minutes.title.trim().takeIf { it.isNotBlank() && it != recordTitle }
    val showLegacyOverview = minutes.overviewPoints.isEmpty() && overview.isNotEmpty() &&
        overview != recordTitle && overview != title &&
        topics.none { it.title.trim() == overview || it.summary.trim() == overview }
    val showTitle = title != null && topics.none { it.title.trim() == title || it.summary.trim() == title }
    if (minutes.overviewPoints.isNotEmpty() || showLegacyOverview || showTitle) item(key = "overview") {
        KoeCard {
            if (showTitle) Heading(minutes.title)
            if (showLegacyOverview) Body(overview)
            Points(StableList(minutes.overviewPoints), citations)
        }
    }
    itemsIndexed(topics, key = { index, _ -> "topic-$index" }) { index, topic ->
        KoeCard {
            if (topic.title.isNotBlank()) {
                Heading(if (topics.size == 1) topic.title else "${index + 1}  ${topic.title}")
            }
            if (topic.summary.trim() != topic.title.trim()) Body(topic.summary)
            citations(topic.summary, StableList(topic.citations))
            Points(StableList(topic.points), citations)
        }
    }
    for ((label, points) in listOf("决策" to minutes.decisions, "行动" to minutes.actions, "问题" to minutes.questions)) {
        if (points.isNotEmpty()) item(key = label) {
            KoeCard {
                Heading(label)
                Points(StableList(points), citations)
            }
        }
    }
    if (minutes.terms.isNotEmpty()) item(key = "terms") {
        KoeCard {
            Heading("术语纠错与热词")
            TermsList(StableList(minutes.terms), onAdoptTerm, isBusy, citations)
        }
    }
}

@Composable
private fun TermsList(
    terms: StableList<StructuredTermSnapshot>,
    onAdoptTerm: ((String) -> Unit)?,
    isBusy: Boolean,
    citations: @Composable (String, StableList<String>) -> Unit,
) {
    val colors = KoeTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        terms.items.forEach { item ->
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = item.term,
                        color = colors.textPrimary,
                        fontSize = KoeFontSizes.sm,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Spacer(Modifier.weight(1f))
                    if (item.isAdopted) {
                        KoeBadge("已加入热词", tint = colors.brand)
                    } else if (onAdoptTerm != null) {
                        KoePrimaryButton(
                            title = "修正并加入热词",
                            onClick = { onAdoptTerm(item.term) },
                            enabled = !isBusy,
                            isPrimary = false,
                            modifier = Modifier.testTag("adopt-term-${item.term}"),
                        )
                    }
                }
                if (item.heard.isNotEmpty()) {
                    Text(
                        text = "原识别：${item.heard.joinToString("、")}",
                        color = colors.textMuted,
                        fontSize = KoeFontSizes.xs,
                    )
                }
                if (item.definition.isNotBlank()) {
                    Body(item.definition)
                }
                citations("", StableList(item.citations))
            }
        }
    }
}

@Composable
private fun Heading(text: String) {
    Text(text, color = KoeTheme.colors.textPrimary, fontSize = KoeFontSizes.md, fontWeight = FontWeight.SemiBold)
}

@Composable
private fun Body(text: String) {
    if (text.isNotBlank()) SelectionContainer {
        Text(text, color = KoeTheme.colors.textSecondary, fontSize = KoeFontSizes.sm)
    }
}

@Composable
private fun Points(points: StableList<StructuredPointSnapshot>, citations: @Composable (String, StableList<String>) -> Unit) {
    points.items.forEach { point ->
        val claim = listOfNotNull(point.text, point.owner, point.due).joinToString(" · ")
        Body("•  $claim")
        citations(claim, StableList(point.citations))
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun Citations(
    detail: RecordDetailSnapshot, claim: String, ids: StableList<String>,
    jump: (String) -> Unit, marks: @Composable (String) -> Unit,
) {
    if (ids.items.isEmpty()) return
    val excerpt = remember(detail, claim, ids) { detail.excerpt(claim, ids.items) }
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        if (excerpt != null) {
            @Suppress("DEPRECATION")
            val clipboard = LocalClipboardManager.current
            KoeFilterChip("复制带引文的观点", false, { clipboard.setText(AnnotatedString(excerpt)) })
        }
        ids.items.forEach { id ->
            Surface(onClick = { jump(id) }, shape = KoeShapes.pill, color = KoeTheme.colors.bgSubtle) {
                Text("[$id]", Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    color = KoeTheme.colors.brand, fontSize = KoeFontSizes.xs)
            }
            marks(id)
        }
    }
}

@Composable
internal fun ChapterTimeline(chapters: StableList<SummaryChapterSnapshot>, jump: (String) -> Unit) {
    KoeCard {
        Heading("章节")
        chapters.items.forEach { chapter ->
            Surface(onClick = { jump(chapter.segmentId) }, color = KoeTheme.colors.surface1) {
                Text("${TimeLabel.duration(chapter.startMs)}   ${chapter.title}",
                    Modifier.fillMaxWidth().padding(vertical = 10.dp), color = KoeTheme.colors.brand)
            }
        }
    }
}
