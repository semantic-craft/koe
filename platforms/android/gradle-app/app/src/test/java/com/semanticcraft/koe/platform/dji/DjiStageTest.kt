package com.semanticcraft.koe.platform.dji

import com.semanticcraft.koe.core.DjiVolumeBatch
import com.semanticcraft.koe.core.DjiVolumeSnapshot
import java.io.File
import java.nio.file.Files
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class DjiStageTest {
    @get:Rule val tmp = TemporaryFolder()
    private val name = "TX01_MIC001_20260101_080000_orig.wav"
    private fun wav(path: String = name, size: Long? = 3) =
        DjiSource(path.split('/'), size, 1700000000000) { "wav".byteInputStream() }

    @Test fun rejectTraversalConflictsUnrecognizedAndOversize() {
        val stage = DjiStage(tmp.root) { 8L shl 30 }
        for (files in listOf(
            listOf(wav("../$name")), listOf(wav("a\\b/$name")), listOf(wav(name), wav(name.lowercase())),
            listOf(wav("music.wav")), listOf(wav("TX05_MIC001_20260101_080000.wav")),
            listOf(wav("DJI_20260230_080000.wav")), listOf(wav(size = 2147483649)), listOf(wav(size = 4)),
        )) {
            assertTrue(runCatching { stage.create(listOf(files)) }.isFailure)
        }
        assertTrue(runCatching { DjiStage(tmp.root) { 1L }.create(listOf(listOf(wav()))) }.isFailure)
    }

    @Test fun immutableDualBatchWaitsForTerminalAndWithdrawal() {
        val stage = DjiStage(tmp.root) { 8L shl 30 }
        val trees = listOf(listOf(wav("REC/$name")), listOf(wav(name.replace("TX01", "TX02"))))
        val first = stage.create(trees)
        val second = stage.create(trees)
        val event = first.event
        assertEquals(DjiVolumeBatch(0, true), event.batch)
        assertEquals(2, event.volumes.size)
        assertTrue(event.volumes.all { it.stagedReadOnly && it.isRemovable })
        assertNotEquals(event.volumes.first().mountPath, second.event.volumes.first().mountPath)
        val file = File(event.volumes.first().mountPath, "REC/$name")
        assertEquals("wav", file.readText())
        assertEquals(1700000000000, file.lastModified())
        val done = event.volumes.map {
            DjiVolumeSnapshot(it.volumeId, it.label, it.mountPath, false, 1, 1, 0, 1, 0, 0, stagedReadOnly = true)
        }
        assertNull(first.observe(emptyList()))
        assertNull(first.observe(done.map { it.copy(importedCount = 0, pendingCount = 1) }))
        assertNull(first.observe(done.map { it.copy(importing = true) }))
        assertNull(first.observe(done.map { it.copy(mountPath = "other") }))
        assertNull(first.observe(listOf(done.first(), done.last().copy(importing = true))))
        assertEquals(emptyList<Any>(), first.observe(done)?.volumes)
        assertTrue(file.exists())
        first.observe(done)
        assertTrue(file.exists())
        first.observe(emptyList())
        assertFalse(file.exists())
        val orphan = File(second.event.volumes.first().mountPath)
        assertTrue(orphan.exists())
        stage.clearOrphans()
        assertFalse(orphan.exists())
    }

    @Test fun failedCopyRollsBackWholeBatchAndDoesNotFollowStagingRootLink() {
        val stage = DjiStage(tmp.root) { 8L shl 30 }
        val truncated = wav(size = 10)
        assertTrue(runCatching { stage.create(listOf(listOf(wav()), listOf(truncated))) }.isFailure)
        val root = File(tmp.root, "dji-volume-stage")
        assertTrue(root.listFiles()!!.isEmpty())
        assertTrue(root.delete())
        val outside = tmp.newFolder()
        Files.createSymbolicLink(root.toPath(), outside.toPath())
        assertTrue(runCatching { stage.create(listOf(listOf(wav()))) }.isFailure)
        assertTrue(outside.listFiles()!!.isEmpty())
    }

    @Test fun orphanSweepDoesNotFollowLinks() {
        val outside = tmp.newFolder()
        val keep = File(outside, "keep").apply { writeText("ok") }
        val stage = DjiStage(tmp.root) { 8L shl 30 }
        val batch = stage.create(listOf(listOf(wav())))
        Files.createSymbolicLink(File(batch.event.volumes.first().mountPath, "link").toPath(), outside.toPath())
        stage.clearOrphans()
        assertTrue(keep.isFile)
    }
}
