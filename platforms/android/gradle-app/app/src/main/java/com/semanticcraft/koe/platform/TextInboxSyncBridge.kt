package com.semanticcraft.koe.platform

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import androidx.core.content.edit
import androidx.core.net.toUri
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.InboxSyncSnapshot
import com.semanticcraft.koe.core.KoeLogger
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.nio.file.Files
import java.util.concurrent.Executor
import java.util.concurrent.Executors

fun interface SafInboxSink {
    fun writePack(treeUri: String, fileName: String, bytes: ByteArray)
}

class ContentResolverSafInboxSink(
    private val context: Context,
) : SafInboxSink {
    override fun writePack(treeUri: String, fileName: String, bytes: ByteArray) {
        require(isValidDocumentName(fileName)) { "同步文件名无效: $fileName" }
        Directory(treeUri).write(fileName) { it.write(bytes) }
    }

    // Each drain owns its directory snapshot and scratch buffer. Skipped packs do no SAF I/O.
    internal fun batchWriter(treeUri: String): (File) -> Unit {
        val directory by lazy(LazyThreadSafetyMode.NONE) { Directory(treeUri) }
        val buffer by lazy(LazyThreadSafetyMode.NONE) { ByteArray(32 * 1024) }
        return { file ->
            val fileName = file.name
            require(isValidDocumentName(fileName)) { "同步文件名无效: $fileName" }
            file.inputStream().use { input ->
                directory.write(fileName) { output ->
                    val bytes = buffer
                    while (true) {
                        val count = input.read(bytes)
                        if (count < 0) break
                        output.write(bytes, 0, count)
                    }
                }
            }
        }
    }

    private inner class Directory(treeUri: String) {
        private val resolver = context.contentResolver
        private val tree = treeUri.toUri()
        private val treeDocId = DocumentsContract.getTreeDocumentId(tree)
        private val parent = DocumentsContract.buildDocumentUriUsingTree(tree, treeDocId)
        private val children = queryChildren(resolver, tree, treeDocId)

        fun write(fileName: String, writeContent: (OutputStream) -> Unit) {
            val existing = children[fileName]?.let { DocumentsContract.buildDocumentUriUsingTree(tree, it) }
            val create = existing == null || delete(fileName, existing)
            val target = if (create) {
                DocumentsContract.createDocument(resolver, parent, TextInboxSyncBridge.PACK_MIME_TYPE, fileName)
                    ?: throw IOException("无法在同步目录创建文件: $fileName")
            } else {
                requireNotNull(existing)
            }
            try {
                if (create) children[fileName] = DocumentsContract.getDocumentId(target)
                val output = openTruncatingOutputStream(resolver, target, requireTruncate = !create)
                    ?: throw IOException("无法打开同步文件输出流: $fileName")
                output.use { stream ->
                    writeContent(stream)
                    stream.flush()
                }
            } catch (error: Exception) {
                if (create) delete(fileName, target)
                if (error is IOException) throw error
                throw IOException(error.message ?: TextInboxSyncBridge.DEFAULT_WRITE_ERROR, error)
            }
        }

        private fun delete(fileName: String, uri: Uri): Boolean {
            val deleted = runCatching { DocumentsContract.deleteDocument(resolver, uri) }.getOrDefault(false)
            if (deleted) children.remove(fileName)
            return deleted
        }
    }

    private fun isValidDocumentName(fileName: String): Boolean =
        fileName.isNotBlank() &&
            !fileName.contains('/') &&
            !fileName.contains('\\') &&
            !fileName.contains('\u0000') &&
            fileName != "." &&
            fileName != ".."

    private fun queryChildren(
        resolver: ContentResolver,
        treeUri: Uri,
        treeDocId: String,
    ): MutableMap<String, String> = runCatching {
        val children = HashMap<String, String>()
        val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, treeDocId)
        resolver.query(
            childrenUri,
            arrayOf(
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            ),
            null,
            null,
            null,
        )?.use { cursor ->
            val idIndex = cursor.getColumnIndex(DocumentsContract.Document.COLUMN_DOCUMENT_ID)
            val nameIndex = cursor.getColumnIndex(DocumentsContract.Document.COLUMN_DISPLAY_NAME)
            if (idIndex < 0 || nameIndex < 0) return@use
            while (cursor.moveToNext()) {
                if (!cursor.isNull(nameIndex) && !cursor.isNull(idIndex)) {
                    children.putIfAbsent(cursor.getString(nameIndex), cursor.getString(idIndex))
                }
            }
        }
        children
    }.getOrElse { HashMap() }

    private fun openTruncatingOutputStream(
        resolver: ContentResolver,
        uri: Uri,
        requireTruncate: Boolean,
    ): OutputStream? = try {
        resolver.openOutputStream(uri, "wt")
    } catch (error: IllegalArgumentException) {
        if (requireTruncate) throw IOException("同步提供方不支持覆写截断", error)
        resolver.openOutputStream(uri)
    } catch (error: UnsupportedOperationException) {
        if (requireTruncate) throw IOException("同步提供方不支持覆写截断", error)
        resolver.openOutputStream(uri)
    }
}

class TextInboxSyncBridge(
    private val sink: SafInboxSink,
    private val savedTreeUriProvider: () -> String? = { null },
    private val ioExecutor: Executor = defaultIoExecutor(),
    private val clockMs: () -> Long = System::currentTimeMillis,
    private val retryBackoffMs: Long = DEFAULT_RETRY_BACKOFF_MS,
) : AndroidHostAdapter {
    constructor(
        context: Context,
        sink: SafInboxSink = ContentResolverSafInboxSink(context.applicationContext),
        ioExecutor: Executor = defaultIoExecutor(),
    ) : this(
        sink = sink,
        savedTreeUriProvider = { readSavedTreeUri(context.applicationContext) },
        ioExecutor = ioExecutor,
    )

    private data class SettledExport(
        val treeUri: String,
        val mtime: Long,
        val length: Long,
        val succeeded: Boolean,
        val atEpochMs: Long,
    )

    private val lock = Any()
    private var boundStore: HostSessionStore? = null
    private var lastObservedTreeUri: String? = null
    private val inFlightPaths = HashSet<String>()
    private val settledByPath = HashMap<String, SettledExport>()

    fun savedTreeUri(): String? = savedTreeUriProvider()?.takeIf { it.isNotBlank() }

    override fun onSessionBound(store: HostSessionStore) {
        synchronized(lock) {
            boundStore = store
            inFlightPaths.clear()
            settledByPath.clear()
        }
        scheduleDrainIfNeeded(store, store.settings.value.inboxSync)
    }

    override fun onSessionUnbound() {
        synchronized(lock) {
            boundStore = null
            inFlightPaths.clear()
            settledByPath.clear()
        }
    }

    override fun onSnapshotChanged(snapshot: HostSnapshot) {
        val store = synchronized(lock) { boundStore } ?: return
        scheduleDrainIfNeeded(store, snapshot.inboxSync)
    }

    private fun scheduleDrainIfNeeded(targetStore: HostSessionStore, inboxSync: InboxSyncSnapshot) {
        val batch: Pair<String, List<String>> = synchronized(lock) {
            if (boundStore !== targetStore) return
            if (!inboxSync.enabled) {
                settledByPath.clear()
                return
            }
            val pending = inboxSync.outboxPendingFiles
            if (pending.isEmpty()) {
                settledByPath.clear()
                return
            }
            settledByPath.keys.retainAll(pending.toSet())
            val resolvedTreeUri = inboxSync.inboxDir?.takeIf { it.isNotBlank() }
                ?: savedTreeUri()
                ?: return
            if (resolvedTreeUri != lastObservedTreeUri || inboxSync.lastError == null) {
                lastObservedTreeUri = resolvedTreeUri
                settledByPath.entries.removeIf { !it.value.succeeded }
            }
            val candidates = pending.filter { srcPath ->
                srcPath.isNotBlank() && inFlightPaths.add(srcPath)
            }
            if (candidates.isEmpty()) return
            resolvedTreeUri to candidates
        }
        val (treeUri, candidates) = batch
        try {
            ioExecutor.execute {
                val writeFile = (sink as? ContentResolverSafInboxSink)?.batchWriter(treeUri)
                for (srcPath in candidates) {
                    try {
                        exportSinglePack(targetStore, treeUri, srcPath, writeFile)
                    } finally {
                        synchronized(lock) {
                            inFlightPaths.remove(srcPath)
                        }
                    }
                }
            }
        } catch (error: Throwable) {
            synchronized(lock) {
                inFlightPaths.removeAll(candidates.toSet())
            }
            KoeLogger.e("KoeInboxSync", "schedule_drain", "SAF inbox sync executor failed", error.javaClass.simpleName, error)
        }
    }

    private fun exportSinglePack(
        targetStore: HostSessionStore,
        treeUri: String,
        srcPath: String,
        writeFile: ((File) -> Unit)?,
    ) {
        if (!isStoreBound(targetStore)) return
        val srcFile = File(srcPath)
        if (runCatching { Files.isSymbolicLink(srcFile.toPath()) }.getOrDefault(true)) return
        if (!srcFile.isFile) return
        val fileName = srcFile.name
        if (fileName.isBlank()) return
        val mtime = srcFile.lastModified()
        val length = srcFile.length()
        val now = clockMs()
        val shouldSkip = synchronized(lock) {
            if (boundStore !== targetStore) return
            val settled = settledByPath[srcPath]
            settled != null &&
                settled.treeUri == treeUri &&
                settled.mtime == mtime &&
                settled.length == length &&
                (settled.succeeded || (now - settled.atEpochMs) < retryBackoffMs)
        }
        if (shouldSkip) return

        try {
            if (writeFile != null) {
                writeFile(srcFile)
            } else {
                sink.writePack(treeUri, fileName, srcFile.readBytes())
            }
            val shouldAck = synchronized(lock) {
                if (boundStore === targetStore) {
                    settledByPath[srcPath] = SettledExport(
                        treeUri = treeUri,
                        mtime = mtime,
                        length = length,
                        succeeded = true,
                        atEpochMs = clockMs(),
                    )
                    true
                } else {
                    false
                }
            }
            if (shouldAck) {
                targetStore.send(HostCommand.AckInboxOutboxExport(fileName = fileName, error = null))
            }
        } catch (error: Exception) {
            val message = error.message?.takeIf { it.isNotBlank() } ?: DEFAULT_WRITE_ERROR
            KoeLogger.w("KoeInboxSync", "write_pack", "SAF inbox write failed", error.javaClass.simpleName, error)
            val shouldAck = synchronized(lock) {
                if (boundStore === targetStore) {
                    settledByPath[srcPath] = SettledExport(
                        treeUri = treeUri,
                        mtime = mtime,
                        length = length,
                        succeeded = false,
                        atEpochMs = clockMs(),
                    )
                    true
                } else {
                    false
                }
            }
            if (shouldAck) {
                targetStore.send(HostCommand.AckInboxOutboxExport(fileName = fileName, error = message))
            }
        }
    }

    private fun isStoreBound(targetStore: HostSessionStore): Boolean =
        synchronized(lock) { boundStore === targetStore }

    companion object {
        const val PREFS_NAME = "koe_inbox_sync"
        const val KEY_TREE_URI = "saf_tree_uri"
        const val PACK_MIME_TYPE = "application/octet-stream"
        const val DEFAULT_WRITE_ERROR = "SAF 写入失败"
        private const val DEFAULT_RETRY_BACKOFF_MS = 30_000L

        fun persistSafTreePermission(context: Context, treeUri: Uri): String {
            val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
            try {
                context.contentResolver.takePersistableUriPermission(treeUri, flags)
            } catch (error: SecurityException) {
                KoeLogger.w(
                    "KoeInboxSync",
                    "persist_saf_uri",
                    "persistable URI permission unavailable",
                    "security_exception",
                    error,
                )
            }
            val raw = treeUri.toString()
            context.applicationContext
                .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .edit { putString(KEY_TREE_URI, raw) }
            return raw
        }

        fun readSavedTreeUri(context: Context): String? =
            context.applicationContext
                .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .getString(KEY_TREE_URI, null)
                ?.takeIf { it.isNotBlank() }

        private fun defaultIoExecutor(): Executor =
            Executors.newSingleThreadExecutor { runnable ->
                Thread(runnable, "koe-inbox-saf-io").apply { isDaemon = true }
            }
    }
}
