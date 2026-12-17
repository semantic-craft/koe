package com.semanticcraft.koe.platform.dji

import com.semanticcraft.koe.core.DjiVolumeDescriptor
import com.semanticcraft.koe.core.DjiVolumeSnapshot
import com.semanticcraft.koe.core.HostAdapterEvent.DjiVolumesChanged
import java.io.File
import java.io.InputStream
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.time.LocalDateTime
import java.time.format.DateTimeFormatter
import java.time.format.ResolverStyle
import java.util.UUID

internal data class DjiSource(
    val parts: List<String>,
    val size: Long?,
    val lastModifiedMs: Long?,
    val open: () -> InputStream,
)

private val recording = Regex(
    """(?:TX0[1-4]_MIC[0-9]{3}_([0-9]{8}_[0-9]{6})(?:_orig|_edit)?|DJI_(?:[0-9]{2}_)?([0-9]{8}_[0-9]{6})|DJI_([0-9]{14})_[0-9]{4})\.wav""",
    RegexOption.IGNORE_CASE,
)
private val stamp = DateTimeFormatter.ofPattern("uuuuMMddHHmmss").withResolverStyle(ResolverStyle.STRICT)

internal fun isDjiRecording(name: String): Boolean {
    if (name.any { it.code > 127 }) return false
    val match = recording.matchEntire(name) ?: return false
    val value = match.groupValues.drop(1).first { it.isNotEmpty() }.replace("_", "")
    return runCatching { LocalDateTime.parse(value, stamp).year in 2020..2099 }.getOrDefault(false)
}

internal fun validateComponent(part: String) {
    require(part.isNotBlank() && part != "." && part != ".." && part.toByteArray().size <= 255)
    require(part.none { it.isISOControl() || it in "/\\:*?\"<>|" })
}

private fun directory(parent: File, name: String): File {
    val dir = File(parent, name)
    check(dir.mkdir() || Files.isDirectory(dir.toPath(), NOFOLLOW_LINKS))
    return dir
}

private fun discard(batch: File) {
    // Files.walk does not follow symbolic links.
    Files.walk(batch.toPath()).use { paths ->
        paths.sorted(Comparator.reverseOrder()).forEach { Files.deleteIfExists(it) }
    }
}

internal class DjiStage(private val cache: File, private val usable: () -> Long) {
    private val root: File
        get() {
            check(Files.isDirectory(cache.toPath(), NOFOLLOW_LINKS))
            return directory(cache, "dji-volume-stage")
        }

    fun clearOrphans() {
        root.listFiles()?.filter { it.name.startsWith("batch-") }?.forEach { discard(it) }
    }

    fun create(trees: List<List<DjiSource>>): StagedBatch {
        require(trees.isNotEmpty() && trees.all { it.isNotEmpty() })
        val batch = Files.createDirectory(File(root, "batch-${UUID.randomUUID()}").toPath()).toFile()
        try {
            val budget = CopyBudget(usable)
            val volumes = trees.mapIndexed { index, files ->
                val mount = directory(batch, "vol-$index")
                val seen = mutableSetOf<String>()
                val paths = files.map { source ->
                    require(source.parts.size in 1..3)
                    source.parts.forEach(::validateComponent)
                    require(isDjiRecording(source.parts.last()))
                    val path = source.parts.joinToString("/")
                    require(seen.add(path.lowercase()))
                    val dir = source.parts.dropLast(1).fold(mount, ::directory)
                    budget.copy(source, File(dir, source.parts.last()))
                    path
                }
                DjiVolumeDescriptor(
                    volumeId = "transient:${batch.name}-$index", label = "NO NAME",
                    mountPath = mount.absolutePath, isRemovable = true,
                    relativeWavPaths = paths, stagedReadOnly = true,
                )
            }
            val event = DjiVolumesChanged.staged(volumes)
            require(event.toJsonString().toByteArray().size <= 2 * 1024 * 1024)
            return StagedBatch(batch, event)
        } catch (e: Exception) {
            discard(batch)
            throw e
        }
    }
}

private class CopyBudget(private val usable: () -> Long) {
    private val buffer = ByteArray(64 * 1024)
    private var total = 0L
    private val fileLimit = 2L shl 30
    private val batchLimit = 8L shl 30
    private val reserve = 256L shl 20

    fun copy(source: DjiSource, target: File) {
        // Rust also takes a source snapshot and writes normalized PCM16.
        val limit = minOf(fileLimit, batchLimit - total, (usable() - reserve - 2 * total) / 3)
        require(limit > 0 && (source.size == null || source.size in 1..limit))
        val temp = Files.createTempFile(target.parentFile!!.toPath(), "wav", ".part")
        var bytes = 0L
        source.open().use { input ->
            Files.newOutputStream(temp).use { output ->
                while (true) {
                    val n = input.read(buffer)
                    if (n < 0) break
                    bytes += n
                    require(n > 0 && bytes <= limit)
                    if (bytes % (8L shl 20) < n) check(usable() > reserve + 2 * (total + bytes))
                    output.write(buffer, 0, n)
                }
            }
        }
        require(bytes > 0 && (source.size == null || source.size == bytes))
        total += bytes
        source.lastModifiedMs?.takeIf { it > 0 }?.let { check(temp.toFile().setLastModified(it)) }
        check(Files.notExists(target.toPath(), NOFOLLOW_LINKS))
        Files.move(temp, target.toPath(), ATOMIC_MOVE)
    }
}

internal class StagedBatch(private val dir: File, val event: DjiVolumesChanged) {
    var terminal: List<DjiVolumeSnapshot>? = null
        private set
    var released = false
        private set

    fun matches(volumes: List<DjiVolumeSnapshot>): Boolean =
        volumes.size == event.volumes.size && event.volumes.all { d ->
            volumes.any { it.volumeId == d.volumeId && it.mountPath == d.mountPath &&
                it.stagedReadOnly && it.wavCount == d.relativeWavPaths.size }
        }

    fun observe(volumes: List<DjiVolumeSnapshot>): DjiVolumesChanged? {
        if (released || volumes.any { it.importing }) return null
        if (terminal != null) {
            if (volumes.isEmpty()) {
                discard(dir)
                released = true
            }
            return null
        }
        if (!matches(volumes) || volumes.any { it.importedCount + it.lastFailedCount != it.wavCount }) return null
        terminal = volumes
        return DjiVolumesChanged.staged(emptyList())
    }
}
