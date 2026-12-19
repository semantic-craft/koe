import KoeAppleCore
import SwiftUI

extension DjiSnapshot {
    var isVisible: Bool { connected || !volumes.isEmpty }
    var displayName: String {
        let name = deviceName?.trimmingCharacters(in: .controlCharacters.union(.whitespacesAndNewlines))
        return name.flatMap { $0.isEmpty ? nil : $0 } ?? "DJI Mic Mini 2S"
    }

    var displayStatus: String {
        if !volumes.isEmpty { return "充电仓已挂载" }
        if audioReady { return "已就绪" }
        if connected {
            if transmitters.contains(where: \.charging) { return "发射器在仓中" }
            return "等待发射器"
        }
        return "未连接"
    }

    func statusColor(_ picker: ModePickerSnapshot?) -> Color {
        if picker?.djiState == "rx_waiting_tx" { return AppColors.warning }
        if !volumes.isEmpty { return AppColors.info }
        if audioReady { return AppColors.success }
        if connected { return AppColors.warning }
        return AppColors.textMuted
    }
}

enum DjiBatteryDisplay {
    static func label(for rawLevel: UInt8) -> String? {
        switch rawLevel {
        case 1: return "满电"
        case 2, 3: return "电量充足"
        case 4, 5: return "电量中等"
        case 6: return "电量偏低"
        case 7: return "电量不足"
        default: return nil
        }
    }

    static func symbol(for rawLevel: UInt8) -> String {
        switch rawLevel {
        case 1: return "battery.100percent"
        case 2, 3: return "battery.75percent"
        case 4, 5: return "battery.50percent"
        case 6: return "battery.25percent"
        default: return "battery.0percent"
        }
    }
}

struct DjiSidebarStatusView: View {
    let store: HostSessionStore
    @State private var isHovered = false

    var body: some View {
        let dji = store.djiSlice
        Button { store.send(.navigate(section: "capture")) } label: {
            VStack(alignment: .leading, spacing: AppSpacing.xs) {
                HStack(spacing: 6) {
                    Circle().fill(dji.statusColor(store.today.picker)).frame(width: 7, height: 7)
                    Text(dji.displayName)
                        .font(.system(size: AppFontSizes.xs, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineLimit(1)
                    Spacer(minLength: 2)
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10, weight: .medium))
                        .foregroundStyle(AppColors.textMuted)
                }
                Text(store.today.picker?.djiBadge ?? dji.displayStatus)
                    .foregroundStyle(AppColors.textSecondary)
                    .lineLimit(1)
            }
            .font(.system(size: AppFontSizes.xs))
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                isHovered ? AppColors.hoverFill : AppColors.surface1,
                in: RoundedRectangle(cornerRadius: AppRadii.cardInner)
            )
            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering in isHovered = hovering }
        .accessibilityLabel("\(dji.displayName)，\(store.today.picker?.djiBadge ?? dji.displayStatus)")
        .accessibilityIdentifier(KoeAccessibilityID.Dji.sidebarStatusButton)
        .accessibilityValue(dji.audioReady ? "ready" : (dji.connected ? "connected" : "disconnected"))
        .help("设置，硬件与音频")
    }
}

public struct DjiDevicePopoverView: View {
    let store: HostSessionStore

    public init(store: HostSessionStore) { self.store = store }

    public var body: some View {
        ScrollView {
            DjiDeviceDetails(store: store, dji: store.djiSlice, showHeader: true)
                .padding(AppSpacing.lg)
        }
        .frame(width: 360)
        .frame(maxHeight: 560)
        .background(AppColors.surfaceElevated)
        .foregroundStyle(AppColors.textPrimary)
        .tint(AppColors.brandAccent)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Dji.popover)
    }
}

private struct CleanConfirmTarget: Identifiable {
    let volume: DjiVolumeSnapshot
    var id: String { volume.volumeId }
}

private struct DjiSafeCleanConfirmSheet: View {
    let volume: DjiVolumeSnapshot
    let onCancel: () -> Void
    let onConfirm: (String) -> Void
    @State private var step = 1

    var body: some View {
        VStack(alignment: .leading, spacing: AppSpacing.lg) {
            Text(step == 1 ? "准备清理已入库的 DJI 录音？（第 1/2 步）" : "最后确认：永久移除卡内已入库文件？（第 2/2 步）")
                .font(.system(size: AppFontSizes.md, weight: .semibold))
                .foregroundStyle(AppColors.textPrimary)
            Text(
                step == 1
                    ? "Koe 将对「\(volume.label)」上的每个 WAV 重新计算 SHA-256，仅清理本机音频完整且记录存活的已入库文件；未导入或校验不匹配的文件将完整保留。"
                    : "此操作会从「\(volume.label)」永久删除已通过三重核验的文件（本机 Koe 音频库中的副本不受影响），删除后无法在发射器端恢复。"
            )
            .font(.system(size: AppFontSizes.sm))
            .foregroundStyle(AppColors.textSecondary)
            .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: AppSpacing.sm) {
                Spacer()
                KoeActionButton("取消", action: onCancel)
                    .keyboardShortcut(.cancelAction)
                    .accessibilityIdentifier(KoeAccessibilityID.Dji.cleanConfirmCancelButton)
                if step == 1 {
                    KoeActionButton("继续核验并确认", isPrimary: true) { step = 2 }
                        .accessibilityIdentifier(KoeAccessibilityID.Dji.cleanConfirmNextButton)
                } else {
                    KoeActionButton("确认永久清理", isDestructive: true) {
                        if let token = volume.cleanConfirmToken {
                            onConfirm(token)
                        }
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.Dji.cleanConfirmExecuteButton)
                }
            }
        }
        .padding(AppSpacing.xl)
        .frame(width: 400)
        .background(AppColors.surfaceElevated)
        .foregroundStyle(AppColors.textPrimary)
        .tint(AppColors.brandAccent)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Dji.cleanConfirmSheet)
    }
}

struct DjiDeviceDetails: View {
    @Environment(\.dismiss) private var dismiss
    let store: HostSessionStore
    let dji: DjiSnapshot
    var showHeader: Bool = true

    @State private var cleanTarget: CleanConfirmTarget?

    var body: some View {
        VStack(alignment: .leading, spacing: AppSpacing.md) {
            if showHeader {
                VStack(alignment: .leading, spacing: AppSpacing.xs) {
                    Text(dji.displayName)
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                    HStack(spacing: 6) {
                        Circle().fill(dji.statusColor(store.today.picker)).frame(width: 8, height: 8)
                        Text(store.today.picker?.djiBadge ?? dji.displayStatus)
                            .font(.system(size: AppFontSizes.sm))
                            .foregroundStyle(AppColors.textSecondary)
                    }
                }
            }
            if dji.volumes.isEmpty {
                VStack(alignment: .leading, spacing: AppSpacing.sm) {
                    Text(RecordingGuide.dji)
                    Text(RecordingGuide.receiver)
                }
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
            }
            if showHeader && store.today.picker?.canSwitchToDji == true {
                KoeActionButton("用大疆接收器收音", systemImage: "mic", isPrimary: true) {
                    store.send(.selectCaptureSource(source: "dji"))
                    dismiss()
                }
                .accessibilityIdentifier(KoeAccessibilityID.Dji.selectSourceButton)
            } else if showHeader && !dji.isVisible {
                KoeActionButton("查看音源设置", systemImage: "slider.horizontal.3") {
                    dismiss()
                    store.send(.navigate(section: "capture"))
                }
                .accessibilityIdentifier(KoeAccessibilityID.Dji.openCaptureButton)
            }
            if dji.connected {
                Toggle(isOn: Binding(
                    get: { dji.txQuickNoteSyncEnabled },
                    set: { store.configureDji(DjiConfigPatch(txQuickNoteSync: $0)) }
                )) {
                    Text("用发射器按键同步启停 Mac 录音")
                        .font(.system(size: AppFontSizes.sm, weight: .medium))
                        .foregroundStyle(AppColors.textPrimary)
                }
                .accessibilityIdentifier(KoeAccessibilityID.Dji.txQuickNoteSyncToggle)
                Text("Mac 空闲且接收器就绪时，短按发射器电源键可同步启停录音。会议和全天听记不受影响。")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            ForEach(dji.transmitters.filter(\.connected), id: \.slot) { tx in
                transmitter(tx)
            }
            if dji.isVisible || !showHeader {
                Divider().overlay(AppColors.border)
                DjiHardwareSettingsSection(store: store, dji: dji)
            }
            if !dji.volumes.isEmpty {
                Divider().overlay(AppColors.border)
                ForEach(dji.volumes, id: \.volumeId) { volume in
                    volumeRow(volume)
                }
                Text("导入不删除设备文件。请在「记录」中回听。Mac 上的副本可能经过转码或压缩，如需保真请另存原始 WAV。")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .foregroundStyle(AppColors.textPrimary)
        .sheet(item: $cleanTarget) { target in
            DjiSafeCleanConfirmSheet(
                volume: target.volume,
                onCancel: { cleanTarget = nil },
                onConfirm: { token in
                    cleanTarget = nil
                    store.cleanVerifiedDjiVolume(volumeID: target.volume.volumeId, confirmToken: token)
                }
            )
        }
    }

    private func transmitter(_ tx: DjiTransmitterSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("TX\(tx.slot + 1)")
                    .font(.system(size: AppFontSizes.sm, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)
                Spacer()
                if let level = tx.batteryLevel, let label = DjiBatteryDisplay.label(for: level) {
                    Label(label, systemImage: DjiBatteryDisplay.symbol(for: level))
                        .foregroundStyle(level >= 6 ? AppColors.danger : AppColors.textSecondary)
                }
                if tx.charging {
                    Label("在仓充电", systemImage: "bolt.fill")
                        .foregroundStyle(AppColors.textSecondary)
                }
            }
            if tx.internalRecording {
                HStack(spacing: 6) {
                    Circle().fill(AppColors.brandLive).frame(width: 7, height: 7)
                    Text("内录中")
                        .font(.system(size: AppFontSizes.xs, weight: .medium))
                        .foregroundStyle(AppColors.brandAccent)
                }
            }
            if let remaining = tx.recordingTimeRemainingTenths, remaining > 0 {
                Text("剩余可录约 \(remaining / 10).\(remaining % 10) 小时")
                    .foregroundStyle(AppColors.textSecondary)
                    .monospacedDigit()
            }
        }
        .font(.system(size: AppFontSizes.xs))
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Dji.transmitterCard(tx.slot))
    }

    private func volumeRow(_ volume: DjiVolumeSnapshot) -> some View {
        VStack(alignment: .leading, spacing: AppSpacing.sm) {
            HStack {
                Label(volume.label, systemImage: "externaldrive.fill")
                    .font(.system(size: AppFontSizes.sm, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)
                Spacer()
                Text("\(volume.wavCount) 段录音")
                    .foregroundStyle(AppColors.textSecondary)
                    .monospacedDigit()
            }
            Text("已导入 \(volume.lastImportedCount) 段，跳过 \(volume.lastSkippedCount) 段")
                .foregroundStyle(AppColors.textSecondary)
                .monospacedDigit()
            if volume.lastCleanedCount > 0 {
                Text("上次已安全清理 \(volume.lastCleanedCount) 段已入库文件")
                    .foregroundStyle(AppColors.success)
                    .monospacedDigit()
            }
            if !volume.canRemember {
                Text("此卷没有稳定标识，下次插入时将按 DJI 文件名识别")
                    .foregroundStyle(AppColors.textMuted)
            }
            if volume.lastFailedCount > 0 {
                Text("\(volume.lastFailedCount) 段未能导入，请重试")
                    .foregroundStyle(AppColors.danger)
            }
            HStack(spacing: AppSpacing.sm) {
                KoeActionButton(volume.importing ? "正在导入…" : "导入新录音", systemImage: "square.and.arrow.down", isPrimary: true) {
                    store.importDjiVolume(volumeID: volume.volumeId)
                }
                .disabled(volume.importing || volume.wavCount == 0)
                .accessibilityIdentifier(KoeAccessibilityID.Dji.volumeImportButton(volume.volumeId))
                .accessibilityValue(volume.importing ? "importing" : "idle")
                if !showHeader || dji.transmitters.contains(where: {
                    $0.connected && ($0.recordingTimeRemainingTenths.map { $0 < 30 } ?? false)
                }) {
                    KoeActionButton("清理已入库文件…", systemImage: "trash") {
                        cleanTarget = CleanConfirmTarget(volume: volume)
                    }
                    .disabled(volume.importing || volume.cleanConfirmToken == nil)
                    .accessibilityIdentifier(KoeAccessibilityID.Dji.volumeCleanButton(volume.volumeId))
                }
            }
        }
        .font(.system(size: AppFontSizes.xs))
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Dji.volumeRow(volume.volumeId))
    }
}
