package com.semanticcraft.koe.ui.screens

import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.OpenDocumentTree
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.KoeApplication
import com.semanticcraft.koe.ui.components.KoeCard
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeTheme

private object ReadOnlyTree : OpenDocumentTree() {
    override fun createIntent(context: Context, input: Uri?): Intent =
        super.createIntent(context, input).apply {
            flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
                Intent.FLAG_GRANT_PREFIX_URI_PERMISSION
        }
}

@Composable
internal fun DjiImportShortcut(onOpenDevice: () -> Unit) {
    val adapter = (LocalContext.current.applicationContext as KoeApplication).djiVolumes
    val state by adapter.state.collectAsStateWithLifecycle()
    if (!state.remembered && !state.attached && !state.busy) return
    TextButton(
        enabled = !state.busy, modifier = Modifier.testTag("today-dji-import"),
        onClick = { if (state.remembered) adapter.importTrees() else onOpenDevice() },
    ) {
        val action = if (state.remembered) "刷新导入" else "导入"
        val label = if (state.message.isEmpty()) "大疆充电仓 USB-C $action" else "大疆充电仓 · ${state.message}"
        Text(label, fontSize = KoeFontSizes.xs)
    }
}

@Composable
internal fun DjiImportCard() {
    val adapter = (LocalContext.current.applicationContext as KoeApplication).djiVolumes
    val state by adapter.state.collectAsStateWithLifecycle()
    val visible = state.remembered || state.attached || state.busy || state.message.isNotEmpty()
    var expanded by rememberSaveable(visible) { mutableStateOf(visible) }
    var first by rememberSaveable { mutableStateOf<Uri?>(null) }
    val lastTree = rememberLauncherForActivityResult(ReadOnlyTree) { uri ->
        if (uri != null) adapter.importTrees(listOfNotNull(first, uri))
        first = null
    }
    val firstTree = rememberLauncherForActivityResult(ReadOnlyTree) { uri ->
        if (uri != null) {
            first = uri
            lastTree.launch(null)
        }
    }
    val title = "大疆充电仓 USB-C 导入"
    KoeCard {
        TextButton(onClick = { expanded = !expanded }, modifier = Modifier.testTag("dji-case")) {
            Text(if (expanded) "$title  收起" else title)
        }
        if (expanded) {
            Text(
                state.message.ifEmpty { "只读导入 WAV。若两个发射器分别挂载，请点“选择双卷”，依次授权两个目录。" },
                color = KoeTheme.colors.textSecondary, fontSize = KoeFontSizes.xs,
            )
            Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                if (state.remembered) {
                    TextButton(enabled = !state.busy, onClick = { adapter.importTrees() }) { Text("刷新导入") }
                }
                TextButton(
                    enabled = !state.busy, modifier = Modifier.testTag("dji-select"),
                    onClick = { lastTree.launch(null) },
                ) { Text("选择目录") }
                TextButton(enabled = !state.busy, onClick = { firstTree.launch(null) }) { Text("选择双卷") }
            }
        }
    }
}
