import KoeAppleCore
import SwiftUI
import ViewInspector
import XCTest
@testable import KoeiOSApp

@MainActor
final class IOSDjiImportAndLaneTests: XCTestCase {
    private let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    private var store: HostSessionStore!

    override func setUp() async throws {
        store = HostSessionStore(workspacePath: root.path, credentials: NativeCredentialsiOS(forceIsolated: true))
    }

    override func tearDown() async throws {
        store.shutdown()
        try? FileManager.default.removeItem(at: root)
    }

    func testDeviceCardStartsCollapsedAndOffersRememberedActions() async throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: root.lastPathComponent))
        defer { defaults.removePersistentDomain(forName: root.lastPathComponent) }
        let importer = DjiStagedVolumeImporter(store: store, stagingRoot: root.appendingPathComponent("stage"), defaults: defaults)
        let today = IOSTodayView(store: store, onOpenDevice: {}, onOpenWorkspace: { _ in }).environment(importer)
        XCTAssertThrowsError(try today.inspect().find(IOSDjiImportCard.self))
        let phone = IOSPhoneCaptureSheet(store: store, onOpenWorkspace: { _ in }).environment(importer)
        let initial = try phone.inspect().find(IOSDjiImportCard.self)
        let toggle = "dji-case-card-toggle"
        let sheet = IOSDeviceSheetView(store: store).environment(importer)
        let secondary = try sheet.inspect().find(IOSDjiImportCard.self)
        XCTAssertNoThrow(try secondary.find(viewWithAccessibilityIdentifier: toggle))
        XCTAssertThrowsError(try secondary.find(viewWithAccessibilityIdentifier: "dji-import-select"))
        XCTAssertNoThrow(try initial.find(viewWithAccessibilityIdentifier: toggle))
        XCTAssertThrowsError(try initial.find(viewWithAccessibilityIdentifier: "dji-import-select"))
        var expanded: Bool?
        let card = IOSDjiImportCard(importer: importer, expanded: Binding(get: { expanded }, set: { expanded = $0 }))
        try card.inspect().find(viewWithAccessibilityIdentifier: toggle).button().tap()
        XCTAssertNoThrow(try card.inspect().find(text: RecordingGuide.dji))
        XCTAssertNoThrow(try card.inspect().find(viewWithAccessibilityIdentifier: "dji-import-select"))
        XCTAssertThrowsError(try card.inspect().find(viewWithAccessibilityIdentifier: "dji-import-refresh"))
        let volume = root.appendingPathComponent("TX1")
        try FileManager.default.createDirectory(at: volume, withIntermediateDirectories: true)
        try Data([1]).write(to: volume.appendingPathComponent("DJI_20261217_100000.wav"))
        try await importer.remember(volume)
        let remembered = try phone.inspect().find(IOSDjiImportCard.self)
        XCTAssertNoThrow(try remembered.find(viewWithAccessibilityIdentifier: "dji-import-refresh"))
        XCTAssertNoThrow(try remembered.find(text: "再选第 2 支"))
        try card.inspect().find(viewWithAccessibilityIdentifier: toggle).button().tap()
        XCTAssertThrowsError(try card.inspect().find(viewWithAccessibilityIdentifier: "dji-import-refresh"))
        try card.inspect().find(viewWithAccessibilityIdentifier: toggle).button().tap()
        XCTAssertNoThrow(try card.inspect().find(viewWithAccessibilityIdentifier: "dji-import-refresh"))
    }

    func testDetailSelectsAvailableLaneOnlyForCurrentRecord() throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "ios-rich-snapshot", withExtension: "json"))
        var json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        json["playback"] = [
            "recordId": "rec-meeting-1", "positionMs": 0, "isPlaying": false, "lane": "dji_tx1",
            "lanes": [
                ["id": "dji_tx1", "available": true],
                ["id": "dji_tx2", "available": true, "interruption": "已对齐"],
                ["id": "dji_backup", "available": false, "interruption": "备份缺失"]
            ]
        ]
        XCTAssertTrue(store.loadDebugSnapshotFixtureJSON(String(decoding: try JSONSerialization.data(withJSONObject: json), as: UTF8.self)))
        let detail = try IOSRecordDetailView(store: store, recordId: "rec-meeting-1").inspect()
        XCTAssertNoThrow(try detail.find(viewWithAccessibilityIdentifier: "lane-dji_tx1"))
        XCTAssertNoThrow(try detail.find(text: "已对齐"))
        XCTAssertNoThrow(try detail.find(text: "备份缺失"))
        XCTAssertThrowsError(try IOSRecordDetailView(store: store, recordId: "other").inspect()
            .find(viewWithAccessibilityIdentifier: "lane-dji_tx1"))
        let backup = try detail.find(viewWithAccessibilityIdentifier: "lane-dji_backup")
        XCTAssertTrue(try backup.find(ViewType.Button.self).isDisabled())
        let second = try detail.find(viewWithAccessibilityIdentifier: "lane-dji_tx2")
        try second.find(ViewType.Button.self).tap()
        XCTAssertTrue(store.recentTraceEntries.contains { $0.name == "select_playback_lane" })
    }
}
