package com.semanticcraft.koe.platform

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.pm.ProviderInfo
import android.database.MatrixCursor
import android.net.Uri
import android.os.Bundle
import android.provider.DocumentsContract
import androidx.core.net.toUri
import com.semanticcraft.koe.bridge.KoeNativeBridge
import com.semanticcraft.koe.core.HostBridgeClient
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.InboxSyncSnapshot
import com.semanticcraft.koe.core.PcmIngestReceipt
import com.semanticcraft.koe.core.PcmIngestStatus
import com.semanticcraft.koe.core.PlaybackProgressReceipt
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.util.concurrent.Executor
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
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
class TextInboxSyncBridgeTest {
    private data class WrittenPack(
        val treeUri: String,
        val fileName: String,
        val bytes: ByteArray,
    )

    private class RecordingInboxBridgeClient(
        var current: HostSnapshot = HostSnapshot.empty.copy(generation = 1L),
    ) : HostBridgeClient {
        val dispatched = mutableListOf<JsonObject>()

        override fun apiVersion(): Int = 2
        override fun sessionCreate(directory: String): Long = 501L
        override fun sessionCreateWithCredentials(
            directory: String,
            credentialBridge: KoeNativeBridge.CredentialBridge,
            isolated: Boolean,
        ): Long = 501L

        override fun sessionDestroy(handle: Long): Boolean = true
        override fun sessionGeneration(handle: Long): Long = current.generation
        override fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String =
            HostJson.json.encodeToString(HostSnapshot.serializer(), current)

        override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String {
            val obj = HostJson.json.parseToJsonElement(commandJson) as JsonObject
            dispatched.add(obj)
            if (obj["type"]?.jsonPrimitive?.content == "ack_inbox_outbox_export") {
                val fileName = obj["fileName"]?.jsonPrimitive?.content.orEmpty()
                val err = obj["error"]?.jsonPrimitive?.content
                val prev = current.inboxSync
                current = if (err == null) {
                    current.copy(
                        generation = current.generation + 1L,
                        inboxSync = prev.copy(
                            exportedCount = prev.exportedCount + 1L,
                            outboxPendingFiles = prev.outboxPendingFiles.filterNot { File(it).name == fileName },
                            lastError = null,
                        ),
                    )
                } else {
                    current.copy(
                        generation = current.generation + 1L,
                        inboxSync = prev.copy(lastError = err),
                    )
                }
            } else {
                current = current.copy(generation = current.generation + 1L)
            }
            return sessionSnapshotJson(handle, nowEpochSec)
        }

        override fun sessionIngestBle(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long = current.generation
        override fun sessionIngestPcm(
            handle: Long,
            recordId: String,
            sessionId: String,
            lane: String,
            sequence: Long,
            epoch: Long,
            capturedStartNs: Long?,
            samples: ShortArray,
            sampleCount: Int,
            lastProjectedNowSec: Long,
            nowEpochSec: Long,
        ): PcmIngestReceipt = PcmIngestReceipt(current.generation, 0L, PcmIngestStatus.REJECTED)

        override fun sessionReportPlaybackProgress(
            handle: Long,
            recordId: String,
            requestId: Long,
            positionMs: Long,
            isPlaying: Boolean,
            lastProjectedNowSec: Long,
            nowEpochSec: Long,
        ): PlaybackProgressReceipt = PlaybackProgressReceipt(
            current.generation,
            current.generation,
            positionMs,
            nowEpochSec,
            isPlaying,
            true,
            false,
        )

        override fun sessionDrainBleTx(handle: Long): ByteArray = ByteArray(0)
        override fun sessionDrainLocalAsr(handle: Long): ByteArray = ByteArray(0)
        override fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long = current.generation
    }

    @Test
    fun resolverQueriesOncePerBatchAndTracksCreatedDocumentsForSameName() {
        val dir = Files.createTempDirectory("koe-inbox-batch").toFile()
        val app = RuntimeEnvironment.getApplication()
        val authority = "koe.test.inbox"
        val tree = DocumentsContract.buildTreeDocumentUri(authority, "root")
        val outputs = mutableListOf<ByteArrayOutputStream>()
        val deleted = mutableListOf<String>()
        var queries = 0
        var largestWrite = 0
        val provider = object : ContentProvider() {
            override fun onCreate() = true
            override fun query(
                uri: Uri, projection: Array<out String>?, selection: String?,
                selectionArgs: Array<out String>?, sortOrder: String?,
            ): MatrixCursor {
                queries++
                return MatrixCursor(requireNotNull(projection)).apply {
                    addRow(arrayOf("old", "a.koepack"))
                }
            }

            override fun call(method: String, arg: String?, extras: Bundle?): Bundle = Bundle().apply {
                when (method) {
                    "android:deleteDocument" -> {
                        val uri = requireNotNull(extras?.getParcelable("uri", Uri::class.java))
                        deleted.add(DocumentsContract.getDocumentId(uri))
                    }
                    "android:createDocument" -> {
                        val uri = DocumentsContract.buildDocumentUriUsingTree(tree, "new" + outputs.size)
                        val output = object : ByteArrayOutputStream() {
                            override fun write(bytes: ByteArray, offset: Int, count: Int) {
                                largestWrite = maxOf(largestWrite, count)
                                super.write(bytes, offset, count)
                            }
                        }
                        outputs.add(output)
                        shadowOf(app.contentResolver).registerOutputStream(uri, output)
                        putParcelable("uri", uri)
                    }
                    else -> error(method)
                }
            }

            override fun getType(uri: Uri): String? = null
            override fun insert(uri: Uri, values: ContentValues?): Uri = error("insert")
            override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = error("delete")
            override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int =
                error("update")
        }
        provider.attachInfo(app, ProviderInfo().also { it.authority = authority })
        ShadowContentResolver.registerProviderInternal(authority, provider)
        try {
            val files = listOf("a.koepack", "b.koepack", "sub/b.koepack").mapIndexed { index, name ->
                File(dir, name).apply {
                    parentFile!!.mkdirs()
                    writeBytes(ByteArray(70_001 + index) { (it + index).toByte() })
                }
            }
            val sync = InboxSyncSnapshot(enabled = true, inboxDir = tree.toString(), outboxPendingFiles = files.map { it.path })
            val snapshot = HostSnapshot.empty.copy(generation = 1, inboxSync = sync)
            val client = RecordingInboxBridgeClient(snapshot)
            val store = HostSessionStore(dir.path, client)
            val adapter = TextInboxSyncBridge(ContentResolverSafInboxSink(app), ioExecutor = Executor(Runnable::run))
            adapter.onSessionBound(store)
            assertEquals(1, queries)
            assertEquals(client.dispatched.toString(), listOf("old", "new1"), deleted)
            assertEquals(3, outputs.size)
            assertEquals(32 * 1024, largestWrite)
            files.forEachIndexed { i, file -> assertArrayEquals(file.readBytes(), outputs[i].toByteArray()) }
            assertEquals(3L, store.settings.value.inboxSync.exportedCount)
            adapter.onSnapshotChanged(snapshot.copy(inboxSync = sync.copy(outboxPendingFiles = emptyList())))
            adapter.onSnapshotChanged(snapshot)
            assertEquals(2, queries)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun emptyQueueReturnsBeforeBuildingPendingSetOrSchedulingIo() {
        val adapter = TextInboxSyncBridge(
            sink = { _, _, _ -> error("unexpected write") },
            savedTreeUriProvider = { error("unexpected directory lookup") },
            ioExecutor = Executor { error("unexpected task") },
        )
        adapter.onSessionBound(HostSessionStore("/tmp/koe-empty", RecordingInboxBridgeClient()))
        val empty = object : AbstractList<String>() {
            override fun isEmpty() = true
            override val size: Int get() = error("empty queue should bypass toSet")
            override fun get(index: Int): String = error("unexpected access")
        }
        adapter.onSnapshotChanged(HostSnapshot.empty.copy(inboxSync = InboxSyncSnapshot(enabled = true, outboxPendingFiles = empty)))
    }

    @Test
    fun outboxKoepackDeliveryWritesToSafSinkAndEmitsSuccessAck() {
        val tempDir = Files.createTempDirectory("koe-inbox-outbox-ok").toFile()
        try {
            val payload = "KOEPACK1\n18\n{\"audio\":{\"included\":false}}".toByteArray(StandardCharsets.UTF_8)
            val packFile = File(tempDir, "rec-sync-1.koepack").apply { writeBytes(payload) }
            val treeUri = "content://com.android.externalstorage.documents/tree/primary%3AKoeInbox"
            val written = mutableListOf<WrittenPack>()
            val bridgeAdapter = TextInboxSyncBridge(
                sink = { targetTree, name, bytes -> written.add(WrittenPack(targetTree, name, bytes)) },
                ioExecutor = Executor(Runnable::run),
            )
            val snapshot = HostSnapshot.empty.copy(
                generation = 10L,
                inboxSync = InboxSyncSnapshot(
                    enabled = true,
                    inboxDir = treeUri,
                    outboxPendingFiles = listOf(packFile.absolutePath),
                ),
            )
            val client = RecordingInboxBridgeClient(snapshot)
            val store = HostSessionStore(workspacePath = tempDir.absolutePath, bridge = client)

            bridgeAdapter.onSessionBound(store)

            assertEquals(1, written.size)
            assertEquals(treeUri, written[0].treeUri)
            assertEquals("rec-sync-1.koepack", written[0].fileName)
            assertArrayEquals(payload, written[0].bytes)

            assertEquals(1, client.dispatched.size)
            val ack = client.dispatched.single()
            assertEquals("ack_inbox_outbox_export", ack["type"]?.jsonPrimitive?.content)
            assertEquals("rec-sync-1.koepack", ack["fileName"]?.jsonPrimitive?.content)
            assertFalse(ack.containsKey("error"))
            assertEquals(1L, store.settings.value.inboxSync.exportedCount)
            assertTrue(store.settings.value.inboxSync.outboxPendingFiles.isEmpty())
        } finally {
            tempDir.deleteRecursively()
        }
    }

    @Test
    fun safSinkFailureEmitsErrorAckWithoutCrashingAndRetriesWhenFolderChanges() {
        val tempDir = Files.createTempDirectory("koe-inbox-outbox-err").toFile()
        try {
            val payload = "KOEPACK1\n2\n{}".toByteArray(StandardCharsets.UTF_8)
            val packFile = File(tempDir, "rec-err-1.koepack").apply { writeBytes(payload) }
            val badTree = "content://com.android.externalstorage.documents/tree/primary%3ABroken"
            val goodTree = "content://com.android.externalstorage.documents/tree/primary%3ARecovered"
            val written = mutableListOf<WrittenPack>()
            var nowMs = 1_000L
            val bridgeAdapter = TextInboxSyncBridge(
                sink = { targetTree, name, bytes ->
                    if (targetTree == badTree) {
                        throw IOException("SAF 目录写入权限失效")
                    }
                    written.add(WrittenPack(targetTree, name, bytes))
                },
                ioExecutor = Executor(Runnable::run),
                clockMs = { nowMs },
                retryBackoffMs = 30_000L,
            )
            val initial = HostSnapshot.empty.copy(
                generation = 20L,
                inboxSync = InboxSyncSnapshot(
                    enabled = true,
                    inboxDir = badTree,
                    outboxPendingFiles = listOf(packFile.absolutePath),
                ),
            )
            val client = RecordingInboxBridgeClient(initial)
            val store = HostSessionStore(workspacePath = tempDir.absolutePath, bridge = client)

            bridgeAdapter.onSessionBound(store)

            assertTrue(written.isEmpty())
            assertEquals(1, client.dispatched.size)
            val errAck = client.dispatched.single()
            assertEquals("ack_inbox_outbox_export", errAck["type"]?.jsonPrimitive?.content)
            assertEquals("rec-err-1.koepack", errAck["fileName"]?.jsonPrimitive?.content)
            assertEquals("SAF 目录写入权限失效", errAck["error"]?.jsonPrimitive?.content)
            assertEquals("SAF 目录写入权限失效", store.settings.value.inboxSync.lastError)

            nowMs += 500L
            bridgeAdapter.onSnapshotChanged(client.current)
            assertEquals(1, client.dispatched.size)

            val updatedFolderSnapshot = client.current.copy(
                generation = client.current.generation + 1L,
                inboxSync = client.current.inboxSync.copy(inboxDir = goodTree),
            )
            client.current = updatedFolderSnapshot
            bridgeAdapter.onSnapshotChanged(updatedFolderSnapshot)

            assertEquals(1, written.size)
            assertEquals(goodTree, written.single().treeUri)
            assertEquals(2, client.dispatched.size)
            val okAck = client.dispatched.last()
            assertEquals("rec-err-1.koepack", okAck["fileName"]?.jsonPrimitive?.content)
            assertFalse(okAck.containsKey("error"))
            assertNull(store.settings.value.inboxSync.lastError)
        } finally {
            tempDir.deleteRecursively()
        }
    }

    @Test
    fun missingSafFolderNoOpsWithoutAckingOrLosingPackAndFallsBackToSavedPrefs() {
        val tempDir = Files.createTempDirectory("koe-inbox-outbox-noop").toFile()
        val appContext = RuntimeEnvironment.getApplication()
        appContext.getSharedPreferences(TextInboxSyncBridge.PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .clear()
            .commit()
        try {
            val payload = "KOEPACK1\n2\n{}".toByteArray(StandardCharsets.UTF_8)
            val packFile = File(tempDir, "rec-staged.koepack").apply { writeBytes(payload) }
            val written = mutableListOf<WrittenPack>()

            val noFolderBridge = TextInboxSyncBridge(
                context = appContext,
                sink = { targetTree, name, bytes -> written.add(WrittenPack(targetTree, name, bytes)) },
                ioExecutor = Executor(Runnable::run),
            )
            val unconfigured = HostSnapshot.empty.copy(
                generation = 30L,
                inboxSync = InboxSyncSnapshot(
                    enabled = true,
                    inboxDir = null,
                    outboxPendingFiles = listOf(packFile.absolutePath),
                ),
            )
            val client = RecordingInboxBridgeClient(unconfigured)
            val store = HostSessionStore(workspacePath = tempDir.absolutePath, bridge = client)

            noFolderBridge.onSessionBound(store)
            noFolderBridge.onSnapshotChanged(unconfigured)

            assertTrue(written.isEmpty())
            assertTrue(client.dispatched.isEmpty())
            assertTrue(packFile.isFile)
            assertArrayEquals(payload, packFile.readBytes())

            val savedUri = "content://com.android.externalstorage.documents/tree/primary%3ASavedKoeInbox"
            val persisted = TextInboxSyncBridge.persistSafTreePermission(appContext, savedUri.toUri())
            assertEquals(savedUri, persisted)
            assertEquals(savedUri, TextInboxSyncBridge.readSavedTreeUri(appContext))

            noFolderBridge.onSnapshotChanged(unconfigured.copy(generation = 31L))
            assertEquals(1, written.size)
            assertEquals(savedUri, written.single().treeUri)
            assertEquals("rec-staged.koepack", written.single().fileName)
            assertEquals(1, client.dispatched.size)
            assertEquals("ack_inbox_outbox_export", client.dispatched.single()["type"]?.jsonPrimitive?.content)
        } finally {
            appContext.getSharedPreferences(TextInboxSyncBridge.PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .clear()
                .commit()
            tempDir.deleteRecursively()
        }
    }

    @Test
    fun hostCommandsSerializeToExactWireSchema() {
        val retention = HostCommand.SetLocalAudioRetentionDays(14)
        assertEquals("set_local_audio_retention_days", retention.commandType)
        val retentionJson = HostJson.json.parseToJsonElement(retention.toJsonString()) as JsonObject
        assertEquals(setOf("type", "days"), retentionJson.keys)
        assertEquals(14, retentionJson["days"]?.jsonPrimitive?.int)

        val configureOn = HostCommand.ConfigureInboxSync(enabled = true, inboxDir = "content://tree/inbox")
        assertEquals("configure_inbox_sync", configureOn.commandType)
        val configureOnJson = HostJson.json.parseToJsonElement(configureOn.toJsonString()) as JsonObject
        assertEquals(setOf("type", "enabled", "inboxDir"), configureOnJson.keys)
        assertEquals(true, configureOnJson["enabled"]?.jsonPrimitive?.boolean)
        assertEquals("content://tree/inbox", configureOnJson["inboxDir"]?.jsonPrimitive?.content)

        val configureOff = HostCommand.ConfigureInboxSync(enabled = false, inboxDir = null)
        val configureOffJson = HostJson.json.parseToJsonElement(configureOff.toJsonString()) as JsonObject
        assertEquals(setOf("type", "enabled"), configureOffJson.keys)
        assertEquals(false, configureOffJson["enabled"]?.jsonPrimitive?.boolean)

        assertEquals("poll_inbox_sync", HostCommand.PollInboxSync.commandType)
        val pollJson = HostJson.json.parseToJsonElement(HostCommand.PollInboxSync.toJsonString()) as JsonObject
        assertEquals(setOf("type"), pollJson.keys)
        assertEquals("poll_inbox_sync", pollJson["type"]?.jsonPrimitive?.content)

        val ackOk = HostCommand.AckInboxOutboxExport(fileName = "pack.koepack")
        assertEquals("ack_inbox_outbox_export", ackOk.commandType)
        val ackOkJson = HostJson.json.parseToJsonElement(ackOk.toJsonString()) as JsonObject
        assertEquals(setOf("type", "fileName"), ackOkJson.keys)
    }
}
