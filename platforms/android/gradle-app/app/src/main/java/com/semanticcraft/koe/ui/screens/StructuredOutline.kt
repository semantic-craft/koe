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

internal fun RecordDetailSnapshot.transcriptItemIndex(segmentId: String?): Int? {
    val segment = segments.indexOfFirst { it.id == segmentId }
    if (segment < 0) return null
    val headerItems = if (!minutesStale && !structuredMinutes?.chapters.isNullOrEmpty()) 2 else 1
    return headerItems + segment
}

internal fun LazyListScope.structuredOutline(minutes: StructuredMinutesSnapshot, recordTitle: String, jump: (String) -> Unit) {
    item(key = "overview") {
        KoeCard {
            Heading(minutes.title.takeIf { it.isNotBlank() && it != recordTitle } ?: "总览")
            Body(minutes.overview)
        }
    }
    itemsIndexed(minutes.topics, key = { index, _ -> "topic-$index" }) { index, topic ->
        KoeCard {
            Heading("${index + 1}  ${topic.title}")
            Body(topic.summary)
            Citations(StableList(topic.citations), jump)
            Points(StableList(topic.points), jump)
        }
    }
    for ((label, points) in listOf("决策" to minutes.decisions, "行动" to minutes.actions, "问题" to minutes.questions)) {
        if (points.isNotEmpty()) item(key = label) {
            KoeCard {
                Heading(label)
                Points(StableList(points), jump)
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
private fun Points(points: StableList<StructuredPointSnapshot>, jump: (String) -> Unit) {
    points.items.forEach { point ->
        Body("•  " + listOfNotNull(point.text, point.owner, point.due).joinToString(" · "))
        Citations(StableList(point.citations), jump)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Citations(ids: StableList<String>, jump: (String) -> Unit) {
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        ids.items.forEach { id ->
            Surface(onClick = { jump(id) }, shape = KoeShapes.pill, color = KoeTheme.colors.bgSubtle) {
                Text("[$id]", Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    color = KoeTheme.colors.brand, fontSize = KoeFontSizes.xs)
            }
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
