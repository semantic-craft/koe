#if canImport(AppKit)
import AppKit
import Foundation
import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("Long transcript virtualization and source focus")
struct LongTranscriptScrollTests {
    @Test("The detail view mounts only a viewport of selectable segments and centers distant source links")
    @MainActor
    func distantSourceFocus() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let segments: [SegmentSnapshot] = (0..<1_200).map { (index: Int) -> SegmentSnapshot in
            let id = "segment-\(index)"
            let body = String(repeating: "Meeting discussion. ", count: index % 4 + 1)
            let line = "Transcript paragraph \(index): " + body
            let startMs = UInt64(index) * 1_000
            let endMs = UInt64(index + 1) * 1_000
            return SegmentSnapshot(id: id, text: line, startMs: startMs, endMs: endMs, speaker: "Speaker")
        }
        let detail = RecordDetailSnapshot(
            id: "long-record", title: "Long meeting", createdAtEpochSec: 1_800_000_000, durationMs: 1_200_000,
            source: "录音豆", status: "已保存", segments: segments, summary: [], highlights: [], canEditTranscript: true
        )
        var fixture = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(HostSnapshot.empty)) as? [String: Any])
        fixture["detail"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(detail))
        fixture["selectedRecordId"] = detail.id
        fixture["section"] = "records"

        func focus(_ segment: SegmentSnapshot) throws {
            fixture["generation"] = store.snapshot.generation + 1
            fixture["focusSegmentId"] = segment.id
            let json = try JSONSerialization.data(withJSONObject: fixture)
            let text = try #require(String(data: json, encoding: .utf8))
            #expect(store.applySnapshotJSON(text) == nil)
        }

        try focus(segments[950])
        let host = NSHostingView(rootView: RecordDetailView(store: store))
        host.sizingOptions = []
        let size = NSSize(width: 1_040, height: 680)
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.titled], backing: .buffered, defer: false
        )
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.frame = NSRect(origin: .zero, size: size)
        window.orderFront(nil)
        defer {
            window.orderOut(nil)
            window.contentView = nil
            window.close()
        }

        try await expectCentered(index: 950, total: segments.count, host: host)
        let mounted = segmentMenus(in: host).count
        print("Long transcript: \(mounted) / \(segments.count) segment menus mounted after distant jump")
        #expect(mounted > 0 && mounted < segments.count / 4)

        try focus(segments[120])
        try await expectCentered(index: 120, total: segments.count, host: host)
        let mountedAfterJumpBack = segmentMenus(in: host).count
        #expect(mountedAfterJumpBack > 0 && mountedAfterJumpBack < segments.count / 4)

        // Segment IDs are scoped to a record; a different record can use the same focus ID.
        var secondSegments = segments
        secondSegments[120] = SegmentSnapshot(
            id: "second-record-120", text: "Transcript paragraph second record 120",
            startMs: 120_000, endMs: 121_000, speaker: "Speaker"
        )
        secondSegments[750] = SegmentSnapshot(
            id: segments[120].id, text: "Transcript paragraph second record source",
            startMs: 750_000, endMs: 751_000, speaker: "Speaker"
        )
        let secondDetail = RecordDetailSnapshot(
            id: "second-record", title: "Another meeting", createdAtEpochSec: 1_800_000_001, durationMs: 1_200_000,
            source: "录音豆", status: "已保存", segments: secondSegments, summary: [], highlights: [], canEditTranscript: true
        )
        fixture["detail"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(secondDetail))
        fixture["selectedRecordId"] = secondDetail.id
        try focus(secondSegments[750])
        try await expectCentered(index: 750, total: secondSegments.count, host: host)
        let mountedSecondRecord = segmentMenus(in: host).count
        #expect(mountedSecondRecord > 0 && mountedSecondRecord < secondSegments.count / 4)
    }

    @MainActor
    private func segmentMenus(in view: NSView) -> [NSPopUpButton] {
        var result = (view as? NSPopUpButton).map { [$0] } ?? []
        for child in view.subviews { result.append(contentsOf: segmentMenus(in: child)) }
        return result
    }

    @MainActor
    private func transcriptScrollView(in view: NSView) -> NSScrollView? {
        if let scroll = view as? NSScrollView, (scroll.documentView?.bounds.height ?? 0) > 1_000 {
            return scroll
        }
        for child in view.subviews {
            if let hit = transcriptScrollView(in: child) { return hit }
        }
        return nil
    }

    @MainActor
    private func expectCentered(index: Int, total: Int, host: NSView) async throws {
        let expectedRatio = (CGFloat(index) + 0.5) / CGFloat(total)
        var lastRatio: CGFloat = -1
        let deadline = ContinuousClock.now + .seconds(10)
        repeat {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            if let scroll = transcriptScrollView(in: host),
               let docHeight = scroll.documentView?.bounds.height, docHeight > 1_000,
               !segmentMenus(in: scroll).isEmpty {
                let ratio = scroll.documentVisibleRect.midY / docHeight
                lastRatio = ratio
                if abs(ratio - expectedRatio) < 0.04 {
                    print("Source focus index \(index): scroll ratio \(ratio) (expected \(expectedRatio))")
                    return
                }
            }
            try await Task.sleep(for: .milliseconds(25))
        } while ContinuousClock.now < deadline
        Issue.record("Source focus did not center paragraph index \(index): lastRatio=\(lastRatio), expected=\(expectedRatio)")
    }
}
#endif
