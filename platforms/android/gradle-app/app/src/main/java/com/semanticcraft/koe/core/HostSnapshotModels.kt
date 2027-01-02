package com.semanticcraft.koe.core

import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

object HostJson {
    val json: Json = Json {
        ignoreUnknownKeys = true
        encodeDefaults = true
        explicitNulls = false
        classDiscriminator = "type"
    }
}

object TimeLabel {
    private val dateFormatter: DateTimeFormatter =
        DateTimeFormatter.ofPattern("M月d日 HH:mm", Locale.CHINA)
    private val timestampFormatter: DateTimeFormatter =
        DateTimeFormatter.ofPattern("uuuu年M月d日 HH:mm:ss", Locale.CHINA)
    private val hourMinuteFormatter: DateTimeFormatter =
        DateTimeFormatter.ofPattern("HH:mm", Locale.US)

    fun duration(ms: Long): String {
        val safeMs = ms.coerceAtLeast(0L)
        val minutes = safeMs / 60_000L
        val seconds = (safeMs / 1_000L) % 60L
        val tens = '0' + (seconds / 10).toInt()
        val ones = '0' + (seconds % 10).toInt()
        if (minutes >= 100L) return "$minutes:$tens$ones"
        return String(charArrayOf('0' + minutes.toInt() / 10, '0' + minutes.toInt() % 10, ':', tens, ones))
    }

    fun date(seconds: Long, zoneId: ZoneId = ZoneId.systemDefault()): String =
        Instant.ofEpochSecond(seconds).atZone(zoneId).format(dateFormatter)

    fun timestamp(seconds: Long, zoneId: ZoneId = ZoneId.systemDefault()): String =
        Instant.ofEpochSecond(seconds).atZone(zoneId).format(timestampFormatter)

    fun hourMinute(seconds: Long, zoneId: ZoneId = ZoneId.systemDefault()): String =
        Instant.ofEpochSecond(seconds).atZone(zoneId).format(hourMinuteFormatter)
}

@Serializable
data class HostPlatformSnapshot(
    val id: String = "android",
    val hostDisplayName: String = "Android",
    val supportsSystemAudio: Boolean = false,
    val supportsSelfUpdate: Boolean = false,
    val nativeSpeechLabel: String = "Android 本机",
    val supportsNativeSpeech: Boolean = id != "android",
) {
    companion object {
        val androidDefault = HostPlatformSnapshot()
        val macosDefault = HostPlatformSnapshot(
            id = "macos",
            hostDisplayName = "Mac",
            supportsSystemAudio = true,
            supportsSelfUpdate = true,
            nativeSpeechLabel = "Apple 本机",
        )
    }
}

enum class HostSection(val rawValue: String, val title: String) {
    TODAY("today", "模式选择"),
    NOTES("notes", "随心闪记"),
    ALL_DAY("all_day", "全天听记"),
    LIVE_MINUTES("live_minutes", "实时纪要"),
    ASK("ask", "问 AI"),
    RECORDS("records", "所有记录"),
    TASKS("tasks", "行动"),
    MEMORY("memory", "记忆"),
    SETTINGS("settings", "模型设置"),
    CAPTURE("capture", "录音管理"),
    TRASH("trash", "回收站"),
    DETAIL("detail", "记录");

    companion object {
        fun fromRaw(raw: String): HostSection? = entries.firstOrNull { it.rawValue == raw }

        fun titleFor(rawSection: String, detailTitle: String? = null): String {
            val section = fromRaw(rawSection) ?: TODAY
            return if (section == DETAIL) detailTitle ?: section.title else section.title
        }
    }
}

@Serializable
enum class CaptureMode(val rawValue: String, val title: String, val purpose: String) {
    @SerialName("quick_note")
    QUICK_NOTE("quick_note", "随心闪记", "快速留下一段想法"),

    @SerialName("all_day")
    ALL_DAY("all_day", "全天听记", "持续记录，随时回看"),

    @SerialName("meeting")
    MEETING("meeting", "实时纪要", "记录讨论并整理纪要");

    val section: HostSection
        get() = when (this) {
            QUICK_NOTE -> HostSection.NOTES
            ALL_DAY -> HostSection.ALL_DAY
            MEETING -> HostSection.LIVE_MINUTES
        }

    companion object {
        fun fromRaw(raw: String): CaptureMode? = entries.firstOrNull { it.rawValue == raw }
    }
}

@Serializable
enum class CaptureAction {
    @SerialName("pause")
    PAUSE,

    @SerialName("resume")
    RESUME,

    @SerialName("end")
    END,

    @SerialName("retry_save")
    RETRY_SAVE,

    @SerialName("retry_stop")
    RETRY_STOP,

    @SerialName("cancel")
    CANCEL,
}

@Serializable
data class SourceSnapshot(
    val recordId: String,
    val segmentId: String,
    val title: String,
    val quote: String,
    val startMs: Long = 0L,
    val marksMs: List<Long> = emptyList(),
) {
    val id: String get() = "$recordId:$segmentId"
}

@Serializable
data class SpeakerSummarySnapshot(
    val name: String,
    val segmentCount: Int = 0,
    val firstSegmentId: String = "",
)

@Serializable
data class SegmentSnapshot(
    val id: String,
    val text: String,
    val originalText: String? = null,
    val isEdited: Boolean = false,
    val startMs: Long = 0L,
    val endMs: Long = 0L,
    val timed: Boolean? = null,
    val speaker: String? = null,
    val recordId: String? = null,
    val segmentId: String? = null,
    val contentRevision: Long? = null,
    val revision: Long? = null,
    val marksMs: List<Long> = emptyList(),
    val audioAvailable: Boolean? = null,
) {
    val canReplay: Boolean get() = timed != false && audioAvailable != false
}

@Serializable
data class ReviewCountsSnapshot(
    val proposedTaskCount: Int = 0,
    val proposedMemoryCount: Int = 0,
    val proposedActionCount: Int = 0,
    val activeMemoryCount: Int = 0,
)

@Serializable
data class CaptureSpanSnapshot(
    val epoch: Long = 0L,
    val startNs: Long = 0L,
    val sampleOffset: Long = 0L,
    val sampleCount: Long = 0L,
)

@Serializable
data class CaptureLaneDetailSnapshot(
    val lane: String,
    val audioPath: String? = null,
    val sampleRate: Int? = null,
    val durationMs: Long = 0L,
    val interruption: String? = null,
    val timeline: List<CaptureSpanSnapshot> = emptyList(),
)

@Serializable
data class RecordSnapshot(
    val id: String,
    val title: String,
    val createdAtEpochSec: Long = 0L,
    val durationMs: Long = 0L,
    val source: String = "",
    val status: String = "",
    val segmentCount: Int = 0,
    val preview: String = "",
    val summaryPreview: String? = null,
    val archived: Boolean = false,
    val canTrash: Boolean = !archived,
    val isTranscribing: Boolean = false,
    val runId: String? = null,
    val ordinal: Long? = null,
    val mode: String? = null,
    val project: String? = null,
) {
    val effectiveMode: String
        get() = mode?.takeIf { it.isNotEmpty() } ?: if (runId != null) "all_day" else "quick_note"

    val modeLabel: String
        get() = (CaptureMode.fromRaw(effectiveMode) ?: CaptureMode.QUICK_NOTE).title

    val isQuickNoteInbox: Boolean
        get() = effectiveMode == "quick_note" && project.isNullOrBlank() && !archived
}

@Serializable
data class RecordWindowSnapshot(
    val windowDays: Int? = null,
    val loadedCount: Int = 0,
    val totalLiveCount: Int = 0,
    val hasMore: Boolean = false,
    val oldestLoadedEpochSec: Long? = null,
    val distinctProjects: List<String> = emptyList(),
) {
    companion object {
        val empty = RecordWindowSnapshot()
    }
}

@Serializable
data class RecordSearchHitSnapshot(
    val record: RecordSnapshot,
    val matchedSegmentId: String? = null,
    val snippet: String = "",
    val startMs: Long? = null,
    val category: String? = null,
)

@Serializable
data class PendingRecordingSnapshot(
    val recordId: String,
    val title: String,
    val reason: String,
    val action: String,
)

@Serializable
data class PendingQueueSnapshot(
    val totalCount: Int = 0,
    val items: List<PendingRecordingSnapshot> = emptyList(),
    val currentId: String? = null,
    val nextId: String? = null,
)

@Serializable
data class ResumeListeningSnapshot(
    val recordId: String,
    val title: String,
    val positionMs: Long,
    val durationMs: Long,
)

@Serializable
data class RecordSearchSnapshot(
    val query: String = "",
    val totalHits: Int = 0,
    val hits: List<RecordSearchHitSnapshot> = emptyList(),
) {
    companion object {
        val empty = RecordSearchSnapshot()
    }
}

@Serializable
data class SummaryChapterSnapshot(
    val title: String,
    val startMs: Long,
    val segmentId: String,
)

@Serializable
data class StructuredPointSnapshot(
    val text: String,
    val owner: String? = null,
    val due: String? = null,
    val citations: List<String>,
)

@Serializable
data class StructuredTopicSnapshot(
    val title: String,
    val summary: String,
    val citations: List<String>,
    val points: List<StructuredPointSnapshot>,
)

@Serializable
data class StructuredTermSnapshot(
    val term: String,
    val definition: String = "",
    val heard: List<String> = emptyList(),
    val adoption: String = "suggested",
    val citations: List<String> = emptyList(),
) {
    val isAdopted: Boolean get() = adoption == "adopted"
}

@Serializable
data class StructuredMinutesSnapshot(
    val title: String,
    val overview: String,
    val chapters: List<SummaryChapterSnapshot>,
    val topics: List<StructuredTopicSnapshot>,
    val decisions: List<StructuredPointSnapshot>,
    val actions: List<StructuredPointSnapshot>,
    val questions: List<StructuredPointSnapshot>,
    val overviewPoints: List<StructuredPointSnapshot> = emptyList(),
    val terms: List<StructuredTermSnapshot> = emptyList(),
)

@Serializable
data class SummarySnapshot(
    val title: String,
    val text: String,
    val sources: List<SourceSnapshot> = emptyList(),
    val imported: Boolean = false,
) {
    val id: String get() = "$title\u001F$text"
}

data class SummarySectionItem(
    val id: String,
    val section: SummarySnapshot,
) {
    companion object {
        fun keyed(sections: List<SummarySnapshot>): List<SummarySectionItem> {
            val used = HashSet<String>(sections.size)
            return sections.map { section ->
                val base = "${section.title}\u0000${section.text}"
                var occurrence = 1
                var candidate = "$base#$occurrence"
                while (!used.add(candidate)) {
                    occurrence += 1
                    candidate = "$base#$occurrence"
                }
                SummarySectionItem(id = candidate, section = section)
            }
        }
    }
}

@Serializable
data class WritingParagraphSnapshot(
    val text: String,
    val citations: List<String> = emptyList(),
)

@Serializable
data class SummaryChangeSnapshot(
    val id: String,
    val kind: String,
    val before: String? = null,
    val after: String? = null,
    val citations: List<String> = emptyList(),
)

@Serializable
data class SummaryReviewSnapshot(
    val draftId: Long,
    val oldTitle: String,
    val newTitle: String,
    val oldText: String,
    val newText: String,
    val paragraphs: List<WritingParagraphSnapshot> = emptyList(),
    val changes: List<SummaryChangeSnapshot> = emptyList(),
)

@Serializable
data class OrganizedWritingSnapshot(
    val recordId: String,
    val inputVersion: Long,
    val revision: Long,
    val text: String,
    val edited: Boolean = false,
    val stale: Boolean = false,
    val paragraphs: List<WritingParagraphSnapshot> = emptyList(),
    val review: SummaryReviewSnapshot? = null,
)

@Serializable
data class RecordDetailSnapshot(
    val id: String,
    val title: String,
    val createdAtEpochSec: Long = 0L,
    val durationMs: Long = 0L,
    val source: String = "",
    val status: String = "",
    val archived: Boolean = false,
    val mode: String? = null,
    val project: String? = null,
    val runId: String? = null,
    val ordinal: Long? = null,
    val segments: List<SegmentSnapshot> = emptyList(),
    val structuredMinutes: StructuredMinutesSnapshot? = null,
    val summary: List<SummarySnapshot> = emptyList(),
    val highlights: List<SourceSnapshot> = emptyList(),
    val audioPath: String? = null,
    val canRetranscribe: Boolean = false,
    val isProcessing: Boolean = false,
    val canTrash: Boolean = !archived && !isProcessing,
    val minutesStale: Boolean = false,
    val canEditTranscript: Boolean = false,
    val speakers: List<SpeakerSummarySnapshot> = emptyList(),
    val captureLanes: List<CaptureLaneDetailSnapshot> = emptyList(),
    val inputVersion: Long? = null,
    val contentRevision: Long? = null,
    val unalignedMarksMs: List<Long> = emptyList(),
    val writing: OrganizedWritingSnapshot? = null,
    val completedCloudChunks: Int = 0,
    val retryEngineHint: String? = null,
) {
    internal val segmentIndex by lazy { TranscriptSegmentIndex(segments) }

    internal fun firstSegmentByGlobalId(id: String?): SegmentSnapshot? =
        id?.let { segmentIndex.firstSegmentByGlobalId(it) }

    val modeLabel: String
        get() = (CaptureMode.fromRaw(mode ?: "quick_note") ?: CaptureMode.QUICK_NOTE).title
}

@Serializable
data class TrashRecordSnapshot(
    val id: String,
    val title: String,
    val createdAtEpochSec: Long = 0L,
    val durationMs: Long = 0L,
    val source: String = "",
    val segmentCount: Int = 0,
    val preview: String = "",
    val trashedAtMs: Long = 0L,
    val expiresAtMs: Long = 0L,
    val remainingDays: Int = 30,
)

@Serializable
data class UndoTrashSnapshot(
    val recordId: String,
    val title: String,
    val recordIds: List<String>? = null,
) {
    val effectiveRecordIds: List<String>
        get() = recordIds?.takeIf { it.isNotEmpty() } ?: listOf(recordId)

    val count: Int get() = effectiveRecordIds.size
}

@Serializable
data class RelatedItemHintSnapshot(
    val existingItemId: String,
    val existingText: String,
    val existingDue: String? = null,
    val relation: String,
    val scoreMilli: Int = 0,
) {
    val label: String
        get() {
            val prefix = if (relation == "possible_update") "疑似改期/修订" else "疑似重复"
            return if (!existingDue.isNullOrBlank()) "$prefix：$existingText（$existingDue）" else "$prefix：$existingText"
        }
}

@Serializable
data class TaskSnapshot(
    val id: String,
    val text: String,
    val state: String,
    val completed: Boolean = false,
    val due: String? = null,
    val sources: List<SourceSnapshot> = emptyList(),
    val relatedHint: RelatedItemHintSnapshot? = null,
)

@Serializable
data class MemorySnapshot(
    val id: String,
    val text: String,
    val state: String,
    val sources: List<SourceSnapshot> = emptyList(),
    val relatedHint: RelatedItemHintSnapshot? = null,
)

@Serializable
data class AskMessageSnapshot(
    val id: String,
    val role: String,
    val text: String,
    val mode: String = "retrieval",
    val sources: List<SourceSnapshot> = emptyList(),
)

@Serializable
data class AskSnapshot(
    val scope: String = "all",
    val recordId: String? = null,
    val phase: String = "idle",
    val messages: List<AskMessageSnapshot> = emptyList(),
)

@Serializable
data class LibraryBackupEntrySnapshot(
    val id: String,
    val path: String,
    val createdEpochSec: Long,
    val byteCount: Long,
    val recordCount: Long,
    val audioCount: Long,
    val includeAudio: Boolean,
    val scheduled: Boolean,
)

@Serializable
data class LibraryRestorePreviewSnapshot(
    val token: String,
    val createdEpochSec: Long,
    val recordCount: Long,
    val audioCount: Long,
    val includeAudio: Boolean,
    val currentRecordCount: Long,
)

@Serializable
data class LibraryBackupSnapshot(
    val intervalDays: Int,
    val keepCount: Int,
    val includeAudio: Boolean,
    val busy: Boolean = false,
    val status: String = "",
    val lastSuccessEpochSec: Long = 0L,
    val entries: List<LibraryBackupEntrySnapshot> = emptyList(),
    val preview: LibraryRestorePreviewSnapshot? = null,
)

@Serializable
data class HostSnapshot(
    val version: Int = 2,
    val generation: Long = 0L,
    val section: String = "today",
    val canGoBack: Boolean = false,
    val selectedRecordId: String? = null,
    val focusSegmentId: String? = null,
    val platform: HostPlatformSnapshot = HostPlatformSnapshot.androidDefault,
    val records: List<RecordSnapshot> = emptyList(),
    val recordWindow: RecordWindowSnapshot? = null,
    val recordSearch: RecordSearchSnapshot = RecordSearchSnapshot.empty,
    val pendingQueue: PendingQueueSnapshot = PendingQueueSnapshot(),
    val resumeListening: ResumeListeningSnapshot? = null,
    val trashRecords: List<TrashRecordSnapshot> = emptyList(),
    val undoTrash: UndoTrashSnapshot? = null,
    val detail: RecordDetailSnapshot? = null,
    val tasks: List<TaskSnapshot> = emptyList(),
    val memories: List<MemorySnapshot> = emptyList(),
    val reviewCounts: ReviewCountsSnapshot? = null,
    val ask: AskSnapshot = AskSnapshot(),
    val device: DeviceSnapshot = DeviceSnapshot.empty,
    val dji: DjiSnapshot = DjiSnapshot(),
    val provider: ProviderSnapshot = ProviderSnapshot.empty,
    val speech: SpeechSnapshot = SpeechSnapshot.empty,
    val appUpdate: AppUpdateSnapshot = AppUpdateSnapshot.empty,
    val inboxSync: InboxSyncSnapshot = InboxSyncSnapshot.empty,
    val libraryBackup: LibraryBackupSnapshot? = null,
    val capture: CaptureStudioSnapshot = CaptureStudioSnapshot.empty,
    val microphone: MicrophoneSnapshot? = null,
    val lifecycle: LifecycleSnapshot? = null,
    val activeCapture: ActiveCaptureSnapshot? = null,
    val liveCaption: LiveCaptionSnapshot? = null,
    val workspaces: ModeWorkspacesSnapshot? = null,
    val playback: PlaybackSnapshot = PlaybackSnapshot.empty,
    val error: String? = null,
    val notice: String? = null,
) {
    val resolvedRecordWindow: RecordWindowSnapshot
        get() = recordWindow ?: RecordWindowSnapshot(
            windowDays = null,
            loadedCount = records.size,
            totalLiveCount = records.size,
            hasMore = false,
            oldestLoadedEpochSec = records.minOfOrNull { it.createdAtEpochSec },
            distinctProjects = records.mapNotNull { it.project?.takeIf(String::isNotBlank) }.distinct().sorted(),
        )

    fun updatingPlayback(generation: Long, positionMs: Long, isPlaying: Boolean): HostSnapshot =
        copy(
            generation = generation,
            playback = playback.updatingProgress(positionMs = positionMs, isPlaying = isPlaying),
        )

    fun updatingMicrophoneProgress(
        generation: Long,
        lane: String,
        nextSequence: Long,
        durationMs: Long,
        level: Double,
        sampleCount: Int,
        precomputedMaxSegmentEndMs: Long? = null,
    ): HostSnapshot {
        val nextMicrophone = microphone?.updatingProgress(
            lane = lane,
            nextSequence = nextSequence,
            durationMs = durationMs,
            level = level,
            sampleCount = sampleCount,
        )
        val nextActiveCapture = activeCapture?.updatingProgress(
            durationMs = durationMs,
            level = level,
        )
        val ws = workspaces
        val liveMinutes = ws?.liveMinutes
        val coverage = liveMinutes?.coverage
        val nextWorkspaces = if (ws != null &&
            liveMinutes != null &&
            coverage != null &&
            nextActiveCapture?.mode == CaptureMode.MEETING &&
            liveMinutes.isActive &&
            liveMinutes.activeRecordId != null &&
            liveMinutes.activeRecordId == liveMinutes.selectedRecordId &&
            liveMinutes.activeRecordId == nextMicrophone?.recordId
        ) {
            val nextAudioDurationMs = maxOf(coverage.audioDurationMs, durationMs)
            val maxEndMs = precomputedMaxSegmentEndMs ?: liveMinutes.segments.maxOfOrNull { it.endMs } ?: 0L
            val nextTranscribedMs: Long
            val nextTranscriptPercent: Int
            if (nextAudioDurationMs > 0L) {
                if (liveMinutes.segments.isNotEmpty() && maxEndMs == 0L) {
                    nextTranscribedMs = nextAudioDurationMs
                    nextTranscriptPercent = 100
                } else {
                    val covered = minOf(maxEndMs, nextAudioDurationMs)
                    val pct = if (covered > Long.MAX_VALUE / 100L) {
                        100
                    } else {
                        ((covered * 100L) / nextAudioDurationMs).coerceAtMost(100L).toInt()
                    }
                    nextTranscribedMs = covered
                    nextTranscriptPercent = pct
                }
            } else if (liveMinutes.segments.isEmpty()) {
                nextTranscribedMs = 0L
                nextTranscriptPercent = 0
            } else {
                nextTranscribedMs = 0L
                nextTranscriptPercent = 100
            }
            val nextCoverage = coverage.copy(
                audioDurationMs = nextAudioDurationMs,
                transcribedDurationMs = nextTranscribedMs,
                transcriptPercent = nextTranscriptPercent,
            )
            if (nextCoverage != coverage) {
                ws.copy(liveMinutes = liveMinutes.copy(coverage = nextCoverage))
            } else {
                ws
            }
        } else {
            ws
        }
        return copy(
            generation = generation,
            microphone = nextMicrophone,
            activeCapture = nextActiveCapture,
            workspaces = nextWorkspaces,
        )
    }

    companion object {
        val empty = HostSnapshot()
    }
}
