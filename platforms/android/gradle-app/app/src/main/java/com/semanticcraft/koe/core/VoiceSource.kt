package com.semanticcraft.koe.core

/** Commands use the physical pair. Only scrolling in the current transcript uses globalSegmentId. */
class VoiceSource internal constructor(
    val recordId: String,
    val segmentId: String,
    val globalSegmentId: String?,
    private val inputVersion: Long?,
    private val marksMs: List<Long>,
    private val detailId: String? = null,
) {
    fun open(markMs: Long? = null): HostCommand? {
        if (markMs != null && (inputVersion == null || markMs !in marksMs)) return null
        return if (inputVersion == null) HostCommand.OpenSource(recordId, segmentId)
        else HostCommand.OpenVoiceSource(recordId, segmentId, inputVersion, markMs, detailId)
    }
}

fun RecordDetailSnapshot.voiceSource(globalSegmentId: String): VoiceSource? =
    segmentIndex.resolveSource(id, inputVersion, contentRevision, globalSegmentId = globalSegmentId)

fun RecordDetailSnapshot.voiceSource(source: SourceSnapshot): VoiceSource? =
    segmentIndex.resolveSource(id, inputVersion, contentRevision, source = source)

fun QuickNoteCardSnapshot.voiceSource(globalSegmentId: String): VoiceSource? =
    segmentIndex.resolveSource(id, inputVersion, globalSegmentId = globalSegmentId)

fun QuickNoteCardSnapshot.voiceSource(source: SourceSnapshot): VoiceSource? =
    segmentIndex.resolveSource(id, inputVersion, source = source)

private data class PhysicalSegmentKey(val recordId: String, val segmentId: String)

private class PhysicalIndex {
    val firstByPhysicalKey = HashMap<PhysicalSegmentKey, Int>()
    val duplicatePhysicalKeys = HashSet<PhysicalSegmentKey>()
}

internal class TranscriptSegmentIndex(private val segments: List<SegmentSnapshot>) {
    private val firstByGlobalId = HashMap<String, Int>()
    private val duplicateGlobalIds = HashSet<String>()
    private val physical: PhysicalIndex?
    val grouped: Boolean get() = physical != null

    init {
        var aliases: PhysicalIndex? = null
        segments.forEachIndexed { index, line ->
            if (firstByGlobalId.putIfAbsent(line.id, index) != null) duplicateGlobalIds.add(line.id)
            // Even a partial alias makes this a grouped transcript. Only complete pairs are addressable.
            if (line.recordId != null || line.segmentId != null) {
                val mappings = aliases ?: PhysicalIndex().also { aliases = it }
                if (line.recordId != null && line.segmentId != null) {
                    val key = PhysicalSegmentKey(line.recordId, line.segmentId)
                    if (mappings.firstByPhysicalKey.putIfAbsent(key, index) != null) {
                        mappings.duplicatePhysicalKeys.add(key)
                    }
                }
            }
        }
        physical = aliases
    }

    fun firstIndexByGlobalId(id: String): Int = firstByGlobalId[id] ?: -1

    fun firstSegmentByGlobalId(id: String): SegmentSnapshot? = firstByGlobalId[id]?.let(segments::get)

    fun uniqueIndexByGlobalId(id: String): Int =
        if (id in duplicateGlobalIds) -1 else firstIndexByGlobalId(id)

    fun uniqueForGlobalId(id: String): SegmentSnapshot? {
        val line = segments.getOrNull(uniqueIndexByGlobalId(id)) ?: return null
        val mappings = physical ?: return line
        val key = PhysicalSegmentKey(line.recordId ?: return null, line.segmentId ?: return null)
        return line.takeUnless { key in mappings.duplicatePhysicalKeys }
    }

    fun uniqueForSource(ownerId: String, source: SourceSnapshot): SegmentSnapshot? {
        val mappings = physical ?: return if (source.recordId == ownerId) uniqueForGlobalId(source.segmentId) else null
        val key = PhysicalSegmentKey(source.recordId, source.segmentId)
        if (key in mappings.duplicatePhysicalKeys) return null
        val line = segments[mappings.firstByPhysicalKey[key] ?: return null]
        return line.takeUnless { it.id in duplicateGlobalIds }
    }
}

private fun TranscriptSegmentIndex.resolveSource(
    ownerId: String,
    inputVersion: Long?,
    contentRevision: Long? = null,
    globalSegmentId: String? = null,
    source: SourceSnapshot? = null,
): VoiceSource? {
    val version = if (grouped) inputVersion ?: return null else inputVersion ?: contentRevision
    val line = if (source == null) uniqueForGlobalId(globalSegmentId ?: return null) else uniqueForSource(ownerId, source)
    if (line == null) {
        // Legacy workspace citations may already point outside the visible transcript.
        if (source == null || version != null || source.recordId.isBlank() || source.segmentId.isBlank()) return null
        return VoiceSource(source.recordId, source.segmentId, null, null, emptyList())
    }
    val recordId = if (grouped) line.recordId ?: return null else ownerId
    val segmentId = if (grouped) line.segmentId ?: return null else line.id
    if (recordId.isBlank() || segmentId.isBlank() || line.id.isBlank()) return null
    return VoiceSource(recordId, segmentId, line.id, version, line.marksMs, detailId = ownerId.takeIf { it != recordId })
}
