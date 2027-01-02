package com.semanticcraft.koe.ui.leaves

import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.progressSemantics
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.platform.playback.PlaybackSpeed
import com.semanticcraft.koe.platform.playback.PlaybackSpeedStore
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme

@Composable
fun AndroidPlayerBar(
    store: HostSessionStore,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
) {
    val playback by store.playback.collectAsStateWithLifecycle()
    val nav by store.navigation.collectAsStateWithLifecycle()
    val asset = playback.asset ?: return
    if (playback.recordId != nav.detailId) return
    val speed = PlaybackSpeed.fromRate(playback.rate)

    val colors = KoeTheme.colors
    val durationMs = (asset.durationNs / 1_000_000L).takeIf { it > 0L } ?: nav.detailDurationMs.coerceAtLeast(1L)
    var dragPosition by remember(playback.recordId, playback.lane, durationMs) { mutableStateOf<Long?>(null) }
    val position = dragPosition ?: playback.positionMs
    var laneMenuExpanded by remember { mutableStateOf(false) }

    Surface(
        modifier = modifier
            .fillMaxWidth()
            .testTag("android-player-bar"),
        color = colors.surface0,
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            HorizontalDivider(thickness = 0.5.dp, color = colors.border)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = if (compact) 4.dp else 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                val seekModifier = Modifier.weight(1f).testTag("player-seek")
                    .semantics { contentDescription = "播放进度" }
                val finishSeek = {
                    dragPosition?.let { store.send(HostCommand.Seek(it)) }
                    dragPosition = null
                }
                if (asset.waveformPeaks.isEmpty()) {
                    Slider(
                        value = position.coerceIn(0L, durationMs).toFloat(),
                        onValueChange = { dragPosition = it.toLong() },
                        onValueChangeFinished = finishSeek,
                        valueRange = 0f..durationMs.toFloat(),
                        colors = SliderDefaults.colors(
                            thumbColor = colors.brand,
                            activeTrackColor = colors.brand,
                            inactiveTrackColor = colors.surfaceContainerHigh,
                        ),
                        modifier = seekModifier,
                    )
                } else {
                    key(playback.recordId, playback.lane) {
                        WaveformSeek(
                            peaks = StableList(asset.waveformPeaks),
                            position = position,
                            duration = durationMs,
                            onPreview = { dragPosition = it },
                            onFinish = finishSeek,
                            modifier = seekModifier,
                        )
                    }
                }

                Text(
                    text = "${TimeLabel.duration(position)} / ${TimeLabel.duration(durationMs)}",
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    fontWeight = FontWeight.Medium,
                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                    modifier = Modifier.testTag("player-position-label"),
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                fun skip(delta: Long) {
                    store.send(HostCommand.Seek(PlaybackSpeedStore.clampedSeekMs(playback.positionMs, delta, durationMs)))
                }
                IconButton(onClick = { skip(-15_000L) }, modifier = Modifier.testTag("player-skip-backward")) {
                    Text("−15", Modifier.semantics { contentDescription = "后退15秒" }, color = colors.textPrimary)
                }
                Surface(
                    onClick = { store.send(HostCommand.Playback(isPlaying = !playback.isPlaying)) },
                    modifier = Modifier
                        .minimumInteractiveComponentSize()
                        .size(40.dp)
                        .testTag("player-toggle-button")
                        .semantics {
                            contentDescription = if (playback.isPlaying) "暂停播放" else "开始播放"
                        },
                    shape = KoeShapes.pill,
                    color = colors.accent,
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = if (playback.isPlaying) Icons.Filled.Pause else Icons.Filled.PlayArrow,
                            contentDescription = null,
                            tint = colors.onAccent,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }
                IconButton(onClick = { skip(15_000L) }, modifier = Modifier.testTag("player-skip-forward")) {
                    Text("+15", Modifier.semantics { contentDescription = "前进15秒" }, color = colors.textPrimary)
                }
                Spacer(Modifier.weight(1f))
                Surface(
                    onClick = {
                        val next = speed.next()
                        PlaybackSpeedStore.save(next)
                        store.send(HostCommand.SetPlaybackRate(next.rate))
                    },
                    modifier = Modifier.minimumInteractiveComponentSize().width(64.dp).testTag("player-speed-button"),
                    shape = KoeShapes.pill,
                    color = colors.brandSoft,
                ) {
                    Box(Modifier.padding(vertical = 6.dp), contentAlignment = Alignment.Center) {
                        Text(speed.label, color = colors.brand, fontSize = KoeFontSizes.sm, fontWeight = FontWeight.Medium)
                    }
                }

                if (playback.lanes.size > 1) {
                    Box {
                        val activeLaneLabel = playback.lanes
                            .firstOrNull { it.id == playback.lane }
                            ?.label ?: "音源"
                        Surface(
                            onClick = { laneMenuExpanded = true },
                            color = colors.surface0,
                            modifier = Modifier.minimumInteractiveComponentSize(),
                        ) {
                            KoeBadge(text = activeLaneLabel, tint = colors.textSecondary)
                        }
                        DropdownMenu(
                            expanded = laneMenuExpanded,
                            onDismissRequest = { laneMenuExpanded = false },
                        ) {
                            playback.lanes.forEach { lane ->
                                DropdownMenuItem(
                                    text = { Text(text = lane.label, fontSize = KoeFontSizes.xs) },
                                    enabled = lane.available,
                                    onClick = {
                                        laneMenuExpanded = false
                                        store.send(HostCommand.SelectPlaybackLane(lane.id))
                                    },
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
internal fun WaveformSeek(
    peaks: StableList<Int>,
    position: Long,
    duration: Long,
    onPreview: (Long?) -> Unit,
    onFinish: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = KoeTheme.colors
    val maximum = remember(peaks) { (peaks.items.maxOrNull() ?: 1).coerceAtLeast(1) }
    val progress = position.coerceIn(0L, duration).toFloat()
    val currentPreview by rememberUpdatedState(onPreview)
    val currentFinish by rememberUpdatedState(onFinish)
    val currentProgress by rememberUpdatedState(progress)
    val playedColor = colors.brand
    val remainingColor = colors.surfaceContainerHigh
    // Read progress only while drawing so ticks invalidate the paint, not the peak buckets.
    val waveform = remember(peaks, duration, playedColor, remainingColor) {
        Modifier.drawWithCache {
            val count = minOf(peaks.items.size, (size.width / 4.dp.toPx()).toInt().coerceAtLeast(1))
            val step = size.width / count
            val stroke = minOf(3.dp.toPx(), step * 0.7f)
            val heights = FloatArray(count) { i ->
                val start = i * peaks.items.size / count
                val end = (i + 1) * peaks.items.size / count
                val peak = (start until end).maxOf { peaks.items[it] }
                maxOf(1.dp.toPx(), size.height * 0.35f * peak / maximum)
            }
            onDrawBehind {
                val played = currentProgress / duration * count
                for (i in heights.indices) {
                    val x = (i + 0.5f) * step
                    drawLine(
                        if (i < played) playedColor else remainingColor,
                        Offset(x, center.y - heights[i]),
                        Offset(x, center.y + heights[i]),
                        stroke,
                        StrokeCap.Round,
                    )
                }
            }
        }
    }
    Spacer(
        modifier = modifier.height(48.dp)
            .progressSemantics(progress, 0f..duration.toFloat())
            .semantics {
                setProgress {
                    currentPreview(it.toLong().coerceIn(0L, duration))
                    currentFinish()
                    true
                }
            }
            .pointerInput(duration, peaks) {
                awaitEachGesture {
                    var change = awaitFirstDown()
                    try {
                        while (!change.isConsumed) {
                            val fraction = (change.position.x / size.width).coerceIn(0f, 1f)
                            currentPreview((duration * fraction.toDouble()).toLong())
                            change.consume()
                            if (!change.pressed) {
                                currentFinish()
                                break
                            }
                            val id = change.id
                            change = awaitPointerEvent().changes.firstOrNull { it.id == id } ?: break
                        }
                    } finally {
                        currentPreview(null)
                    }
                }
            }
            .then(waveform),
    )
}

@Composable
fun AndroidMiniPlayerBar(
    store: HostSessionStore,
    visibleRecordId: String?,
    onOpenRecord: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val playback by store.playback.collectAsStateWithLifecycle()
    val asset = playback.asset ?: return
    val id = playback.recordId ?: return
    if (id == visibleRecordId) return
    val records by store.records.collectAsStateWithLifecycle()
    val record = remember(records, id) { records.firstOrNull { it.id == id } }
    val duration = record?.durationMs?.takeIf { it > 0 } ?: asset.durationNs / 1_000_000
    val colors = KoeTheme.colors
    Surface(
        onClick = { onOpenRecord(id) },
        color = colors.surface0,
        modifier = modifier
            .fillMaxWidth()
            .testTag("mini-player-bar"),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            HorizontalDivider(thickness = 0.5.dp, color = colors.border)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .padding(start = 4.dp, end = 16.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                IconButton(onClick = { store.send(HostCommand.Playback(!playback.isPlaying)) }) {
                    Icon(
                        imageVector = if (playback.isPlaying) Icons.Filled.Pause else Icons.Filled.PlayArrow,
                        contentDescription = if (playback.isPlaying) "暂停播放" else "开始播放",
                        tint = colors.accent,
                        modifier = Modifier.size(20.dp),
                    )
                }
                Text(
                    text = record?.title ?: "录音回放",
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.sm,
                    fontWeight = FontWeight.Medium,
                    modifier = Modifier.weight(1f),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "${TimeLabel.duration(playback.positionMs)} / ${TimeLabel.duration(duration)}",
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                )
            }
        }
    }
}
