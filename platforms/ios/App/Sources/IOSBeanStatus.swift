import KoeAppleCore
import SwiftUI

extension DeviceSnapshot {
    var awaitingBeanAuthentication: Bool { phase == "connected" && !connected }

    func beanStatusLabel(released: Bool) -> String {
        if released { return "录音豆 已让出" }
        if connected, let batteryPercent { return "录音豆已连接 · 电量 \(batteryPercent)%" }
        if connected { return "录音豆已连接" }
        if awaitingBeanAuthentication { return "录音豆连接未完成" }
        if isReconnectingOffline { return "录音豆重连中" }
        if phase == "scanning" { return "正在查找录音豆" }
        return phase == "disconnected" ? "连接录音豆" : "录音豆 连接中"
    }

    var showsOfflineTransfer: Bool {
        connected && ((busy && transferPhase == "pulling_offline") || files.contains(where: \.downloading))
    }
}

struct IOSOfflineTransferProgress: View {
    let device: DeviceSnapshot

    private var title: String {
        guard let file = device.files.first(where: \.downloading), file.durationMs > 0 else {
            return "正在取回录音"
        }
        return "正在取回录音 · \(TimeLabel.duration(file.durationMs))"
    }

    var body: some View {
        let ratio = min(1, max(0, device.progress))
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(title)
                    .font(IOSFonts.subheadlineMedium)
                Spacer()
                Text(ratio < 0.01 ? "不足 1%" : "\(Int(ratio * 100))%")
                    .font(IOSFonts.footnote)
                    .monospacedDigit()
            }
            .foregroundStyle(IOSColors.textPrimary)
            ProgressView(value: ratio)
                .tint(IOSColors.brand)
                .accessibilityLabel(title)
                .accessibilityIdentifier("transfer-progress")
            Text("请让录音豆靠近手机。取回后可在「记录」中查看。")
                .font(IOSFonts.caption)
                .foregroundStyle(IOSColors.textSecondary)
        }
    }
}

extension DeviceSnapshot {
    var transferInterrupted: Bool {
        transferPhase == "suspended" || isReconnectingOffline || (!connected && progress > 0 && progress < 1)
    }

    func compactBeanLabel(released: Bool) -> String {
        if released { return "已让出" }
        if transferInterrupted { return isReconnectingOffline ? "正在重连" : "连接中断" }
        if connected { return batteryPercent.map { "录音豆 \($0)%" } ?? "录音豆已连接" }
        if phase == "disconnected" { return "未连接" }
        return beanStatusLabel(released: false)
    }

    var transferLabel: String {
        progress < 0.01 ? "不足 1%" : "\(Int(min(1, progress) * 100))%"
    }
}

extension DeviceFileSnapshot {
    var visibleTitle: String { recordTitle ?? displayTitle ?? title }
    var localID: String? { entryRecordId ?? recordId }

    var shortStatus: String {
        if downloading { return "正在取回" }
        if queued || queuedForTranscribe { return "已排队" }
        switch recordStage {
        case "transcribing": return "正在转成文字"
        case "needs_consent": return "待确认"
        case "summarizing": return "正在整理重点"
        case "failed": return "未完成"
        case "no_speech": return "未听到说话声"
        case "ready": return recordTitle == nil ? "已转成文字" : "已整理"
        default: return synced ? "待转写" : "在录音豆上"
        }
    }
}

enum IOSRecordingLabel {
    static func duration(_ ms: UInt64) -> String {
        let seconds = (ms / 1000) % 60
        return ms < 60_000 ? "\(seconds) 秒" : "\(ms / 60_000) 分 " + String(format: "%02d 秒", seconds)
    }

    static func time(_ seconds: UInt64) -> String {
        let date = Date(timeIntervalSince1970: Double(seconds))
        if Calendar.current.isDateInToday(date) { return "今天 " + TimeLabel.timeOfDay(seconds) }
        if Calendar.current.isDateInYesterday(date) { return "昨天 " + TimeLabel.timeOfDay(seconds) }
        return TimeLabel.date(seconds)
    }
}
