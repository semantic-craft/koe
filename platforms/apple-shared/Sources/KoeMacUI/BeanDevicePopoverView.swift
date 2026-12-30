import KoeAppleCore
import SwiftUI

public struct BeanDevicePopoverView: View {
    @Environment(\.dismiss) private var dismiss
    let store: HostSessionStore

    public init(store: HostSessionStore) {
        self.store = store
    }

    public var body: some View {
        let device = store.device
        let released = store.today.beanControlState == "released"
        VStack(alignment: .leading, spacing: AppSpacing.md) {
            HStack(spacing: AppSpacing.sm) {
                Image(systemName: "waveform.badge.mic")
                    .foregroundStyle(AppColors.textPrimary)
                Text(device.deviceName)
                    .font(.system(size: AppFontSizes.sm, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)
                    .lineLimit(1)
                Spacer()
                KoeBadge(statusLabel(device: device, released: released), tint: statusTint(device: device, released: released))
            }

            Text(RecordingGuide.bean)
                .font(.system(size: AppFontSizes.sm))
                .fixedSize(horizontal: false, vertical: true)

            Text(statusSubtitle(device: device, released: released))
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .fixedSize(horizontal: false, vertical: true)

            if device.connected && !released {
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

            HStack(spacing: AppSpacing.sm) {
                if device.connected {
                    if store.today.picker?.canSwitchToBean == true {
                        KoeActionButton("用录音豆收音", systemImage: "mic", isPrimary: true) {
                            store.send(.selectCaptureSource(source: "bean"))
                            dismiss()
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.Device.beanSelectButton)
                    }
                    KoeActionButton("查看离线录音", systemImage: "folder") {
                        dismiss()
                        store.send(.navigate(section: "capture"))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.Device.beanFilesButton)
                } else if store.today.picker?.canConnectBean ?? true {
                    KoeActionButton("扫描录音豆", systemImage: "antenna.radiowaves.left.and.right", isPrimary: true) {
                        dismiss()
                        store.send(.deviceOpenGuide)
                        store.bridgeActions.requestBleScan()
                    }
                    .disabled(device.busy)
                    .accessibilityIdentifier(KoeAccessibilityID.Device.beanConnectButton)
                }
            }

            Toggle(isOn: Binding(
                get: { !released },
                set: { useMac in
                    if useMac {
                        store.bridgeActions.requestBleScan()
                    } else {
                        store.send(.deviceRelease)
                    }
                }
            )) {
                Text("Mac 使用录音豆")
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(AppColors.textPrimary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .toggleStyle(.switch)
            .disabled(released ? device.busy : !store.canReleaseToPhone)
            .accessibilityLabel("Mac 使用录音豆")
            .accessibilityIdentifier(KoeAccessibilityID.Device.beanMacUseToggle)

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
            }

            BeanRecordingControls(device: device, send: { store.send($0) }) { id in
                dismiss()
                store.send(.selectRecord(recordId: id))
            }
            .font(.system(size: AppFontSizes.xs, weight: .medium))
        }
        .padding(AppSpacing.lg)
        .frame(width: 344)
        .background(AppColors.surfaceElevated)
        .foregroundStyle(AppColors.textPrimary)
        .tint(AppColors.brandAccent)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Device.beanPopover)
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

    private func statusLabel(device: DeviceSnapshot, released: Bool) -> String {
        if released { return "Mac 已断开" }
        return device.state
    }

    private func statusTint(device: DeviceSnapshot, released: Bool) -> Color {
        if released { return AppColors.textMuted }
        if device.connected { return AppColors.success }
        return device.phase == "disconnected" ? AppColors.textMuted : AppColors.warning
    }

    private func statusSubtitle(device: DeviceSnapshot, released: Bool) -> String {
        if released {
            return "在 iPhone 的「今天」打开「安克录音豆」。若显示「已让出」，点「用本机连接」，否则点「扫描录音豆」。"
        }
        if device.connected {
            if device.transferPhase == "pulling_offline" { return "正在取回离线录音" }
            if device.files.isEmpty { return "暂无离线录音。可在「查看离线录音」中刷新列表。" }
            return "已入库 \(device.files.filter(\.synced).count) / \(device.files.count) 段离线录音"
        }
        return "请靠近 Mac 并打开蓝牙。若手机正在连接，请先让出控制权。"
    }
}
