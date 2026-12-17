package com.semanticcraft.koe.platform.dji

import android.content.ContentResolver
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document

internal class DjiTreeReader(private val resolver: ContentResolver) {
    private val columns = arrayOf(
        Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
        Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED,
    )

    fun scan(tree: Uri): List<DjiSource> {
        require(tree.scheme == ContentResolver.SCHEME_CONTENT && DocumentsContract.isTreeUri(tree))
        val files = mutableListOf<DjiSource>()
        val visited = mutableSetOf<String>()
        var remaining = 20_000

        fun visit(parent: String, parts: List<String>) {
            require(visited.add(parent))
            val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parent)
            val names = mutableSetOf<String>()
            requireNotNull(resolver.query(children, columns, null, null, null)).use { cursor ->
                while (cursor.moveToNext()) {
                    require(--remaining >= 0)
                    val id = requireNotNull(cursor.getString(0))
                    val name = requireNotNull(cursor.getString(1))
                    validateComponent(name)
                    if (name.startsWith('.') || name.startsWith('~') || name.endsWith(".tmp", true)) continue
                    require(names.add(name.lowercase()))
                    if (cursor.getString(2) == Document.MIME_TYPE_DIR) {
                        if (parts.size < 2) visit(id, parts + name)
                    } else if (isDjiRecording(name)) {
                        val uri = DocumentsContract.buildDocumentUriUsingTree(tree, id)
                        val size = if (cursor.isNull(3)) null else cursor.getLong(3).takeIf { it >= 0 }
                        files.add(DjiSource(parts + name, size, cursor.getLong(4)) {
                            requireNotNull(resolver.openInputStream(uri))
                        })
                    }
                }
                check(!cursor.extras.getBoolean(DocumentsContract.EXTRA_LOADING))
            }
        }
        visit(DocumentsContract.getTreeDocumentId(tree), emptyList())
        return files
    }

    fun remember(trees: List<Uri>, previous: List<Uri>) {
        val read = Intent.FLAG_GRANT_READ_URI_PERMISSION
        val acquired = mutableListOf<Uri>()
        try {
            for (tree in trees) {
                resolver.takePersistableUriPermission(tree, read)
                acquired.add(tree)
            }
        } catch (e: SecurityException) {
            (acquired - previous.toSet()).forEach { runCatching { resolver.releasePersistableUriPermission(it, read) } }
            throw e
        }
        (previous - trees.toSet()).forEach { runCatching { resolver.releasePersistableUriPermission(it, read) } }
    }
}
