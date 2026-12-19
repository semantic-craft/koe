import AppKit
import SwiftUI

public struct ProductAssetImage: View {
    public let name: String
    public let size: CGFloat

    public init(name: String, size: CGFloat = 220) {
        self.name = name
        self.size = size
    }

    public static func resolveImageURL(named name: String) -> URL? {
        for ext in ["webp", "png"] {
            if let url = Bundle.main.url(forResource: name, withExtension: ext, subdirectory: "product") {
                return url
            }
            if let url = Bundle.main.url(forResource: name, withExtension: ext) {
                return url
            }
        }
        var dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        for _ in 0..<8 {
            for ext in ["webp", "png"] {
                let candidate = dir.appendingPathComponent("assets/product/\(name).\(ext)")
                if FileManager.default.fileExists(atPath: candidate.path) {
                    return candidate
                }
            }
            let parent = dir.deletingLastPathComponent()
            if parent.path == dir.path { break }
            dir = parent
        }
        let cwd = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        for ext in ["webp", "png"] {
            let candidate = cwd.appendingPathComponent("assets/product/\(name).\(ext)")
            if FileManager.default.fileExists(atPath: candidate.path) {
                return candidate
            }
        }
        return nil
    }

    @MainActor
    private static var imageCache: [String: NSImage] = [:]

    @MainActor
    private static func loadCachedImage(named name: String) -> NSImage? {
        if let cached = imageCache[name] {
            return cached
        }
        guard let url = resolveImageURL(named: name), let loaded = NSImage(contentsOf: url) else {
            return nil
        }
        imageCache[name] = loaded
        return loaded
    }

    public var body: some View {
        Group {
            if let nsImage = Self.loadCachedImage(named: name) {
                Image(nsImage: nsImage)
                    .resizable()
                    .interpolation(.high)
                    .scaledToFit()
            } else {
                Image(systemName: "waveform.badge.mic")
                    .font(.system(size: AppFontSizes.lg))
                    .foregroundStyle(AppColors.accent)
            }
        }
        .frame(width: size, height: size)
    }
}

struct PulsingRingIndicator: View {
    var body: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 30.0)) { context in
            let progress = (context.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 1.4)) / 1.4
            let ringSize = 18.0 + 32.0 * progress
            ZStack {
                Circle()
                    .stroke(AppColors.brandLive.opacity(0.9 * (1.0 - progress)), lineWidth: 2.5)
                    .frame(width: ringSize, height: ringSize)
                Circle()
                    .fill(AppColors.brandLive.opacity(0.26))
                    .frame(width: 24, height: 24)
                Circle()
                    .fill(AppColors.brandLive)
                    .frame(width: 10, height: 10)
            }
            .frame(width: 52, height: 52)
        }
    }
}

public struct ConnectGuideSheet: View {
    public let store: HostSessionStore

    public init(store: HostSessionStore) {
        self.store = store
    }

    private var device: DeviceSnapshot {
        store.device
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            if let guide = device.guide {
                if guide.mode == "onboarding" {
                    onboardingContent(guide)
                } else {
                    connectGuideContent(guide)
                }
            }
        }
        .padding(AppSpacing.page)
        .frame(width: 520)
        .background(AppColors.surfaceElevated, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
        .shadow(color: Color.black.opacity(0.28), radius: 20, x: 0, y: 10)
        .foregroundStyle(AppColors.textPrimary)
        .tint(AppColors.brandAccent)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Device.connectGuideSheet)
    }

    private func connectGuideContent(_ guide: DeviceGuideSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(guide.title)
                        .font(.system(size: AppFontSizes.lg, weight: .semibold))
                    Text(guide.subtitle)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textSecondary)
                }
                Spacer()
                KoeBadge(device.state, tint: statusTint)
            }

            HStack {
                Spacer()
                visualStage(imageName: guide.imageName, highlightTarget: guide.highlightTarget)
                Spacer()
            }
            .padding(.vertical, 6)
            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))

            VStack(alignment: .leading, spacing: 10) {
                instructionRow(step: "1", text: "确认 Mac 蓝牙已开启，其他设备已断开连接。")
                instructionRow(step: "2", text: "如指示灯闪烁提示配对，按一下充电盒按钮确认。")
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.control))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control).stroke(AppColors.border))

            HStack(spacing: 10) {
                Circle()
                    .fill(statusTint)
                    .frame(width: 8, height: 8)
                Text(device.statusDetail)
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textSecondary)
                Spacer()
            }

            HStack(spacing: 10) {
                KoeActionButton("稍后连接") {
                    store.send(.deviceCloseGuide)
                }
                .accessibilityIdentifier(KoeAccessibilityID.Device.connectGuideLaterButton)
                Spacer()
                KoeActionButton(
                    guide.primaryLabel,
                    systemImage: "antenna.radiowaves.left.and.right",
                    isPrimary: true
                ) {
                    store.bridgeActions.requestBleScan()
                }
                .accessibilityIdentifier(KoeAccessibilityID.Device.connectGuidePrimaryButton)
            }
        }
    }

    private func onboardingContent(_ guide: DeviceGuideSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack {
                VStack(alignment: .leading, spacing: 6) {
                    Text(guide.title)
                        .font(.system(size: AppFontSizes.lg, weight: .semibold))
                    Text(guide.subtitle)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textSecondary)
                }
                Spacer()
                KoeBadge("\(guide.step + 1) / \(max(guide.totalSteps, 1))", tint: AppColors.accent)
            }

            if guide.step == 0 {
                HStack(spacing: 14) {
                    batteryCard(
                        title: "麦克风",
                        imageName: "guide_connect_device",
                        percent: device.batteryPercent,
                        charging: device.charging
                    )
                    batteryCard(
                        title: "充电仓",
                        imageName: "guide_connect_case",
                        percent: device.boxBatteryPercent,
                        charging: device.boxCharging
                    )
                }
            } else {
                HStack {
                    Spacer()
                    visualStage(imageName: guide.imageName, highlightTarget: guide.highlightTarget)
                    Spacer()
                }
                .padding(.vertical, 10)
                .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
                .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
            }

            HStack(spacing: 8) {
                ForEach(0..<max(guide.totalSteps, 1), id: \.self) { index in
                    Capsule()
                        .fill(index == guide.step ? AppColors.accent : AppColors.border)
                        .frame(width: index == guide.step ? 22 : 8, height: 6)
                }
                Spacer()
                KoeActionButton("跳过引导") {
                    store.send(.deviceCloseGuide)
                }
                .accessibilityIdentifier(KoeAccessibilityID.Device.onboardingSkipButton)
                KoeActionButton(guide.primaryLabel, isPrimary: true) {
                    store.send(.deviceOnboardingNext)
                }
                .accessibilityIdentifier(KoeAccessibilityID.Device.onboardingNextButton)
            }
        }
    }

    private func visualStage(imageName: String, highlightTarget: String) -> some View {
        let stageSize: CGFloat = 220
        return ZStack(alignment: .topLeading) {
            ProductAssetImage(name: imageName, size: stageSize)
            if let point = highlightPoint(for: highlightTarget, size: stageSize) {
                PulsingRingIndicator()
                    .position(x: point.x, y: point.y)
            }
        }
        .frame(width: stageSize, height: stageSize)
    }

    private func highlightPoint(for target: String, size: CGFloat) -> CGPoint? {
        switch target {
        case "case_button":
            return CGPoint(x: size * 0.25, y: size * 0.80)
        case "record_button":
            return CGPoint(x: size * 0.765, y: size * 0.59)
        case "center":
            return CGPoint(x: size * 0.50, y: size * 0.50)
        default:
            return nil
        }
    }

    private func instructionRow(step: String, text: String) -> some View {
        HStack(spacing: 10) {
            Text(step)
                .font(.system(size: AppFontSizes.xs, weight: .semibold))
                .foregroundStyle(AppColors.onAccent)
                .frame(width: 20, height: 20)
                .background(AppColors.accent, in: Circle())
            Text(text)
                .font(.system(size: AppFontSizes.sm))
                .foregroundStyle(AppColors.textPrimary)
        }
    }

    private func batteryCard(title: String, imageName: String, percent: Int?, charging: Bool) -> some View {
        let clamped = percent.map { max(0, min($0, 100)) }
        return VStack(spacing: 12) {
            ProductAssetImage(name: imageName, size: 104)
            HStack {
                Text(title)
                    .font(.system(size: AppFontSizes.sm, weight: .medium))
                Spacer()
                if let clamped {
                    Text(charging ? "\(clamped)% 充电中" : "\(clamped)%")
                        .font(.system(size: AppFontSizes.xs, weight: .medium))
                        .foregroundStyle(clamped <= 20 ? AppColors.warning : AppColors.success)
                } else {
                    Text("电量未知")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                }
            }
            if let clamped {
                ProgressView(value: Double(clamped), total: 100.0)
                    .tint(clamped <= 20 ? AppColors.warning : AppColors.success)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
    }

    private var statusTint: Color {
        if device.connected { return AppColors.success }
        switch device.phase {
        case "scanning", "connecting", "handshaking":
            return AppColors.warning
        default:
            return AppColors.textMuted
        }
    }
}
