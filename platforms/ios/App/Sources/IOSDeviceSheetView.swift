import KoeAppleCore
import SwiftUI

struct IOSDeviceSheetView: View {
    let store: HostSessionStore
    var onOpenRecord: (String) -> Void = { _ in }
    @Environment(\.dismiss) private var dismiss

    private var isReleased: Bool { store.today.beanControlState == "released" }

    var body: some View {
        let device = store.device

        IOSContentHuggingSheet(minHeight: 340, maxHeight: 680) {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 10) {
                    Image(systemName: "waveform.badge.mic")
                        .font(IOSFonts.headline)
                        .foregroundStyle(IOSColors.brand)
                    Text(device.deviceName)
                        .font(IOSFonts.headline)
                        .foregroundStyle(IOSColors.textPrimary)
                        .lineLimit(1)
                    IOSBadge(
                        isReleased ? "已让出" : device.state,
                        tint: isReleased ? IOSColors.textMuted : (device.connected ? IOSColors.success : IOSColors.warning)
                    )
                    Spacer()
                    IOSPrimaryButton("完成", isPrimary: false, minimumHeight: 34) {
                        dismiss()
                    }
                    .accessibilityIdentifier("device-sheet-close")
                }

                Text(RecordingGuide.bean)
                    .font(IOSFonts.subheadline)
                    .foregroundStyle(IOSColors.textPrimary)
                    .accessibilityIdentifier("bean-recording-guide")

                Text(device.statusDetail)
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)

                IOSHostErrorBar(store: store, identifier: "device-error")
                disconnectedScanButton
                    .accessibilityIdentifier("device-connect-button")

                LazyVGrid(
                    columns: [
                        GridItem(.flexible(), spacing: 10, alignment: .top),
                        GridItem(.flexible(), spacing: 10, alignment: .top),
                    ],
                    spacing: 10
                ) {
                    telemetryTile(
                        label: "录音豆电量",
                        value: device.batteryPercent.map { device.charging ? "\($0)% 充电中" : "\($0)%" } ?? "—"
                    )
                    telemetryTile(
                        label: "充电仓电量",
                        value: device.boxBatteryPercent.map { device.boxCharging ? "\($0)% 充电中" : "\($0)%" } ?? "—"
                    )
                    telemetryTile(
                        label: "固件版本",
                        value: device.firmwareVersion.isEmpty ? "—" : device.firmwareVersion
                    )
                    telemetryTile(
                        label: "设备存储",
                        value: device.storageLabel, ratio: device.storageUsedRatio
                    )
                }

                VStack(alignment: .leading, spacing: 8) {
                    Text("蓝牙控制权")
                        .font(IOSFonts.captionSemibold)
                        .foregroundStyle(IOSColors.textPrimary)
                    HStack(spacing: 4) {
                        controlButton(
                            title: "用本机连接",
                            active: !isReleased
                        ) {
                            if isReleased {
                                store.send(.deviceOpenGuide)
                                store.bridgeActions.requestBleScan()
                            }
                        }
                        .disabled(device.busy)
                        .accessibilityIdentifier("device-control-acquire")

                        controlButton(
                            title: "让出控制权",
                            active: isReleased
                        ) {
                            if !isReleased {
                                store.send(.deviceRelease)
                            }
                        }
                        .disabled(isReleased || !store.canReleaseToPhone)
                        .accessibilityIdentifier("device-control-release")
                    }
                    .padding(4)
                    .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
                    .overlay(
                        RoundedRectangle(cornerRadius: IOSRadii.control)
                            .stroke(IOSColors.border, lineWidth: 1)
                    )
                }

                Toggle(
                    "启动时自动连接录音豆",
                    isOn: Binding(
                        get: { device.autoConnect },
                        set: { store.send(.setBleAutoConnect(enabled: $0)) }
                    )
                )
                .tint(IOSColors.brand)
                .font(IOSFonts.subheadlineMedium)
                .foregroundStyle(IOSColors.textPrimary)

                if let guide = device.guide {
                    IOSCard {
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Text(guide.mode == "onboarding"
                                    ? "连接引导  \(guide.step + 1) / \(max(guide.totalSteps, 1))"
                                    : "连接引导")
                                    .font(.system(size: AppFontSizes.xs, weight: .semibold))
                                    .foregroundStyle(IOSColors.textMuted)
                                Spacer()
                                IOSPrimaryButton("关闭引导", isPrimary: false) {
                                    store.send(.deviceCloseGuide)
                                }
                                .accessibilityIdentifier("device-guide-close")
                            }
                            Text(guide.title)
                                .accessibilityIdentifier("device-guide-title")
                                .font(.system(size: AppFontSizes.sm, weight: .semibold))
                                .foregroundStyle(IOSColors.textPrimary)
                            Text(guide.subtitle)
                                .font(.system(size: AppFontSizes.xs))
                                .foregroundStyle(IOSColors.textSecondary)
                            guidePrimaryButton(guide)
                            .accessibilityIdentifier("device-guide-next")
                        }
                    }
                }

                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("离线录音文件 (\(device.files.count))")
                            .font(.system(size: AppFontSizes.xs, weight: .semibold))
                            .foregroundStyle(IOSColors.textPrimary)
                        Spacer()
                        if !device.files.isEmpty {
                            IOSPrimaryButton("全部取回", isPrimary: false) {
                                store.send(.deviceDownloadAll)
                            }
                            .disabled(device.busy || !device.connected)
                        }
                    }

                    if (device.busy && device.transferPhase == "pulling_offline") || device.files.contains(where: \.downloading) {
                        ProgressView(value: device.progress) {
                            Text("下载进度").font(IOSFonts.caption)
                        } currentValueLabel: {
                            Text(device.progress, format: .percent.precision(.fractionLength(0)))
                        }
                        .tint(IOSColors.brand)
                        .accessibilityIdentifier("transfer-progress")
                    }
                    if device.files.isEmpty {
                        Text(device.connected ? "暂未读取到离线录音。" : "连接录音豆后，在这里取回离线录音。")
                            .font(IOSFonts.caption)
                            .foregroundStyle(IOSColors.textMuted)
                    } else {
                        ForEach(device.files) { file in
                            HStack(spacing: 10) {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(file.title)
                                        .font(IOSFonts.footnoteMedium)
                                        .foregroundStyle(IOSColors.textPrimary)
                                        .lineLimit(1)
                                    Text(TimeLabel.duration(file.durationMs))
                                        .font(IOSFonts.caption)
                                        .foregroundStyle(IOSColors.textMuted)
                                        .monospacedDigit()
                                }
                                Spacer()
                                if file.synced {
                                    if let id = file.recordId, !id.isEmpty {
                                        IOSInlineTextButton("查看记录") {
                                            dismiss()
                                            onOpenRecord(id)
                                        }
                                        .accessibilityIdentifier("device-open-record-\(id)")
                                    } else {
                                        IOSBadge("已取回", tint: IOSColors.success)
                                    }
                                } else {
                                    IOSPrimaryButton(file.downloading ? "取回中" : "取回", isPrimary: false, minimumHeight: 34) {
                                        store.send(.deviceDownload(fileId: file.fileId))
                                    }
                                    .disabled(file.downloading || device.busy || !device.connected)
                                }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
                        }
                    }
                }

                HStack(spacing: 8) {
                    IOSPrimaryButton("刷新状态", systemImage: "arrow.clockwise", isPrimary: false) {
                        store.send(.deviceRefresh)
                        store.bridgeActions.flushBleOutbound()
                    }
                    .disabled(device.busy)

                    IOSPrimaryButton("连接引导", systemImage: "questionmark.circle", isPrimary: false) {
                        store.send(.deviceOpenGuide)
                    }
                    .accessibilityIdentifier("device-guide-open")
                }
            }
            .padding(.horizontal, 20)
            .padding(.top, 18)
            .padding(.bottom, 12)
        }
    }

    var disconnectedScanButton: IOSPrimaryButton? {
        guard !store.device.connected, !isReleased else { return nil }
        return IOSPrimaryButton("扫描录音豆", systemImage: "antenna.radiowaves.left.and.right") {
            store.bridgeActions.requestBleScan()
        }
    }

    func guidePrimaryButton(_ guide: DeviceGuideSnapshot) -> IOSPrimaryButton? {
        switch guide.mode {
        case "connect_guide":
            return IOSPrimaryButton(guide.primaryLabel) { store.bridgeActions.requestBleScan() }
        case "onboarding":
            return IOSPrimaryButton(guide.primaryLabel) { store.send(.deviceOnboardingNext) }
        default:
            return nil
        }
    }

    private func telemetryTile(label: String, value: String, ratio: Double? = nil) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(label)
                .font(IOSFonts.caption)
                .foregroundStyle(IOSColors.textMuted)
            Text(value)
                .font(IOSFonts.subheadlineSemibold)
                .foregroundStyle(IOSColors.textPrimary)
                .monospacedDigit()
                .lineLimit(1)
            if let ratio {
                ProgressView(value: ratio)
                    .tint(IOSColors.brand)
                    .accessibilityLabel("存储占用")
                    .accessibilityIdentifier("storage-progress")
            }
            Spacer(minLength: 0)
        }
        .padding(12)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
    }

    private func controlButton(title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(active ? IOSFonts.footnoteSemibold : IOSFonts.footnoteMedium)
                .foregroundStyle(active ? IOSColors.onAccent : IOSColors.textSecondary)
                .frame(maxWidth: .infinity)
                .frame(minHeight: 38)
                .background(
                    active ? IOSColors.accent : Color.clear,
                    in: RoundedRectangle(cornerRadius: IOSRadii.controlInner)
                )
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}
