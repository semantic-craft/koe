package com.semanticcraft.koe.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class VoiceSourceTest {
    private val json = HostJson.json
    private val segments = """[
        {"id":"S1","text":"周一","recordId":"a","segmentId":"S1","contentRevision":3,"revision":1},
        {"id":"S2","text":"改到周二","recordId":"b","segmentId":"S1","contentRevision":5,"revision":2,
         "marksMs":[107000,107000,109000]}
    ]"""
    private val source = """{"recordId":"b","segmentId":"S1","title":"改期","quote":"改到周二","marksMs":[107000,107000,109000]}"""
    private val detailJson = """{"id":"a","title":"改期","inputVersion":17,"segments":$segments,
        "highlights":[$source],"unalignedMarksMs":[117000]}"""
    private val detail = json.decodeFromString<RecordDetailSnapshot>(detailJson)

    @Test fun repeatedLookupsReuseEachSnapshotsIndexAndCopiesRejectAmbiguity() {
        var reads = 0
        val lines = object : AbstractList<SegmentSnapshot>() {
            override val size = detail.segments.size
            override fun get(index: Int): SegmentSnapshot {
                reads++
                return detail.segments[index]
            }
        }
        val record = detail.copy(segments = lines)
        val card = QuickNoteCardSnapshot("a", "改期", segments = lines, inputVersion = 17)
        val citation = detail.highlights.single()
        repeat(10) {
            assertEquals("S2", record.voiceSource(citation)?.globalSegmentId)
            assertEquals("b", card.voiceSource("S2")?.recordId)
        }
        // One construction pass per snapshot, then at most one indexed read per lookup.
        org.junit.Assert.assertTrue("segment reads: $reads", reads <= lines.size * 2 + 20)
        val duplicateId = lines + lines.last().copy(recordId = "c")
        val duplicatePair = lines + lines.last().copy(id = "S3")
        assertNull(record.copy(segments = duplicateId).voiceSource(citation))
        assertNull(card.copy(segments = duplicatePair).voiceSource("S2"))
        assertEquals("S2", record.voiceSource(citation)?.globalSegmentId)
    }

    private fun assertWire(expected: String, command: HostCommand?) {
        assertEquals(json.parseToJsonElement(expected), json.parseToJsonElement(requireNotNull(command).toJsonString()))
    }

    @Test fun keepsVersionAndMarksWhenDecodingRustSnapshots() {
        assertEquals(17L, detail.inputVersion)
        assertEquals(listOf(117000L), detail.unalignedMarksMs)
        assertEquals(5L, detail.segments.last().contentRevision)
        assertEquals(2L, detail.segments.last().revision)
        val marks = listOf(107000L, 107000L, 109000L)
        assertEquals(marks, detail.segments.last().marksMs)
        assertEquals(marks, detail.highlights.single().marksMs)
        assertEquals(marks.map { HostCommand.OpenVoiceSource("b", "S1", 17, it, detailId = "a") },
            marks.map { detail.voiceSource(detail.highlights.single())?.open(it) })
        assertNull(detail.voiceSource("S2")?.open(117000))
        assertNull(detail.voiceSource("S1")?.open(107000))
    }

    @Test fun resolvesGlobalReferencesAndPhysicalCitationsWithoutAliasingLocalIds() {
        val second = requireNotNull(detail.voiceSource("S2"))
        assertEquals("S2", detail.voiceSource(detail.highlights.single())?.globalSegmentId)
        assertEquals(HostCommand.OpenVoiceSource("a", "S1", 17), detail.voiceSource("S1")?.open())
        assertEquals(HostCommand.OpenVoiceSource("b", "S1", 17, detailId = "a"), second.open())
        assertEquals(HostCommand.EditSegmentText("b", "S1", "周三"), HostCommand.EditSegmentText(second.recordId, second.segmentId, "周三"))
        assertEquals(HostCommand.CreateTask("b", "S1"), HostCommand.CreateTask(second.recordId, second.segmentId))
        assertEquals(HostCommand.AddHighlight("b", "S1"), HostCommand.AddHighlight(second.recordId, second.segmentId))
        val wire = """{"type":"open_voice_source","recordId":"b","segmentId":"S1","inputVersion":17,"markMs":109000,"detailId":"a"}"""
        assertWire(wire, second.open(109000))
    }

    @Test fun quickNotesUseTheSamePhysicalPairAndVersion() {
        val card = json.decodeFromString<QuickNoteCardSnapshot>(detailJson)
        assertEquals(HostCommand.OpenVoiceSource("b", "S1", 17, detailId = "a"), card.voiceSource("S2")?.open())
        assertEquals(HostCommand.OpenVoiceSource("b", "S1", 17, detailId = "a"), card.voiceSource(detail.highlights.single())?.open())
        val wire = """{"type":"open_voice_source","recordId":"b","segmentId":"S1","inputVersion":17,"detailId":"a"}"""
        assertWire(wire, card.voiceSource("S2")?.open())
        assertNull(card.copy(inputVersion = null).voiceSource("S2"))
    }

    @Test fun matchingDetailAndLegacyCommandsDoNotAddRoutingFields() {
        val sameRecord = """{"type":"open_voice_source","recordId":"a","segmentId":"S1","inputVersion":17}"""
        val noRoute = """{"type":"open_voice_source","recordId":"b","segmentId":"S1","inputVersion":17}"""
        assertWire(sameRecord, detail.voiceSource("S1")?.open())
        assertWire(noRoute, HostCommand.OpenVoiceSource("b", "S1", 17))
    }

    @Test fun refusesIncompleteOrAmbiguousMappings() {
        val first = detail.segments.first()
        val last = detail.segments.last()
        assertNull(detail.voiceSource("S3"))
        assertNull(detail.voiceSource(detail.highlights.single().copy(segmentId = "S2")))
        assertNull(detail.copy(segments = listOf(first, last.copy(recordId = null))).voiceSource("S2"))
        assertNull(detail.copy(segments = listOf(first, SegmentSnapshot("S2", "周二"))).voiceSource("S2"))
        assertNull(detail.copy(segments = listOf(first, last.copy(recordId = "a"))).voiceSource("S2"))
        assertNull(detail.copy(inputVersion = null, contentRevision = 3).voiceSource("S2"))
    }

    @Test fun revisionsOnSingleRecordingsDoNotRequirePhysicalAliases() {
        for (record in listOf("first", "second")) {
            val single = json.decodeFromString<RecordDetailSnapshot>(
                """{"id":"$record","title":"改期","inputVersion":17,"segments":[
                   {"id":"S1","text":"我会周五发送通知。","speaker":"甲","startMs":7204000,"endMs":7206000,"contentRevision":17,"revision":1},
                   {"id":"S2","text":"改到下周一。","speaker":"甲","startMs":8100000,"endMs":8102000,"contentRevision":17,"revision":2}]}"""
            )
            for (segment in single.segments) {
                val expected = HostCommand.OpenVoiceSource(record, segment.id, 17)
                assertEquals(expected, single.voiceSource(segment.id)?.open())
                assertEquals(expected, single.voiceSource(detail.highlights.single().copy(
                    recordId = record, segmentId = segment.id, startMs = segment.startMs, quote = segment.text
                ))?.open())
            }
            assertNull(single.voiceSource(detail.highlights.single()))
        }
    }

    @Test fun singleRecordsAndOldSnapshotsKeepTheirOriginalIds() {
        val old = json.decodeFromString<RecordDetailSnapshot>(
            """{"id":"a","title":"改期","segments":[{"id":"S1","text":"周一"}]}"""
        )
        assertEquals(HostCommand.OpenSource("a", "S1"), old.voiceSource("S1")?.open())
        assertNull(old.voiceSource("S1")?.open(107000))
        val external = detail.highlights.single()
        assertEquals(HostCommand.OpenSource("b", "S1"), old.voiceSource(external)?.open())
        assertWire("""{"type":"open_source","recordId":"b","segmentId":"S1"}""", old.voiceSource(external)?.open())
        assertNull(old.voiceSource(external)?.globalSegmentId)
        val marked = old.copy(inputVersion = 3, segments = listOf(old.segments.single().copy(marksMs = listOf(107000))))
        assertEquals(HostCommand.OpenVoiceSource("a", "S1", 3, 107000), marked.voiceSource("S1")?.open(107000))
        assertNull(marked.voiceSource(external))
        assertEquals(HostCommand.OpenVoiceSource("a", "S1", 3), old.copy(contentRevision = 3).voiceSource("S1")?.open())
    }
}
