package com.semanticcraft.koe.platform.dji

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbConstants
import android.hardware.usb.UsbManager
import android.net.Uri
import android.os.StatFs
import android.os.storage.StorageManager
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.platform.AndroidHostAdapter
import java.io.IOException
import java.util.concurrent.Executors
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow

data class DjiImportState(
    val remembered: Boolean = false,
    val attached: Boolean = false,
    val busy: Boolean = false,
    val message: String = "",
)

class AndroidDjiVolumeAdapter(private val context: Context) : AndroidHostAdapter {
    private val worker = Executors.newSingleThreadExecutor()
    private val prefs by lazy { context.getSharedPreferences("dji-case", Context.MODE_PRIVATE) }
    private val reader = DjiTreeReader(context.contentResolver)
    private val stage = DjiStage(context.cacheDir) { StatFs(context.cacheDir.path).availableBytes }
    private val status by lazy { MutableStateFlow(DjiImportState(remembered = prefs.contains("trees"))) }
    val state by lazy { status.asStateFlow() }
    @Volatile private var session: HostSessionStore? = null
    @Volatile private var batch: StagedBatch? = null
    private var sawActiveImport = false

    private val mounts = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = checkAttachment()
    }

    init {
        worker.execute { runCatching { stage.clearOrphans() } }
    }

    override fun onSessionBound(store: HostSessionStore) {
        session = store
        val filter = IntentFilter(Intent.ACTION_MEDIA_MOUNTED).apply {
            addAction(Intent.ACTION_MEDIA_UNMOUNTED)
            addAction(Intent.ACTION_MEDIA_REMOVED)
            addDataScheme("file")
        }
        ContextCompat.registerReceiver(context, mounts, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        checkAttachment()
    }

    override fun onSessionUnbound() {
        context.unregisterReceiver(mounts)
        session = null
        // A detached runtime may still hold file handles. Leave its batch to startup recovery.
        worker.execute {
            batch = null
            status.value = DjiImportState(remembered = prefs.contains("trees"))
        }
    }

    fun checkAttachment() {
        worker.execute {
            val attached = runCatching {
                context.getSystemService(UsbManager::class.java)?.deviceList.orEmpty().values.any { device ->
                    device.vendorId == 0x2CA3 && (0 until device.interfaceCount).any {
                        device.getInterface(it).interfaceClass == UsbConstants.USB_CLASS_MASS_STORAGE
                    }
                } || context.getSystemService(StorageManager::class.java).storageVolumes.any {
                    it.isRemovable && it.getDescription(context).contains("DJI", ignoreCase = true)
                }
            }.getOrDefault(false)
            status.value = status.value.copy(attached = attached)
        }
    }

    private fun remembered() = prefs.getStringSet("trees", emptySet()).orEmpty().sorted().map(Uri::parse)

    fun importTrees(selected: List<Uri>? = null) {
        val store = session ?: return
        worker.execute {
            if (store !== session || batch != null) return@execute
            status.value = status.value.copy(busy = true, message = "正在扫描充电仓…")
            try {
                val previous = remembered()
                val trees = selected ?: previous
                require(trees.isNotEmpty() && trees.distinct().size == trees.size)
                val sources = trees.map(reader::scan)
                if (sources.any { it.isEmpty() }) {
                    status.value = status.value.copy(busy = false, message = "未找到大疆内录 WAV，请重新选择录音目录")
                    return@execute
                }
                if (selected != null) {
                    reader.remember(trees, previous)
                    prefs.edit { putStringSet("trees", trees.map { it.toString() }.toSet()) }
                }
                status.value = status.value.copy(remembered = true, message = "正在只读复制 ${sources.sumOf { it.size }} 个文件…")
                val staged = stage.create(sources)
                if (store !== session) return@execute
                sawActiveImport = false
                batch = staged
                status.value = status.value.copy(message = "正在导入…")
                store.send(staged.event) { reconcile(store, staged, published = true) }
            } catch (_: Exception) {
                status.value = status.value.copy(busy = false, message = "导入失败，请检查连接、目录权限和可用空间")
            }
        }
    }

    override fun onSnapshotChanged(snapshot: HostSnapshot) {
        val staged = batch ?: return
        val store = session ?: return
        reconcile(store, staged)
    }

    private fun reconcile(store: HostSessionStore, staged: StagedBatch, published: Boolean = false) {
        worker.execute {
            if (store !== session || batch !== staged) return@execute
            val volumes = store.currentDji().volumes
            if (published && staged.terminal == null && !staged.matches(volumes)) {
                // A failed dispatch cannot establish ownership. Only startup may reclaim this batch.
                batch = null
                status.value = status.value.copy(busy = false, message = "未能挂载暂存卷，请重试")
                return@execute
            }
            val withdraw = try {
                staged.observe(volumes)
            } catch (_: IOException) {
                batch = null
                status.value = status.value.copy(busy = false, message = "实体卡未改动，暂存文件将在下次启动时清理")
                return@execute
            }
            if (withdraw != null) {
                store.send(withdraw) { reconcile(store, staged) }
            } else if (staged.released) {
                val done = requireNotNull(staged.terminal)
                val failed = done.sumOf { it.lastFailedCount }
                val result = "已导入 ${done.sumOf { it.importedCount }} 个" + if (failed > 0) "，失败 $failed 个" else ""
                status.value = status.value.copy(busy = false, message = "$result · 实体卡只读，未改动")
                batch = null
            } else if (volumes.any { it.importing }) {
                sawActiveImport = true
                val imported = volumes.sumOf { it.importedCount }
                status.value = status.value.copy(message = "正在导入 · 已入库 $imported 个")
            } else if (staged.terminal == null && (sawActiveImport || (published && store.navigation.value.effectiveError != null))) {
                // An interrupted or rejected import lacks final counts. Retain its files until restart.
                batch = null
                status.value = status.value.copy(busy = false, message = "导入未完成，请重新连接充电仓后刷新")
            }
        }
    }
}
