#if canImport(AppKit)
import AppKit
import Foundation
import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("RecordDetailView jumpable highlight chips bar")
struct RecordDetailHighlightJumpTests {
    @Test("Highlight jump bar renders timestamped quote chips, switches to transcript, seeks playback, and re-scrolls on repeat tap")
    @MainActor
    func highlightChipsSwitchTabSeekPlaybackAndRescrollOnRepeatTap() async throws {
        _ = NSApplication.shared
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        let totalSegments = 60
        let recordId = try populateTimedRecord(in: store, segmentCount: totalSegments)
        let initialDetail = try #require(store.snapshot.detail)
        #expect(initialDetail.id == recordId)
        #expect(initialDetail.segments.count == totalSegments)
        #expect(initialDetail.highlights.isEmpty)

        let size = NSSize(width: 1_040, height: 680)
        let host = NSHostingView(rootView: RecordDetailView(store: store))
        host.sizingOptions = []
        let window = NSWindow(
            contentRect: NSRect(x: -16_000, y: -16_000, width: size.width, height: size.height),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.alphaValue = 0
        window.collectionBehavior = [.ignoresCycle, .transient]
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.frame = NSRect(origin: .zero, size: size)
        window.orderFront(nil)
        defer {
            window.orderOut(nil)
            window.contentView = nil
            window.close()
        }

        host.layoutSubtreeIfNeeded()
        host.displayIfNeeded()
        #expect(findAccessibilityElement(in: host, identifier: "record-detail-highlight-bar") == nil)

        let earlySegment = initialDetail.segments[8]
        let distantSegment = initialDetail.segments[48]
        store.send(.addHighlight(recordId: recordId, segmentId: earlySegment.id))
        store.send(.addHighlight(recordId: recordId, segmentId: distantSegment.id))
        store.send(.selectRecord(recordId: recordId))

        #expect(store.recordDetail.focusSegmentId == nil)
        let highlightsAfterAdd = try #require(store.recordDetail.detail?.highlights)
        #expect(highlightsAfterAdd.contains(where: { $0.segmentId == earlySegment.id }))
        #expect(highlightsAfterAdd.contains(where: { $0.segmentId == distantSegment.id }))
        #expect(store.playback.positionMs == 0)

        let earlyChipId = "record-detail-highlight-chip-\(earlySegment.id)"
        let distantChipId = "record-detail-highlight-chip-\(distantSegment.id)"

        let earlyChip = try await waitForAccessibilityElement(in: window, host: host, identifier: earlyChipId)
        let distantChip = try await waitForAccessibilityElement(in: window, host: host, identifier: distantChipId)

        let earlyLabel = accessibilityText(for: earlyChip)
        let distantLabel = accessibilityText(for: distantChip)
        #expect(earlyLabel.contains(TimeLabel.duration(earlySegment.startMs)))
        #expect(earlyLabel.contains("日常访谈段落 8"))
        #expect(distantLabel.contains(TimeLabel.duration(distantSegment.startMs)))
        #expect(distantLabel.contains("日常访谈段落 48"))

        #expect(transcriptScrollView(in: host) == nil)

        #expect(distantChip.accessibilityPerformPress())
        #expect(store.snapshot.error == nil)
        #expect(store.recordDetail.focusSegmentId == distantSegment.id)
        #expect(store.playback.positionMs == distantSegment.startMs)
        try await expectCentered(index: 48, total: totalSegments, host: host)

        let scroll = try #require(transcriptScrollView(in: host))
        scroll.contentView.scroll(to: .zero)
        scroll.reflectScrolledClipView(scroll.contentView)
        host.layoutSubtreeIfNeeded()
        let topRatio = scroll.documentVisibleRect.midY / max(1, scroll.documentView?.bounds.height ?? 1)
        #expect(topRatio < 0.30)
        #expect(store.recordDetail.focusSegmentId == distantSegment.id)

        let distantChipRepeat = try await waitForAccessibilityElement(in: window, host: host, identifier: distantChipId)
        #expect(distantChipRepeat.accessibilityPerformPress())
        #expect(store.recordDetail.focusSegmentId == distantSegment.id)
        #expect(store.playback.positionMs == distantSegment.startMs)
        try await expectCentered(index: 48, total: totalSegments, host: host)

        let earlyChipTap = try await waitForAccessibilityElement(in: window, host: host, identifier: earlyChipId)
        #expect(earlyChipTap.accessibilityPerformPress())
        #expect(store.recordDetail.focusSegmentId == earlySegment.id)
        #expect(store.playback.positionMs == earlySegment.startMs)
        try await expectCentered(index: 8, total: totalSegments, host: host)
    }

    @Test("Highlight preview formatter trims multiline whitespace and deduplicates repeated segment highlights")
    func highlightPreviewFormattingAndDeduplication() {
        let raw = "  第一行双敲星标\n\t第二行补充了超过二十四个字符的完整上下文细节  "
        let formatted = RecordDetailView.highlightPreviewQuote(raw, maxCharacters: 24)
        #expect(!formatted.contains("\n"))
        #expect(!formatted.contains("\t"))
        #expect(formatted.hasSuffix("…"))
        #expect(formatted.count == 25)
        #expect(RecordDetailView.highlightPreviewQuote("   ") == "重点段落")

        let first = SourceSnapshot(recordId: "rec-1", segmentId: "S12", title: "Bean", quote: "首次标记", startMs: 12_000)
        let duplicate = SourceSnapshot(recordId: "rec-1", segmentId: "S12", title: "Bean", quote: "重复标记", startMs: 12_000)
        let second = SourceSnapshot(recordId: "rec-1", segmentId: "S30", title: "Bean", quote: "第二处标记", startMs: 30_000)
        #expect(RecordDetailView.deduplicatedHighlights([first, duplicate, second]) == [first, second])
    }

    @MainActor
    private func populateTimedRecord(in store: HostSessionStore, segmentCount: Int) throws -> String {
        let nowSec: UInt64 = 1_800_200_000
        store.send(.localAsrReadiness(state: "ready", message: "就绪"), nowEpochSec: nowSec)
        store.send(.configureSpeech(engine: "apple_speech", modelId: nil), nowEpochSec: nowSec)
        store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true), nowEpochSec: nowSec)
        let mic = try #require(store.snapshot.microphone)
        store.send(
            .microphonePrepared(recordId: mic.recordId, sessionId: mic.sessionId, epoch: mic.epoch, clockNs: 1_000_000_000),
            nowEpochSec: nowSec
        )
        store.send(
            .microphoneStarted(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone", sampleRate: 16_000),
            nowEpochSec: nowSec
        )

        var detectedOperationId: UInt64?
        let halfSecondSamples = [Int16](repeating: 400, count: 8_000)
        let totalChunks = segmentCount * 2
        for chunkIndex in 0..<totalChunks {
            let seq = UInt64(chunkIndex)
            let receipt = store.ingestMicrophonePCM(
                recordId: mic.recordId,
                sessionId: mic.sessionId,
                lane: "microphone",
                sequence: seq,
                epoch: mic.epoch,
                capturedStartNs: 1_000_000_000 + seq * 500_000_000,
                samples: halfSecondSamples,
                nowEpochSec: nowSec
            )
            #expect(receipt.status == .accepted)
            let rawEffects = store.drainLocalASREffectsData()
            if detectedOperationId == nil, !rawEffects.isEmpty {
                let effects = try LocalSpeechEffect.decodeBinary(rawEffects)
                detectedOperationId = effects.compactMap { effect -> UInt64? in
                    if case let .start(opId, _) = effect { return opId }
                    return nil
                }.first
            }
            if chunkIndex.isMultiple(of: 2), let opId = detectedOperationId {
                let segIndex = UInt64(chunkIndex / 2)
                let startMs = segIndex * 1_000
                let endMs = (segIndex + 1) * 1_000
                let text = "日常访谈段落 \(segIndex)：校准离线音频时间轴与蓝牙状态同步细节。"
                store.send(
                    .localAsrResult(operationId: opId, text: text, startMs: startMs, endMs: endMs, isFinal: true),
                    nowEpochSec: nowSec
                )
                store.pollTimers(elapsedMs: 50, nowEpochSec: nowSec)
            }
        }

        store.refreshSnapshot(nowEpochSec: nowSec)
        store.send(.captureAction(action: .end), nowEpochSec: nowSec + 1)
        store.send(
            .microphoneStopped(
                recordId: mic.recordId,
                sessionId: mic.sessionId,
                lane: "microphone",
                sequence: UInt64(totalChunks),
                epoch: mic.epoch
            ),
            nowEpochSec: nowSec + 1
        )
        _ = store.drainLocalASREffectsData()
        let operationId = try #require(detectedOperationId)
        store.send(.localAsrFinished(operationId: operationId), nowEpochSec: nowSec + 2)
        store.pollTimers(elapsedMs: 250, nowEpochSec: nowSec + 2)
        store.send(.selectRecord(recordId: mic.recordId), nowEpochSec: nowSec + 2)
        return mic.recordId
    }

    @MainActor
    private func waitForAccessibilityElement(
        in window: NSWindow,
        host: NSView,
        identifier: String
    ) async throws -> NSView {
        let deadline = ContinuousClock.now + .seconds(3)
        while ContinuousClock.now < deadline {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            if let match = findAccessibilityElement(in: host, identifier: identifier)
                ?? (window.contentView.flatMap { findAccessibilityElement(in: $0, identifier: identifier) }) {
                return match
            }
            try await Task.sleep(for: .milliseconds(20))
        }
        throw RecordDetailTestError("Missing accessibility element \(identifier)")
    }

    @MainActor
    private func findAccessibilityElement(
        in root: NSView,
        identifier: String
    ) -> NSView? {
        if root.accessibilityIdentifier() == identifier {
            return root
        }
        if let doc = (root as? NSScrollView)?.documentView,
           let hit = findAccessibilityElement(in: doc, identifier: identifier) {
            return hit
        }
        for subview in root.subviews {
            if let hit = findAccessibilityElement(in: subview, identifier: identifier) {
                return hit
            }
        }
        return nil
    }

    @MainActor
    private func accessibilityText(for view: NSView) -> String {
        [
            view.accessibilityLabel(),
            view.accessibilityTitle(),
        ]
        .compactMap { $0 }
        .joined(separator: " ")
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
        let deadline = ContinuousClock.now + .seconds(5)
        repeat {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            if let scroll = transcriptScrollView(in: host),
               let docHeight = scroll.documentView?.bounds.height,
               docHeight > 1_000 {
                let ratio = scroll.documentVisibleRect.midY / docHeight
                lastRatio = ratio
                if abs(ratio - expectedRatio) < 0.08 {
                    return
                }
            }
            try await Task.sleep(for: .milliseconds(25))
        } while ContinuousClock.now < deadline
        Issue.record("Highlight jump did not center segment index \(index): lastRatio=\(lastRatio), expected=\(expectedRatio)")
    }
}

private struct RecordDetailTestError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}
#endif
