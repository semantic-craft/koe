import CoreBluetooth
import Foundation
@testable import KoeAppleCore
import os
import Testing

@Suite("HostDiagnosticLog redaction, error formatting, and HostSessionStore decode diagnostics")
struct HostDiagnosticsTests {
    @Test("HostDiagnosticLog.redact scrubs API keys, Bearer tokens, secret key-value pairs, and enforces 300-byte UTF-8 cap")
    func redactScrubsSecretsAndCapsLength() {
        let raw = """
        auth=Bearer tok_abc.123_XYZ key=sk-secret123456 apiKey=xyz \
        "deepseekApiKey":"ds_raw_999" token: tok_val secret="my_secret" password='hunter2'
        """
        let redacted = HostDiagnosticLog.redact(raw)

        #expect(!redacted.contains("tok_abc"))
        #expect(!redacted.contains("sk-secret123456"))
        #expect(!redacted.contains("xyz"))
        #expect(!redacted.contains("ds_raw_999"))
        #expect(!redacted.contains("tok_val"))
        #expect(!redacted.contains("my_secret"))
        #expect(!redacted.contains("hunter2"))
        #expect(redacted.contains("Bearer [REDACTED]"))
        #expect(redacted.contains("[REDACTED]"))

        let innocent = "keyNotFound path=ask-question.records[0].title"
        #expect(HostDiagnosticLog.redact(innocent) == innocent)

        let longCJK = String(repeating: "诊", count: 150)
        let truncated = HostDiagnosticLog.redact(longCJK)
        #expect(truncated.utf8.count <= HostDiagnosticLog.maxDetailUTF8Bytes)
        #expect(truncated.hasSuffix("..."))
    }

    @Test("HostDiagnosticLog.redact catches truncated JSON strings, prefixed secret keys, Authorization schemes, and dotted sk- keys")
    func redactCoversTruncatedJsonPrefixedKeysAuthorizationAndDottedSk() {
        let cases: [(input: String, forbidden: [String])] = [
            (#"...{"deepseekApiKey":"ds_secret_99..."#, ["ds_secret_99"]),
            (#""apiKey":"raw_secret_without_closing_quote"#, ["raw_secret_without_closing_quote"]),
            ("DASHSCOPE_API_KEY=ds_raw_999 DEEPSEEK_API_KEY=ds_alt_888", ["ds_raw_999", "ds_alt_888"]),
            (#""qwenApiKey":"ds_raw_999" qwen_api_key=qwen_val_777"#, ["ds_raw_999", "qwen_val_777"]),
            ("authToken=tok_1 client_secret=sec_1 private_key=pk_secret_2", ["tok_1", "sec_1", "pk_secret_2"]),
            ("Authorization: Basic dXNlcjpwYXNz", ["dXNlcjpwYXNz", "Basic dXNlc"]),
            (#""authorization":"Basic dXNlcjpwYXNz""#, ["dXNlcjpwYXNz"]),
            ("key=sk-proj.abc.def trailing=ok", ["sk-proj", "abc", "def"]),
        ]

        for entry in cases {
            let redacted = HostDiagnosticLog.redact(entry.input)
            for secret in entry.forbidden {
                #expect(!redacted.contains(secret), "leaked \(secret) in \(redacted)")
            }
            #expect(redacted.contains("[REDACTED]"))
        }

        let preserved = "keyNotFound path=config.apiKey expected=Int"
        #expect(HostDiagnosticLog.redact(preserved) == preserved)
    }

    @Test("HostDiagnosticLog.describe formats DecodingError paths, redacts EncodingError without leaking value, and describes NSError")
    func describeErrorsWithPathsAndNoSecretLeaks() {
        struct Nested: Codable {
            struct Child: Codable { let title: String }
            let records: [Child]
        }

        let missingKeyJSON = Data(#"{"records":[{"other":"x"}]}"#.utf8)
        do {
            _ = try JSONDecoder().decode(Nested.self, from: missingKeyJSON)
            Issue.record("Expected keyNotFound")
        } catch {
            let text = HostDiagnosticLog.describe(error: error)
            #expect(text.contains("keyNotFound"))
            #expect(text.contains("records[0].title"))
            #expect(HostDiagnosticLog.errorCode(for: error) == "decoding_key_not_found")
        }

        let wrongTypeJSON = Data(#"{"records":[{"title":42}]}"#.utf8)
        do {
            _ = try JSONDecoder().decode(Nested.self, from: wrongTypeJSON)
            Issue.record("Expected typeMismatch")
        } catch {
            let text = HostDiagnosticLog.describe(error: error)
            #expect(text.contains("typeMismatch"))
            #expect(text.contains("records[0].title"))
            #expect(HostDiagnosticLog.errorCode(for: error) == "decoding_type_mismatch")
        }

        struct SecretCarrier: Encodable {
            let apiKey: String
            func encode(to encoder: any Encoder) throws {
                let container = encoder.container(keyedBy: CodingKeys.self)
                throw EncodingError.invalidValue(
                    apiKey,
                    EncodingError.Context(
                        codingPath: container.codingPath + [CodingKeys.apiKey],
                        debugDescription: "Cannot encode value for apiKey=\(apiKey)"
                    )
                )
            }
            enum CodingKeys: String, CodingKey { case apiKey }
        }

        do {
            _ = try JSONEncoder().encode(SecretCarrier(apiKey: "sk-supersecretvalue999"))
            Issue.record("Expected EncodingError.invalidValue")
        } catch {
            let text = HostDiagnosticLog.describe(error: error)
            #expect(text.contains("invalidValue"))
            #expect(text.contains("path=apiKey"))
            #expect(!text.contains("sk-supersecretvalue999"))
            #expect(HostDiagnosticLog.errorCode(for: error) == "encoding_invalid_value")
        }

        let nsErr = NSError(
            domain: "com.semanticcraft.test",
            code: 133,
            userInfo: [NSLocalizedDescriptionKey: "failed with Bearer secret_token_123"]
        )
        let nsText = HostDiagnosticLog.describe(error: nsErr)
        #expect(nsText.contains("com.semanticcraft.test"))
        #expect(nsText.contains("133"))
        #expect(!nsText.contains("secret_token_123"))
    }

    @Test("HostDiagnosticLog ring buffer caps entries and notifies injected test sink")
    func ringBufferCapsAndNotifiesSink() {
        let observed = OSAllocatedUnfairLock(initialState: [HostDiagnosticEntry]())
        let log = HostDiagnosticLog(maxCapacity: 3) { entry in
            observed.withLock { $0.append(entry) }
        }
        for idx in 1...5 {
            log.info(category: "test", event: "evt_\(idx)", detail: "detail_\(idx)")
        }
        let entries = log.recentEntries()
        #expect(entries.count == 3)
        #expect(entries.map(\.event) == ["evt_3", "evt_4", "evt_5"])
        #expect(observed.withLock(\.count) == 5)
    }

    @Test("HostSessionStore pinpoints exact failing field path in HostDiagnosticLog and HostTraceEntry.errorDetail")
    @MainActor
    func hostSessionStoreLogsExactDecodingFieldPath() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("koe-diag-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let diagnostics = HostDiagnosticLog()
        let store = HostSessionStore(workspacePath: directory.path, diagnostics: diagnostics)
        defer { store.shutdown() }

        let baselineTraceJSON = store.exportTraceJSON()
        #expect(!baselineTraceJSON.contains("errorDetail"))

        let wrongGenerationJSON = """
        {
          "version": 2,
          "generation": "oops",
          "section": "today",
          "canGoBack": false,
          "selectedRecordId": null,
          "focusSegmentId": null,
          "records": [],
          "detail": null,
          "tasks": [],
          "memories": [],
          "ask": { "scope": "all", "recordId": null, "phase": "idle", "messages": [] },
          "device": { "state": "未连接", "connected": false, "busy": false, "files": [], "progress": 0.0 },
          "provider": { "configured": false, "model": "qwen-plus" },
          "playback": { "recordId": null, "positionMs": 0, "isPlaying": false },
          "error": null,
          "notice": null
        }
        """
        let acceptedWrongType = store.loadDebugSnapshotFixtureJSON(wrongGenerationJSON)
        #expect(!acceptedWrongType)

        let typeDiag = try #require(diagnostics.recentEntries().last)
        #expect(typeDiag.level == "error")
        #expect(typeDiag.detail.contains("typeMismatch"))
        #expect(typeDiag.detail.contains("generation"))

        let typeTrace = try #require(store.recentTraceEntries.last)
        #expect(typeTrace.hasError)
        #expect(typeTrace.errorDetail?.contains("generation") == true)

        let missingRecordTitleJSON = """
        {
          "version": 2,
          "generation": 9,
          "section": "today",
          "canGoBack": false,
          "selectedRecordId": null,
          "focusSegmentId": null,
          "records": [
            {
              "id": "rec-1",
              "createdAtEpochSec": 1700000000,
              "durationMs": 1000,
              "source": "文本",
              "status": "已保存",
              "segmentCount": 0,
              "preview": ""
            }
          ],
          "detail": null,
          "tasks": [],
          "memories": [],
          "ask": { "scope": "all", "recordId": null, "phase": "idle", "messages": [] },
          "device": { "state": "未连接", "connected": false, "busy": false, "files": [], "progress": 0.0 },
          "provider": { "configured": false, "model": "qwen-plus" },
          "playback": { "recordId": null, "positionMs": 0, "isPlaying": false },
          "error": null,
          "notice": null
        }
        """
        let acceptedMissingKey = store.loadDebugSnapshotFixtureJSON(missingRecordTitleJSON)
        #expect(!acceptedMissingKey)

        let keyDiag = try #require(diagnostics.recentEntries().last)
        #expect(keyDiag.level == "error")
        #expect(keyDiag.detail.contains("keyNotFound"))
        #expect(keyDiag.detail.contains("records[0].title"))

        let keyTrace = try #require(store.recentTraceEntries.last)
        #expect(keyTrace.hasError)
        #expect(keyTrace.errorDetail?.contains("records[0].title") == true)
    }

    @Test("HostDiagnosticLog.redact strips device serial numbers, MAC addresses, BLE encryption keys, and transcript bodies")
    func redactStripsDeviceSerialsKeysAndTranscriptBodies() {
        let rawDevice = """
        sn=D3200A9F81C22 "serialNumber":"A3200998877" device_sn: SN_776655 \
        peer=D3200-F0192A3B lower=d3200native639d0 under_D3200_ABC123 \
        mac=AA:BB:CC:11:22:33 tag_aa:bb:cc:44:55:66 cause=reclaim
        """
        let rawContent = """
        sharedKey=deadbeef01020304 "wrap_key":"a1b2c3d4e5f6" audio_key=cafebabe99 \
        "transcript":"今天下午三点开秘密评审会" quote="敏感原文摘录" utterance_text='绝密发言正文' \
        count=1 total=3
        """
        let redacted = HostDiagnosticLog.redact(rawDevice) + " " + HostDiagnosticLog.redact(rawContent)

        for secret in [
            "D3200A9F81C22",
            "A3200998877",
            "SN_776655",
            "D3200-F0192A3B",
            "d3200native639d0",
            "D3200_ABC123",
            "AA:BB:CC:11:22:33",
            "aa:bb:cc:44:55:66",
            "deadbeef01020304",
            "a1b2c3d4e5f6",
            "cafebabe99",
            "今天下午三点开秘密评审会",
            "敏感原文摘录",
            "绝密发言正文",
        ] {
            #expect(!redacted.contains(secret), "leaked \(secret) in \(redacted)")
        }
        #expect(redacted.contains("cause=reclaim"))
        #expect(redacted.contains("count=1 total=3"))
    }

    @Test("HostDiagnosticLog.recordAcceptanceMarker writes 0600 redacted workspace JSONL and rejects symlink targets")
    func acceptanceMarkerWritesPrivateJsonlAndRejectsSymlink() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("koe-marker-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let log = HostDiagnosticLog(maxCapacity: 20)
        let entry = log.recordAcceptanceMarker(
            .bleAutoReconnected,
            category: "ble",
            detail: "cause=wake sn=D3200A9F81C22 sharedKey=00112233 transcript=\"机密会话\"",
            workspacePath: directory.path
        )
        #expect(entry.event == "ble_auto_reconnected")
        #expect(!entry.detail.contains("D3200A9F81C22"))
        #expect(!entry.detail.contains("00112233"))
        #expect(!entry.detail.contains("机密会话"))

        let jsonlURL = directory.appendingPathComponent(HostDiagnosticLog.acceptanceMarkersFilename)
        let attrs = try FileManager.default.attributesOfItem(atPath: jsonlURL.path)
        let perms = (attrs[.posixPermissions] as? NSNumber)?.intValue ?? 0
        #expect(perms & 0o777 == 0o600)

        let rawLines = try String(contentsOf: jsonlURL, encoding: .utf8)
            .split(separator: "\n")
            .map(String.init)
        #expect(rawLines.count == 1)
        let parsed = try #require(try JSONSerialization.jsonObject(with: Data(rawLines[0].utf8)) as? [String: Any])
        #expect(parsed["event"] as? String == "ble_auto_reconnected")
        #expect((parsed["detail"] as? String)?.contains("D3200A9F81C22") == false)

        try FileManager.default.removeItem(at: jsonlURL)
        let decoyURL = directory.appendingPathComponent("decoy.txt")
        try Data("untouched".utf8).write(to: decoyURL)
        try FileManager.default.createSymbolicLink(at: jsonlURL, withDestinationURL: decoyURL)
        _ = log.recordAcceptanceMarker(
            .bleYieldClean60s,
            category: "ble",
            detail: "reason=phone_handoff",
            workspacePath: directory.path
        )
        #expect(try String(contentsOf: decoyURL, encoding: .utf8) == "untouched")
        try FileManager.default.removeItem(at: jsonlURL)

        let symDirURL = directory.appendingPathComponent("sym-workspace")
        try FileManager.default.createSymbolicLink(at: symDirURL, withDestinationURL: directory)
        _ = log.recordAcceptanceMarker(
            .bleYieldClean60s,
            category: "ble",
            detail: "reason=phone_handoff",
            workspacePath: symDirURL.path + "/"
        )
        #expect(!FileManager.default.fileExists(atPath: jsonlURL.path))

        let seedLine = #"{"detail":"\#(String(repeating: "x", count: 200))","event":"ble_auto_reconnected","pid":1,"timestampEpochMs":1000}"# + "\n"
        let largeSeed = String(repeating: seedLine, count: (140 * 1024) / seedLine.utf8.count)
        try Data(largeSeed.utf8).write(to: jsonlURL)
        _ = log.recordAcceptanceMarker(
            .inboxPackIngested,
            category: "inbox",
            detail: "count=1 total=99",
            workspacePath: directory.path
        )
        let compactedText = try String(contentsOf: jsonlURL, encoding: .utf8)
        let compactedLines = compactedText.split(separator: "\n").map(String.init)
        #expect(compactedLines.count == 64)
        #expect(compactedText.contains("count=1 total=99"))
        for line in compactedLines {
            #expect((try? JSONSerialization.jsonObject(with: Data(line.utf8))) is [String: Any])
        }
    }

    @Test("BluetoothBridge and TextInboxSyncBridge emit ble_auto_reconnected, ble_yield_clean_60s, and inbox_pack_ingested without PII")
    @MainActor
    func realCallSitesEmitThreeRedactedAcceptanceMarkers() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("koe-pr5-sites-\(UUID().uuidString)")
        let workspaceDir = root.appendingPathComponent("workspace", isDirectory: true)
        let inboxDir = root.appendingPathComponent("KoeInbox", isDirectory: true)
        try FileManager.default.createDirectory(at: workspaceDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: inboxDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let diagnostics = HostDiagnosticLog(maxCapacity: 50)
        let store = HostSessionStore(
            workspacePath: workspaceDir.path,
            credentials: AppleCredentialStore(mode: .isolated),
            diagnostics: diagnostics
        )
        defer { store.shutdown() }

        let peer = ReconnectTestPeer()
        peer.name = "soundcore Work D3200-SECRET99"
        let defaults = ReconnectTestDefaultsStore(initial: [BluetoothBridge.savedPeripheralKey: peer.identifier.uuidString])
        let central = ReconnectTestCentral()
        central.knownPeers = [peer]
        let yieldClock = VirtualReconnectClock()
        let bridge = BluetoothBridge(store: store, defaultsStore: defaults)
        bridge.makeCentral = { delegate, _ in
            central.delegate = delegate
            return central
        }
        bridge.scheduleYieldCleanTimer = { delay, action in
            yieldClock.schedule(delay, action: action)
        }
        defer { bridge.shutdown() }

        bridge.activateHost(allowsCoreBluetooth: true)
        bridge.centralStateDidChange(.poweredOn)
        bridge.requestScan()
        markDiagnosticPeerReady(peer, on: bridge, central: central)
        #expect(!diagnostics.recentEntries().contains { $0.event == "ble_auto_reconnected" })

        bridge.yieldForHost(.phoneHandoff)
        yieldClock.advance(by: 30)
        #expect(!diagnostics.recentEntries().contains { $0.event == "ble_yield_clean_60s" })

        bridge.reclaimFromHostYield()
        yieldClock.advance(by: 45)
        #expect(!diagnostics.recentEntries().contains { $0.event == "ble_yield_clean_60s" })

        markDiagnosticPeerReady(peer, on: bridge, central: central)
        let autoEntry = try #require(diagnostics.recentEntries().last { $0.event == "ble_auto_reconnected" })
        #expect(autoEntry.detail == "cause=reclaim")
        #expect(!autoEntry.detail.contains("SECRET99"))
        #expect(!autoEntry.detail.contains(peer.identifier.uuidString))

        bridge.yieldForHost(.phoneHandoff)
        yieldClock.advance(by: 60)
        let yieldEntry = try #require(diagnostics.recentEntries().last { $0.event == "ble_yield_clean_60s" })
        #expect(yieldEntry.detail == "reason=phone_handoff")

        store.send(.configureInboxSync(enabled: true, inboxDir: inboxDir.path))
        let packJSON = """
        {
          "format": "koe-material-pack",
          "version": 2,
          "exportedAt": "2026-12-14T00:00:00Z",
          "material": {
            "contentHash": "54370a7178413ef4ee81e569935f80e855235d517443e8f349de9feea66f9868",
            "title": "私密闪记标题",
            "deviceFileId": 1770000123,
            "origin": "bean"
          },
          "audio": { "included": false },
          "segments": [
            {
              "id": 1,
              "text": "绝不能出现在诊断日志里的私密转写正文",
              "startMs": 0,
              "endMs": 2000,
              "language": "zh",
              "provider": "qwen"
            }
          ]
        }
        """
        let packBody = Data(packJSON.utf8)
        var wire = Data("KOEPACK1\n\(packBody.count)\n".utf8)
        wire.append(packBody)
        try wire.write(to: inboxDir.appendingPathComponent("mobile-note.koepack"), options: .atomic)

        let inboxBridge = TextInboxSyncBridge()
        defer { inboxBridge.stop() }
        inboxBridge.syncDirectoryWatcher(snapshot: store.snapshot.inboxSync, store: store)

        let inboxEntry = try #require(diagnostics.recentEntries().last { $0.event == "inbox_pack_ingested" })
        #expect(inboxEntry.detail == "count=1 total=1")
        #expect(!inboxEntry.detail.contains("私密"))
        #expect(!inboxEntry.detail.contains("mobile-note"))

        let jsonlText = try String(
            contentsOf: workspaceDir.appendingPathComponent(HostDiagnosticLog.acceptanceMarkersFilename),
            encoding: .utf8
        )
        for marker in ["ble_auto_reconnected", "ble_yield_clean_60s", "inbox_pack_ingested"] {
            #expect(jsonlText.contains(marker))
        }
        for forbidden in ["SECRET99", peer.identifier.uuidString, "私密", "mobile-note"] {
            #expect(!jsonlText.contains(forbidden))
        }
    }
}

@MainActor
private func markDiagnosticPeerReady(
    _ peer: ReconnectTestPeer,
    on bridge: BluetoothBridge,
    central: ReconnectTestCentral
) {
    peer.state = .connected
    bridge.peripheral = peer
    bridge.reconnectingPeripheral = nil
    bridge.pendingServices = 0
    bridge.writeCharacteristic = CBMutableCharacteristic(
        type: BluetoothBridge.writeCharacteristicUUID,
        properties: [.write, .writeWithoutResponse],
        value: nil,
        permissions: .writeable
    )
    bridge.notifyFound = true
    bridge.notifyReady = true
    bridge.checkReady()
    _ = central
}

@Suite("Long snapshot decoding")
struct SnapshotDecodeBenchmarkTests {
    @Test("Decode 2,000 records and 3,000 segments from a NUL-terminated snapshot")
    @MainActor
    func decodeLongSnapshot() throws {
        let text = String(repeating: "会议记录：需要同步 Unicode 数据与原文。🎙️ ", count: 9)
        let records: [RecordSnapshot] = (0..<2_000).map { (index: Int) -> RecordSnapshot in
            let id = "record-\(index)"
            let title = "会议 \(index)"
            return RecordSnapshot(
                id: id, title: title, createdAtEpochSec: 1_800_000_000,
                durationMs: 3_000_000, source: "录音豆", status: "已保存",
                segmentCount: 3_000, preview: text, archived: false
            )
        }
        let segments: [SegmentSnapshot] = (0..<3_000).map { (index: Int) -> SegmentSnapshot in
            let id = "segment-\(index)"
            let line = "\(index) \(text)"
            let startMs = UInt64(index) * 1_000
            let endMs = UInt64(index + 1) * 1_000
            return SegmentSnapshot(id: id, text: line, startMs: startMs, endMs: endMs, speaker: "发言人")
        }
        let detail = RecordDetailSnapshot(
            id: records[0].id, title: records[0].title, createdAtEpochSec: records[0].createdAtEpochSec,
            durationMs: 3_000_000, source: "录音豆", status: "已保存", segments: segments, summary: [], highlights: []
        )
        var fixture = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(HostSnapshot.empty)) as? [String: Any])
        fixture["records"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(records))
        fixture["detail"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(detail))
        let json = try JSONSerialization.data(withJSONObject: fixture)
        // Own the C buffer outside the measured interval, like a Rust ABI response.
        let response = UnsafeMutablePointer<CChar>.allocate(capacity: json.count + 1)
        defer { response.deallocate() }
        json.copyBytes(to: UnsafeMutableRawBufferPointer(start: response, count: json.count))
        response[json.count] = 0

        let decoder = JSONDecoder()
        func copied() throws -> HostSnapshot {
            try decoder.decode(HostSnapshot.self, from: Data(String(cString: response).utf8))
        }
        func borrowed() throws -> HostSnapshot {
            try HostSessionStore.decodeSnapshot(response)
        }

        let baseline = try copied()
        let decoded = try borrowed()
        #expect(decoded == baseline)
        #expect(baseline.records.count == 2_000)
        #expect(baseline.detail?.segments.count == 3_000)

        let clock = ContinuousClock()
        var copiedTimes: [Duration] = []
        var borrowedTimes: [Duration] = []
        for index in 0..<9 {
            if index.isMultiple(of: 2) {
                copiedTimes.append(try clock.measure { _ = try copied() })
                borrowedTimes.append(try clock.measure { _ = try borrowed() })
            } else {
                borrowedTimes.append(try clock.measure { _ = try borrowed() })
                copiedTimes.append(try clock.measure { _ = try copied() })
            }
        }
        let before = copiedTimes.sorted()[4]
        let after = borrowedTimes.sorted()[4]
        print("Long snapshot decode (\(json.count) bytes, median of 9): String/Data \(before), borrowed Data \(after)")

        // Simulate freeing/reusing the ABI buffer: decoded Strings and slices must own their contents.
        memset(response, 0, json.count)
        #expect(decoded == baseline)
    }
}
