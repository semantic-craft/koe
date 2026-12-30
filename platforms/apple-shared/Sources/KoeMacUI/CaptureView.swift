import KoeAppleCore
import SwiftUI

public struct CaptureView: View {
    let store: HostSessionStore
    @State private var showSecondaryDji = false

    public init(store: HostSessionStore) { self.store = store }

    private var device: DeviceSnapshot { store.device }
    private var dji: DjiSnapshot { store.djiSlice }
    private var capture: CaptureStudioSnapshot { store.captureStudio.studio }
    private var isRecordingLocked: Bool { store.captureStudio.isRecordingLocked }

    static func shouldExpandSecondaryDji(
        djiConnected: Bool,
        selectedSource: String,
        hasMountedVolumes: Bool
    ) -> Bool {
        djiConnected || selectedSource == "dji" || hasMountedVolumes
    }

    private var shouldAutoExpandDji: Bool {
        Self.shouldExpandSecondaryDji(
            djiConnected: dji.connected,
            selectedSource: capture.selectedSource,
            hasMountedVolumes: !dji.volumes.isEmpty
        )
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 24) {
            primaryBeanSectionCard
            sourceSelectionDeck
            secondaryDjiSectionCard
            localAudioStorageCard
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Capture.settingsContainer)
        .onAppear {
            showSecondaryDji = shouldAutoExpandDji
        }
        .onChange(of: shouldAutoExpandDji) { _, shouldExpand in
            showSecondaryDji = shouldExpand
        }
    }

    private var sourceSelectionDeck: some View {
        let isAuto = capture.selectionMode == "auto"
        let macInputs = capture.inputs.filter { !$0.isDji }
        return KoeCard {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 5) {
                        HStack(spacing: 8) {
                            Text("当前生效音源").font(.system(size: AppFontSizes.xs)).foregroundStyle(AppColors.textMuted)
                            Button { store.send(.selectCaptureSource(source: "auto")) } label: {
                                HStack(spacing: 4) {
                                    Image(systemName: isAuto ? "checkmark.circle.fill" : "circle")
                                    Text("自动优先")
                                }
                                .font(.system(size: AppFontSizes.xs, weight: .medium))
                                .foregroundStyle(isAuto ? AppColors.accent : AppColors.textSecondary)
                                .padding(.horizontal, 8).padding(.vertical, 3)
                                .background(isAuto ? AppColors.accentSoft : AppColors.bgSubtle, in: Capsule())
                                .overlay(Capsule().stroke((isAuto ? AppColors.accent : AppColors.border).opacity(0.8), lineWidth: 0.5))
                                .contentShape(Rectangle())
                            }.buttonStyle(.plain)
                            .focusEffectDisabled()
                            .disabled(isRecordingLocked)
                            .accessibilityIdentifier(KoeAccessibilityID.Capture.autoPriorityButton)
                            .accessibilityValue(isAuto ? "selected" : "unselected")
                        }
                        HStack(spacing: 8) {
                            Text(capture.selectedLabel).font(.system(size: AppFontSizes.md, weight: .semibold))
                            Text(isAuto ? "\(capture.selectedBadge) · 自动优先" : "\(capture.selectedBadge) · 手动指定")
                                .font(.system(size: AppFontSizes.xs))
                                .foregroundStyle(AppColors.textSecondary)
                        }
                    }
                    Spacer()
                    Text("自动优先级：Soundcore Work 录音豆 > DJI Mic Mini 2S > 蓝牙/USB 与本机麦克风。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                        .multilineTextAlignment(.trailing)
                        .frame(maxWidth: 280, alignment: .trailing)
                }
                KoeHairlineDivider()
                VStack(alignment: .leading, spacing: 10) {
                    HStack(spacing: 6) {
                        Text("Mac 蓝牙、USB 与本机麦克风").font(.system(size: AppFontSizes.xs, weight: .medium)).foregroundStyle(AppColors.textSecondary)
                        Text("· 支持双路采集系统音频").font(.system(size: AppFontSizes.xs)).foregroundStyle(AppColors.textMuted)
                    }
                    if capture.inputs.isEmpty {
                        fallbackSystemDefaultCard
                    } else if macInputs.isEmpty {
                        Text("当前未检测到其他蓝牙、USB 或本机麦克风；可连接录音豆或接入其他麦克风。")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                    } else {
                        ForEach(macInputs) { input in macInputCard(input) }
                    }
                }
                VStack(alignment: .leading, spacing: 10) {
                    Text("系统音频采集").font(.system(size: AppFontSizes.xs)).foregroundStyle(AppColors.textMuted)
                    systemAudioToggle
                }
            }
        }
    }

    private var djiSourceCard: some View {
        let selected = capture.selectedSource == "dji"
        let description: String = if !dji.volumes.isEmpty {
            "充电仓已连接。请在下方检查导入结果，或点「导入新录音」。"
        } else if store.today.picker?.djiState == "rx_ready" {
            "选择接收器作为 Mac 音源后，回到「今天」开始录音。"
        } else if dji.connected {
            "已接入接收器。请开启发射器，等 Mac 识别出 USB 音频输入。"
        } else {
            "插入 DJI 接收器实时收音，或插入充电仓导入离线录音。"
        }
        return Button { store.send(.selectCaptureSource(source: "dji")) } label: {
            HStack(spacing: 12) {
                Image(systemName: "mic.badge.plus").foregroundStyle(selected ? AppColors.accent : AppColors.textSecondary)
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 8) {
                        Text(dji.displayName).font(.system(size: AppFontSizes.sm, weight: .medium))
                        KoeBadge("DJI 专属", tint: AppColors.accent)
                        KoeBadge(store.today.picker?.djiBadge ?? dji.displayStatus, tint: dji.statusColor(store.today.picker))
                    }
                    Text(description)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                }
                Spacer()
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? AppColors.accent : AppColors.textMuted)
            }
            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
            .background(selected ? AppColors.accentSoft : AppColors.bgSubtle.opacity(0.65), in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous).stroke((selected ? AppColors.accent.opacity(0.45) : AppColors.border).opacity(0.85), lineWidth: 0.5))
            .contentShape(Rectangle())
        }.buttonStyle(.plain)
        .focusEffectDisabled()
        .disabled(isRecordingLocked)
        .accessibilityIdentifier(KoeAccessibilityID.Capture.djiSourceCard)
        .accessibilityValue(selected ? "selected" : "unselected")
    }

    private var systemAudioToggle: some View {
        let on = capture.includeSystemAudio
        let available = capture.canIncludeSystemAudio
        return HStack(spacing: 8) {
            Button { store.send(.setCaptureSystemAudio(enabled: !on)) } label: {
                HStack(spacing: 10) {
                    Image(systemName: "speaker.wave.2")
                        .foregroundStyle(on && available ? AppColors.accent : AppColors.textSecondary)
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 8) {
                            Text("同时采集系统音频").font(.system(size: AppFontSizes.sm, weight: .medium))
                            if !available {
                                KoeBadge("录音豆模式仅录麦克风", tint: AppColors.textMuted)
                            }
                        }
                        Text("使用 DJI 或 Mac 麦克风进行随心闪记或实时纪要时，同步录制远端会议声音（不含 Koe 自身播放）。")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                    }
                    Spacer()
                    Image(systemName: on && available ? "checkmark.circle.fill" : "circle")
                        .foregroundStyle(on && available ? AppColors.accent : AppColors.textMuted)
                }
                .padding(12).frame(maxWidth: .infinity, alignment: .leading)
                .background(on && available ? AppColors.accentSoft : AppColors.bgSubtle.opacity(0.65), in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous).stroke((on && available ? AppColors.accent.opacity(0.45) : AppColors.border).opacity(0.85), lineWidth: 0.5))
                .opacity(available ? 1.0 : 0.72)
                .contentShape(Rectangle())
            }.buttonStyle(.plain)
            .focusEffectDisabled()
            .disabled(isRecordingLocked || !available)
            .accessibilityLabel("同时采集系统音频")
            .accessibilityIdentifier(KoeAccessibilityID.Capture.systemAudioToggle)
            .accessibilityValue(on ? "enabled" : "disabled")
            InfoTip("全天听记和录音豆只录麦克风。DJI 接收器与 Mac 麦克风均支持双路采集系统音频；任一路失败会标记采集不完整并保留另一路。")
        }
    }

    private var primaryBeanSectionCard: some View {
        let batteryBadge = device.connected
            ? [device.batteryPercent.map { "\($0)%" }, device.boxBatteryPercent.map { "仓 \($0)%" }]
                .compactMap { $0 }
                .joined(separator: " ")
            : ""
        return KoeCard {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 8) {
                    Label("安克录音豆 · Soundcore Work", systemImage: "waveform.badge.mic")
                        .font(.system(size: AppFontSizes.md, weight: .medium))
                        .foregroundStyle(AppColors.textPrimary)
                    if device.connected {
                        Circle().fill(AppColors.success).frame(width: 6, height: 6)
                        Text(device.state)
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.success)
                    }
                    if !batteryBadge.isEmpty {
                        Text(batteryBadge)
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textSecondary)
                            .monospacedDigit()
                    }
                    if !device.files.isEmpty {
                        Text("\(device.files.count) 条离线文件")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                            .monospacedDigit()
                    }
                    Spacer()
                }
                beanSourceCard
                KoeHairlineDivider()
                offlineFilesSection
            }
        }
    }

    private var secondaryDjiSectionCard: some View {
        KoeCard {
            DisclosureGroup(isExpanded: $showSecondaryDji) {
                VStack(alignment: .leading, spacing: 12) {
                    djiSourceCard
                    DjiDeviceDetails(store: store, dji: dji, showHeader: false)
                        .padding(AppSpacing.md)
                        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
                }
                .padding(.top, 12)
            } label: {
                HStack(spacing: 8) {
                    Label("大疆 · DJI Mic Mini 2S", systemImage: "mic.badge.plus")
                        .font(.system(size: AppFontSizes.md, weight: .medium))
                        .foregroundStyle(AppColors.textPrimary)
                    KoeBadge(store.today.picker?.djiBadge ?? dji.displayStatus, tint: dji.statusColor(store.today.picker))
                    if !dji.volumes.isEmpty {
                        let pending = dji.volumes.reduce(0) { $0 + $1.pendingCount }
                        if pending > 0 {
                            KoeBadge("\(pending) 段待导入", tint: AppColors.info)
                        }
                    }
                    Spacer()
                }
                .contentShape(Rectangle())
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier(KoeAccessibilityID.Capture.djiDisclosure)
            }
        }
    }

    private var beanSourceCard: some View {
        let selected = capture.selectedSource == "bean"
        return Button { store.send(.selectCaptureSource(source: "bean")) } label: {
            HStack(spacing: 12) {
                Image(systemName: "waveform.badge.mic").foregroundStyle(selected ? AppColors.accent : AppColors.textSecondary)
                VStack(alignment: .leading, spacing: 3) {
                    Text(device.deviceName).font(.system(size: AppFontSizes.sm, weight: .medium)).foregroundStyle(AppColors.textPrimary)
                    Text(RecordingGuide.bean)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                }
                Spacer()
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? AppColors.accent : AppColors.textMuted)
            }
            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
            .background(selected ? AppColors.accentSoft : AppColors.bgSubtle.opacity(0.65), in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous).stroke((selected ? AppColors.accent.opacity(0.45) : AppColors.border).opacity(0.85), lineWidth: 0.5))
            .contentShape(Rectangle())
        }.buttonStyle(.plain)
        .focusEffectDisabled()
        .disabled(isRecordingLocked)
        .accessibilityIdentifier(KoeAccessibilityID.Capture.beanSourceCard)
        .accessibilityValue(selected ? "selected" : "unselected")
    }

    private func macInputCard(_ input: AudioInputSnapshot) -> some View {
        let selected = capture.selectedSource == input.sourceKey
            || (capture.selectedSource == "system_default" && input.isDefault)
        let iconName = switch input.transport {
        case "bluetooth": "headphones"
        case "usb": "cable.connector"
        case "built_in": "laptopcomputer"
        default: "mic"
        }
        return Button { store.send(.selectCaptureSource(source: input.sourceKey)) } label: {
            HStack(spacing: 10) {
                Image(systemName: iconName).foregroundStyle(selected ? AppColors.accent : AppColors.textSecondary)
                Text(input.name).font(.system(size: AppFontSizes.sm, weight: .medium)).foregroundStyle(AppColors.textPrimary)
                Text(input.isDefault ? "\(input.badge) · 系统默认" : input.badge)
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
                Spacer()
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? AppColors.accent : AppColors.textMuted)
            }
            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
            .background(selected ? AppColors.accentSoft : AppColors.bgSubtle.opacity(0.65), in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous).stroke((selected ? AppColors.accent.opacity(0.45) : AppColors.border).opacity(0.85), lineWidth: 0.5))
            .contentShape(Rectangle())
        }.buttonStyle(.plain)
        .focusEffectDisabled()
        .disabled(isRecordingLocked)
        .accessibilityIdentifier(KoeAccessibilityID.Capture.macInputCard(input.sourceKey))
        .accessibilityValue(selected ? "selected" : "unselected")
    }

    private var fallbackSystemDefaultCard: some View {
        let selected = capture.selectedSource == "system_default"
        return Button { store.send(.selectCaptureSource(source: "system_default")) } label: {
            HStack(spacing: 10) {
                Image(systemName: "mic").foregroundStyle(selected ? AppColors.accent : AppColors.textSecondary)
                Text("系统默认麦克风").font(.system(size: AppFontSizes.sm, weight: .medium))
                KoeBadge("系统默认", tint: AppColors.textSecondary)
                Spacer()
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? AppColors.accent : AppColors.textMuted)
            }
            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
            .background(selected ? AppColors.accentSoft : AppColors.bgSubtle.opacity(0.65), in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous).stroke((selected ? AppColors.accent.opacity(0.45) : AppColors.border).opacity(0.85), lineWidth: 0.5))
            .contentShape(Rectangle())
        }.buttonStyle(.plain)
        .focusEffectDisabled()
        .disabled(isRecordingLocked)
        .accessibilityIdentifier(KoeAccessibilityID.Capture.systemDefaultSourceCard)
        .accessibilityValue(selected ? "selected" : "unselected")
    }

    private var offlineFilesSection: some View {
        let pendingCount = device.files.filter { !$0.synced }.count
        return VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 8) {
                Label("录音豆离线文件", systemImage: "folder")
                    .font(.system(size: AppFontSizes.sm, weight: .medium))
                KoeBadge("\(device.files.count) 条文件", tint: AppColors.textMuted)
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.offlineFilesCountBadge)
                    .accessibilityValue("\(device.files.count)")
                Spacer()
                if device.connected {
                    KoeActionButton("刷新列表", systemImage: "arrow.clockwise") {
                        store.send(.deviceRefresh)
                        store.bridgeActions.flushBleOutbound()
                    }
                    .disabled(device.busy)
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.offlineFilesRefreshButton)
                    KoeActionButton("全部取回", isPrimary: true) {
                        store.send(.deviceDownloadAll)
                        store.bridgeActions.flushBleOutbound()
                    }
                    .disabled(device.busy || pendingCount == 0)
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.offlineFilesDownloadAllButton)
                }
            }

            BeanRecordingControls(device: device, send: { store.send($0) }) { id in
                store.send(.selectRecord(recordId: id))
            }
            .font(.system(size: AppFontSizes.sm, weight: .medium))

            if device.connected {
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Text("设备内部存储（\(device.deviceName)）")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textSecondary)
                        Spacer()
                        Text(device.storageLabel)
                            .font(.system(size: AppFontSizes.xs, design: .monospaced))
                            .foregroundStyle(AppColors.textSecondary)
                    }
                    if let ratio = device.storageUsedRatio {
                        ProgressView(value: ratio)
                            .accessibilityLabel("设备内部存储已用比例")
                    }
                }
            }
            if device.isReconnectingOffline {
                ProgressView("正在重新连接录音豆…")
                    .controlSize(.small)
                    .font(.system(size: AppFontSizes.xs))
            } else if device.busy && device.transferPhase == "pulling_offline" {
                ProgressView(value: device.progress)
                    .accessibilityLabel("录音豆文件取回进度")
            }
            if device.connected || device.isReconnectingOffline {
                if device.files.isEmpty && !device.isReconnectingOffline {
                    Text("设备上暂无离线录音文件。离线录音会在连接后显示并支持自动或手动取回。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                } else {
                    VStack(spacing: 8) {
                        ForEach(device.files) { file in
                            offlineFileRow(file)
                        }
                    }
                }
            } else {
                HStack {
                    Text("打开蓝牙，让录音豆靠近 Mac，再点「连接录音豆」。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                    Spacer()
                    KoeActionButton("连接录音豆", systemImage: "antenna.radiowaves.left.and.right") {
                        store.send(.deviceOpenGuide)
                        store.bridgeActions.requestBleScan()
                    }
                    .disabled(device.busy)
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.connectBeanButton)
                }
            }
        }
    }

    private func offlineFileRow(_ file: DeviceFileSnapshot) -> some View {
        HStack(spacing: 12) {
            Text(file.title)
                .font(.system(size: AppFontSizes.sm, weight: .medium))
                .foregroundStyle(AppColors.textPrimary)
                .lineLimit(1)
            Spacer()
            Text(TimeLabel.duration(file.durationMs))
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .monospacedDigit()
            KoeBadge("Opus", tint: AppColors.textMuted)
            if file.downloading {
                HStack(spacing: 6) {
                    ProgressView(value: device.progress).frame(width: 72)
                    Text("\(Int((device.progress * 100).rounded()))%")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textSecondary)
                        .monospacedDigit()
                }
                KoeActionButton("传输中") {}
                    .disabled(true)
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.offlineFileAction(file.id))
                    .accessibilityValue("downloading")
            } else if file.queued {
                KoeActionButton("等待取回") {}
                    .disabled(true)
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.offlineFileAction(file.id))
                    .accessibilityValue("queued")
            } else if file.synced {
                KoeBadge("已入库", tint: AppColors.success)
                if let recordId = file.recordId {
                    KoeActionButton("查看记录") {
                        store.send(.selectRecord(recordId: recordId))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.Capture.offlineFileAction(file.id))
                    .accessibilityValue("synced")
                }
            } else {
                KoeBadge("待取回", tint: AppColors.textMuted)
                KoeActionButton("取回", isPrimary: true) {
                    store.send(.deviceDownload(fileId: file.id))
                    store.bridgeActions.flushBleOutbound()
                }
                .disabled(!device.canDownloadOfflineFile(file))
                .accessibilityIdentifier(KoeAccessibilityID.Capture.offlineFileAction(file.id))
                .accessibilityValue("pending")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.control))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Capture.offlineFileRow(file.id))
    }

    private var localAudioStorageCard: some View {
        let storage = capture.audioStorage
        let sizeText = ByteCountFormatter.string(
            fromByteCount: Int64(clamping: storage?.totalBytes ?? 0),
            countStyle: .file
        )
        let countText = "\(storage?.fileCount ?? 0) 个音频文件"
        return KoeCard {
            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 8) {
                    Label("本机音频保存", systemImage: "internaldrive")
                        .font(.system(size: AppFontSizes.md, weight: .medium))
                    KoeBadge("已占 \(sizeText) / \(countText)", tint: AppColors.textMuted)
                    Spacer()
                    if let path = storage?.path, !path.isEmpty {
                        KoeActionButton("在访达中显示", systemImage: "folder") {
                            store.bridgeActions.revealPathInFinder(path)
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.Capture.revealAudioFolderButton)
                    }
                }
                if let path = storage?.path, !path.isEmpty {
                    HStack(spacing: 8) {
                        Text("保存位置")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                        Text(path)
                            .font(.system(size: AppFontSizes.xs, design: .monospaced))
                            .foregroundStyle(AppColors.textSecondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.control))
                }
                Text("所有录音原文件默认保存在本机，音频与工作区数据分离保管，支持随时重新转写或回听核对。")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
            }
        }
    }
}
