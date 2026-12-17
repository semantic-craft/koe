package com.semanticcraft.koe.platform.dji

import android.content.ContentProvider
import android.content.ContentValues
import android.database.MatrixCursor
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import com.semanticcraft.koe.core.DjiSnapshot
import com.semanticcraft.koe.core.DjiVolumeSnapshot
import com.semanticcraft.koe.core.HostAdapterEvent
import com.semanticcraft.koe.core.HostBridgeClient
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.ui.KoeComposeUiTest
import java.io.File
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowContentResolver

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class DjiTreeReaderTest {
    private val authority = "koe.test.dji"
    private val app = RuntimeEnvironment.getApplication()
    private val trees = listOf("02", "01").map { DocumentsContract.buildTreeDocumentUri(authority, it) }

    private val provider = object : ContentProvider() {
        override fun onCreate() = true
        override fun query(
            uri: Uri, projection: Array<out String>?, selection: String?,
            selectionArgs: Array<out String>?, sortOrder: String?,
        ): MatrixCursor {
            val slot = DocumentsContract.getTreeDocumentId(uri)
            val parent = DocumentsContract.getDocumentId(uri)
            return MatrixCursor(requireNotNull(projection)).apply {
                when (parent) {
                    slot -> {
                        addRow(arrayOf<Any?>("dir", "Record", Document.MIME_TYPE_DIR, null, null))
                        addRow(arrayOf<Any?>("hidden", ".cache", Document.MIME_TYPE_DIR, null, null))
                        addRow(arrayOf<Any?>("music", "song.wav", "audio/wav", 4, 0))
                    }
                    "dir" -> addRow(arrayOf<Any?>("sub", "Day", Document.MIME_TYPE_DIR, null, null))
                    "sub" -> {
                        addRow(arrayOf<Any?>("deep", "Other", Document.MIME_TYPE_DIR, null, null))
                        addRow(arrayOf<Any?>("file", "TX${slot}_MIC001_20260101_080000.wav", "audio/wav", 3, 0))
                    }
                    else -> error("Unexpected traversal")
                }
            }
        }

        override fun getType(uri: Uri): String? = null
        override fun insert(uri: Uri, values: ContentValues?): Uri = error("write")
        override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = error("delete")
        override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int =
            error("update")
    }

    @Test
    fun twoTreesPublishOneReadOnlyEventThenWithdrawBeforeReclaim() {
        ShadowContentResolver.registerProviderInternal(authority, provider)
        for (tree in trees) {
            val file = DocumentsContract.buildDocumentUriUsingTree(tree, "file")
            shadowOf(app.contentResolver).registerInputStream(file, "wav".byteInputStream())
        }
        val events = mutableListOf<HostAdapterEvent.DjiVolumesChanged>()
        val bridge = object : HostBridgeClient by KoeComposeUiTest.FakeUiBridgeClient() {
            override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String {
                val event = HostJson.json.decodeFromString<HostAdapterEvent>(commandJson) as HostAdapterEvent.DjiVolumesChanged
                events.add(event)
                val live = events.last { it.volumes.isNotEmpty() }
                assertTrue(live.volumes.all { File(it.mountPath).isDirectory })
                val done = event.volumes.map {
                    DjiVolumeSnapshot(it.volumeId, it.label, it.mountPath, false, 1, 1, 0, 1, 0, 0, stagedReadOnly = true)
                }
                return HostJson.json.encodeToString(HostSnapshot.serializer(), HostSnapshot.empty.copy(
                    generation = 1L + events.size, dji = DjiSnapshot(volumes = done),
                ))
            }
        }
        val store = HostSessionStore(app.filesDir.path, bridge)
        org.robolectric.shadows.ShadowStatFs.registerStats(app.cacheDir.path, 1000000, 900000, 900000)
        val adapter = AndroidDjiVolumeAdapter(app)
        adapter.onSessionBound(store)
        try {
            adapter.importTrees(trees)
            val result = runBlocking {
                withTimeout(5000) { adapter.state.first { !it.busy && it.message.isNotEmpty() } }
            }
            assertTrue(result.message, result.message.contains("已导入 2 个"))
            assertEquals(listOf(2, 0), events.map { it.volumes.size })
            assertTrue(events.first().batch!!.last)
            events.first().volumes.forEach {
                assertTrue(it.stagedReadOnly)
                assertTrue(it.relativeWavPaths.single().startsWith("Record/Day/TX"))
                assertFalse(File(it.mountPath).exists())
            }
            for (tree in trees) {
                val file = DocumentsContract.buildDocumentUriUsingTree(tree, "file")
                shadowOf(app.contentResolver).registerInputStream(file, "wav".byteInputStream())
            }
            adapter.importTrees()
            runBlocking {
                withTimeout(5000) { adapter.state.first { it !== result && !it.busy } }
            }
            assertEquals(listOf(2, 0, 2, 0), events.map { it.volumes.size })
            assertFalse(events[0].volumes.first().mountPath == events[2].volumes.first().mountPath)
            val permissions = app.contentResolver.persistedUriPermissions
            assertEquals(trees.toSet(), permissions.map { it.uri }.toSet())
            assertTrue(permissions.all { it.isReadPermission && !it.isWritePermission })
        } finally {
            adapter.onSessionUnbound()
            store.shutdown()
        }
    }
}
