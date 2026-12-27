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
