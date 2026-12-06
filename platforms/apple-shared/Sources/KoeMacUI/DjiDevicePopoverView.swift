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
        .frame(width: 340)
        .frame(maxHeight: 520)
        .background(AppColors.surface0)
    }
}

struct DjiDeviceDetails: View {
    let store: HostSessionStore
    let dji: DjiSnapshot
    var showHeader: Bool = true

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
            ForEach(dji.transmitters.filter(\.connected), id: \.slot) { tx in
                transmitter(tx)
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
                Text("只读取，不删除卡内原文件")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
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
            if !volume.canRemember {
                Text("此充电仓仅支持手动导入")
                    .foregroundStyle(AppColors.textMuted)
            }
            if volume.lastFailedCount > 0 {
                Text("\(volume.lastFailedCount) 段未能导入，请重试")
                    .foregroundStyle(AppColors.danger)
            }
            KoeActionButton(volume.importing ? "正在导入…" : "导入新录音", systemImage: "square.and.arrow.down", isPrimary: true) {
                store.importDjiVolume(volumeID: volume.volumeId)
            }
            .disabled(volume.importing || volume.wavCount == 0)
        }
        .font(.system(size: AppFontSizes.xs))
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
