import AppKit
import KoeMacUI

extension KoeAppDelegate {
    func addNavigationItems(to menu: NSMenu) {
        let activeSection = store.flatMap { HostSection(rawValue: $0.navigation.section) }?.sidebarSection
        for section in HostSection.menuSections {
            let item = NSMenuItem(title: section.title, action: #selector(navigate(_:)), keyEquivalent: "")
            item.target = self
            item.representedObject = section.rawValue
            item.state = activeSection == section ? .on : .off
            menu.addItem(item)
        }
    }

    @objc private func navigate(_ item: NSMenuItem) {
        if let section = item.representedObject as? String { store?.send(.navigate(section: section)) }
        KoeWindowPresenter.presentPrimaryWorkspaceWindow()
    }

    @objc func importFromMenu() {
        KoeWindowPresenter.presentPrimaryWorkspaceWindow()
        files.importFile()
    }

    func addCaptureItems(to menu: NSMenu) {
        if let capture = store?.activeCapture {
            if capture.actions.contains(.pause) {
                addAction("暂停当前录音", #selector(pauseCurrentCapture), to: menu)
            }
            if capture.actions.contains(.resume) {
                addAction("继续当前录音", #selector(resumeCurrentCapture), to: menu)
            }
            if capture.actions.contains(.end) {
                if capture.phase == "recording" {
                    addAction("标记重点", #selector(markActiveCapture), to: menu)
                }
                addAction("结束当前录音", #selector(endCurrentCapture), to: menu)
            }
        } else {
            addAction("开始录音", #selector(startQuickNote), to: menu)
            addAction("开启全天听记", #selector(startAllDay), to: menu)
            addAction("开始会议（自动带系统音频）", #selector(startSystemAudioMeeting), to: menu)
        }
        if store?.djiSlice.volumes.contains(where: { $0.pendingCount > 0 && !$0.importing }) == true {
            addAction("导入充电仓新录音", #selector(importPendingCaseRecordings), to: menu)
        }
    }

    var hardwareStatusTitle: String {
        let picker = store?.today.picker
        let djiStatus: String? = {
            guard let dji = store?.djiSlice else { return nil }
            if !dji.volumes.isEmpty { return "DJI 充电仓已挂载" }
            guard dji.connected else { return nil }
            let summary = picker?.djiState == "rx_ready" ? picker?.djiSummary : picker?.djiBadge
            let channel: String? = switch dji.rxChannelMode {
            case "mono": "单声道"
            case "stereo": "双人立体声"
            case "quadraphonic": "四声道"
            default: nil
            }
            return [dji.deviceName ?? "DJI Mic Mini 2S", summary, channel].compactMap { $0 }.joined(separator: "  |  ")
        }()

        if let device = store?.device, device.connected {
            let beanText = [
                picker?.beanBadge ?? "录音豆 已连接",
                device.batteryPercent.map { "\($0)%" }
            ]
            .compactMap { $0 }
            .joined(separator: " ")
            if let djiStatus {
                return "\(beanText)  |  \(djiStatus)"
            }
            return beanText
        }
        if let djiStatus {
            return djiStatus
        }
        if picker?.beanControlOwner == "phone" {
            return "录音豆 · Mac 已断开"
        }
        return "本机音源"
    }

    @discardableResult
    func addAction(_ title: String, _ action: Selector, to menu: NSMenu) -> NSMenuItem {
        let item = menu.addItem(withTitle: title, action: action, keyEquivalent: "")
        item.target = self
        return item
    }

    @objc private func startSystemAudioMeeting() { store?.send(.startSystemAudioMeeting) }
    @objc private func startQuickNote() { store?.startCapture(.quickNote, stayOnPage: true) }
    @objc private func startAllDay() { store?.startCapture(.allDay, stayOnPage: true) }
    @objc private func pauseCurrentCapture() { store?.performCaptureAction(.pause) }
    @objc private func resumeCurrentCapture() { store?.performCaptureAction(.resume) }
    @objc private func markActiveCapture() { store?.send(.markActiveCapture) }
    @objc private func endCurrentCapture() { store?.performCaptureAction(.end) }
    @objc private func importPendingCaseRecordings() {
        guard let store else { return }
        store.bridgeActions.rescanDjiVolumes { [weak store] in
            guard let store else { return }
            store.reconcileMenuSlicesIfNeeded()
            for volume in store.djiSlice.volumes where volume.pendingCount > 0 && !volume.importing {
                store.send(.djiAction(action: .importVolume, volumeId: volume.volumeId))
            }
        }
    }
}
