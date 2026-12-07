import AppKit
import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@MainActor
@Suite("System 1 workspace navigation")
struct WaveBNavigationTests {
    @Test("Deep links render the unified page with the requested tab selected")
    func workspaceRoutes() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        let root = KoeWorkspaceRootView(store: store)
        let routes: [(String, AnyView)] = [
            ("capture", AnyView(SettingsDoctorView(store: store, initialTab: .hardware))),
            ("memory", AnyView(TasksView(store: store, initialTab: .memory))),
            ("tasks", AnyView(TasksView(store: store, initialTab: .actions))),
            ("today", AnyView(TodayView(store: store)))
        ]
        for (route, expected) in routes {
            store.send(.navigate(section: route))
            let section = store.navigation.section
            #expect(section == route)
            let routed = try await render(root.page(section), width: 843, height: 618)
            let target = try await render(expected, width: 843, height: 618)
            #expect(routed == target, "Unexpected page header for \(route)")
            if let path = ProcessInfo.processInfo.environment["KOE_WAVE_B_RENDER_DIR"] {
                let png = try await render(root, width: 1040, height: 680, fullPage: true)
                try png.write(to: URL(fileURLWithPath: path).appendingPathComponent("\(route).png"))
            }
        }
    }

    @Test("Today leaves the global toolbar clear and ignores legacy mode picker cards")
    func todayChrome() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        #expect(store.navigation.section == "today")
        let root = KoeWorkspaceRootView(store: store)
        let page = try await render(root, width: 1040, height: 680, fullPage: true)
        let bitmap = try #require(NSBitmapImageRep(data: page))
        let scale = bitmap.pixelsWide / 1040
        for x in stride(from: 900, to: 1018, by: 4) {
            let color = try #require(bitmap.colorAt(x: x * scale, y: 30 * scale)?.usingColorSpace(.deviceRGB))
            #expect(color.brightnessComponent > 0.95, "Unexpected control at the right of the Today toolbar")
        }

        var fixture = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(store.snapshot)) as? [String: Any])
        var workspaces = try #require(fixture["workspaces"] as? [String: Any])
        var picker = try #require(workspaces["picker"] as? [String: Any])
        var cards = try #require(picker["cards"] as? [[String: Any]])
        try #require(!cards.isEmpty)
        cards[0]["title"] = "旧模式入口"
        picker["cards"] = cards
        workspaces["picker"] = picker
        fixture["workspaces"] = workspaces
        let changed = try JSONDecoder().decode(HostSnapshot.self, from: JSONSerialization.data(withJSONObject: fixture))
        store.today = TodaySlice(snapshot: changed)
        let after = try await render(root, width: 1040, height: 680, fullPage: true)
        #expect(page == after, "Legacy mode cards must not appear on the Today timeline")
    }

    @Test("Record type filters open their original capture workspaces")
    func workspaceShortcuts() {
        #expect(RecordFilterCategory.allDay.workspaceSection == .allDay)
        #expect(RecordFilterCategory.quickNote.workspaceSection == .notes)
        #expect(RecordFilterCategory.meeting.workspaceSection == .liveMinutes)
        #expect(RecordFilterCategory.all.workspaceSection == nil)
    }

    @Test("Local-day boundaries and action preview exclude yesterday, tomorrow and reviewed items")
    func todayContents() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        let day = try #require(Calendar.current.dateInterval(of: .day, for: .now))
        let midnight = UInt64(day.start.timeIntervalSince1970)
        let tomorrow = UInt64(day.end.timeIntervalSince1970)
        store.records = [tomorrow, tomorrow - 1, midnight, midnight - 1].map {
            RecordSnapshot(id: String($0), title: "记录", createdAtEpochSec: $0, durationMs: 0,
                           source: "文字", status: "ready", segmentCount: 0, preview: "", archived: false)
        }
        let states = ["accepted", "dismissed"] + Array(repeating: "proposed", count: 7)
        store.tasks = states.enumerated().map { index, state in
            TaskSnapshot(id: String(index), text: "行动", state: state,
                         completed: index == 0, due: nil, sources: [])
        }
        #expect(TodayTimeline(store: store, date: day.start).records.map(\.createdAtEpochSec) == [tomorrow - 1, midnight])
        #expect(TodayView(store: store).pendingTasks.map(\.id) == ["2", "3", "4", "5", "6"])
    }

    private func render(_ view: some View, width: CGFloat, height: CGFloat, fullPage: Bool = false) async throws -> Data {
        let host = NSHostingView(rootView: view.preferredColorScheme(.light))
        let frame = CGRect(x: 0, y: 0, width: width, height: height)
        let window = NSWindow(contentRect: frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.frame = frame
        host.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(40))
        host.layoutSubtreeIfNeeded()
        let bitmap = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: bitmap)
        if !fullPage {
            let image = try #require(bitmap.cgImage)
            let rect = CGRect(x: 0, y: 0, width: image.width, height: image.height / 10)
            let header = try #require(image.cropping(to: rect))
            return try #require(NSBitmapImageRep(cgImage: header).representation(using: .png, properties: [:]))
        }
        return try #require(bitmap.representation(using: .png, properties: [:]))
    }
}
