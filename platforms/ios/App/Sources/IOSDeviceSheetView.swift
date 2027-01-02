import KoeAppleCore
import SwiftUI

struct IOSDeviceSheetView: View {
    let store: HostSessionStore
    var onOpenRecord: (String) -> Void = { _ in }
    var onOpenSettings: () -> Void = {}
    @Environment(\.dismiss) private var dismiss
    @Environment(DjiStagedVolumeImporter.self) private var importer: DjiStagedVolumeImporter?
    @State private var djiExpanded: Bool? = false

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
                        isReleased ? "已让出" : (device.awaitingBeanAuthentication ? "连接未完成" : device.state),
                        tint: isReleased ? IOSColors.textMuted : (device.connected ? IOSColors.success : IOSColors.warning)
                    )
                    Spacer()
                    IOSPrimaryButton("完成", isPrimary: false, minimumHeight: 34) {
                        dismiss()
                    }
                    .accessibilityIdentifier("device-sheet-close")
                }

                IOSHostErrorBar(store: store, identifier: "device-error")
                connectionSection

                if device.connected, let guide = device.guide, guide.mode == "onboarding" {
                    IOSCard {
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Text("连接引导  \(guide.step + 1) / \(max(guide.totalSteps, 1))")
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
                            IOSPrimaryButton(guide.primaryLabel) { store.send(.deviceOnboardingNext) }
                                .accessibilityIdentifier("device-guide-next")
                        }
                    }
                }

                if device.connected {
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
                }

                if device.connected || (device.awaitingBeanAuthentication && !isReleased) {
                    HStack {
                        Text("换设备时让出连接，本机将停止自动重连。")
                            .font(IOSFonts.caption)
                            .foregroundStyle(IOSColors.textSecondary)
                        Spacer()
                        IOSPrimaryButton("让出控制权", systemImage: "arrow.right.arrow.left", isPrimary: false) {
                            store.send(.deviceRelease)
                        }
                        .disabled(!store.canReleaseToPhone)
                        .accessibilityIdentifier("device-control-release")
                    }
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

                BeanRecordingControls(device: device, send: { store.send($0) }) { id in
                    dismiss()
                    onOpenRecord(id)
                }
                .font(IOSFonts.subheadlineMedium)
                .foregroundStyle(IOSColors.textPrimary)
                .tint(IOSColors.brand)

                if device.connected {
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

                Text(RecordingGuide.bean)
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
                    .accessibilityIdentifier("bean-recording-guide")

                if device.connected || !device.files.isEmpty {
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

                        if device.files.isEmpty && !device.isReconnectingOffline {
                            Text(device.connected ? "暂未读取到离线录音。" : "连接录音豆后，在这里取回离线录音。")
                                .font(IOSFonts.caption)
                                .foregroundStyle(IOSColors.textMuted)
                        } else {
                            ForEach(device.files) { file in
                                HStack(spacing: 10) {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(file.visibleTitle)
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
                }

                if let importer {
                    Divider()
                    IOSDjiImportCard(importer: importer, expanded: $djiExpanded)
                }
            }
            .padding(.horizontal, 20)
            .padding(.top, 18)
            .padding(.bottom, 12)
        }
    }

    private var setupHint: String? {
        let settings = store.settings
        if settings.speech.engine == "cloud" {
            if !settings.provider.asrConfigured { return "云端转写尚未配置，仍可取回录音。" }
            if settings.provider.meetingAudioPolicy == "local_only" { return "音频只留本机，云端转写已关闭。可在设置中选择本机识别。" }
        }
        return settings.provider.configured ? nil : "文字整理尚未配置，仍可取回录音。"
    }

    @ViewBuilder
    private var connectionSection: some View {
        let device = store.device
        if device.isReconnectingOffline {
            ProgressView("正在重新连接录音豆…")
                .font(IOSFonts.caption)
                .tint(IOSColors.brand)
                .accessibilityIdentifier("transfer-progress")
        } else if device.connected {
            if device.showsOfflineTransfer {
                IOSOfflineTransferProgress(device: device)
            }
            if let setupHint {
                HStack {
                    Text(setupHint).font(IOSFonts.footnote)
                    Spacer()
                    Button("去设置") {
                        onOpenSettings()
                        dismiss()
                    }
                    .fixedSize()
                    .accessibilityIdentifier("device-open-settings")
                }
            }
        } else if !device.awaitingBeanAuthentication || isReleased {
            connectionGuide
        }
        if !isReleased && !device.statusDetail.isEmpty && (device.connected || device.awaitingBeanAuthentication || device.isReconnectingOffline) {
            Text(device.statusDetail)
                .font(IOSFonts.footnote)
                .foregroundStyle(IOSColors.textSecondary)
        }
    }

    private var connectionGuide: some View {
        let device = store.device
        let searching = device.phase != "disconnected" && !isReleased
        let scanGuide = device.guide?.mode == "connect_guide" ? device.guide : nil
        let interrupted = device.transferPhase == "suspended"
        let title: String = {
            if searching { return device.phase == "scanning" ? "正在查找录音豆" : "录音豆连接中" }
            if isReleased { return "用本机连接" }
            if interrupted { return "重新连接" }
            if let label = scanGuide?.primaryLabel, !label.isEmpty { return label }
            return "连接录音豆"
        }()

        return VStack(alignment: .leading, spacing: 10) {
            Text("把录音豆放入充电仓，靠近手机。")
                .font(IOSFonts.subheadlineMedium)
                .foregroundStyle(IOSColors.textPrimary)
            Text("打开蓝牙，允许 Koe 使用蓝牙。看到「已连接」后，就能取回录音。")
            IOSPrimaryButton(title, systemImage: "antenna.radiowaves.left.and.right", fillsWidth: true, minimumHeight: 44) {
                if scanGuide == nil || isReleased { store.send(.deviceOpenGuide) }
                store.bridgeActions.requestBleScan()
            }
            .disabled(searching || (device.busy && !interrupted))
            .accessibilityIdentifier(isReleased ? "device-control-acquire" : (scanGuide == nil ? "device-connect-button" : "device-guide-next"))
            Text("找不到录音豆？短按充电仓下方的按钮。若已连到 Mac，请在 Koe 的「录音豆」菜单选「切回手机」。若连到了其他手机，请在那台手机上点「让出控制权」。")
        }
        .font(IOSFonts.footnote)
        .foregroundStyle(IOSColors.textSecondary)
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
