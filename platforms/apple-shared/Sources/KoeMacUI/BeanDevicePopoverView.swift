import SwiftUI

public struct BeanDevicePopoverView: View {
    let store: HostSessionStore

    public init(store: HostSessionStore) {
        self.store = store
    }

    public var body: some View {
        let device = store.device
        let isPhoneOwner = store.today.picker?.beanControlOwner == "phone"
        VStack(alignment: .leading, spacing: AppSpacing.md) {
            HStack(spacing: AppSpacing.sm) {
                Image(systemName: "waveform.badge.mic")
                    .foregroundStyle(AppColors.textPrimary)
                Text(device.deviceName)
                    .font(.system(size: AppFontSizes.sm, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)
                    .lineLimit(1)
                Spacer()
                KoeBadge(statusLabel(device: device, isPhoneOwner: isPhoneOwner), tint: statusTint(device: device, isPhoneOwner: isPhoneOwner))
            }

            Text(statusSubtitle(device: device, isPhoneOwner: isPhoneOwner))
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .fixedSize(horizontal: false, vertical: true)

            if device.connected && !isPhoneOwner {
                LazyVGrid(columns: [GridItem(.flexible(), spacing: AppSpacing.sm), GridItem(.flexible(), spacing: AppSpacing.sm)], spacing: AppSpacing.sm) {
                    telemetryTile(
                        label: "麦克风电量",
                        value: device.batteryPercent.map { device.charging ? "\($0)% 充电中" : "\($0)%" } ?? "—"
                    )
                    telemetryTile(
                        label: "充电仓电量",
                        value: device.boxBatteryPercent.map { device.boxCharging ? "\($0)% 充电中" : "\($0)%" } ?? "—"
                    )
                }
            }

            Toggle(isOn: Binding(
                get: { !isPhoneOwner },
                set: { useMac in
                    if useMac {
                        store.bridgeActions.requestBleScan()
                    } else {
                        store.send(.deviceRelease)
                    }
                }
            )) {
                Text(isPhoneOwner ? "手机接管" : "Mac 使用")
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(AppColors.textPrimary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .toggleStyle(.switch)
            .disabled(isPhoneOwner ? device.busy : !store.canReleaseToPhone)
            .accessibilityLabel("Mac 使用录音豆")
            .accessibilityIdentifier(KoeAccessibilityID.Device.beanMacUseToggle)
            .accessibilityValue(!isPhoneOwner ? "enabled" : "disabled")

            Divider().overlay(AppColors.border)

            HStack {
                Text("启动时自动重连")
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(AppColors.textPrimary)
                Spacer()
                Toggle("", isOn: Binding(
                    get: { device.autoConnect },
                    set: { store.send(.setBleAutoConnect(enabled: $0)) }
                ))
                .labelsHidden()
                .toggleStyle(.switch)
                .disabled(device.autoConnect && !store.canReleaseToPhone)
                .accessibilityLabel("启动时自动重连录音豆")
                .accessibilityIdentifier(KoeAccessibilityID.Device.beanAutoConnectToggle)
                .accessibilityValue(device.autoConnect ? "enabled" : "disabled")
            }
        }
        .padding(AppSpacing.lg)
        .frame(width: 344)
        .background(AppColors.surfaceElevated)
        .foregroundStyle(AppColors.textPrimary)
        .tint(AppColors.brandAccent)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Device.beanPopover)
        .accessibilityValue(isPhoneOwner ? "phone" : device.phase)
    }

    private func telemetryTile(label: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: AppSpacing.xs) {
            Text(label)
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textMuted)
            Text(value)
                .font(.system(size: AppFontSizes.xs, weight: .semibold))
                .foregroundStyle(AppColors.textPrimary)
                .monospacedDigit()
                .lineLimit(1)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
    }

    private func statusLabel(device: DeviceSnapshot, isPhoneOwner: Bool) -> String {
        if isPhoneOwner { return "手机接管" }
        return device.state
    }

    private func statusTint(device: DeviceSnapshot, isPhoneOwner: Bool) -> Color {
        if isPhoneOwner { return AppColors.textMuted }
        if device.connected { return AppColors.success }
        return device.phase == "disconnected" ? AppColors.textMuted : AppColors.warning
    }

    private func statusSubtitle(device: DeviceSnapshot, isPhoneOwner: Bool) -> String {
        if isPhoneOwner {
            return "已断开蓝牙并关闭自动重连，可直接在手机端使用 soundcore App。"
        }
        if device.connected {
            return device.transferPhase == "pulling_offline" ? "正在同步离线录音" : "已入库 \(device.files.filter(\.synced).count) / \(device.files.count) 段离线录音"
        }
        return "等待录音豆连接，连接后将自动同步离线录音。"
    }
}
