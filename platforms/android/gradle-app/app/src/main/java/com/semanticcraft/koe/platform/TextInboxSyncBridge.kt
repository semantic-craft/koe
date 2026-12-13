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
        val resolver = context.contentResolver
        val tree = treeUri.toUri()
        val treeDocId = DocumentsContract.getTreeDocumentId(tree)
        val parentDocUri = DocumentsContract.buildDocumentUriUsingTree(tree, treeDocId)
        val existingUri = findExistingChildDocument(resolver, tree, treeDocId, fileName)
        var createdFresh = false
        val targetUri = if (existingUri != null) {
            val deleted = runCatching { DocumentsContract.deleteDocument(resolver, existingUri) }.getOrDefault(false)
            if (deleted) {
                createdFresh = true
                DocumentsContract.createDocument(resolver, parentDocUri, TextInboxSyncBridge.PACK_MIME_TYPE, fileName)
                    ?: throw IOException("无法在同步目录创建文件: $fileName")
            } else {
                existingUri
            }
        } else {
            createdFresh = true
            DocumentsContract.createDocument(resolver, parentDocUri, TextInboxSyncBridge.PACK_MIME_TYPE, fileName)
                ?: throw IOException("无法在同步目录创建文件: $fileName")
        }
        try {
            val output = openTruncatingOutputStream(resolver, targetUri, requireTruncate = !createdFresh)
                ?: throw IOException("无法打开同步文件输出流: $fileName")
            output.use { stream ->
                stream.write(bytes)
                stream.flush()
            }
        } catch (error: Exception) {
            if (createdFresh) {
                runCatching { DocumentsContract.deleteDocument(resolver, targetUri) }
            }
            if (error is IOException) throw error
            throw IOException(error.message ?: TextInboxSyncBridge.DEFAULT_WRITE_ERROR, error)
        }
    }

    private fun isValidDocumentName(fileName: String): Boolean =
        fileName.isNotBlank() &&
            !fileName.contains('/') &&
            !fileName.contains('\\') &&
            !fileName.contains('\u0000') &&
            fileName != "." &&
            fileName != ".."

    private fun findExistingChildDocument(
        resolver: ContentResolver,
        treeUri: Uri,
        treeDocId: String,
        fileName: String,
    ): Uri? = runCatching {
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
            if (idIndex < 0 || nameIndex < 0) return@use null
            while (cursor.moveToNext()) {
                if (!cursor.isNull(nameIndex) && cursor.getString(nameIndex) == fileName && !cursor.isNull(idIndex)) {
                    val docId = cursor.getString(idIndex)
                    return@use DocumentsContract.buildDocumentUriUsingTree(treeUri, docId)
                }
            }
            null
        }
    }.getOrNull()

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
            settledByPath.keys.retainAll(pending.toSet())
            if (pending.isEmpty()) return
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
                for (srcPath in candidates) {
                    try {
                        exportSinglePack(targetStore, treeUri, srcPath)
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

    private fun exportSinglePack(targetStore: HostSessionStore, treeUri: String, srcPath: String) {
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
            val bytes = srcFile.readBytes()
            sink.writePack(treeUri, fileName, bytes)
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
