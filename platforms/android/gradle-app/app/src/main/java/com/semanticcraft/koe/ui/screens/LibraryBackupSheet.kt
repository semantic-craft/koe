package com.semanticcraft.koe.ui.screens

import android.content.ActivityNotFoundException
import android.text.format.Formatter
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material.icons.outlined.Remove
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.KoeApplication
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.LibraryBackupEntrySnapshot
import com.semanticcraft.koe.core.LibraryBackupSnapshot
import com.semanticcraft.koe.core.LibraryRestorePreviewSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.platform.files.sanitizeExportFileName
import com.semanticcraft.koe.ui.components.KoeFilterChip
import com.semanticcraft.koe.ui.components.KoeModalSheet
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeTheme
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch

private val backupIntervals = listOf(0 to "关闭", 1 to "每天", 7 to "每 7 天", 30 to "每 30 天")

@Composable
internal fun LibraryBackupSheet(
    store: HostSessionStore, backup: LibraryBackupSnapshot, error: String?, onDismiss: () -> Unit,
) {
    val colors = KoeTheme.colors
    val files = (LocalContext.current.applicationContext as KoeApplication).fileActions
    val copying by files.copyingLibraryBackup.collectAsStateWithLifecycle()
    val scope = rememberCoroutineScope()
    var sending by remember { mutableStateOf(false) }
    val enabled = !sending && !copying && !backup.busy
    val preview = backup.preview
    var confirmingRestore by remember(preview?.token, backup.busy) { mutableStateOf(false) }
    var deleting by remember(preview?.token, backup.busy) { mutableStateOf<LibraryBackupEntrySnapshot?>(null) }
    var exportingId by rememberSaveable { mutableStateOf<String?>(null) }
    val openBackup = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) files.previewLibraryBackup(store, uri)
    }
    val saveBackup = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        val id = exportingId
        exportingId = null
        if (uri != null && id != null) files.saveLibraryBackup(store, id, uri)
    }
    fun launchPicker(entry: LibraryBackupEntrySnapshot? = null) {
        try {
            if (entry == null) openBackup.launch(arrayOf("*/*"))
            else {
                exportingId = entry.id
                saveBackup.launch(sanitizeExportFileName(entry.id, defaultBase = "Koe 备份", extension = "koebackup"))
            }
        } catch (_: ActivityNotFoundException) {
            exportingId = null
            store.reportNativeError("系统未找到可用的文件选择器。")
        }
    }
    fun send(command: HostCommand) {
        if (sending || copying || backup.busy) return
        sending = true
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                store.sendReturningErrorAsync(command)
            } finally {
                sending = false
            }
        }
    }
    val list = rememberLazyListState()
    LaunchedEffect(preview?.token) { if (preview != null) list.scrollToItem(0) }
    KoeModalSheet(onDismissRequest = onDismiss, scrollContent = false) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            WorkspaceTitle("整库备份与恢复", Modifier.weight(1f).semantics { heading() })
            KoePrimaryButton("返回", onDismiss, isPrimary = false)
        }
        if (error != null) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(error, Modifier.weight(1f), color = colors.danger, fontSize = KoeFontSizes.sm)
                TextButton(onClick = store::clearError) { Text("知道了") }
            }
        }
        val status = if (copying) "正在复制备份文件…" else backup.status
        if (status.isNotBlank()) Text(status, Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            color = colors.textSecondary, fontSize = KoeFontSizes.sm)
        LazyColumn(
            state = list, modifier = Modifier.weight(1f, fill = false).fillMaxWidth().testTag("backup-list"),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            if (preview != null) {
                item(key = "preview") {
                    RestorePreview(preview, enabled, onCancel = { send(HostCommand.CancelLibraryRestore) },
                        onRestore = { confirmingRestore = true })
                }
            } else {
                item(key = "options") {
                    BackupOptions(backup, enabled, ::send, onOpen = { launchPicker() })
                }
                item(key = "saved") {
                    WorkspaceTitle("本机备份 ${backup.entries.size} 份", Modifier.semantics { heading() })
                    if (backup.lastSuccessEpochSec > 0) {
                        Text("上次备份 · ${TimeLabel.timestamp(backup.lastSuccessEpochSec)}", color = colors.textSecondary,
                            fontSize = KoeFontSizes.xs)
                    }
                }
                items(backup.entries, key = { it.id }) { entry ->
                    BackupRow(entry, enabled, onExport = { launchPicker(entry) }, onDelete = { deleting = entry },
                        onPreview = { send(HostCommand.PreviewLibraryRestore(entry.path)) })
                }
            }
        }
    }
    if (preview != null && confirmingRestore) {
        BackupConfirmation(
            title = "替换本机资料？",
            message = "将用 ${TimeLabel.timestamp(preview.createdEpochSec)} 的备份替换当前 ${preview.currentRecordCount} 条记录和本机音频。此操作无法撤销。",
            action = "恢复并替换", onDismiss = { confirmingRestore = false },
        ) {
            confirmingRestore = false
            if (store.settings.value.libraryBackup?.preview?.token == preview.token) {
                send(HostCommand.ConfirmLibraryRestore(preview.token))
            }
        }
    }
    deleting?.takeIf { it in backup.entries }?.let { entry ->
        BackupConfirmation(
            title = "删除这份备份？",
            message = "${TimeLabel.timestamp(entry.createdEpochSec)} · ${entry.recordCount} 条记录。只删除这份备份，保留当前资料和其他备份。",
            action = "确认删除", onDismiss = { deleting = null },
        ) {
            deleting = null
            send(HostCommand.DeleteLibraryBackup(entry.id))
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun BackupOptions(backup: LibraryBackupSnapshot, enabled: Boolean, send: (HostCommand) -> Unit, onOpen: () -> Unit) {
    val colors = KoeTheme.colors
    fun configure(days: Int = backup.intervalDays, keep: Int = backup.keepCount, audio: Boolean = backup.includeAudio) {
        send(HostCommand.ConfigureLibraryBackup(days, keep, audio))
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("备份含文稿和事项，不含密钥。\n文件未加密，请妥善保管。", color = colors.textSecondary, fontSize = KoeFontSizes.sm)
        WorkspaceSwitch("包含本机音频", backup.includeAudio, "适用于手动和自动备份", enabled) { configure(audio = it) }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            KoePrimaryButton("立即备份", { send(HostCommand.CreateLibraryBackup) }, enabled = enabled)
            KoePrimaryButton("选择备份文件", onOpen, enabled = enabled, isPrimary = false)
        }
        HorizontalDivider(Modifier.padding(vertical = 4.dp), color = colors.border)
        WorkspaceTitle("自动备份", Modifier.semantics { heading() })
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            backupIntervals.forEach { (days, label) ->
                KoeFilterChip(label, backup.intervalDays == days, { configure(days = days) }, enabled = enabled)
            }
        }
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text("保留最近 ${backup.keepCount} 份", Modifier.weight(1f), color = colors.textPrimary, fontSize = KoeFontSizes.sm)
            IconButton(
                onClick = { configure(keep = backup.keepCount - 1) },
                modifier = Modifier.testTag("backup-fewer"), enabled = enabled && backup.keepCount > 1,
            ) { Icon(Icons.Outlined.Remove, contentDescription = "减少自动备份保留份数") }
            IconButton(
                onClick = { configure(keep = backup.keepCount + 1) },
                modifier = Modifier.testTag("backup-more"), enabled = enabled && backup.keepCount < 30,
            ) { Icon(Icons.Outlined.Add, contentDescription = "增加自动备份保留份数") }
        }
        Text("Koe 运行且空闲时自动备份。保留份数只影响自动备份，手动备份不受影响。", color = colors.textSecondary, fontSize = KoeFontSizes.xs)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun BackupRow(
    entry: LibraryBackupEntrySnapshot, enabled: Boolean, onExport: () -> Unit, onDelete: () -> Unit, onPreview: () -> Unit,
) {
    val colors = KoeTheme.colors
    val kind = if (entry.scheduled) "自动" else "手动"
    val size = Formatter.formatFileSize(LocalContext.current, entry.byteCount)
    val audio = if (entry.includeAudio) "${entry.audioCount} 个音频文件" else "不含音频"
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        HorizontalDivider(color = colors.border)
        Text("${TimeLabel.timestamp(entry.createdEpochSec)} · $kind", color = colors.textPrimary,
            fontSize = KoeFontSizes.sm, fontWeight = FontWeight.SemiBold)
        Text("${entry.recordCount} 条记录 · $audio · $size", color = colors.textSecondary, fontSize = KoeFontSizes.sm)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            KoePrimaryButton("预检", onPreview, Modifier.testTag("backup-preview-" + entry.id), isPrimary = false, enabled = enabled)
            KoePrimaryButton("另存为", onExport, Modifier.testTag("backup-export-" + entry.id), isPrimary = false, enabled = enabled)
            KoePrimaryButton("删除", onDelete, Modifier.testTag("backup-delete-" + entry.id),
                isPrimary = false, isDestructive = true, enabled = enabled)
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RestorePreview(preview: LibraryRestorePreviewSnapshot, enabled: Boolean, onCancel: () -> Unit, onRestore: () -> Unit) {
    val colors = KoeTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        WorkspaceTitle("恢复预览", Modifier.semantics { heading() })
        Text("${TimeLabel.timestamp(preview.createdEpochSec)}\n${preview.recordCount} 条记录 · ${preview.audioCount} 个音频文件",
            color = colors.textPrimary, fontSize = KoeFontSizes.sm)
        if (!preview.includeAudio || preview.audioCount == 0L) {
            Text("备份不含音频，无法恢复原声。", color = colors.danger, fontSize = KoeFontSizes.sm)
        }
        Text("将替换当前 ${preview.currentRecordCount} 条记录和本机音频，无法撤销。建议先备份当前资料。",
            color = colors.textPrimary, fontSize = KoeFontSizes.sm)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            KoePrimaryButton("取消恢复", onCancel, enabled = enabled, isPrimary = false)
            KoePrimaryButton("恢复备份", onRestore, enabled = enabled && preview.token.isNotBlank(),
                isPrimary = false, isDestructive = true)
        }
    }
}

@Composable
private fun BackupConfirmation(title: String, message: String, action: String, onDismiss: () -> Unit, onConfirm: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
        modifier = Modifier.padding(horizontal = 16.dp).widthIn(max = 560.dp).fillMaxWidth(),
        containerColor = KoeTheme.colors.sheetSurface,
        title = { Text(title) },
        text = { Text(message) },
        dismissButton = { TextButton(onClick = onDismiss) { Text("取消") } },
        confirmButton = { TextButton(onClick = onConfirm) { Text(action, color = KoeTheme.colors.danger) } },
    )
}
