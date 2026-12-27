package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.semanticcraft.koe.core.RecordDetailSnapshot
import com.semanticcraft.koe.core.StructuredMinutesSnapshot
import com.semanticcraft.koe.core.StructuredPointSnapshot
import com.semanticcraft.koe.core.SummaryChapterSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTheme

internal val RecordDetailSnapshot.visibleChapters: List<SummaryChapterSnapshot>
    get() {
        val minutes = structuredMinutes?.takeUnless { minutesStale } ?: return emptyList()
        return minutes.chapters.takeUnless {
            mode == "quick_note" && segments.size == 1 && it.size == 1 && minutes.topics.size <= 1
        }.orEmpty()
    }

internal fun RecordDetailSnapshot.transcriptItemIndex(segmentId: String?): Int? {
    val segment = segments.indexOfFirst { it.id == segmentId }
    if (segment < 0) return null
    val headerItems = if (visibleChapters.isEmpty()) 1 else 2
    return headerItems + segment
}

internal fun LazyListScope.structuredOutline(minutes: StructuredMinutesSnapshot, recordTitle: String, citations: @Composable (StableList<String>) -> Unit) {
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
            citations(StableList(topic.citations))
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
private fun Points(points: StableList<StructuredPointSnapshot>, citations: @Composable (StableList<String>) -> Unit) {
    points.items.forEach { point ->
        Body("•  " + listOfNotNull(point.text, point.owner, point.due).joinToString(" · "))
        citations(StableList(point.citations))
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun Citations(ids: StableList<String>, jump: (String) -> Unit, marks: @Composable (String) -> Unit) {
    if (ids.items.isEmpty()) return
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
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
