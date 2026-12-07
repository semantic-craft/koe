import Foundation
import Testing
@testable import KoeAppleCore
@testable import KoeMacUI

@Suite("DJI-first Wave 1 UI state, ModePicker projection, and compatible bean collapse")
struct DjiFirstWave1Tests {
    private static let rxFrameHex =
        "5536043d5a02b4ec005b0303260003000000002080310c0000000000000000000000000000000000030000000000000012000000d290"

    private static func makeTxPacketHex(charging: Bool) -> String {
        let rxBytes = stride(from: 0, to: rxFrameHex.count, by: 2).compactMap { offset -> UInt8? in
            let start = rxFrameHex.index(rxFrameHex.startIndex, offsetBy: offset)
            let end = rxFrameHex.index(start, offsetBy: 2)
            return UInt8(rxFrameHex[start..<end], radix: 16)
        }
        var payload = Array(rxBytes[11..<52])
        var slot = [UInt8](repeating: 0, count: 32)
        slot[0] = 2
        slot[1] = 1
        slot[7] = 4 | (charging ? 2 : 0)
        payload.append(contentsOf: slot)

        let totalLen = UInt16(payload.count + 13)
        var frame: [UInt8] = [
            0x55,
            UInt8(totalLen & 0xff),
            UInt8((totalLen >> 8) & 0xff) | 0x04,
            0x00,
            0x5a, 0x02, 0x01, 0x00, 0x00, 0x5b, 0x03
        ]
        frame[3] = crc8Duml(Array(frame[0..<3]))
        frame.append(contentsOf: payload)
        let crc = crc16Duml(frame)
        frame.append(UInt8(crc & 0xff))
        frame.append(UInt8((crc >> 8) & 0xff))
        return frame.map { String(format: "%02x", $0) }.joined()
    }

    private static func crc8Duml(_ bytes: [UInt8]) -> UInt8 {
        var crc: UInt8 = 0x77
        for byte in bytes {
            crc ^= byte
            for _ in 0..<8 {
                crc = (crc & 1) != 0 ? (crc >> 1) ^ 0x8c : (crc >> 1)
            }
        }
        return crc
    }

    private static func crc16Duml(_ bytes: [UInt8]) -> UInt16 {
        var crc: UInt16 = 0x3692
        for byte in bytes {
            crc ^= UInt16(byte)
            for _ in 0..<8 {
                crc = (crc & 1) != 0 ? (crc >> 1) ^ 0x8408 : (crc >> 1)
            }
        }
        return crc
    }

    @Test("ModePicker and slices project DJI disconnected, RX ready, and case mounted states while preferring DJI over BT/Mac mic")
    @MainActor
    func djiFirstModePickerThreeStatesAndPriority() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        // 1. Disconnected state: neutral DJI guidance, bean controls and sidebar dock hidden.
        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "builtin", name: "MacBook Pro 麦克风", transport: "built_in", isDefault: true),
            HostAudioInputDescriptor(id: "airpods", name: "AirPods Pro", transport: "bluetooth", isDefault: false)
        ]))
        let disconnectedPicker = try #require(store.today.picker)
        #expect(disconnectedPicker.djiState == "disconnected")
        #expect(disconnectedPicker.djiBadge == "DJI 未连接")
        #expect(disconnectedPicker.djiBadgeTone == "muted")
        #expect(disconnectedPicker.showBeanControls == false)
        #expect(disconnectedPicker.guidanceText == "插入 DJI 接收器实时收音，或插入充电仓导入离线录音")
        #expect(store.sidebar.showBeanDock == false)
        #expect(store.captureStudio.studio.selectedSource == "input:airpods")
        _ = TodayView(store: store).body
        _ = CaptureView(store: store).body
        _ = SidebarView(store: store).body
        _ = DjiDevicePopoverView(store: store).body

        // 2. DJI RX ready state: DJI wins auto priority over AirPods & Built-in mic.
        store.send(.syncAudioInputs(inputs: [
            HostAudioInputDescriptor(id: "2CA3:4015", name: "Wireless Mic Rx", transport: "usb", isDefault: true),
            HostAudioInputDescriptor(id: "builtin", name: "MacBook Pro 麦克风", transport: "built_in", isDefault: false),
            HostAudioInputDescriptor(id: "airpods", name: "AirPods Pro", transport: "bluetooth", isDefault: false)
        ]))
        #expect(store.captureStudio.studio.inputs.first(where: { $0.id == "2CA3:4015" })?.isDji == true)
        store.djiUsbConnected(productID: 0x4015)
        store.djiUsbPacket(hex: Self.makeTxPacketHex(charging: false))

        #expect(store.captureStudio.studio.selectedSource == "dji")
        #expect(store.captureStudio.studio.selectedInputId == "2CA3:4015")
        #expect(store.captureStudio.studio.selectedBadge == "DJI 专属")
        #expect(store.captureStudio.studio.canStart == true)
        #expect(store.captureStudio.studio.canIncludeSystemAudio == true)

        let readyPicker = try #require(store.today.picker)
        #expect(readyPicker.djiState == "rx_ready")
        #expect(readyPicker.djiBadge == "DJI 已就绪")
        #expect(readyPicker.djiBadgeTone == "success")
        #expect(readyPicker.djiSummary?.contains("TX1") == true)
        #expect(readyPicker.canSwitchToDji == false)
        #expect(readyPicker.guidanceText == "DJI Mic Mini 2S 已就绪，可打开下方模式开关，或按 TX 电源键独立内录后回仓导入")

        // Manual switch to Built-in exposes one-click switch back to DJI.
        store.send(.selectCaptureSource(source: "input:builtin"))
        #expect(store.today.picker?.canSwitchToDji == true)
        store.send(.selectCaptureSource(source: "auto"))

        // 3. DJI charging case mounted (TX docked): blue badge, quick-import volume id, and avoid_dji fallback.
        store.djiUsbPacket(hex: Self.makeTxPacketHex(charging: true))
        let caseDir = directory.appendingPathComponent("dji-case")
        try FileManager.default.createDirectory(at: caseDir, withIntermediateDirectories: true)
        store.djiVolumesChanged([
            HostDjiVolumeDescriptor(
                volumeId: "case-swift-1",
                label: "NO NAME",
                mountPath: caseDir.path,
                isRemovable: true,
                relativeWavPaths: ["TX_MIC001_20261206_100000/TX01_MIC001_20261206_100000_orig.wav"]
            )
        ])

        #expect(store.captureStudio.studio.selectedSource == "input:airpods")
        let mountedPicker = try #require(store.today.picker)
        #expect(mountedPicker.djiState == "case_mounted")
        #expect(mountedPicker.djiBadge == "充电仓已挂载")
        #expect(mountedPicker.djiBadgeTone == "info")
        #expect(mountedPicker.djiImportVolumeId == "case-swift-1")
        #expect(mountedPicker.djiSummary?.contains("DJI TX1") == true)
        #expect(mountedPicker.guidanceText.contains("只读导入"))
        _ = TodayView(store: store).body
        _ = CaptureView(store: store).body
        _ = SidebarView(store: store).body
        _ = DjiDevicePopoverView(store: store).body
    }

    @Test("Compatible bean section stays collapsed when unused and expands when connected, selected, or holding offline files")
    @MainActor
    func compatibleBeanCollapseAndSidebarDockPolicy() throws {
        #expect(CaptureView.shouldExpandCompatibleBean(deviceConnected: false, selectedSource: "dji", hasOfflineFiles: false) == false)
        #expect(CaptureView.shouldExpandCompatibleBean(deviceConnected: false, selectedSource: "system_default", hasOfflineFiles: false) == false)
        #expect(CaptureView.shouldExpandCompatibleBean(deviceConnected: true, selectedSource: "dji", hasOfflineFiles: false) == true)
        #expect(CaptureView.shouldExpandCompatibleBean(deviceConnected: false, selectedSource: "bean", hasOfflineFiles: false) == true)
        #expect(CaptureView.shouldExpandCompatibleBean(deviceConnected: false, selectedSource: "dji", hasOfflineFiles: true) == true)

        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }

        #expect(store.sidebar.showBeanDock == false)
        #expect(store.today.picker?.showBeanControls == false)

        var saved = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(HostSnapshot.empty)) as? [String: Any])
        saved["device"] = ["connected": false, "state": "未连接", "busy": false,
                           "files": [["id": 1, "title": "旧录音", "durationMs": 1000]]]
        let offline = try JSONDecoder().decode(HostSnapshot.self, from: JSONSerialization.data(withJSONObject: saved))
        #expect(SidebarSlice(snapshot: offline).showBeanDock == false)

        // A saved preference alone does not make the bean active.
        store.send(.selectCaptureSource(source: "bean"))
        #expect(store.today.picker?.showBeanControls == false)
        #expect(store.captureStudio.studio.selectedSource == "bean")

        // Active BLE scanning surfaces the sidebar bean dock pill cleanly.
        store.send(.deviceEvent(event: "scanning", connectionId: "scan-bean"))
        #expect(store.sidebar.showBeanDock == true)
        _ = SidebarView(store: store).body
        _ = TodayView(store: store).body
        _ = CaptureView(store: store).body
    }
}
