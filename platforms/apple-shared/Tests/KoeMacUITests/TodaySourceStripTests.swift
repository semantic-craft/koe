import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("Today source strip layout")
@MainActor
struct TodaySourceStripTests {
    @Test("Active meeting controls fit the same single row at narrow widths")
    func activeMeetingLayout() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = HostSessionStore(workspacePath: root.path)
        defer { store.shutdown() }
        store.activeCapture = ActiveCaptureSnapshot(mode: .meeting, phase: "recording", sourceLabel: "DJI Mic Mini 2S",
                                                   durationMs: 18_000, actions: [.pause, .end, .cancel], error: nil, level: 0.3)
        func height(_ width: CGFloat) throws -> Int {
            let bar = ActiveCaptureBar(store: store, compact: true).frame(width: width)
            return try #require(ImageRenderer(content: bar).cgImage).height
        }
        #expect(try height(535) == height(1_200))
    }

    @Test("Bean-first, DJI coexist, DJI primary, and Mac fallback keep capture actions on one line")
    func hardwareLayouts() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = HostSessionStore(workspacePath: root.path)
        defer { store.shutdown() }

        let scenarios: [(kind: String, state: String, slots: Int, bean: Bool)] = [
            ("bean", "disconnected", 0, true),
            ("bean", "case_mounted", 0, true),
            ("bean", "rx_ready", 2, true),
            ("dji", "rx_ready", 1, false),
            ("system", "disconnected", 0, false)
        ]
        for (kind, state, slots, bean) in scenarios {
            let mounted = state == "case_mounted"
            let picker = ModePickerSnapshot(
                primaryHardwareKind: kind,
                primaryHardwareTitle: kind == "bean" ? "Soundcore Work" : (kind == "dji" ? "DJI Mic Mini 2S" : "MacBook Pro 麦克风"),
                primaryHardwareBadge: kind == "bean" ? "录音豆 已连接" : (kind == "dji" ? "DJI 已就绪" : "本机内置"),
                secondaryDjiReady: bean && state != "disconnected",
                sourceLabel: bean ? "Soundcore Work" : "MacBook Pro 麦克风",
                sourceBadge: bean ? "录音豆" : "本机内置",
                djiState: state,
                djiBadge: mounted ? "充电仓已挂载" : (state == "disconnected" ? "DJI 未连接" : "DJI 已就绪"),
                djiSummary: mounted ? "充电仓录音可导入" : (state == "rx_ready" ? "TX1 电量充足（内录中）" : nil),
                canSwitchToBean: false,
                canConnectBean: !bean,
                cards: []
            )
            var snapshot = HostSnapshot.empty
            snapshot.workspaces = ModeWorkspacesSnapshot(
                picker: picker, quickNote: .empty, allDay: .empty, liveMinutes: .empty
            )
            var data = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(snapshot)) as? [String: Any])
            data["device"] = [
                "connected": bean,
                "state": bean ? "已连接" : "未连接",
                "busy": false,
                "deviceName": "Soundcore Work",
                "batteryPercent": bean ? 85 : NSNull(),
                "boxBatteryPercent": bean ? 72 : NSNull()
            ]
            data["dji"] = [
                "connected": slots > 0, "audioReady": slots > 0,
                "rxChannelMode": slots == 2 ? "stereo" : "mono",
                "transmitters": (0..<slots).map { ["slot": $0 + 1, "connected": true] as [String: Any] }
            ] as [String: Any]
            let fixture = try JSONDecoder().decode(HostSnapshot.self, from: JSONSerialization.data(withJSONObject: data))
            store.today = TodaySlice(snapshot: fixture)
            store.djiSlice = fixture.dji
            let page = TodayView(store: store)
            func stripSize(_ width: CGFloat) throws -> CGSize {
                let image = try #require(ImageRenderer(content: page.sourceStrip(store.today).frame(width: width)).cgImage)
                return CGSize(width: image.width, height: image.height)
            }
            let idealHeight = try stripSize(1_200).height
            #expect(idealHeight <= 96)
            for width: CGFloat in [583, 720, 843] {
                #expect(try stripSize(width) == CGSize(width: width, height: idealHeight))
            }
            if let path = ProcessInfo.processInfo.environment["KOE_WAVE_B_RENDER_DIR"] {
                store.records = [RecordSnapshot(
                    id: "1", title: "下周的访谈提纲", createdAtEpochSec: UInt64(Date().timeIntervalSince1970),
                    durationMs: 32_000, source: bean ? "Soundcore Work" : "MacBook Pro 麦克风", status: "ready", segmentCount: 1,
                    preview: "", archived: false, mode: "quick_note"
                )]
                store.tasks = [TaskSnapshot(id: "1", text: "确认访谈时间", state: "proposed", completed: false, due: nil, sources: [])]
                let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 583, height: 480),
                                      styleMask: [.borderless], backing: .buffered, defer: false)
                let host = NSHostingView(rootView: page.background(AppColors.surface0).preferredColorScheme(.light))
                window.contentView = host
                host.layoutSubtreeIfNeeded()
                let bitmap = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds))
                host.cacheDisplay(in: host.bounds, to: bitmap)
                let png = try #require(bitmap.representation(using: .png, properties: [:]))
                try png.write(to: URL(fileURLWithPath: path).appendingPathComponent("\(kind)-\(state)-\(slots).png"))
            }
        }
    }
}
