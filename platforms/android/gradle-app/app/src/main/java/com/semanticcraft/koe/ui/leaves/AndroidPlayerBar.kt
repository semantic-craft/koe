package com.semanticcraft.koe.ui.leaves

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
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
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.components.KoeBadge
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
    if (playback.asset == null || playback.recordId != nav.detailId) return

    val colors = KoeTheme.colors
    val durationMs = nav.detailDurationMs.coerceAtLeast(1L)
    var dragPosition by remember(playback.recordId, playback.lane) { mutableStateOf<Long?>(null) }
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

                Slider(
                    value = position.coerceIn(0L, durationMs).toFloat(),
                    onValueChange = { dragPosition = it.toLong() },
                    onValueChangeFinished = {
                        dragPosition?.let { store.send(HostCommand.Seek(it)) }
                        dragPosition = null
                    },
                    valueRange = 0f..durationMs.toFloat(),
                    colors = SliderDefaults.colors(
                        thumbColor = colors.brand,
                        activeTrackColor = colors.brand,
                        inactiveTrackColor = colors.surfaceContainerHigh,
                    ),
                    modifier = Modifier
                        .weight(1f)
                        .testTag("player-seek")
                        .semantics { contentDescription = "播放进度" },
                )

                Text(
                    text = "${TimeLabel.duration(position)} / ${TimeLabel.duration(nav.detailDurationMs)}",
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    fontWeight = FontWeight.Medium,
                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                    modifier = Modifier.testTag("player-position-label"),
                )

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
    val record = records.firstOrNull { it.id == id }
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
