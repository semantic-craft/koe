import SwiftUI
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("Today source strip layout")
@MainActor
struct TodaySourceStripTests {
    @Test("Mounted case and connected bean keep their action rows at single-line height")
    func simultaneousHardwareLayout() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        func stripHeight(width: CGFloat, showBean: Bool) throws -> CGFloat {
            let picker = ModePickerSnapshot(
                sourceLabel: "BlackHole 2ch", sourceBadge: "系统音源",
                djiState: "case_mounted", djiBadge: "充电仓已挂载",
                djiSummary: "充电仓录音可导入", djiImportVolumeId: "test-case",
                showBeanControls: showBean, beanBadge: "录音豆 已连接",
                guidanceText: "选择音源", canSwitchToBean: true, cards: []
            )
            var snapshot = HostSnapshot.empty
            snapshot.workspaces = ModeWorkspacesSnapshot(
                picker: picker, quickNote: .empty, allDay: .empty, liveMinutes: .empty
            )
            let card = TodayView(store: store).sourceStrip(TodaySlice(snapshot: snapshot))
                .frame(width: width)
            let renderer = ImageRenderer(content: card)
            let image = try #require(renderer.cgImage)
            return CGFloat(image.height)
        }

        let idealHeight = try stripHeight(width: 1_200, showBean: true)
        let primaryHeight = try stripHeight(width: 1_200, showBean: false)
        #expect(idealHeight >= primaryHeight + 34)

        // An 840 pt window leaves 583 pt after the sidebar, separator and page padding.
        for width: CGFloat in [583, 720, 860] {
            let height = try stripHeight(width: width, showBean: true)
            #expect(height == idealHeight, "Action rows grew at card width \(width)")
        }
    }
}
