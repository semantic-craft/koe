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
    segments.resolveSource(id, inputVersion, contentRevision, globalSegmentId = globalSegmentId)

fun RecordDetailSnapshot.voiceSource(source: SourceSnapshot): VoiceSource? =
    segments.resolveSource(id, inputVersion, contentRevision, source = source)

fun QuickNoteCardSnapshot.voiceSource(globalSegmentId: String): VoiceSource? =
    segments.resolveSource(id, inputVersion, globalSegmentId = globalSegmentId)

fun QuickNoteCardSnapshot.voiceSource(source: SourceSnapshot): VoiceSource? =
    segments.resolveSource(id, inputVersion, source = source)

private fun List<SegmentSnapshot>.resolveSource(
    ownerId: String,
    inputVersion: Long?,
    contentRevision: Long? = null,
    globalSegmentId: String? = null,
    source: SourceSnapshot? = null,
): VoiceSource? {
    // Revisions are also present on single recordings. Only physical aliases
    // indicate a joined transcript, including partial mappings we must reject.
    val grouped = any { it.recordId != null || it.segmentId != null }
    // A missing mapping in a grouped transcript must never redirect an action to the first recording.
    val version = if (grouped) inputVersion ?: return null else inputVersion ?: contentRevision
    val line = when {
        source == null -> singleOrNull { it.id == globalSegmentId }
        grouped -> singleOrNull { it.recordId == source.recordId && it.segmentId == source.segmentId }
        source.recordId == ownerId -> singleOrNull { it.id == source.segmentId }
        else -> null
    }
    if (line == null) {
        // Legacy workspace citations may already point outside the visible transcript.
        if (source == null || version != null || source.recordId.isBlank() || source.segmentId.isBlank()) return null
        return VoiceSource(source.recordId, source.segmentId, null, null, emptyList())
    }
    val recordId = if (grouped) line.recordId ?: return null else ownerId
    val segmentId = if (grouped) line.segmentId ?: return null else line.id
    if (recordId.isBlank() || segmentId.isBlank() || line.id.isBlank()) return null
    if (grouped && any { it !== line && (it.id == line.id || (it.recordId == recordId && it.segmentId == segmentId)) }) return null
    return VoiceSource(recordId, segmentId, line.id, version, line.marksMs, detailId = ownerId.takeIf { it != recordId })
}
