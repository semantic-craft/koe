package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Clear
import androidx.compose.material.icons.outlined.DeleteOutline
import androidx.compose.material.icons.outlined.Inbox
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.SwipeToDismissBox
import androidx.compose.material3.SwipeToDismissBoxValue
import androidx.compose.material3.Text
import androidx.compose.material3.rememberSwipeToDismissBoxState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.RecordFilterCategory
import com.semanticcraft.koe.core.RecordSearchHitSnapshot
import com.semanticcraft.koe.core.SourceSnapshot
import com.semanticcraft.koe.core.loadOlderRecords
import com.semanticcraft.koe.core.matches
import com.semanticcraft.koe.core.recordSearch
import com.semanticcraft.koe.core.recordsSlice
import com.semanticcraft.koe.core.searchRecords
import com.semanticcraft.koe.ui.components.KoeEmptyState
import com.semanticcraft.koe.ui.components.KoeFilterChip
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.components.StableList
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTabularDigits
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

private const val SEARCH_DEBOUNCE_MS = 180L
private const val MAX_SEARCH_QUERY_CHARS = 256

private data class RecordsNavigation(val savingRecordId: String?, val trashCount: Int)

private val stringListSaver = listSaver<List<String>, String>(
    save = { it },
    restore = { it },
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun RecordsScreen(
    store: HostSessionStore,
    onSelectRecord: (String) -> Unit,
    modifier: Modifier = Modifier,
    onOpenSource: ((SourceSnapshot) -> Unit)? = null,
) {
    val recordsSlice by store.recordsSlice.collectAsStateWithLifecycle()
    val records = recordsSlice.records
    val activeWindow = recordsSlice.recordWindow
    val activeSearch = recordsSlice.recordSearch
    val navigationStates = remember(store) {
        store.navigation.map { RecordsNavigation(it.savingRecordId, it.trashCount) }.distinctUntilChanged()
    }
    val navigation by navigationStates.collectAsStateWithLifecycle(
        initialValue = remember(store) {
            store.navigation.value.let { RecordsNavigation(it.savingRecordId, it.trashCount) }
        },
    )
    val colors = KoeTheme.colors
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val scope = rememberCoroutineScope()

    var searchQuery by rememberSaveable { mutableStateOf(activeSearch.query) }
    var lastDispatchedQuery by remember { mutableStateOf(activeSearch.query) }
    var filterCategory by rememberSaveable { mutableStateOf(RecordFilterCategory.ALL) }
    var showTrashSheet by rememberSaveable { mutableStateOf(false) }

    var sort by rememberSaveable { mutableStateOf(RecordSort.NEWEST) }
    var project by rememberSaveable { mutableStateOf<String?>(null) }
    var selecting by rememberSaveable { mutableStateOf(false) }
    var selectedIds by rememberSaveable(stateSaver = stringListSaver) { mutableStateOf(emptyList()) }
    var trashingIds by remember { mutableStateOf(emptySet<String>()) }

    val trimmedQuery = searchQuery.trim().take(MAX_SEARCH_QUERY_CHARS)
    val isSearchActive = trimmedQuery.isNotEmpty()
    val searchPending = isSearchActive && activeSearch.query != trimmedQuery

    LaunchedEffect(isSearchActive) {
        if (isSearchActive && (selecting || selectedIds.isNotEmpty())) {
            selecting = false
            selectedIds = emptyList()
        }
    }

    LaunchedEffect(trimmedQuery) {
        if (trimmedQuery.isEmpty()) {
            if (lastDispatchedQuery.isNotEmpty() || store.recordSearch.value.query.isNotEmpty()) {
                lastDispatchedQuery = ""
                store.searchRecords("")
            }
        } else if (lastDispatchedQuery != trimmedQuery && store.recordSearch.value.query != trimmedQuery) {
            delay(SEARCH_DEBOUNCE_MS)
            if (lastDispatchedQuery != trimmedQuery && store.recordSearch.value.query != trimmedQuery) {
                lastDispatchedQuery = trimmedQuery
                store.searchRecords(trimmedQuery)
            }
        }
    }

    fun trashRecord(recordId: String) {
        if (recordId in trashingIds) return
        trashingIds = trashingIds + recordId
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                store.sendReturningErrorAsync(HostCommand.TrashRecord(recordId))
            } finally {
                trashingIds = trashingIds - recordId
            }
        }
    }

    fun openSearchHit(hit: RecordSearchHitSnapshot) {
        val segmentId = hit.matchedSegmentId?.takeIf(String::isNotBlank)
        if (segmentId != null) {
            val source = SourceSnapshot(
                recordId = hit.record.id,
                segmentId = segmentId,
                title = hit.record.title,
                quote = hit.snippet,
                startMs = hit.startMs ?: 0L,
            )
            if (onOpenSource != null) {
                onOpenSource(source)
            } else {
                store.send(HostCommand.OpenSource(recordId = source.recordId, segmentId = source.segmentId))
            }
        } else {
            onSelectRecord(hit.record.id)
        }
    }

    val projects = remember(activeWindow.distinctProjects, records) {
        val fromWindow = activeWindow.distinctProjects
            .filter(String::isNotBlank)
            .distinct()
            .sorted()
        if (fromWindow.isNotEmpty()) {
            fromWindow
        } else {
            records.mapNotNull { it.project?.takeIf(String::isNotBlank) }.distinct().sorted()
        }
    }
    val filteredRecords = remember(records, filterCategory, project) {
        records.filter {
            it.matches(filterCategory, "") && (project == null || it.project.orEmpty().ifBlank { "" } == project)
        }
    }
    val filteredHits = remember(activeSearch, trimmedQuery, filterCategory, project) {
        if (trimmedQuery.isEmpty() || activeSearch.query != trimmedQuery) {
            emptyList()
        } else {
            activeSearch.hits.filter { hit ->
                hit.record.matches(filterCategory, "") &&
                    (project == null || hit.record.project.orEmpty().ifBlank { "" } == project)
            }
        }
    }
    val sortedRecords = remember(filteredRecords, sort) {
        filteredRecords.sortedWith(sort.order)
    }
    val selectedIdSet = remember(selectedIds) { selectedIds.toSet() }
    val selected = remember(sortedRecords, selectedIdSet) {
        sortedRecords.filter { it.id in selectedIdSet }
    }
    LaunchedEffect(filteredRecords) {
        val nextIds = selected.map { it.id }
        if (nextIds != selectedIds) selectedIds = nextIds
    }

    val exportableRecords = remember(isSearchActive, filteredHits, filteredRecords) {
        if (isSearchActive) filteredHits.map { it.record } else filteredRecords
    }
    val countLabel = when {
        searchPending -> "正在搜索全历史…"
        isSearchActive -> {
            val hasLocalFilter = filterCategory != RecordFilterCategory.ALL || project != null
            val displayCount = if (hasLocalFilter) filteredHits.size else activeSearch.totalHits
            "共 $displayCount 条匹配记录"
        }
        else -> "共 ${filteredRecords.size} 条记录"
    }

    LazyColumn(
        modifier = modifier.fillMaxSize().background(colors.bgPanel),
        contentPadding = PaddingValues(bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item(key = "records-controls") {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 10.dp, bottom = 2.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = searchQuery,
                    onValueChange = { searchQuery = it },
                    placeholder = {
                        Text(
                            text = "搜索记录标题或内容…",
                            fontSize = KoeFontSizes.sm,
                            color = colors.textMuted,
                        )
                    },
                    leadingIcon = {
                        Icon(
                            imageVector = Icons.Outlined.Search,
                            contentDescription = null,
                            tint = colors.textMuted,
                            modifier = Modifier.size(18.dp),
                        )
                    },
                    trailingIcon = {
                        if (searchQuery.isNotEmpty()) {
                            IconButton(
                                onClick = { searchQuery = "" },
                                modifier = Modifier.testTag("records-search-clear"),
                            ) {
                                Icon(
                                    imageVector = Icons.Outlined.Clear,
                                    contentDescription = "清空搜索",
                                    tint = colors.textMuted,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }
                    },
                    singleLine = true,
                    shape = KoeShapes.control,
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = colors.accent,
                        unfocusedBorderColor = colors.border,
                        focusedContainerColor = colors.surface1,
                        unfocusedContainerColor = colors.surface1,
                        focusedTextColor = colors.textPrimary,
                        unfocusedTextColor = colors.textPrimary,
                    ),
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                    keyboardActions = KeyboardActions(
                        onSearch = {
                            focusManager.clearFocus()
                            keyboardController?.hide()
                            if (trimmedQuery.isNotEmpty() && lastDispatchedQuery != trimmedQuery) {
                                lastDispatchedQuery = trimmedQuery
                                store.searchRecords(trimmedQuery)
                            }
                        },
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp)
                        .testTag("records-search-input"),
                )

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 16.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    RecordFilterCategory.entries.forEach { category ->
                        KoeFilterChip(
                            label = category.title,
                            modifier = Modifier.testTag("records-filter-" + category.name.lowercase()),
                            selected = filterCategory == category,
                            onClick = { filterCategory = category },
                        )
                    }
                }

                RecordBatchControls(
                    sort,
                    { sort = it },
                    project,
                    StableList(projects),
                    { project = it },
                    selecting && !isSearchActive,
                    {
                        if (!isSearchActive) {
                            selecting = !selecting
                            selectedIds = emptyList()
                        }
                    },
                    StableList(selected),
                    navigation.savingRecordId,
                    store,
                )

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = countLabel,
                        color = colors.textMuted,
                        fontSize = KoeFontSizes.xs,
                        style = TextStyle(fontFeatureSettings = KoeTabularDigits),
                        maxLines = 1,
                    )
                    Box(
                        modifier = Modifier.weight(1f),
                        contentAlignment = Alignment.CenterEnd,
                    ) {
                        Row(
                            modifier = Modifier.horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            if (selecting && !isSearchActive) {
                                val allSelected = sortedRecords.isNotEmpty() && selected.size == sortedRecords.size
                                KoePrimaryButton(
                                    title = if (allSelected) "取消全选" else "全选",
                                    isPrimary = false,
                                    enabled = sortedRecords.isNotEmpty(),
                                    onClick = { selectedIds = if (allSelected) emptyList() else sortedRecords.map { it.id } },
                                    modifier = Modifier.testTag("records-batch-select-all"),
                                )
                            }
                            KoePrimaryButton(
                                title = "导入",
                                isPrimary = false,
                                onClick = { store.bridgeActions.requestImportFile() },
                                modifier = Modifier.testTag("records-import-button"),
                            )
                            if (exportableRecords.isNotEmpty()) {
                                KoePrimaryButton(
                                    title = "导出",
                                    isPrimary = false,
                                    enabled = isSearchActive || !selecting || selected.isNotEmpty(),
                                    onClick = {
                                        val targets = if (selecting && !isSearchActive) selected else exportableRecords
                                        store.bridgeActions.requestExportRecords(targets.map { it.id })
                                    },
                                    modifier = Modifier.testTag("records-export-batch-button"),
                                )
                            }
                            KoePrimaryButton(
                                title = if (navigation.trashCount > 0) "回收站 (${navigation.trashCount})" else "回收站",
                                icon = Icons.Outlined.DeleteOutline,
                                isPrimary = false,
                                onClick = { showTrashSheet = true },
                                modifier = Modifier.testTag("records-trash-button"),
                            )
                        }
                    }
                }
            }
        }
        if (isSearchActive) {
            if (searchPending) {
                item(key = "records-search-pending") {
                    Text(
                        text = "正在搜索全历史记录…",
                        color = colors.textMuted,
                        fontSize = KoeFontSizes.xs,
                        modifier = Modifier.padding(horizontal = 20.dp, vertical = 12.dp),
                    )
                }
            } else if (filteredHits.isEmpty()) {
                item(key = "records-search-empty") {
                    KoeEmptyState(
                        icon = Icons.Outlined.Search,
                        title = "未找到匹配记录",
                        detail = "换个关键词，或清空筛选条件重试。",
                    )
                }
            } else {
                items(filteredHits, key = { "search-hit-" + it.record.id }) { hit ->
                    RecordSearchHitCard(
                        hit = hit,
                        onOpen = { openSearchHit(hit) },
                        modifier = Modifier.padding(horizontal = 16.dp),
                    )
                }
            }
        } else {
            if (filteredRecords.isEmpty()) {
                item(key = "records-empty") {
                    val device by store.device.collectAsStateWithLifecycle()
                    if (records.isEmpty() && filterCategory == RecordFilterCategory.ALL &&
                        project == null && device.showTransferProgress
                    ) {
                        Column(Modifier.padding(horizontal = 20.dp, vertical = 12.dp)) {
                            DeviceTransferProgress(device)
                        }
                    } else {
                        KoeEmptyState(
                            icon = Icons.Outlined.Inbox,
                            title = "暂无匹配记录",
                            detail = "切换筛选条件，或在今天页保存文字闪记与录音。",
                        )
                    }
                }
            } else {
                items(sortedRecords, key = { "record-" + it.id }) { record ->
                    val isTrashing = record.id in trashingIds
                    val canTrash by rememberUpdatedState(
                        !selecting && !isTrashing && record.canTrash && navigation.savingRecordId != record.id,
                    )
                    val dismissState = rememberSwipeToDismissBoxState(
                        confirmValueChange = { value ->
                            if (canTrash && value == SwipeToDismissBoxValue.EndToStart) {
                                trashRecord(record.id)
                            }
                            false
                        },
                    )
                    SwipeToDismissBox(
                        state = dismissState,
                        modifier = Modifier.padding(horizontal = 16.dp),
                        enableDismissFromStartToEnd = false,
                        enableDismissFromEndToStart = canTrash,
                        backgroundContent = {
                            if (canTrash) RecordSwipeTrashBackground()
                        },
                    ) {
                        RecordRowCard(
                            record = record,
                            canTrash = canTrash,
                            selected = if (selecting) record.id in selectedIdSet else null,
                            onOpen = {
                                if (!selecting) onSelectRecord(record.id)
                                else selectedIds = if (record.id in selectedIdSet) {
                                    selectedIds - record.id
                                } else {
                                    selectedIds + record.id
                                }
                            },
                            onTrash = { trashRecord(record.id) },
                        )
                    }
                }
            }
            if (activeWindow.hasMore) {
                item(key = "records-window-footer") {
                    RecordWindowFooter(
                        windowDays = activeWindow.windowDays,
                        loadedCount = activeWindow.loadedCount,
                        totalLiveCount = activeWindow.totalLiveCount,
                        onLoadOlder = { store.loadOlderRecords() },
                        modifier = Modifier.padding(horizontal = 16.dp),
                    )
                }
            }
        }
    }

    if (showTrashSheet) {
        val trashRecords by store.trashRecords.collectAsStateWithLifecycle()
        TrashSheet(
            trashRecords = StableList(trashRecords),
            onRestore = { id -> store.send(HostCommand.RestoreRecord(id)) },
            onPurge = { id -> store.send(HostCommand.PurgeRecord(id)) },
            onEmptyTrash = { store.send(HostCommand.EmptyTrash) },
            onDismiss = { showTrashSheet = false },
        )
    }
}
