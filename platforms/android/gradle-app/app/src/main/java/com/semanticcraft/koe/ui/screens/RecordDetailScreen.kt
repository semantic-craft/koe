package com.semanticcraft.koe.ui.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.Subject
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.StarOutline
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.VoiceSource
import com.semanticcraft.koe.core.voiceSource
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.OrganizedWritingSnapshot
import com.semanticcraft.koe.core.PendingQueueSnapshot
import com.semanticcraft.koe.core.RecordDetailSnapshot
import com.semanticcraft.koe.core.SourceSnapshot
import com.semanticcraft.koe.core.SummarySectionItem
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoeEmptyState
import com.semanticcraft.koe.ui.components.KoeFilterChip
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.leaves.AndroidPlayerBar
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

private val highlightWhitespace = Regex("\\s+")

private fun highlightPreview(quote: String): String {
    val normalized = quote.trim().replace(highlightWhitespace, " ").ifEmpty { "重点段落" }
    if (normalized.codePointCount(0, normalized.length) <= 24) return normalized
    return normalized.take(normalized.offsetByCodePoints(0, 24)) + "…"
}

private enum class DetailTab(val label: String) {
    SUMMARY("纪要"),
    TRANSCRIPT("原文"),
    HIGHLIGHTS("重点"),
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun RecordDetailScreen(
    store: HostSessionStore,
    recordId: String,
    modifier: Modifier = Modifier,
    onOpenSource: (SourceSnapshot) -> Unit = {},
    onTrashed: () -> Unit = {},
    onAsk: (String) -> Unit = {},
    compact: Boolean = false,
    onNextPending: (String) -> Unit = { store.send(HostCommand.NextPending(it)) },
) {
    val slice by store.recordDetail.collectAsStateWithLifecycle()
    val colors = KoeTheme.colors
    val scope = rememberCoroutineScope()
    var selectedTab by rememberSaveable(recordId) { mutableStateOf(DetailTab.SUMMARY) }

    val highlightToken = remember { AtomicLong(0L) }
    var highlightJump by remember(recordId) { mutableStateOf<Job?>(null) }
    DisposableEffect(recordId) {
        onDispose {
            highlightToken.incrementAndGet()
            highlightJump?.cancel()
        }
    }

    LaunchedEffect(recordId) {
        if (store.recordDetail.value.detail?.id != recordId) {
            store.send(HostCommand.SelectRecord(recordId))
        }
    }

    val detail = slice.detail?.takeIf { it.id == recordId }
    // The visible recording can be a later audio part. Rust addresses edits
    // and review commands to the owner of the whole note.
    val writing = detail?.writing
    val reviewPending = writing?.review != null ||
        slice.pendingQueue?.items?.any { it.recordId == recordId && it.action == "review" } == true
    // Keep the version the user actually opened while Rust publishes newer snapshots.
    var editing by remember(recordId) { mutableStateOf<OrganizedWritingSnapshot?>(null) }
    var reviewing by remember(recordId) { mutableStateOf<RecordDetailSnapshot?>(null) }
    val summaryState = rememberLazyListState()
    val transcriptState = rememberLazyListState()
    val highlightsState = rememberLazyListState()
    var returnTab by rememberSaveable(recordId) { mutableStateOf<DetailTab?>(null) }
    BackHandler(enabled = selectedTab == DetailTab.TRANSCRIPT && returnTab != null) {
        selectedTab = returnTab ?: DetailTab.SUMMARY
        returnTab = null
    }
    val listState = when (selectedTab) {
        DetailTab.SUMMARY -> summaryState
        DetailTab.TRANSCRIPT -> transcriptState
        DetailTab.HIGHLIGHTS -> highlightsState
    }
    val minutes = detail?.structuredMinutes?.takeUnless { detail.minutesStale }?.takeIf {
        it.overviewPoints.isNotEmpty() || it.overview.isNotBlank() || it.topics.any { topic ->
            topic.title.isNotBlank() || topic.summary.isNotBlank() || topic.citations.isNotEmpty() || topic.points.isNotEmpty()
        } || it.decisions.isNotEmpty() || it.actions.isNotEmpty() || it.questions.isNotEmpty()
    }
    val sections = remember(detail, minutes) {
        detail?.summary?.filter {
            (it.imported || minutes == null && !detail.minutesStale) &&
                (it.text.isNotBlank() || it.sources.isNotEmpty())
        }.orEmpty()
    }
    val keyedSections = remember(sections) { SummarySectionItem.keyed(sections) }
    val chapters = detail?.visibleChapters.orEmpty()
    val focusIndex = detail?.transcriptItemIndex(slice.focusSegmentId)
    fun scrollToSegment(index: Int) {
        if (selectedTab != DetailTab.TRANSCRIPT) returnTab = selectedTab
        selectedTab = DetailTab.TRANSCRIPT
        transcriptState.requestScrollToItem(index)
    }
    LaunchedEffect(recordId, slice.focusSegmentId, focusIndex) {
        focusIndex?.let(::scrollToSegment)
    }
    fun openLine(source: VoiceSource?, markMs: Long? = null, replay: Boolean = false) {
        val command = source?.open(markMs) ?: return
        val globalId = source.globalSegmentId ?: return
        val index = detail?.transcriptItemIndex(globalId) ?: return
        val token = highlightToken.incrementAndGet()
        highlightJump?.cancel()
        highlightJump = scope.launch(start = CoroutineStart.UNDISPATCHED) {
            val voice = command as? HostCommand.OpenVoiceSource
            val outcome = if (replay) {
                store.openHighlightSourceAsync(source.recordId, source.segmentId, detailId = recordId, voice = voice)
            } else {
                if (store.sendReturningErrorAsync(command) != null) return@launch
                null
            }
            if (outcome?.error != null || highlightToken.get() != token || store.recordDetail.value.detail?.id != recordId) return@launch
            scrollToSegment(index)
            if (outcome?.canAutoPlay == true) {
                store.playRecordIfPaused(
                    expectedRecordId = source.recordId,
                    expectedRequestId = outcome.expectedPlaybackRequestId,
                    detailId = recordId,
                    voice = voice,
                    isStillValid = { highlightToken.get() == token },
                )
            }
        }
    }
    fun jumpTo(segmentId: String) = openLine(detail?.voiceSource(segmentId))
    val highlights = remember(detail) {
        detail?.highlights.orEmpty().distinctBy { it.recordId to it.segmentId }.mapNotNull { source ->
            val line = detail?.voiceSource(source) ?: return@mapNotNull null
            line.globalSegmentId?.let { source to line }
        }
    }
    fun followSource(source: SourceSnapshot) {
        val line = detail?.voiceSource(source) ?: return
        if (line.open() is HostCommand.OpenVoiceSource) {
            openLine(line)
        } else {
            onOpenSource(source)
            detail.transcriptItemIndex(line.globalSegmentId)?.let(::scrollToSegment)
        }
    }
    val fallbackRecord = if (detail == null) key(store, recordId) {
        val fallback = remember(store, recordId) {
            store.records.map { records -> records.firstOrNull { it.id == recordId } }.distinctUntilChanged()
        }
        val record by fallback.collectAsStateWithLifecycle(
            initialValue = remember(store, recordId) { store.records.value.firstOrNull { it.id == recordId } },
        )
        record
    } else null

    editing?.let { original ->
        WritingEditor(original, store) { editing = null }
    }
    reviewing?.let { preview ->
        SummaryReviewSheet(preview, store, onDismiss = { reviewing = null }) { id ->
            val line = preview.voiceSource(id) ?: return@SummaryReviewSheet
            reviewing = null
            openLine(line)
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(colors.bgPanel),
    ) {
        SingleChoiceSegmentedButtonRow(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 10.dp),
        ) {
            DetailTab.entries.forEachIndexed { index, tab ->
                SegmentedButton(
                    selected = selectedTab == tab,
                    onClick = { selectedTab = tab; returnTab = null },
                    shape = SegmentedButtonDefaults.itemShape(index = index, count = DetailTab.entries.size),
                    colors = SegmentedButtonDefaults.colors(
                        activeContainerColor = colors.accent,
                        activeContentColor = colors.onAccent,
                        inactiveContainerColor = colors.surface1,
                        inactiveContentColor = colors.textSecondary,
                        activeBorderColor = colors.accent,
                        inactiveBorderColor = colors.border,
                    ),
                ) {
                    Text(text = tab.label, fontSize = KoeFontSizes.xs, fontWeight = FontWeight.Medium)
                }
            }
        }

        if (highlights.isNotEmpty() && selectedTab != DetailTab.HIGHLIGHTS && detail?.inputVersion == null && detail?.contentRevision == null) {
            Row(
                Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                highlights.forEach { (source, line) ->
                    val canReplay = detail?.firstSegmentByGlobalId(line.globalSegmentId)?.canReplay == true
                    val preview = remember(source.quote) { highlightPreview(source.quote) }
                    KoeFilterChip(
                        if (canReplay) "回听 ${TimeLabel.duration(source.startMs)} $preview" else "原话 $preview",
                        line.globalSegmentId == slice.focusSegmentId,
                        { openLine(line, replay = canReplay) },
                        Modifier.testTag("record-detail-highlight-chip-${line.globalSegmentId}"),
                    )
                }
            }
        }

        if (selectedTab == DetailTab.TRANSCRIPT && detail != null && detail.speakers.isNotEmpty()) {
            Row(
                Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                detail.speakers.forEach { speaker ->
                    KoeFilterChip("${speaker.name} · ${speaker.segmentCount}", false, { jumpTo(speaker.firstSegmentId) })
                }
            }
        }

        LazyColumn(
            state = listState,
            modifier = Modifier.weight(1f),
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (detail != null) {
                item(key = "detail-header") {
                    DetailHeaderCard(
                        detail, store, slice.pendingQueue, onNextPending, onTrashed,
                        reviewPending, onReview = { reviewing = detail.takeIf { writing?.review != null } },
                    ) { onAsk("") }
                }

                when (selectedTab) {
                    DetailTab.SUMMARY -> {
                        if (writing != null) item(key = "writing") {
                            WritingCard(detail, writing, onEdit = { editing = writing }, jump = ::jumpTo)
                        }
                        if (detail.minutesStale) item {
                            KoeCard {
                                Text(
                                    text = "原文已更新，当前纪要已过期。",
                                    color = colors.textSecondary,
                                    fontSize = KoeFontSizes.sm,
                                )
                                if (!reviewPending) KoePrimaryButton(
                                    "重新整理", { store.send(HostCommand.Summarize(detail.id)) }, enabled = !detail.isProcessing,
                                )
                            }
                        }
                        if (minutes != null) {
                            structuredOutline(
                                minutes = minutes,
                                recordTitle = detail.title,
                                onAdoptTerm = if (detail.canEditTranscript) {
                                    { term -> store.send(HostCommand.AdoptMinuteTerm(detail.id, term)) }
                                } else {
                                    null
                                },
                                isBusy = detail.isProcessing,
                            ) { claim, ids ->
                                Citations(detail, claim, ids, ::jumpTo) { id ->
                                    val segment = detail.firstSegmentByGlobalId(id)
                                    if (segment != null && segment.marksMs.isNotEmpty()) {
                                        val line = detail.voiceSource(id)
                                        ManualMarks(line, StableList(segment.marksMs)) { openLine(line, it) }
                                    }
                                }
                            }
                        }
                        if (detail.minutesStale) {
                            val sources = detail.summary.filterNot { it.imported }.flatMap { it.sources }
                                .distinctBy { it.recordId to it.segmentId }
                                .mapNotNull { source ->
                                    detail.firstSegmentByGlobalId(detail.voiceSource(source)?.globalSegmentId)?.let { source.copy(quote = it.text) }
                                }
                            if (sources.isNotEmpty()) item {
                                WorkspaceSources(StableList(sources), ::followSource, "summary")
                            }
                        }
                        if (minutes == null && sections.isEmpty() && detail.segments.isNotEmpty()) {
                            item { WorkspaceTitle("原话") }
                            items(detail.segments, key = { "quote-" + it.id }) { TranscriptSegment(it) }
                        } else {
                            items(keyedSections, key = { it.id }) { keyed ->
                                val item = keyed.section
                                KoeCard {
                                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                        if (item.title.isNotBlank()) Text(
                                            text = item.title,
                                            color = colors.textPrimary,
                                            fontSize = KoeFontSizes.md,
                                            fontWeight = FontWeight.SemiBold,
                                        )
                                        if (item.text.isNotBlank()) SelectionContainer {
                                            Text(
                                                text = item.text,
                                                color = colors.textSecondary,
                                                fontSize = KoeFontSizes.sm,
                                            )
                                        }
                                        WorkspaceSources(StableList(item.sources), ::followSource, "summary")
                                    }
                                }
                            }
                        }

                        items(slice.recordTasks, key = { "task-" + it.id }) { task ->
                            TaskItemCard(task, store, ::followSource)
                        }
                        items(slice.recordMemories, key = { "memory-" + it.id }) { memory ->
                            MemoryItemCard(memory, store, ::followSource)
                        }
                        if (minutes != null) item(key = "next-steps") {
                            KoePrimaryButton("AI 分析下一步", {
                                scope.launch {
                                    if (store.sendReturningErrorAsync(HostCommand.SetAskScope("record", recordId)) == null) {
                                        onAsk("根据这条记录，下一步最值得做什么？请列出具体行动并引用原文。")
                                    }
                                }
                            }, Modifier.fillMaxWidth())
                        }
                    }

                    DetailTab.TRANSCRIPT -> {
                        if (chapters.isNotEmpty()) item(key = "chapters") {
                            ChapterTimeline(StableList(chapters), ::jumpTo)
                        }
                        if (detail.segments.isEmpty()) {
                            item(key = "transcript-empty") {
                                KoeEmptyState(
                                    icon = Icons.AutoMirrored.Outlined.Subject,
                                    title = "暂无原文段落",
                                    detail = "录音完成转写后将按时间顺序展示原文。",
                                )
                            }
                        } else {
                            items(detail.segments, key = { it.id }) { segment ->
                                val isFocused = slice.focusSegmentId == segment.id
                                val line = detail.voiceSource(segment.id)
                                KoeCard(
                                    borderColor = if (isFocused) colors.accent else colors.border,
                                ) {
                                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                        Row(
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                                        ) {
                                            if (segment.canReplay) Surface(
                                                onClick = {
                                                    if (line?.open() is HostCommand.OpenVoiceSource) {
                                                        openLine(line, replay = true)
                                                    } else if (line == null || !store.navigation.value.hasPlayableDetailAsset) {
                                                        store.reportNativeError("这条记录没有可播放的音频。")
                                                    } else {
                                                        scope.launch(start = CoroutineStart.UNDISPATCHED) {
                                                            if (store.sendReturningErrorAsync(HostCommand.Seek(segment.startMs)) == null) {
                                                                store.send(HostCommand.Playback(true))
                                                            }
                                                        }
                                                    }
                                                },
                                                shape = KoeShapes.pill,
                                                color = colors.bgSubtle,
                                                border = BorderStroke(0.5.dp, colors.border),
                                                modifier = Modifier
                                                    .minimumInteractiveComponentSize()
                                                    .heightIn(min = 32.dp)
                                                    .testTag("segment-time-" + segment.id),
                                            ) {
                                                Text(
                                                    text = "回听 ${TimeLabel.duration(segment.startMs)}",
                                                    color = colors.brand,
                                                    fontSize = KoeFontSizes.xs,
                                                    fontWeight = FontWeight.SemiBold,
                                                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                                                )
                                            } else if (segment.timed != false) {
                                                Text(
                                                    text = TimeLabel.duration(segment.startMs),
                                                    color = colors.textSecondary,
                                                    fontSize = KoeFontSizes.xs,
                                                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                                                )
                                            }
                                            val speaker = segment.speaker
                                            if (!speaker.isNullOrBlank()) {
                                                KoeBadge(text = speaker, tint = colors.textSecondary)
                                            }
                                            if (isFocused) {
                                                KoeBadge(text = "定位段落", tint = colors.brand)
                                            }
                                        }
                                        if (segment.timed != false && segment.audioAvailable == false) {
                                            Text("这段原音不可用", color = colors.textSecondary, fontSize = KoeFontSizes.xs)
                                        }
                                        SelectionContainer {
                                            Text(
                                                text = segment.text,
                                                color = colors.textPrimary,
                                                fontSize = KoeFontSizes.sm,
                                            )
                                        }
                                        ManualMarks(line, StableList(segment.marksMs)) { openLine(line, it) }
                                        TranscriptEditors(store, detail, segment)
                                        if (line != null) Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                            KoePrimaryButton(
                                                title = "标重点",
                                                modifier = Modifier.testTag("segment-highlight-${segment.id}"),
                                                isPrimary = false,
                                                onClick = { store.send(HostCommand.AddHighlight(line.recordId, line.segmentId)) },
                                            )
                                            KoePrimaryButton(
                                                title = "建待办",
                                                isPrimary = false,
                                                onClick = { store.send(HostCommand.CreateTask(line.recordId, line.segmentId)) },
                                            )
                                            KoePrimaryButton(
                                                title = "存记忆",
                                                isPrimary = false,
                                                onClick = { store.send(HostCommand.SaveMemory(line.recordId, line.segmentId)) },
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }

                    DetailTab.HIGHLIGHTS -> {
                        if (detail.unalignedMarksMs.isNotEmpty()) item(key = "unaligned-marks") {
                            Text("未对应到原文的手动重点 · " + detail.unalignedMarksMs.joinToString("、", transform = TimeLabel::duration),
                                color = colors.textSecondary, fontSize = KoeFontSizes.sm)
                        }
                        if (highlights.isEmpty() && detail.unalignedMarksMs.isEmpty()) {
                            item(key = "highlights-empty") {
                                KoeEmptyState(
                                    icon = Icons.Outlined.StarOutline,
                                    title = "暂无重点摘录",
                                    detail = "在原文页签中点击标重点，将关键句收敛到这里。",
                                )
                            }
                        } else {
                            items(highlights, key = { it.second.globalSegmentId!! }) { (highlight, line) ->
                                KoeCard(Modifier.testTag("highlight-card-${line.globalSegmentId}").clickable { openLine(line) }) {
                                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                        ManualMarks(line, StableList(highlight.marksMs)) { openLine(line, it) }
                                        if (highlight.marksMs.isEmpty()) Text(
                                            text = "查看原话",
                                            color = colors.textMuted,
                                            fontSize = KoeFontSizes.xs,
                                            fontWeight = FontWeight.Medium,
                                            style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                                        )
                                        SelectionContainer {
                                            Text(
                                                text = highlight.quote,
                                                color = colors.textPrimary,
                                                fontSize = KoeFontSizes.sm,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if (fallbackRecord != null) {
                item(key = "fallback") {
                    KoeCard {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text(
                                text = fallbackRecord.title,
                                color = colors.textPrimary,
                                fontSize = KoeFontSizes.lg,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = fallbackRecord.preview.ifEmpty { "正在读取记录详情…" },
                                color = colors.textSecondary,
                                fontSize = KoeFontSizes.sm,
                            )
                        }
                    }
                }
            } else {
                item(key = "missing") {
                    KoeEmptyState(
                        icon = Icons.Outlined.Description,
                        title = "未找到记录详情",
                        detail = "该记录可能已移入回收站。",
                    )
                }
            }
        }

        val parts = remember(detail) { detail?.segments.orEmpty().mapNotNull { it.recordId }.distinct() }
        PlaybackContext(store, recordId, StableList(parts))
        AndroidPlayerBar(store = store, compact = compact)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun ManualMarks(line: VoiceSource?, marks: StableList<Long>, open: (Long) -> Unit) {
    if (marks.items.isEmpty()) return
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        marks.items.forEach { ms ->
            val label = "手动重点 ${TimeLabel.duration(ms)}"
            if (line?.open(ms) != null) {
                KoeFilterChip(label, false, { open(ms) }, Modifier.testTag("mark-${line.globalSegmentId}-$ms"))
            } else {
                Text(label, color = KoeTheme.colors.textSecondary, fontSize = KoeFontSizes.sm)
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun DetailHeaderCard(
    detail: RecordDetailSnapshot,
    store: HostSessionStore,
    queue: PendingQueueSnapshot?,
    onNextPending: (String) -> Unit,
    onTrashed: () -> Unit,
    reviewPending: Boolean,
    onReview: () -> Unit,
    onAsk: () -> Unit,
) {
    val navigation by store.navigation.collectAsStateWithLifecycle()
    val scope = rememberCoroutineScope()
    val pending = queue?.items?.firstOrNull { it.recordId == detail.id }
    val needsTranscription = pending?.action == "transcribe"
    var renaming by rememberSaveable(detail.id) { mutableStateOf(false) }
    var actionInFlight by remember(detail.id) { mutableStateOf(false) }
    if (renaming) TextEditorDialog("记录名称", detail.title, { renaming = false }, { value ->
        store.sendReturningErrorAsync(HostCommand.RenameRecord(detail.id, value)) == null
    }, singleLine = true)
    val colors = KoeTheme.colors
    KoeCard {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                KoeBadge(text = detail.modeLabel, tint = colors.accent)
                KoeBadge(text = detail.status, tint = colors.textSecondary)
                Spacer(modifier = Modifier.weight(1f))
                if (detail.durationMs > 0L) Text(
                    text = TimeLabel.duration(detail.durationMs),
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    fontWeight = FontWeight.Medium,
                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                )
            }

            Text(
                text = detail.title,
                color = colors.textPrimary,
                fontSize = KoeFontSizes.lg,
                fontWeight = FontWeight.SemiBold,
            )

            Text(
                text = "${TimeLabel.date(detail.createdAtEpochSec)} · ${detail.source} · ${detail.segments.size} 段原文",
                color = colors.textMuted,
                fontSize = KoeFontSizes.xs,
                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
            )
            val retryHint = detail.retryEngineHint ?: detail.completedCloudChunks.takeIf { it > 0 }?.let {
                "已保存 ${it} 段转写。重试会复用原音和配置仍匹配的片段。其余片段会重新上传，可能再次计费。"
            }
            if (retryHint != null && !detail.isProcessing && (needsTranscription || detail.canRetranscribe)) {
                Text(
                    text = retryHint,
                    color = colors.textSecondary,
                    fontSize = KoeFontSizes.sm,
                )
            }

            FlowRow(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                KoePrimaryButton(
                    title = when {
                        reviewPending -> "查看新稿"
                        needsTranscription -> "转写录音"
                        else -> "整理纪要"
                    },
                    enabled = !detail.isProcessing && (!reviewPending || detail.writing?.review != null),
                    onClick = {
                        when {
                            reviewPending -> onReview()
                            needsTranscription -> store.send(HostCommand.Transcribe(detail.id))
                            else -> store.send(HostCommand.Summarize(detail.id))
                        }
                    },
                )
                if (queue?.nextId != null) {
                    KoePrimaryButton("下一条", { onNextPending(detail.id) }, isPrimary = false)
                }
                KoePrimaryButton("问这条记录", {
                    if (actionInFlight) return@KoePrimaryButton
                    actionInFlight = true
                    scope.launch(start = CoroutineStart.UNDISPATCHED) {
                        try {
                            if (store.sendReturningErrorAsync(HostCommand.SetAskScope("record", detail.id)) == null) onAsk()
                        } finally {
                            actionInFlight = false
                        }
                    }
                }, Modifier.testTag("detail-ask"), enabled = !actionInFlight, isPrimary = false)
                KoePrimaryButton(
                    title = "导出",
                    isPrimary = false,
                    onClick = { store.bridgeActions.requestExportWorkspace(detail.id, null, "${detail.title}.md") },
                    modifier = Modifier.testTag("detail-export-button"),
                )
            }

            HorizontalDivider(thickness = 0.5.dp, color = colors.border.copy(alpha = 0.65f))

            FlowRow(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                KoePrimaryButton("重命名", { renaming = true }, Modifier.testTag("detail-rename"), isPrimary = false)
                if (detail.canRetranscribe && !needsTranscription) {
                    KoePrimaryButton(
                        title = "重新转写",
                        isPrimary = false,
                        onClick = { store.send(HostCommand.Transcribe(detail.id)) },
                    )
                }
                KoePrimaryButton(
                    title = if (detail.archived) "取消归档" else "归档",
                    modifier = Modifier.testTag("detail-archive"),
                    isPrimary = false,
                    onClick = { store.send(HostCommand.SetRecordArchived(detail.id, !detail.archived)) },
                )
                KoePrimaryButton(
                    title = "移入回收站",
                    onClick = {
                        if (actionInFlight || !detail.canTrash || store.navigation.value.savingRecordId == detail.id) return@KoePrimaryButton
                        actionInFlight = true
                        scope.launch(start = CoroutineStart.UNDISPATCHED) {
                            try {
                                if (store.sendReturningErrorAsync(HostCommand.TrashRecord(detail.id)) == null) onTrashed()
                            } finally {
                                actionInFlight = false
                            }
                        }
                    },
                    modifier = Modifier.testTag("detail-trash"),
                    isPrimary = false,
                    enabled = !actionInFlight && detail.canTrash && navigation.savingRecordId != detail.id,
                    isDestructive = true,
                )
            }
        }
    }
}

@Composable
private fun PlaybackContext(store: HostSessionStore, recordId: String, parts: StableList<String>) {
    val playback by store.playback.collectAsStateWithLifecycle()
    val part = parts.items.indexOf(playback.recordId)
    if (part < 0 && playback.recordId != recordId) return
    if (parts.items.size > 1 && part >= 0 && playback.asset != null) {
        Text("原片 ${part + 1} / ${parts.items.size}", Modifier.padding(horizontal = 16.dp),
            color = KoeTheme.colors.textSecondary, fontSize = KoeFontSizes.xs)
    }
    if (playback.lanes.none {
            it.id == "dji_tx1" || it.id == "dji_tx2" || it.id.startsWith("dji_backup")
        }
    ) return
    Row(
        modifier = Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        playback.lanes.forEach { lane ->
            FilterChip(
                selected = lane.id == playback.lane,
                enabled = lane.available,
                onClick = { store.send(HostCommand.SelectPlaybackLane(lane.id)) },
                label = { Text(lane.label) },
                modifier = Modifier.testTag("lane-${lane.id}"),
            )
        }
    }
}
