import KoeAppleCore
import SwiftUI
import ViewInspector
import XCTest
@testable import KoeiOSApp

@MainActor
final class IOSBeanFlowTests: XCTestCase {
    private let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    private var store: HostSessionStore!
    private var home: IOSTodayView {
        IOSTodayView(store: store, onOpenDevice: {}, onOpenWorkspace: { _ in })
    }

    override func setUp() async throws {
        store = HostSessionStore(workspacePath: root.path, credentials: NativeCredentialsiOS(forceIsolated: true))
    }

    override func tearDown() async throws {
        store.shutdown()
        try? FileManager.default.removeItem(at: root)
    }

    private func load(_ stage: String = "ready", blocker: String? = nil, consent: String = "ask",
                      transfer: String? = nil, error: String? = nil, longTranscript: Bool = false, configured: Bool = true) throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-bean-snapshot", withExtension: "json"))
        typealias Object = [String: Any]
        var json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? Object)
        var detail = try XCTUnwrap(json["detail"] as? Object)
        var device = try XCTUnwrap(json["device"] as? Object)
        var files = try XCTUnwrap(device["files"] as? [Object])
        var speech = try XCTUnwrap(json["speech"] as? Object)
        var provider = try XCTUnwrap(json["provider"] as? Object)
        provider["textSummaryConsent"] = consent
        provider["configured"] = configured
        speech["blocker"] = blocker
        if blocker != nil && stage != "failed" { speech["pendingRetryRecordId"] = detail["id"] }
        detail["recordStage"] = stage
        detail["needsTextSummaryConsent"] = stage == "needs_consent"
        if longTranscript {
            let segments = try XCTUnwrap(detail["segments"] as? [Object])
            detail["segments"] = (0..<48).map { index in
                var segment = segments[index % segments.count]
                segment["id"] = "row-\(index)"
                return segment
            }
        }
        files[0]["recordStage"] = stage
        if stage != "ready" || !configured {
            detail["structuredMinutes"] = nil
            files[0]["recordTitle"] = nil
        }
        if let transfer {
            device["connected"] = transfer == "pulling_offline"
            device["phase"] = transfer == "pulling_offline" ? "connected" : "disconnected"
            device["transferPhase"] = transfer
            device["progress"] = 0.004
            files[0]["synced"] = false
            files[0]["entryRecordId"] = nil
            files[0]["recordId"] = nil
            files[0]["recordStage"] = nil
            files[0]["queuedForTranscribe"] = stage == "queued"
            files[0]["downloading"] = true
        }
        device["files"] = files
        json["device"] = device
        json["speech"] = speech
        json["provider"] = provider
        json["detail"] = detail
        json["error"] = error
        json["generation"] = store.snapshot.generation + 1
        let data = try JSONSerialization.data(withJSONObject: json)
        XCTAssertTrue(store.loadDebugSnapshotFixtureJSON(String(decoding: data, as: UTF8.self)))
    }

    func testFirstConnectAndSecondaryPhoneEntry() throws {
        var scans = 0
        store.bridgeActions.requestBleScan = { scans += 1 }
        try home.inspect().find(viewWithAccessibilityIdentifier: "bean-connect").button().tap()
        XCTAssertEqual(scans, 1)
        XCTAssertNoThrow(try home.inspect().find(button: "用手机直接录"))
        XCTAssertThrowsError(try home.inspect().find(viewWithAccessibilityIdentifier: "mode-switch-notes"))
    }

    func testLatestAndQueueProgress() throws {
        try load("pending_transcribe", consent: "allowed", transfer: "pulling_offline")
        XCTAssertNoThrow(try home.inspect().find(text: "并整理重点"))
        try home.inspect().find(viewWithAccessibilityIdentifier: "bean-transcribe").button().tap()
        XCTAssertEqual(store.recentTraceEntries.last?.name, "queue_bean_recording")
        try load("queued", transfer: "pulling_offline")
        XCTAssertNoThrow(try home.inspect().find(text: "不足 1%"))
        XCTAssertNoThrow(try home.inspect().find(text: "已排队，传完自动转写"))
        XCTAssertNoThrow(try home.inspect().find(text: "录音豆上的其他录音"))
    }

    func testRecoveryNeverRescansDuringAutomaticReconnect() throws {
        var scans = 0
        store.bridgeActions.requestBleScan = { scans += 1 }
        try load("queued", transfer: "reconnecting")
        XCTAssertThrowsError(try home.inspect().find(button: "重新连接并继续").tap())
        XCTAssertEqual(scans, 0)
        try load("queued", transfer: "suspended")
        try home.inspect().find(button: "重新连接并继续").tap()
        XCTAssertEqual(scans, 1)
        try load("failed")
        XCTAssertNoThrow(try home.inspect().find(button: "原地重试转写"))
        XCTAssertNoThrow(try home.inspect().find(button: "先听原音"))
        try load("no_speech")
        XCTAssertNoThrow(try home.inspect().find(button: "重新转写"))
        XCTAssertNoThrow(try home.inspect().find(text: "未检测到说话声 · 原音已保存"))
    }

    func testInterruptedCloudRecordingOffersAppleWithoutQueuedRetry() throws {
        try load("failed", blocker: "cloud_selected_local_only")
        XCTAssertNil(store.settings.speech.pendingRetryRecordId)
        let button = "改用 Apple 本机并开始转写"
        XCTAssertNoThrow(try IOSRecordDetailView(store: store, recordId: "bean-0").inspect().find(button: button))
        try home.inspect().find(button: button).tap()
        XCTAssertEqual(store.recentTraceEntries.last?.name, "resolve_speech_and_transcribe")
    }

    func testSpeechBlockersOnHomeAndDetail() throws {
        for (code, text) in [
            ("cloud_selected_local_only", "改用 Apple 本机并开始转写"),
            ("apple_preparing", "正在准备 Apple 中文离线语音包（原音不上传），就绪后自动继续转写"),
            ("apple_unavailable", "先保留原音稍后处理"),
            ("cloud_unconfigured", "去配置云端语音凭据")
        ] {
            try load("pending_transcribe", blocker: code)
            XCTAssertNoThrow(try home.inspect().find(text: text))
            XCTAssertNoThrow(try IOSRecordDetailView(store: store, recordId: "bean-0").inspect().find(text: text))
        }
    }

    func testConsentDoesNotHideTranscriptOrStartPlayback() throws {
        try load("needs_consent")
        XCTAssertNoThrow(try home.inspect().find(text: "周六上午九点，在植物园南门集合。"))
        XCTAssertNoThrow(try home.inspect().find(viewWithAccessibilityIdentifier: "segment-time-s0"))
        XCTAssertNoThrow(try IOSRecordDetailView(store: store, recordId: "bean-0").inspect().find(button: "同意并整理重点"))
        try home.inspect().find(button: "这次只看文字").tap()
        XCTAssertEqual(store.recentTraceEntries.last?.name, "set_text_summary_consent")
        XCTAssertFalse(store.playback.isPlaying)
        try load("transcribing", consent: "allowed")
        XCTAssertNoThrow(try home.inspect().find(text: "正在手机上转成文字…"))
        XCTAssertThrowsError(try home.inspect().find(button: "同意并整理重点"))
    }

    func testAllowedWithoutProviderOffersTextSettingsAndKeepsTranscript() throws {
        try load("ready", consent: "allowed", configured: false)
        var section: IOSSettingsFocusSection?
        var view = home
        view.onSettings = { section = $0 }
        try view.inspect().find(button: "配置文字服务以整理重点").tap()
        XCTAssertEqual(section, .textService)
        XCTAssertNoThrow(try view.inspect().find(viewWithAccessibilityIdentifier: "segment-time-s2"))
        XCTAssertThrowsError(try view.inspect().find(button: "同意并整理重点"))
        XCTAssertThrowsError(try view.inspect().find(button: "整理重点"))
        try load("ready", consent: "allowed")
        XCTAssertThrowsError(try view.inspect().find(button: "配置文字服务以整理重点"))
        XCTAssertNoThrow(try view.inspect().find(text: "周末带孩子去植物园"))
    }

    func testLocalSwitchAndCloudSetupStayBoundToThisRecording() throws {
        try load("pending_transcribe", blocker: "cloud_selected_local_only")
        var commands: [HostCommand] = []
        var opened = false
        func card() -> IOSSpeechReadinessCard {
            IOSSpeechReadinessCard(speech: store.settings.speech, recordId: "bean-0", supportsApple: true,
                                   openSettings: { opened = true }, send: { commands.append($0) })
        }
        try card().inspect().find(button: "改用 Apple 本机并开始转写").tap()
        try load("pending_transcribe", blocker: "cloud_unconfigured")
        try card().inspect().find(button: "去配置云端语音凭据").tap()
        XCTAssertTrue(opened)
        XCTAssertEqual(commands, [.resolveSpeechAndTranscribe(engine: "apple_speech", recordId: "bean-0", allowCloudAudio: false)])
    }

    func testReadingContinuesWhenMinutesArrive() throws {
        try load("summarizing", consent: "allowed")
        let view = home
        XCTAssertNoThrow(try view.inspect().find(viewWithAccessibilityIdentifier: "segment-time-s2"))
        try load("ready", consent: "allowed")
        XCTAssertNoThrow(try view.inspect().find(viewWithAccessibilityIdentifier: "segment-time-s2"))
        XCTAssertNoThrow(try view.inspect().find(text: "周末带孩子去植物园"))
        XCTAssertNoThrow(try view.inspect().find(text: "查一下南门停车场开放时间"))
        XCTAssertNoThrow(try view.inspect().find(button: "问这条录音"))
    }

    func testReadingAnchorSurvivesMinutesAboveTranscript() async throws {
        try load("summarizing", consent: "allowed", longTranscript: true)
        let host = UIHostingController(rootView: home)
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = host
        window.isHidden = false
        defer { window.isHidden = true }
        window.layoutIfNeeded()
        func verticalScroll(_ view: UIView) -> UIScrollView? {
            if let scroll = view as? UIScrollView, scroll.contentSize.height > scroll.bounds.height { return scroll }
            return view.subviews.lazy.compactMap { verticalScroll($0) }.first
        }
        try await Task.sleep(for: .milliseconds(250))
        let scroll = try XCTUnwrap(verticalScroll(host.view))
        scroll.setContentOffset(CGPoint(x: 0, y: scroll.contentSize.height / 2), animated: false)
        try await Task.sleep(for: .milliseconds(200))
        let height = scroll.contentSize.height
        let remaining = height - scroll.contentOffset.y
        try load("ready", consent: "allowed", longTranscript: true)
        try await Task.sleep(for: .milliseconds(350))
        XCTAssertTrue(scroll === verticalScroll(host.view))
        XCTAssertNotEqual(scroll.contentSize.height, height)
        XCTAssertEqual(scroll.contentSize.height - scroll.contentOffset.y, remaining, accuracy: 2)
    }

    func testRecordsUnifiesReviewAndAsk() throws {
        try load()
        let view = IOSRecordsView(store: store, onSelectRecord: { _ in })
        XCTAssertNoThrow(try view.inspect().find(text: "待办 (2)"))
        XCTAssertNoThrow(try view.inspect().find(text: "记忆 (0)"))
        XCTAssertNoThrow(try view.inspect().find(viewWithAccessibilityIdentifier: "records-ask"))
        let row = IOSRecordCardRow(record: try XCTUnwrap(store.records.first))
        XCTAssertThrowsError(try row.inspect().find(text: "全天听记"))
    }

    func testPlatformPrecedesAdapters() throws {
        let session = IOSLaunchSession(bridgeActions: HostBridgeActions(), arguments: ["Koe", "-koe-workspace", root.appendingPathComponent("launch").path],
                                       environment: [:], source: TestMicrophone(), allowsCoreBluetooth: false)
        defer { session.shutdown() }
        let events = session.store.recentTraceEntries.filter { $0.kind == "event" }
        XCTAssertEqual(events.first?.name, "sync_app_metadata")
        XCTAssertEqual(session.store.settings.provider.textSummaryConsent, "ask")
    }

    func testTwoTabsAndSelectiveErrorSuppression() throws {
        XCTAssertEqual(IOSAppTab.allCases, [.recordings, .records])
        let policy = "音频只留本机；请切换到 Apple 本机语音，或先保留原音稍后处理。文字纪要与问答仍可使用已配置的文字服务。"
        for message in [policy, "存储空间不足", "蓝牙已断开", "网络不可用", "音频只留本机；未能保存设置"] {
            try load("pending_transcribe", blocker: "cloud_selected_local_only", error: message)
            let bar = IOSHostErrorBar(store: store, speechCardVisible: true)
            if message == policy {
                XCTAssertThrowsError(try bar.inspect().find(text: message))
            } else {
                XCTAssertNoThrow(try bar.inspect().find(text: message))
            }
            XCTAssertNoThrow(try IOSHostErrorBar(store: store).inspect().find(text: message))
        }
    }

    func testExplicitQueueOrderAndTextDecisions() throws {
        try load("needs_consent")
        var commands: [HostCommand] = []
        let choices = IOSBeanQueueChoices(fileId: 7) { commands.append($0) }
        try choices.inspect().find(button: "排在后面").tap()
        try choices.inspect().find(button: "优先取回这条").tap()
        let consent = IOSTextConsentCard(recordId: "bean-0", provider: store.settings.provider) { commands.append($0) }
        try consent.inspect().find(button: "同意并整理重点").tap()
        try consent.inspect().find(button: "这次只看文字").tap()
        XCTAssertEqual(commands, [
            .queueBeanRecording(fileId: 7, prioritize: false),
            .queueBeanRecording(fileId: 7, prioritize: true),
            .setTextSummaryConsent(consent: "allowed", recordId: "bean-0", remember: true),
            .setTextSummaryConsent(consent: "dismiss_once", recordId: "bean-0", remember: nil)
        ])
    }

    func testOldSystemNeverOffersDownloadOrSilentUpload() throws {
        try load("pending_transcribe", blocker: "apple_unavailable")
        var commands: [HostCommand] = []
        let old = IOSSpeechReadinessCard(speech: store.settings.speech, recordId: "bean-0", supportsApple: false,
                                         openSettings: {}, send: { commands.append($0) })
        XCTAssertThrowsError(try old.inspect().find(button: "重试检查 / 下载本机语音"))
        try old.inspect().find(button: "使用云端转写（会上传音频）").tap()
        XCTAssertTrue(commands.isEmpty)
        let modern = IOSSpeechReadinessCard(speech: store.settings.speech, recordId: "bean-0", supportsApple: true,
                                            openSettings: {}, send: { commands.append($0) })
        try modern.inspect().find(button: "重试检查 / 下载本机语音").tap()
        XCTAssertEqual(commands, [.requestLocalSpeechPrepare(recordId: "bean-0")])
    }
}
