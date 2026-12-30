package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowForward
import androidx.compose.material.icons.outlined.Bolt
import androidx.compose.material.icons.outlined.EditNote
import androidx.compose.material.icons.outlined.GraphicEq
import androidx.compose.material.icons.outlined.Headphones
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.KeyboardArrowUp
import androidx.compose.material.icons.outlined.Mic
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material.icons.outlined.Summarize
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSection
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.ModePickerCardSnapshot
import com.semanticcraft.koe.core.ModePickerSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.core.TodaySlice
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoeInfoTip
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch

@Composable
fun TodayScreen(
    store: HostSessionStore,
    onOpenWorkspace: (AndroidModeWorkspaceRoute) -> Unit,
    onOpenRecording: (String, HostCommand) -> Unit,
    modifier: Modifier = Modifier,
    onOpenCaptureSource: () -> Unit = {},
    onOpenDevice: () -> Unit = {},
) {
    val today by store.today.collectAsStateWithLifecycle()
    val colors = KoeTheme.colors
    val cards = today.picker?.cards?.takeIf { it.isNotEmpty() } ?: ModePickerSnapshot.defaultCards

    LazyColumn(
        modifier = modifier
            .fillMaxSize()
            .background(colors.bgPanel),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item(key = "today-header") {
            TodayHeaderCard(today, onOpenCaptureSource)
            DjiImportShortcut(onOpenDevice)
        }

        if (today.resumeListening != null || today.pendingQueue.items.isNotEmpty()) {
            item(key = "today-recordings") {
                TodayRecordings(today, onOpenRecording)
            }
        }

        item(key = "quick-note-card") {
            QuickNoteComposer(store)
        }

        items(cards, key = { it.id }) { card ->
            ModePickerCard(
                card = card,
                onToggle = { store.toggleModeSession(card) },
                onEnterWorkspace = { onOpenWorkspace(workspaceRouteFor(card.id)) },
            )
        }
    }
}

@Composable
private fun TodayRecordings(today: TodaySlice, onOpen: (String, HostCommand) -> Unit) {
    val colors = KoeTheme.colors
    val queue = today.pendingQueue
    val items = queue.items.take(20)
    var expanded by rememberSaveable { mutableStateOf(false) }
    KoeCard(contentPadding = PaddingValues(horizontal = 16.dp, vertical = 8.dp)) {
        today.resumeListening?.let { resume ->
            val position = TimeLabel.duration(resume.positionMs)
            val duration = TimeLabel.duration(resume.durationMs)
            RecordingShortcut(
                title = resume.title,
                subtitle = "继续回听 · $position / $duration",
                icon = Icons.Outlined.Headphones,
                onClick = { onOpen(resume.recordId, HostCommand.ResumeListening(resume.recordId)) },
            )
            if (items.isNotEmpty()) HorizontalDivider(color = colors.border)
        }
        if (items.isNotEmpty()) {
            val canExpand = items.size > 1
            val toggle = if (!canExpand) Modifier else Modifier
                .clickable(role = Role.Button, onClickLabel = if (expanded) "收起" else "展开") { expanded = !expanded }
                .heightIn(min = 48.dp)
            Row(
                modifier = Modifier.fillMaxWidth().then(toggle),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "待处理录音 ${queue.totalCount} 条",
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.sm,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.weight(1f),
                )
                if (canExpand) {
                    Text(
                        text = when {
                            expanded -> "收起"
                            queue.totalCount > items.size -> "展开前 ${items.size} 条"
                            else -> "展开"
                        },
                        color = colors.textSecondary,
                        fontSize = KoeFontSizes.xs,
                    )
                    Icon(
                        imageVector = if (expanded) Icons.Outlined.KeyboardArrowUp else Icons.Outlined.KeyboardArrowDown,
                        contentDescription = null,
                        tint = colors.textSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
            val visibleItems = if (expanded) items else items.take(1)
            visibleItems.forEach { item ->
                RecordingShortcut(
                    title = item.title,
                    subtitle = item.reason,
                    icon = if (item.action == "transcribe") Icons.Outlined.GraphicEq else Icons.Outlined.Summarize,
                    onClick = { onOpen(item.recordId, HostCommand.OpenPending(item.recordId)) },
                )
            }
        }
    }
}

@Composable
private fun RecordingShortcut(title: String, subtitle: String, icon: ImageVector, onClick: () -> Unit) {
    val colors = KoeTheme.colors
    Row(
        modifier = Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).heightIn(min = 48.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(icon, contentDescription = null, tint = colors.accent, modifier = Modifier.size(20.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                text = title,
                color = colors.textPrimary,
                fontSize = KoeFontSizes.sm,
                fontWeight = FontWeight.Medium,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = subtitle,
                color = colors.textSecondary,
                fontSize = KoeFontSizes.xs,
                style = TextStyle(fontFeatureSettings = KoeTabularDigits),
            )
        }
        Icon(
            imageVector = Icons.AutoMirrored.Outlined.ArrowForward,
            contentDescription = null,
            tint = colors.textSecondary,
            modifier = Modifier.size(18.dp),
        )
    }
}

@Composable
internal fun QuickNoteComposer(store: HostSessionStore) {
    val colors = KoeTheme.colors
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val scope = rememberCoroutineScope()
    var quickNoteDraft by rememberSaveable { mutableStateOf("") }
    var saving by remember { mutableStateOf(false) }

    fun submitQuickNote() {
        val submittedDraft = quickNoteDraft
        val trimmed = submittedDraft.trim()
        if (saving || trimmed.isEmpty()) return
        saving = true
        focusManager.clearFocus()
        keyboardController?.hide()
        val title = trimmed.take(24)
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                val error = store.sendReturningErrorAsync(HostCommand.CreateNote(title = title, text = trimmed, stayOnPage = true))
                if (error == null && quickNoteDraft == submittedDraft) {
                    quickNoteDraft = ""
                }
            } finally {
                saving = false
            }
        }
    }

    KoeCard {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    imageVector = Icons.Outlined.EditNote,
                    contentDescription = null,
                    tint = colors.accent,
                    modifier = Modifier.size(18.dp),
                )
                Text(
                    text = "快速文字闪记",
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.sm,
                    fontWeight = FontWeight.SemiBold,
                )
                Spacer(modifier = Modifier.weight(1f))
                KoeInfoTip(
                    title = "文字闪记",
                    message = "输入文字后按完成或点击保存，将直接写入本地 Rust 工作区。",
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = quickNoteDraft,
                    onValueChange = { quickNoteDraft = it },
                    placeholder = {
                        Text(
                            text = "快速记下一段想法…",
                            fontSize = KoeFontSizes.sm,
                            color = colors.textMuted,
                        )
                    },
                    singleLine = true,
                    shape = KoeShapes.control,
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = colors.accent,
                        unfocusedBorderColor = colors.border,
                        focusedContainerColor = colors.bgSubtle,
                        unfocusedContainerColor = colors.bgSubtle,
                        focusedTextColor = colors.textPrimary,
                        unfocusedTextColor = colors.textPrimary,
                    ),
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { submitQuickNote() }),
                    modifier = Modifier
                        .weight(1f)
                        .testTag("quick-note-input"),
                )

                KoePrimaryButton(
                    title = "保存",
                    isPrimary = true,
                    enabled = !saving && quickNoteDraft.isNotBlank(),
                    onClick = { submitQuickNote() },
                    modifier = Modifier.testTag("quick-note-submit"),
                )
            }
        }
    }
}

@Composable
private fun TodayHeaderCard(today: TodaySlice, onOpenCaptureSource: () -> Unit) {
    val colors = KoeTheme.colors
    KoeCard(shape = KoeShapes.largeCard) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = "模式选择",
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.lg,
                    fontWeight = FontWeight.SemiBold,
                )
                KoeInfoTip(
                    title = "模式说明",
                    message = "三种模式共享本地录音与转写引擎，按场景独立组织内容。进入工作区不会自动开始录音。",
                )
                Spacer(modifier = Modifier.weight(1f))
                Surface(
                    onClick = onOpenCaptureSource,
                    shape = KoeShapes.pill,
                    color = colors.bgSubtle,
                    border = BorderStroke(0.5.dp, colors.border),
                    modifier = Modifier
                        .minimumInteractiveComponentSize()
                        .heightIn(min = 36.dp)
                        .testTag("today-capture-source-button"),
                ) {
                    Row(
                        modifier = Modifier.padding(start = 10.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Outlined.Mic,
                            contentDescription = null,
                            tint = colors.textSecondary,
                            modifier = Modifier.size(14.dp),
                        )
                        Text(
                            text = today.picker?.sourceLabel ?: today.captureSelectedLabel,
                            color = colors.textPrimary,
                            fontSize = KoeFontSizes.xs,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Icon(
                            imageVector = Icons.Outlined.KeyboardArrowDown,
                            contentDescription = null,
                            tint = colors.textMuted,
                            modifier = Modifier.size(16.dp),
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
                    text = "共 ${today.recordCount} 条记录 · 待确认行动 ${today.proposedActionCount} 项",
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                    modifier = Modifier.weight(1f),
                )
                KoeBadge(
                    text = today.picker?.sourceBadge ?: today.captureSelectedBadge,
                    tint = colors.textSecondary,
                )
            }
        }
    }
}

@Composable
private fun ModePickerCard(
    card: ModePickerCardSnapshot,
    onToggle: () -> Unit,
    onEnterWorkspace: () -> Unit,
) {
    val colors = KoeTheme.colors
    KoeCard(
        borderColor = if (card.isSessionActive) colors.brand.copy(alpha = 0.4f) else colors.border,
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Surface(
                    shape = KoeShapes.control,
                    color = if (card.isSessionActive) colors.brandSoft else colors.bgSubtle,
                    modifier = Modifier.size(36.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = modeIconFor(card.id),
                            contentDescription = null,
                            tint = if (card.isSessionActive) colors.brand else colors.accent,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }

                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = card.title,
                            color = colors.textPrimary,
                            fontSize = KoeFontSizes.md,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        KoeBadge(
                            text = card.statusBadge,
                            tint = if (card.isSessionActive) colors.brand else colors.textSecondary,
                        )
                    }
                    Text(
                        text = card.metricText,
                        color = colors.textMuted,
                        fontSize = KoeFontSizes.xs,
                        style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            Text(
                text = card.subtitle,
                color = colors.textSecondary,
                fontSize = KoeFontSizes.xs,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Switch(
                        checked = card.isSessionActive,
                        onCheckedChange = { onToggle() },
                        enabled = card.canToggleSession,
                        colors = SwitchDefaults.colors(
                            checkedThumbColor = Color.White,
                            checkedTrackColor = colors.brand,
                            uncheckedThumbColor = colors.textMuted,
                            uncheckedTrackColor = colors.bgSubtle,
                            uncheckedBorderColor = colors.border,
                        ),
                        modifier = Modifier
                            .testTag("mode-switch-${card.id}")
                            .semantics {
                                contentDescription = "${card.title}录音开关"
                            },
                    )
                    Text(
                        text = if (card.isSessionActive) "录音中" else "待机",
                        color = if (card.isSessionActive) colors.brand else colors.textSecondary,
                        fontSize = KoeFontSizes.xs,
                        fontWeight = FontWeight.Medium,
                    )
                }

                KoePrimaryButton(
                    title = "进入工作区",
                    icon = Icons.AutoMirrored.Outlined.ArrowForward,
                    isPrimary = card.isSessionActive,
                    onClick = onEnterWorkspace,
                    modifier = Modifier.testTag("enter-workspace-" + card.id),
                )
            }
        }
    }
}

private fun workspaceRouteFor(cardId: String): AndroidModeWorkspaceRoute =
    when (cardId) {
        HostSection.ALL_DAY.rawValue -> AndroidModeWorkspaceRoute.ALL_DAY
        HostSection.LIVE_MINUTES.rawValue -> AndroidModeWorkspaceRoute.LIVE_MINUTES
        else -> AndroidModeWorkspaceRoute.QUICK_NOTE
    }

private fun modeIconFor(cardId: String): ImageVector =
    when (cardId) {
        HostSection.NOTES.rawValue -> Icons.Outlined.Bolt
        HostSection.ALL_DAY.rawValue -> Icons.Outlined.Schedule
        HostSection.LIVE_MINUTES.rawValue -> Icons.Outlined.Summarize
        else -> Icons.Outlined.GraphicEq
    }
