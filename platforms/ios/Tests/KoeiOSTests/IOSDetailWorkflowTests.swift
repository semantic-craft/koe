import KoeAppleCore
import SwiftUI
import ViewInspector
import XCTest
@testable import KoeiOSApp

@MainActor
final class IOSDetailWorkflowTests: XCTestCase {
    private var directory: URL!
    private var store: HostSessionStore!

    override func setUp() async throws {
        directory = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        store = HostSessionStore(workspacePath: directory.path, credentials: NativeCredentialsiOS(forceIsolated: true))
    }

    override func tearDown() async throws {
        store.shutdown()
        store = nil
        try? FileManager.default.removeItem(at: directory)
    }

    private func loadMeeting(phase: String = "recording", stale: Bool = false) throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-rich-snapshot", withExtension: "json"))
        var json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        var capture = try XCTUnwrap(json["activeCapture"] as? [String: Any])
        capture["phase"] = phase
        json["activeCapture"] = capture
        var detail = try XCTUnwrap(json["detail"] as? [String: Any])
        detail["minutesStale"] = stale
        json["detail"] = detail
        let data = try JSONSerialization.data(withJSONObject: json)
        XCTAssertTrue(store.loadDebugSnapshotFixtureJSON(String(decoding: data, as: UTF8.self)))
    }

    func testTodayRecordingActionsOpenWithoutProcessingAndNextUsesCurrentID() throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-rich-snapshot", withExtension: "json"))
        var json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let id = "rec-meeting-1"
        let item = ["recordId": id, "title": "设计讨论", "reason": "等待整理", "action": "summarize"]
        json["pendingQueue"] = ["totalCount": 24, "currentId": id, "nextId": "rec-B", "items": [item]] as [String: Any]
        json["resumeListening"] = ["recordId": "rec-B", "title": "回访", "positionMs": 61_250, "durationMs": 307_000] as [String: Any]
        let data = try JSONSerialization.data(withJSONObject: json)
        XCTAssertTrue(store.loadDebugSnapshotFixtureJSON(String(decoding: data, as: UTF8.self)))

        var commands: [HostCommand] = []
        let today = IOSTodayView(
            store: store, onOpenDevice: {}, onOpenWorkspace: { _ in }, onOpenRecording: { commands.append($0) }
        )
        let actions = try today.inspect().find(TodayRecordingActions.self)
        XCTAssertNoThrow(try actions.find(text: "等待整理"))
        XCTAssertNoThrow(try actions.find(text: "01:01 / 05:07"))
        try actions.find(viewWithAccessibilityIdentifier: "today-pending-recording-rec-meeting-1").button().tap()
        try actions.find(viewWithAccessibilityIdentifier: "today-resume-listening").button().tap()
        let detail = IOSRecordDetailView(store: store, recordId: id, onNextPending: { commands.append($0) })
        let next = try detail.inspect().find(viewWithAccessibilityIdentifier: "record-detail-next-pending")
        try next.find(ViewType.Button.self).tap()
        XCTAssertEqual(commands, [.openPending(recordId: id), .resumeListening(recordId: "rec-B"), .nextPending(recordId: id)])
        XCTAssertFalse(store.recentTraceEntries.contains { ["summarize", "transcribe"].contains($0.name) })
        let process = try detail.inspect().find(viewWithAccessibilityIdentifier: "record-detail-process-pending")
        try process.find(ViewType.Button.self).tap()
        XCTAssertTrue(store.recentTraceEntries.contains { $0.name == "summarize" })
    }

    func testPartialCloudRetryDisplaysSavedChunkCountWithoutAutomaticProcessing() throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-rich-snapshot", withExtension: "json"))
        var json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        var detail = try XCTUnwrap(json["detail"] as? [String: Any])
        let id = try XCTUnwrap(detail["id"] as? String)
        detail["completedCloudChunks"] = 3
        detail["status"] = "转写失败"
        json["detail"] = detail
        let data = try JSONSerialization.data(withJSONObject: json)
        XCTAssertTrue(store.loadDebugSnapshotFixtureJSON(String(decoding: data, as: UTF8.self)))
        let view = try IOSRecordDetailView(store: store, recordId: id).inspect()
        XCTAssertNoThrow(try view.find(text: "已保存 3 段转写。重试会复用原音和配置仍匹配的片段。其余片段会重新上传，可能再次计费。"))
        XCTAssertFalse(store.recentTraceEntries.contains { $0.name == "transcribe" })
    }

    func testSummaryReviewOpensWithoutResubmittingAndLaterLeavesDraftUntouched() async throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-rich-snapshot", withExtension: "json"))
        var json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        var detail = try XCTUnwrap(json["detail"] as? [String: Any])
        let id = try XCTUnwrap(detail["id"] as? String)
        let item = ["recordId": id, "title": "设计讨论", "reason": "新稿待复核", "action": "review"]
        json["pendingQueue"] = ["totalCount": 1, "currentId": id, "items": [item]] as [String: Any]
        let review: [String: Any] = [
            "draftId": 9, "oldTitle": "原题", "newTitle": "新题", "oldText": "原稿", "newText": "修订稿",
            "paragraphs": [], "changes": [["id": "c1", "kind": "added", "after": "安排访谈", "citations": []] as [String: Any]]
        ]
        detail["writing"] = [
            "recordId": id, "inputVersion": 12, "revision": 2, "edited": true, "stale": false,
            "text": "保留手改稿", "paragraphs": [], "review": review
        ] as [String: Any]
        json["detail"] = detail
        let data = try JSONSerialization.data(withJSONObject: json)
        XCTAssertTrue(store.loadDebugSnapshotFixtureJSON(String(decoding: data, as: UTF8.self)))
        var mounted: IOSRecordDetailView?
        var detailView = IOSRecordDetailView(store: store, recordId: id)
        detailView.inspectOnAppear = { mounted = $0 }
        let files = IOSFileActions(store: store, stagingRoot: directory.appendingPathComponent("exports"))
        let host = UIHostingController(rootView: detailView.environment(files))
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = host
        window.isHidden = false
        defer { window.isHidden = true; mounted = nil }
        window.layoutIfNeeded()
        let deadline = ContinuousClock.now + .seconds(5)
        while mounted == nil && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(25))
        }
        let view = try XCTUnwrap(mounted)
        XCTAssertNoThrow(try view.inspect().find(text: "保留手改稿"))
        XCTAssertNoThrow(try view.inspect().find(viewWithAccessibilityIdentifier: "record-writing-edit"))
        let button = try view.inspect().find(viewWithAccessibilityIdentifier: "record-detail-review-writing")
        try button.find(ViewType.Button.self).tap()
        while host.presentedViewController == nil && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(25))
        }
        XCTAssertNotNil(host.presentedViewController)
        XCTAssertThrowsError(try view.inspect().find(viewWithAccessibilityIdentifier: "record-detail-process-pending"))
        let preview = try XCTUnwrap(RecordingReviewPreview(try XCTUnwrap(store.recordDetail.detail)))
        let sheet = RecordingReviewSheet(preview: preview, store: store) { _ in XCTFail("Unexpected source navigation") }
        let toggle = try sheet.inspect().find(viewWithAccessibilityIdentifier: "record-review-change-c1").toggle()
        XCTAssertFalse(try toggle.isOn())
        try sheet.inspect().find(viewWithAccessibilityIdentifier: "record-review-later").button().tap()
        XCTAssertFalse(store.recentTraceEntries.contains { ["summarize", "review_summary"].contains($0.name) })
        XCTAssertEqual(store.recordDetail.detail?.writing?.review?.draftId, 9)
    }

    func testSearchShowsOriginAndOpensMatchedSentenceOrDetail() throws {
        try loadMeeting()
        let record = try XCTUnwrap(store.records.first)
        var commands: [HostCommand] = []
        for segment in ["seg-1", nil] {
            let hit = RecordSearchHitSnapshot(record: record, matchedSegmentId: segment, category: "item", snippet: "周五交付")
            let results = IOSRecordSearchResultsList(
                hits: [hit], isSearchPending: false,
                onSelectRecord: { commands.append(.selectRecord(recordId: $0)) },
                onOpenSource: { commands.append(.openSource(recordId: $0, segmentId: $1)) }
            )
            let button = try results.inspect().find(viewWithAccessibilityIdentifier: "records-search-hit-\(record.id)").button()
            XCTAssertNoThrow(try button.find(text: "事项"))
            try button.tap()
        }
        XCTAssertEqual(commands, [.openSource(recordId: record.id, segmentId: "seg-1"), .selectRecord(recordId: record.id)])
    }

    func testGlobalMarkOnlyWhileRecording() throws {
        let actions = IOSCaptureActionButtons(store: store, mode: .meeting)
        let mark = "capture-action-mark"
        try loadMeeting()
        XCTAssertNoThrow(try actions.inspect().find(viewWithAccessibilityIdentifier: mark))
        try loadMeeting(phase: "paused")
        XCTAssertEqual(store.activeCapture?.phase, "paused")
        XCTAssertThrowsError(try actions.inspect().find(viewWithAccessibilityIdentifier: mark))
    }

    func testCopyAvailableForCitedSummaryAndPointOnlyWhileCurrent() throws {
        try loadMeeting()
        let view = IOSRecordDetailView(store: store, recordId: "rec-meeting-1")
        let summary = "copy-quoted-point-topic-0"
        let point = "copy-quoted-point-topic-0.0"
        XCTAssertNoThrow(try view.inspect().find(viewWithAccessibilityIdentifier: summary))
        XCTAssertNoThrow(try view.inspect().find(viewWithAccessibilityIdentifier: point))
        XCTAssertThrowsError(try view.inspect().find(viewWithAccessibilityIdentifier: "copy-quoted-point-overview"))
        try loadMeeting(stale: true)
        XCTAssertTrue(try XCTUnwrap(store.recordDetail.detail).minutesStale)
        XCTAssertThrowsError(try view.inspect().find(viewWithAccessibilityIdentifier: point))
    }

    func testExcerptButtonIsSeparateFromSourceJump() throws {
        try loadMeeting()
        var opened: [String] = []
        let ask = IOSAskView(store: store) { opened.append($0.segmentId) }
        try ask.inspect().find(viewWithAccessibilityIdentifier: "ask-source-excerpt-1").button().tap()
        XCTAssertTrue(opened.isEmpty)
        try ask.inspect().find(viewWithAccessibilityIdentifier: "ask-source-chip-1").button().tap()
        XCTAssertEqual(opened, ["seg-1"])
    }

    func testRestoreOfficialDefaultsResetsCustomEndpointsAndModelPair() throws {
        var draft = ModelSettingsDraft()
        draft.applyPreset("deepseek-full")
        draft.customAsrEndpoint = "https://example.invalid/asr"
        draft.customChatEndpoint = "https://example.invalid/chat"
        let presets = IOSModelPresets(store: store, draft: Binding(get: { draft }, set: { draft = $0 }))
        try presets.inspect().find(viewWithAccessibilityIdentifier: "settings-restore-official-defaults").button().tap()
        XCTAssertEqual(store.settings.speech.engine, "apple_speech")
        XCTAssertEqual(store.settings.provider.meetingAudioPolicy, "local_only")
        XCTAssertEqual(draft.matchedPreset(speechEngine: "cloud",
                                           catalog: store.settings.provider.effectiveCatalog), "hybrid")
        XCTAssertEqual(draft.customAsrEndpoint, "")
        XCTAssertEqual(draft.customChatEndpoint, "")
    }

    func testSpeakerChoicesExcludeCurrentAndOnlyApplyToSpeakerEdits() throws {
        try loadMeeting()
        let detail = try XCTUnwrap(store.recordDetail.detail)
        let segment = try XCTUnwrap(detail.segments.first)
        let names = detail.speakers.map(\.name) + [" ", "周宁"]
        let single = IOSRecordEdit.speaker(detail.id, segment)
        let merge = IOSRecordEdit.renameSpeaker(detail.id, "林序")
        XCTAssertEqual(single.speakerChoices(names), ["周宁"])
        XCTAssertEqual(merge.speakerChoices(names), ["周宁"])
        XCTAssertEqual(IOSRecordEdit.text(detail.id, segment).speakerChoices(names), [])
        XCTAssertEqual(IOSRecordEdit.title(detail).speakerChoices(names), [])
    }

    func testQuickPickAppliesAndMergesWithoutAdditionalSave() throws {
        store.send(.createNote(title: "会谈", text: "开场"))
        let detail = try XCTUnwrap(store.recordDetail.detail)
        let segment = try XCTUnwrap(detail.segments.first)
        let pick = IOSRecordEditorSheet(store: store, edit: .speaker(detail.id, segment), existingSpeakers: ["甲", "乙"])
        try pick.inspect().find(button: "甲").tap()
        XCTAssertEqual(store.recordDetail.detail?.segments.first?.speaker, "甲")
        let merge = IOSRecordEditorSheet(store: store, edit: .renameSpeaker(detail.id, "甲"), existingSpeakers: ["甲", "乙"])
        try merge.inspect().find(button: "合并到 乙").tap()
        XCTAssertEqual(store.recordDetail.detail?.segments.first?.speaker, "乙")
    }

    func testSelectAllUsesVisibleProjectThenClears() throws {
        try loadMeeting()
        var query = IOSRecordListQuery()
        query.project = .project("Koe iOS")
        let visible = query.results(in: store.records)
        let row = IOSRecordCardRow(record: try XCTUnwrap(visible.first))
        XCTAssertNoThrow(try row.inspect().find(text: "Koe iOS"))
        var ids: Set<String> = ["rec-note-1"]
        let selection = Binding(get: { ids }, set: { ids = $0 })
        let button = IOSRecordSelectAllButton(records: visible, selectedIDs: selection)
        try button.inspect().find(button: "全选").tap()
        XCTAssertEqual(ids, ["rec-meeting-1"])
        try button.inspect().find(button: "取消全选").tap()
        XCTAssertTrue(ids.isEmpty)
        let empty = IOSRecordSelectAllButton(records: [], selectedIDs: selection)
        XCTAssertTrue(try empty.inspect().find(ViewType.Button.self).isDisabled())
    }

    private func timedHighlight() throws -> SourceSnapshot {
        store.send(.localAsrReadiness(state: "ready", message: "就绪"))
        store.send(.configureSpeech(engine: "apple_speech", modelId: nil))
        store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
        let mic = try XCTUnwrap(store.snapshot.microphone)
        store.send(.microphonePrepared(recordId: mic.recordId, sessionId: mic.sessionId, epoch: mic.epoch, clockNs: 1_000_000_000))
        store.send(.microphoneStarted(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone", sampleRate: 16_000))
        var operation: UInt64?
        for seq in UInt64(0)..<32 {
            let receipt = store.ingestMicrophonePCM(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone",
                sequence: seq, epoch: mic.epoch, capturedStartNs: 1_000_000_000 + seq * 500_000_000,
                samples: [Int16](repeating: 400, count: 8000))
            XCTAssertEqual(receipt.status, .accepted)
            let data = store.drainLocalASREffectsData()
            if !data.isEmpty {
                for effect in try LocalSpeechEffect.decodeBinary(data) {
                    if case let .start(id, _) = effect { operation = id }
                }
            }
            if seq.isMultiple(of: 2), let operation {
                store.send(.localAsrResult(operationId: operation, text: "测试段落 \(seq)", startMs: seq * 500,
                                           endMs: seq * 500 + 1000, isFinal: true))
                store.pollTimers(elapsedMs: 50)
            }
        }
        store.send(.captureAction(action: .end))
        store.send(.microphoneStopped(recordId: mic.recordId, sessionId: mic.sessionId, lane: "microphone", sequence: 32, epoch: mic.epoch))
        store.send(.localAsrFinished(operationId: try XCTUnwrap(operation)))
        store.pollTimers(elapsedMs: 250)
        store.send(.selectRecord(recordId: mic.recordId))
        let segment = try XCTUnwrap(store.recordDetail.detail?.segments.dropFirst(10).first)
        store.send(.addHighlight(recordId: mic.recordId, segmentId: segment.id))
        return try XCTUnwrap(store.recordDetail.detail?.highlights.first { $0.segmentId == segment.id })
    }

    func testJoinedTranscriptEditsUseLocalSentenceInSecondRecording() throws {
        let json = #"{"id":"S3","text":"第二片","isEdited":false,"startMs":107000,"endMs":110000,"recordId":"second","segmentId":"S1","marksMs":[107000,109000]}"#
        let segment = try JSONDecoder().decode(SegmentSnapshot.self, from: Data(json.utf8))
        XCTAssertEqual(IOSRecordEdit.text("first", segment).command("修订"),
                       .editSegmentText(recordId: "second", segmentId: "S1", text: "修订"))
        XCTAssertEqual(IOSRecordEdit.speaker("first", segment).command("乙"),
                       .setSegmentSpeaker(recordId: "second", segmentId: "S1", speaker: "乙"))
        let source = SourceSnapshot(recordId: "first", title: "会谈", segment: segment)
        let targets = IOSVoiceHighlight.entries(source: source, segment: segment)
        XCTAssertEqual(targets.map(\.globalId), ["S3", "S3"])
        XCTAssertEqual(targets.map(\.source.recordId), ["second", "second"])
        XCTAssertEqual(targets.map(\.source.segmentId), ["S1", "S1"])
        XCTAssertEqual(targets.compactMap(\.markMs), [107000, 109000])
        XCTAssertEqual(Set(targets.map(\.id)).count, 2)

        let repeated = SegmentSnapshot(id: "S4", text: "重复标记", startMs: 110000, endMs: 112000,
                                       recordId: "third", segmentId: "S1", marksMs: [111000, 111000])
        let third = SourceSnapshot(recordId: "first", title: "会谈", segment: repeated)
        let all = targets + IOSVoiceHighlight.entries(source: third, segment: repeated)
        XCTAssertEqual(Set(all.map(\.id)).count, 4)
        XCTAssertEqual(all.map(\.tag), ["S3", "S3-1", "S4", "S4-1"])
    }

    func testTimedChipAndCardOpenSilentlyAndRepeatedTapRecenters() async throws {
        let source = try timedHighlight()
        let segments = try XCTUnwrap(store.recordDetail.detail?.segments)
        let index = try XCTUnwrap(segments.firstIndex { $0.id == source.segmentId })
        let expected = (CGFloat(index) + 0.5) / CGFloat(segments.count)
        var mounted: IOSRecordDetailView?
        var view = IOSRecordDetailView(store: store, recordId: source.recordId)
        view.inspectOnAppear = { mounted = $0 }
        let host = UIHostingController(rootView: view.environment(IOSFileActions(store: store, stagingRoot: directory.appendingPathComponent("export"))))
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = host
        window.isHidden = false
        defer { window.isHidden = true; mounted = nil }
        window.layoutIfNeeded()
        let mountDeadline = ContinuousClock.now + .seconds(5)
        while mounted == nil && ContinuousClock.now < mountDeadline {
            try await Task.sleep(for: .milliseconds(25))
        }
        let detail = try XCTUnwrap(mounted)
        func verticalScroll(in view: UIView) -> UIScrollView? {
            if let scroll = view as? UIScrollView, scroll.contentSize.height > scroll.bounds.height { return scroll }
            return view.subviews.lazy.compactMap { verticalScroll(in: $0) }.first
        }
        let chip = "record-detail-highlight-chip-\(source.segmentId)"
        for tag in [chip, chip, "highlight-card-\(source.segmentId)"] {
            if tag != chip {
                try detail.inspect().find(ViewType.Picker.self).select(value: IOSRecordDetailTab.highlights)
                await Task.yield()
            }
            try detail.inspect().find(viewWithAccessibilityIdentifier: tag).button().tap()
            XCTAssertEqual(store.playback.positionMs, source.startMs)
            XCTAssertFalse(store.playback.isPlaying)
            XCTAssertEqual(detail.focusTarget, source.segmentId)
            let deadline = ContinuousClock.now + .seconds(5)
            repeat {
                try await Task.sleep(for: .milliseconds(50))
                if let scroll = verticalScroll(in: host.view),
                   abs(scroll.bounds.midY / scroll.contentSize.height - expected) < 0.09 { break }
            } while ContinuousClock.now < deadline
            let scroll = try XCTUnwrap(verticalScroll(in: host.view))
            XCTAssertEqual(scroll.bounds.midY / scroll.contentSize.height, expected, accuracy: 0.09)
            scroll.setContentOffset(.zero, animated: false)
            XCTAssertEqual(scroll.contentOffset.y, 0, accuracy: 1)
        }
    }

    func testTimestampExplicitlyPlaysAfterSilentJump() throws {
        let source = try timedHighlight()
        let detail = try XCTUnwrap(store.recordDetail.detail)
        let segment = try XCTUnwrap(detail.segment(for: source))
        store.send(detail.openSourceCommand(for: source))
        XCTAssertFalse(store.playback.isPlaying)
        let timestamp = IOSSegmentPlaybackButton(store: store, recordID: detail.id, segment: segment, detail: detail)
        try timestamp.inspect().find(ViewType.Button.self).tap()
        XCTAssertTrue(store.playback.isPlaying)
    }

    func testTimedSourceCanSeekWithoutRetainedAudioAndUntimedTextCannot() throws {
        store.send(.createNote(title: "无音频归档", text: "保留的转写"))
        let detail = try XCTUnwrap(store.recordDetail.detail)
        let first = try XCTUnwrap(detail.segments.first)
        let timed = SegmentSnapshot(id: first.id, text: first.text, startMs: 1000, endMs: 2000, timed: true)
        let button = try IOSSegmentPlaybackButton(store: store, recordID: detail.id, segment: timed).inspect().find(ViewType.Button.self)
        XCTAssertFalse(button.isDisabled())
        try button.tap()
        XCTAssertEqual(store.playback.recordId, detail.id)
        XCTAssertFalse(store.playback.isPlaying)
        XCTAssertTrue(store.recentTraceEntries.contains { $0.name == "seek" })
        let untimed = SegmentSnapshot(id: first.id, text: first.text, startMs: 0, endMs: 0, timed: false)
        XCTAssertTrue(try IOSSegmentPlaybackButton(store: store, recordID: detail.id, segment: untimed).inspect().find(ViewType.Button.self).isDisabled())
    }

    func testSuccessfulQuestionClearsDraftDespiteObserverReportingAnotherError() throws {
        store.send(.createNote(title: "建筑", text: "屋顶修缮计划"))
        var draft = " 屋顶 "
        let composer = IOSAskComposer(store: store, questionDraft: Binding(get: { draft }, set: { draft = $0 }))
        store.onTraceRecorded = { [weak store] in store?.reportNativeError("设备提示") }
        defer { store.onTraceRecorded = nil }
        try composer.inspect().find(button: "发送").tap()
        XCTAssertEqual(store.navigation.effectiveError, "设备提示")
        XCTAssertEqual(draft, "")
        XCTAssertEqual(store.ask.messages.first?.text, "屋顶")
        store.shutdown()
        draft = "保留问题"
        try composer.inspect().find(button: "发送").tap()
        XCTAssertEqual(draft, "保留问题")
    }
}

extension IOSDetailWorkflowTests {
    func testSettingsHidesMissingBackupAndRequiresPreviewBeforeRestore() throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-rich-snapshot", withExtension: "json"))
        var json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        func apply() throws {
            let data = try JSONSerialization.data(withJSONObject: json)
            XCTAssertTrue(store.loadDebugSnapshotFixtureJSON(String(decoding: data, as: UTF8.self)))
        }
        json.removeValue(forKey: "libraryBackup")
        try apply()
        let settings = IOSSettingsView(store: store)
        XCTAssertThrowsError(try settings.inspect().find(viewWithAccessibilityIdentifier: "settings-library-backup"))
        var backup: [String: Any] = [
            "intervalDays": 7, "keepCount": 3, "includeAudio": true,
            "busy": false, "status": "", "lastSuccessEpochSec": 1_800_000_000,
            "entries": [["id": "a.koebackup", "path": "/test/a.koebackup", "createdEpochSec": 1_800_000_000,
                         "byteCount": 5_120_000_000, "recordCount": 12, "audioCount": 9,
                         "includeAudio": true, "scheduled": false] as [String: Any]]
        ]
        json["libraryBackup"] = backup
        try apply()
        XCTAssertNoThrow(try settings.inspect().find(viewWithAccessibilityIdentifier: "settings-library-backup"))
        let controls = LibraryBackupControls(store: store, previewFile: { _ in }, export: { _ in })
        XCTAssertNoThrow(try controls.inspect().find(viewWithAccessibilityIdentifier: "library-backup-create"))
        XCTAssertThrowsError(try controls.inspect().find(viewWithAccessibilityIdentifier: "library-backup-restore"))
        backup["preview"] = ["token": "synthetic", "createdEpochSec": 1_800_000_000,
                             "recordCount": 12, "currentRecordCount": 4,
                             "audioCount": 0, "includeAudio": false] as [String: Any]
        json["libraryBackup"] = backup
        try apply()
        let preview = try controls.inspect()
        XCTAssertNoThrow(try preview.find(text: "12 条记录 · 不含音频"))
        XCTAssertNoThrow(try preview.find(viewWithAccessibilityIdentifier: "library-backup-cancel"))
        XCTAssertNoThrow(try preview.find(viewWithAccessibilityIdentifier: "library-backup-restore"))
        XCTAssertFalse(store.recentTraceEntries.contains { $0.name == "confirm_library_restore" })
    }
}
