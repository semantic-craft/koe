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

    var statusColor: Color {
        if !volumes.isEmpty { return .blue }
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
    @State private var showDetails = false

    var body: some View {
        let dji = store.djiSlice
        Button { showDetails.toggle() } label: {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Circle().fill(dji.statusColor).frame(width: 7, height: 7)
                    Text(dji.displayName)
                        .font(.system(size: AppFontSizes.xs, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineLimit(1)
                    Spacer(minLength: 2)
                    Image(systemName: "chevron.right")
                        .foregroundStyle(AppColors.textMuted)
                }
                Text(dji.displayStatus)
                    .foregroundStyle(AppColors.textSecondary)
                    .lineLimit(1)
            }
            .font(.system(size: AppFontSizes.xs))
            .padding(.horizontal, 10)
            .padding(.vertical, 9)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(showDetails ? AppColors.accentSoft : AppColors.surface0, in: RoundedRectangle(cornerRadius: AppRadii.control))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control).stroke(showDetails ? AppColors.accent : AppColors.border))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(dji.displayName)，\(dji.displayStatus)")
        .popover(isPresented: $showDetails, arrowEdge: .trailing) {
            DjiDevicePopoverView(store: store)
        }
    }
}

public struct DjiDevicePopoverView: View {
    let store: HostSessionStore

    public init(store: HostSessionStore) { self.store = store }

    public var body: some View {
        ScrollView {
            DjiDeviceDetails(store: store, dji: store.djiSlice, showHeader: true)
                .padding(16)
        }
        .frame(width: 360)
        .frame(maxHeight: 560)
        .background(AppColors.surface0)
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
        VStack(alignment: .leading, spacing: 16) {
            Text(step == 1 ? "准备清理已入库的 DJI 录音？（第 1/2 步）" : "最后确认：永久移除卡内已入库文件？（第 2/2 步）")
                .font(.system(size: AppFontSizes.md, weight: .semibold))
            Text(
                step == 1
                    ? "Koe 将对「\(volume.label)」上的每个 WAV 重新计算 SHA-256，仅清理本机音频完整且记录存活的已入库文件；未导入或校验不匹配的文件将完整保留。"
                    : "此操作会从「\(volume.label)」永久删除已通过三重核验的文件（本机 Koe 音频库中的副本不受影响），删除后无法在发射器端恢复。"
            )
            .font(.system(size: AppFontSizes.sm))
            .foregroundStyle(AppColors.textSecondary)
            .fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("取消", action: onCancel)
                    .keyboardShortcut(.cancelAction)
                if step == 1 {
                    Button("继续核验并确认") { step = 2 }
                        .buttonStyle(.borderedProminent)
                } else {
                    Button("确认永久清理", role: .destructive) {
                        if let token = volume.cleanConfirmToken {
                            onConfirm(token)
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(AppColors.danger)
                }
            }
        }
        .padding(20)
        .frame(width: 400)
    }
}

struct DjiDeviceDetails: View {
    let store: HostSessionStore
    let dji: DjiSnapshot
    var showHeader: Bool = true

    @State private var cleanTarget: CleanConfirmTarget?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if showHeader {
                VStack(alignment: .leading, spacing: 5) {
                    Text(dji.displayName)
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                    Label {
                        Text(dji.displayStatus)
                    } icon: {
                        Circle().fill(dji.statusColor).frame(width: 8, height: 8)
                    }
                    .font(.system(size: AppFontSizes.sm))
                    .foregroundStyle(AppColors.textSecondary)
                }
            }
            if !dji.isVisible {
                Text("插入 DJI 接收器即可 48 kHz 实时收音，或插入充电仓以只读方式导入离线录音。")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
                KoeActionButton("打开录音管理", systemImage: "slider.horizontal.3") {
                    store.send(.navigate(section: "capture"))
                }
            }
            if dji.connected {
                Toggle("按 TX 内录键联动桌面随心闪记", isOn: Binding(
                    get: { dji.txQuickNoteSyncEnabled },
                    set: { store.setDjiTxQuickNoteSync($0) }
                ))
                .font(.system(size: AppFontSizes.sm))
                Text("桌面空闲且接收器就绪时，短按 TX 内录键启停随心闪记；不打断进行中的会议或全天听记。")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            ForEach(dji.transmitters.filter(\.connected), id: \.slot) { tx in
                transmitter(tx)
            }
            if dji.connected {
                Divider()
                DjiHardwareSettingsSection(store: store, dji: dji)
            }
            if !dji.volumes.isEmpty {
                Divider()
                ForEach(dji.volumes, id: \.volumeId) { volume in
                    volumeRow(volume)
                }
                let rememberable = dji.volumes.filter(\.canRemember)
                Toggle("插入时自动导入", isOn: Binding(
                    get: { !rememberable.isEmpty && dji.autoImportEnabled && rememberable.allSatisfy(\.remembered) },
                    set: { enabled in
                        if enabled {
                            for volume in rememberable where !volume.remembered {
                                store.rememberDjiVolume(volumeID: volume.volumeId)
                            }
                        }
                        store.setDjiAutoImport(enabled)
                    }
                ))
                .font(.system(size: AppFontSizes.sm))
                .disabled(rememberable.isEmpty)
                Text("默认只读，不自动删卡；仅经二次确认并逐文件三重核验后才清理已入库 WAV。")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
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
                Text("TX\(tx.slot + 1)").font(.system(size: AppFontSizes.sm, weight: .medium))
                Spacer()
                if let level = tx.batteryLevel, let label = DjiBatteryDisplay.label(for: level) {
                    Label(label, systemImage: DjiBatteryDisplay.symbol(for: level))
                        .foregroundStyle(level >= 6 ? AppColors.danger : AppColors.textSecondary)
                }
                if tx.charging { Label("在仓充电", systemImage: "bolt.fill") }
            }
            if tx.internalRecording {
                Label {
                    Text("内录中")
                } icon: {
                    Circle().fill(AppColors.danger).frame(width: 8, height: 8)
                }
                .foregroundStyle(AppColors.danger)
            }
            if let remaining = tx.recordingTimeRemainingTenths, remaining > 0 {
                Text("剩余可录约 \(remaining / 10).\(remaining % 10) 小时")
                    .foregroundStyle(AppColors.textSecondary)
            }
        }
        .font(.system(size: AppFontSizes.xs))
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.control))
    }

    private func volumeRow(_ volume: DjiVolumeSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label(volume.label, systemImage: "externaldrive.fill")
                    .font(.system(size: AppFontSizes.sm, weight: .medium))
                Spacer()
                Text("\(volume.wavCount) 段录音")
                    .foregroundStyle(AppColors.textSecondary)
            }
            Text("已导入 \(volume.lastImportedCount) 段，跳过 \(volume.lastSkippedCount) 段")
                .foregroundStyle(AppColors.textSecondary)
            if volume.lastCleanedCount > 0 {
                Text("上次已安全清理 \(volume.lastCleanedCount) 段已入库文件")
                    .foregroundStyle(AppColors.success)
            }
            if !volume.canRemember {
                Text("此充电仓仅支持手动导入")
                    .foregroundStyle(AppColors.textMuted)
            }
            if volume.lastFailedCount > 0 {
                Text("\(volume.lastFailedCount) 段未能导入，请重试")
                    .foregroundStyle(AppColors.danger)
            }
            HStack(spacing: 8) {
                KoeActionButton(volume.importing ? "正在导入…" : "导入新录音", systemImage: "square.and.arrow.down", isPrimary: true) {
                    store.importDjiVolume(volumeID: volume.volumeId)
                }
                .disabled(volume.importing || volume.wavCount == 0)
                KoeActionButton("清理已入库文件…", systemImage: "trash") {
                    cleanTarget = CleanConfirmTarget(volume: volume)
                }
                .disabled(volume.importing || volume.cleanConfirmToken == nil)
            }
        }
        .font(.system(size: AppFontSizes.xs))
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
