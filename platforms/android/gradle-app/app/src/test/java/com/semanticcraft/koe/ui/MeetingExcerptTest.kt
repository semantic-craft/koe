package com.semanticcraft.koe.ui

import com.semanticcraft.koe.core.RecordDetailSnapshot
import com.semanticcraft.koe.core.SegmentSnapshot
import com.semanticcraft.koe.ui.screens.excerpt
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class MeetingExcerptTest {
    private val detail = RecordDetailSnapshot("meeting", "例会", segments = listOf(
        SegmentSnapshot("A", "确认", speaker = "甲", startMs = 3723456, endMs = 3724000,
            recordId = "part-1", segmentId = "S1", contentRevision = 7, revision = 2),
        SegmentSnapshot("B", "周五", originalText = "周四", isEdited = true, recordId = "part-2", segmentId = "S1"),
        SegmentSnapshot("C", "完成", isEdited = true),
    ))

    @Test fun deduplicatesViewIdsInTranscriptOrderAndRetainsPhysicalOrigins() {
        assertEquals(
            """
            纪要归纳（非原话）
            周五完成

            part-1#S1 · 甲 · 时间轴 01:02:03 · 3723456–3724000 ms · 记录版本 7 · 句段版本 2
            原文转写「确认」

            part-2#S1 · 未知发言人 · 未计时
            原始识别「周四」
            修订文本「周五」

            meeting#C · 未知发言人 · 未计时
            修订文本「完成」
            """.trimIndent(),
            detail.excerpt("周五完成", listOf("C", "B", "A", "B")),
        )
    }

    @Test fun repeatedExcerptsOnlyReadCitedLinesAndRejectDuplicateViewIds() {
        var reads = 0
        val lines = object : AbstractList<SegmentSnapshot>() {
            override val size = detail.segments.size
            override fun get(index: Int): SegmentSnapshot {
                reads++
                return detail.segments[index]
            }
        }
        val record = detail.copy(segments = lines)
        val expected = detail.excerpt("结论", listOf("B"))
        assertEquals(expected, record.excerpt("结论", listOf("B")))
        reads = 0
        assertEquals(expected, record.excerpt("结论", listOf("B", "B")))
        assertEquals(1, reads)
        val ambiguous = record.copy(segments = lines + lines[1])
        assertNull(ambiguous.excerpt("结论", listOf("B")))
        assertEquals(detail.excerpt("结论", listOf("C")), ambiguous.excerpt("结论", listOf("C")))
    }

    @Test fun staleEmptyAndUnresolvedClaimsCannotBeCopied() {
        assertNull(detail.copy(minutesStale = true).excerpt("结论", listOf("A")))
        assertNull(detail.excerpt("", listOf("A")))
        assertNull(detail.excerpt("结论", emptyList()))
        assertNull(detail.excerpt("结论", listOf("A", "missing")))
        assertNull(detail.excerpt("结论", listOf("S1")))
    }
}
