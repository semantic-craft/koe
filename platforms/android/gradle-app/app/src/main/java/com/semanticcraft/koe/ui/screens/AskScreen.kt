package com.semanticcraft.koe.ui.screens

import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.semantics.semantics
import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.Send
import androidx.compose.material.icons.outlined.Forum
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.PersonOutline
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.AskMessageSnapshot
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.SourceSnapshot
import com.semanticcraft.koe.core.loadOlderRecords
import com.semanticcraft.koe.core.recordWindow
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.components.KoeEmptyState
import com.semanticcraft.koe.ui.components.KoeFilterChip
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme

@OptIn(androidx.compose.ui.ExperimentalComposeUiApi::class)
@Composable
fun AskScreen(
    store: HostSessionStore,
    onOpenSource: (SourceSnapshot) -> Unit,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
    initialQuestion: String = "",
    onQuestionLoaded: () -> Unit = {},
) {
    val ask by store.ask.collectAsStateWithLifecycle()
    val records by store.records.collectAsStateWithLifecycle()
    val recordWindow by store.recordWindow.collectAsStateWithLifecycle()
    val navigation by store.navigation.collectAsStateWithLifecycle()
    val settings by store.settings.collectAsStateWithLifecycle()
    val colors = KoeTheme.colors
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val scope = rememberCoroutineScope()

    var questionDraft by rememberSaveable { mutableStateOf("") }
    LaunchedEffect(initialQuestion) {
        if (initialQuestion.isNotEmpty()) {
            if (questionDraft.isEmpty()) questionDraft = initialQuestion
            onQuestionLoaded()
        }
    }
    var submitting by remember { mutableStateOf(false) }
    var inspectedSource by remember { mutableStateOf<SourceSnapshot?>(null) }

    val scopedRecord = (ask.recordId ?: navigation.selectedRecordId)
        ?.let { id -> records.firstOrNull { it.id == id } }

    var picking by rememberSaveable { mutableStateOf(false) }
    val listState = rememberLazyListState()
    LaunchedEffect(ask.messages.size, ask.phase) {
        val last = ask.messages.size.coerceAtLeast(1) - 1 + if (ask.phase == "pending") 1 else 0
        listState.scrollToItem(last)
    }
    if (picking) AlertDialog(
        modifier = Modifier.semantics { testTagsAsResourceId = true },
        onDismissRequest = { picking = false },
        title = { Text("选择问答记录") },
        text = {
            LazyColumn {
                item {
                    TextButton(onClick = {
                        scope.launch(start = CoroutineStart.UNDISPATCHED) {
                            if (store.sendReturningErrorAsync(HostCommand.SetAskScope("all")) == null) picking = false
                        }
                    }) { Text("全部记录") }
                }
                items(records, key = { it.id }) { record ->
                    TextButton(onClick = {
                        scope.launch(start = CoroutineStart.UNDISPATCHED) {
                            if (store.sendReturningErrorAsync(HostCommand.SetAskScope("record", record.id)) == null) picking = false
                        }
                    }, modifier = Modifier.fillMaxWidth().testTag("ask-scope-" + record.id)) { Text(record.title) }
                }
                if (recordWindow.hasMore) {
                    item(key = "ask-load-older") {
                        TextButton(
                            onClick = { store.loadOlderRecords() },
                            modifier = Modifier.fillMaxWidth().testTag("ask-scope-load-older"),
                        ) { Text("加载更早记录") }
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = { picking = false }) { Text("关闭") } },
    )

    fun submitQuestion() {
        val submittedDraft = questionDraft
        val trimmed = submittedDraft.trim()
        if (submitting || trimmed.isEmpty() || ask.phase == "pending") return
        submitting = true
        focusManager.clearFocus()
        keyboardController?.hide()
        val askScope = ask.scope
        val askRecordId = ask.recordId
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                if (store.sendReturningErrorAsync(HostCommand.Ask(trimmed, askScope, askRecordId)) == null &&
                    questionDraft == submittedDraft
                ) {
                    questionDraft = ""
                }
            } finally {
                submitting = false
            }
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(colors.bgPanel),
    ) {
        if (!compact) Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 10.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier
                    .weight(1f)
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                KoeFilterChip(
                    label = "全部记录",
                    selected = ask.scope == "all",
                    onClick = { store.send(HostCommand.SetAskScope(scope = "all", recordId = null)) },
                )
                if (records.isNotEmpty()) KoeFilterChip(
                    label = "选择记录",
                    selected = false,
                    onClick = { picking = true },
                    modifier = Modifier.testTag("ask-scope-picker"),
                    trailingIcon = Icons.Outlined.KeyboardArrowDown,
                )
                if (scopedRecord != null) {
                    KoeFilterChip(
                        label = scopedRecord.title,
                        selected = ask.scope == "record" && ask.recordId == scopedRecord.id,
                        onClick = {
                            store.send(HostCommand.SetAskScope(scope = "record", recordId = scopedRecord.id))
                        },
                    )
                }
            }

            if (!settings.provider.configured) {
                KoeBadge(
                    text = "本地检索",
                    tint = colors.textMuted,
                    modifier = Modifier.padding(end = 16.dp),
                )
            }
        }

        LazyColumn(
            state = listState,
            modifier = Modifier.weight(1f),
            contentPadding = PaddingValues(if (compact) 6.dp else 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (ask.messages.isEmpty()) {
                item(key = "ask-empty") {
                    KoeEmptyState(
                        icon = Icons.Outlined.Forum,
                        title = "向已保存的记录提问",
                        detail = "提问讨论结论、待办或决定，回答将附带可追溯的原文出处。",
                    )
                }
            } else {
                items(ask.messages, key = { it.id }) { message ->
                    AskMessageCard(
                        message = message,
                        compact = compact,
                        onOpenSource = onOpenSource,
                        onInspectSource = { source -> inspectedSource = source },
                    )
                }
            }

            if (ask.phase == "pending") {
                item(key = "ask-pending") {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        modifier = Modifier.padding(horizontal = 4.dp),
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            strokeWidth = 2.dp,
                            color = colors.accent,
                        )
                        Text(
                            text = "正在查阅相关记录…",
                            color = colors.textMuted,
                            fontSize = KoeFontSizes.xs,
                        )
                    }
                }
            }
        }

        HorizontalDivider(thickness = 0.5.dp, color = colors.border)

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .imePadding()
                .background(colors.surface0)
                .padding(horizontal = 16.dp, vertical = if (compact) 2.dp else 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (compact && records.isNotEmpty()) {
                KoeFilterChip(
                    label = scopedRecord?.title?.takeIf { ask.scope == "record" } ?: "选择记录",
                    selected = ask.scope == "record",
                    modifier = Modifier.widthIn(max = 168.dp).testTag("ask-scope-picker"),
                    onClick = { picking = true },
                )
            }
            val inputModifier = Modifier.weight(1f).testTag("ask-question-input")
            if (compact) {
                // A landscape IME can leave less than the Material field's vertical padding.
                BasicTextField(
                    value = questionDraft,
                    onValueChange = { questionDraft = it },
                    singleLine = false,
                    maxLines = 4,
                    textStyle = TextStyle(color = colors.textPrimary, fontSize = KoeFontSizes.sm),
                    cursorBrush = SolidColor(colors.accent),
                    modifier = inputModifier,
                    decorationBox = { field ->
                        Box(
                            Modifier.fillMaxWidth().heightIn(min = 40.dp)
                                .background(colors.surface1, KoeShapes.control)
                                .border(1.dp, colors.border, KoeShapes.control)
                                .padding(horizontal = 12.dp, vertical = 2.dp),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            if (questionDraft.isEmpty()) Text("问问你记下来的事…", color = colors.textMuted, fontSize = KoeFontSizes.sm)
                            field()
                        }
                    },
                )
            } else OutlinedTextField(
                value = questionDraft,
                onValueChange = { questionDraft = it },
                placeholder = {
                    Text(
                        text = "问问你记下来的事…",
                        fontSize = KoeFontSizes.sm,
                        color = colors.textMuted,
                    )
                },
                singleLine = false,
                maxLines = 4,
                shape = KoeShapes.control,
                colors = OutlinedTextFieldDefaults.colors(
                    focusedBorderColor = colors.accent,
                    unfocusedBorderColor = colors.border,
                    focusedContainerColor = colors.surface1,
                    unfocusedContainerColor = colors.surface1,
                    focusedTextColor = colors.textPrimary,
                    unfocusedTextColor = colors.textPrimary,
                ),
                modifier = inputModifier,
            )

            KoePrimaryButton(
                title = "发送",
                icon = Icons.AutoMirrored.Outlined.Send,
                isPrimary = true,
                enabled = !submitting && questionDraft.isNotBlank() && ask.phase != "pending",
                onClick = { submitQuestion() },
                modifier = Modifier.testTag("ask-question-submit"),
            )
        }
    }

    val currentSource = inspectedSource
    if (currentSource != null) {
        SourceEvidenceSheet(
            source = currentSource,
            onDismiss = { inspectedSource = null },
            onJumpToRecord = {
                inspectedSource = null
                onOpenSource(currentSource)
            },
        )
    }
}

@Composable
private fun AskMessageCard(
    message: AskMessageSnapshot,
    compact: Boolean,
    onOpenSource: (SourceSnapshot) -> Unit,
    onInspectSource: (SourceSnapshot) -> Unit,
) {
    val colors = KoeTheme.colors
    val isUser = message.role == "user"

    val body: @Composable () -> Unit = {
        SelectionContainer { Text(message.text, color = colors.textPrimary, fontSize = KoeFontSizes.sm) }
    }
    KoeCard(contentPadding = PaddingValues(if (compact) 8.dp else 16.dp)) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            if (compact) body()
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    imageVector = if (isUser) Icons.Outlined.PersonOutline else Icons.Outlined.Forum,
                    contentDescription = null,
                    tint = if (isUser) colors.textMuted else colors.brand,
                    modifier = Modifier.size(16.dp),
                )
                Text(
                    text = if (isUser) "你" else "Koe",
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    fontWeight = FontWeight.SemiBold,
                )
                if (!isUser && message.mode == "retrieval") {
                    KoeBadge(text = "原文检索", tint = colors.textMuted)
                }
                if (!isUser) {
                    Spacer(modifier = Modifier.weight(1f))
                    val clipboard = LocalContext.current.getSystemService(ClipboardManager::class.java)
                    TextButton(
                        onClick = {
                            clipboard?.setPrimaryClip(ClipData.newPlainText("Koe", message.text))
                        },
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                        modifier = Modifier.testTag("copy-" + message.id),
                    ) {
                        Text(
                            text = "复制",
                            color = colors.textSecondary,
                            fontSize = KoeFontSizes.xs,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                }
            }

            if (!compact) body()

            if (message.sources.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    message.sources.forEachIndexed { index, source ->
                        val rank = index + 1
                        Surface(
                            shape = KoeShapes.pill,
                            color = colors.bgSubtle,
                            border = BorderStroke(0.5.dp, colors.border),
                        ) {
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Box(
                                    modifier = Modifier
                                        .minimumInteractiveComponentSize()
                                        .heightIn(min = 36.dp)
                                        .testTag("ask-source-chip-$rank")
                                        .clickable { onOpenSource(source) }
                                        .padding(horizontal = 12.dp, vertical = 8.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        text = "[S$rank]",
                                        color = colors.brand,
                                        fontSize = KoeFontSizes.xs,
                                        fontWeight = FontWeight.SemiBold,
                                        style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                                    )
                                }
                                VerticalDivider(
                                    modifier = Modifier.height(16.dp),
                                    thickness = 0.5.dp,
                                    color = colors.border,
                                )
                                Box(
                                    modifier = Modifier
                                        .minimumInteractiveComponentSize()
                                        .heightIn(min = 36.dp)
                                        .clickable { onInspectSource(source) }
                                        .padding(horizontal = 12.dp, vertical = 8.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        text = "查看摘录",
                                        color = colors.textPrimary,
                                        fontSize = KoeFontSizes.xs,
                                        fontWeight = FontWeight.Medium,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
