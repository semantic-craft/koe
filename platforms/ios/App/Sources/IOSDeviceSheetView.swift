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

                Text(connectionHint)
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
                if !device.connected && !isReleased && !device.isReconnectingOffline {
                    Text("将录音豆放入充电盒，靠近本机后扫描。\(RecordingGuide.pairing)")
                        .font(IOSFonts.footnote)
                        .foregroundStyle(IOSColors.textSecondary)
                }

                IOSHostErrorBar(store: store, identifier: "device-error")
                disconnectedScanButton
                    .accessibilityIdentifier("device-connect-button")

                if isReleased {
                    IOSPrimaryButton("用本机连接", systemImage: "antenna.radiowaves.left.and.right") {
                        store.send(.deviceOpenGuide)
                        store.bridgeActions.requestBleScan()
                    }
                    .disabled(device.busy)
                    .accessibilityIdentifier("device-control-acquire")
                } else if device.connected {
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

                    IOSPrimaryButton("让出控制权", systemImage: "arrow.right.arrow.left", isPrimary: false) {
                        store.send(.deviceRelease)
                    }
                    .disabled(!store.canReleaseToPhone)
                    .accessibilityIdentifier("device-control-release")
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

                    if device.isReconnectingOffline {
                        ProgressView("正在重新连接录音豆…")
                            .font(IOSFonts.caption)
                            .tint(IOSColors.brand)
                            .accessibilityIdentifier("transfer-progress")
                    } else if (device.busy && device.transferPhase == "pulling_offline") || device.files.contains(where: \.downloading) {
                        ProgressView(value: device.progress) {
                            Text("下载进度").font(IOSFonts.caption)
                        } currentValueLabel: {
                            Text(device.progress, format: .percent.precision(.fractionLength(0)))
                        }
                        .tint(IOSColors.brand)
                        .accessibilityIdentifier("transfer-progress")
                    }
                    if device.files.isEmpty && !device.isReconnectingOffline {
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
                                if file.downloading || file.queued {
                                    IOSPrimaryButton(file.downloading ? "取回中" : "等待取回", isPrimary: false, minimumHeight: 34) {}
                                        .disabled(true)
                                        .accessibilityIdentifier("device-download-\(file.fileId)")
                                        .accessibilityValue(file.downloading ? "downloading" : "queued")
                                } else if file.synced {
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
                                    IOSPrimaryButton("取回", isPrimary: false, minimumHeight: 34) {
                                        store.send(.deviceDownload(fileId: file.fileId))
                                        store.bridgeActions.flushBleOutbound()
                                    }
                                    .disabled(!device.canDownloadOfflineFile(file))
                                    .accessibilityIdentifier("device-download-\(file.fileId)")
                                    .accessibilityValue("pending")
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
                    .disabled(device.isReconnectingOffline)
                    .accessibilityIdentifier("device-guide-open")
                }
            }
            .padding(.horizontal, 20)
            .padding(.top, 18)
            .padding(.bottom, 12)
        }
    }

    var connectionHint: String {
        isReleased ? "已让出蓝牙连接。其他设备断开后，点「用本机连接」重新连接。" : store.device.statusDetail
    }

    var disconnectedScanButton: IOSPrimaryButton? {
        guard !store.device.connected, !store.device.isReconnectingOffline, !isReleased else { return nil }
        return IOSPrimaryButton("扫描录音豆", systemImage: "antenna.radiowaves.left.and.right") {
            store.bridgeActions.requestBleScan()
        }
    }

    func guidePrimaryButton(_ guide: DeviceGuideSnapshot) -> IOSPrimaryButton? {
        switch guide.mode {
        case "connect_guide":
            guard !store.device.isReconnectingOffline else { return nil }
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
}
