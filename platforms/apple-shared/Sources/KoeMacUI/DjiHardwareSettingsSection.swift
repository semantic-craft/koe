import SwiftUI

struct DjiHardwareSettingsSection: View {
    let store: HostSessionStore
    let dji: DjiSnapshot

    @State private var isExpanded = false

    private var onlineTransmitters: [DjiTransmitterSnapshot] {
        dji.transmitters.filter(\.connected)
    }

    private var isRecordingLocked: Bool {
        store.captureStudio.isRecordingLocked
    }

    var body: some View {
        DisclosureGroup(isExpanded: $isExpanded) {
            VStack(alignment: .leading, spacing: 12) {
                Toggle("充电仓插入自动只读导入", isOn: Binding(
                    get: { dji.autoImportEnabled }, set: { store.configureDji(DjiConfigPatch(autoImport: $0)) }
                ))
                .accessibilityIdentifier(KoeAccessibilityID.Dji.autoImportToggle)
                .accessibilityValue(dji.autoImportEnabled ? "enabled" : "disabled")
                Toggle("2TX 离仓自动双人立体声", isOn: Binding(
                    get: { dji.autoStereoOnDualTx }, set: { store.configureDji(DjiConfigPatch(autoStereoOnDualTx: $0)) }
                ))
                .accessibilityIdentifier(KoeAccessibilityID.Dji.autoStereoToggle)
                .accessibilityValue(dji.autoStereoOnDualTx ? "enabled" : "disabled")
                if let primary = onlineTransmitters.first(where: { $0.slot + 1 == dji.primaryTxSlot }) ?? onlineTransmitters.first {
                    sharedRecordingControls(primary)
                    ForEach(onlineTransmitters, id: \.slot) { tx in
                        remoteRecordingControl(tx)
                    }
                } else {
                    Text("取出并连接至少一颗 TX 发射器后，可调整 32-bit Float、自动内录策略与远程启停内录。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                        .fixedSize(horizontal: false, vertical: true)
                }
                DisclosureGroup("更多接收器设置") {
                    channelModeControl
                    primaryTxSlotControl
                    noiseCancellationControl
                    micLedPrivacyControl
                }
                .accessibilityIdentifier(KoeAccessibilityID.Dji.moreReceiverDisclosure)
                if let hint = dji.statusHint, !hint.isEmpty {
                    Text(hint)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Text("所有状态以设备回读为准，不包含任何格式化存储操作。")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(.top, 8)
        } label: {
            HStack(spacing: 6) {
                Label("硬件设置", systemImage: "slider.horizontal.3")
                    .font(.system(size: AppFontSizes.sm, weight: .medium))
                    .foregroundStyle(AppColors.textPrimary)
                if let mode = dji.rxChannelMode {
                    KoeBadge(Self.channelModeBadge(mode), tint: AppColors.textSecondary)
                }
                Spacer()
            }
            .contentShape(Rectangle())
        }
        .accessibilityIdentifier(KoeAccessibilityID.Dji.settingsDisclosure)
        .accessibilityValue(isExpanded ? "expanded" : "collapsed")
    }

    static func channelModeBadge(_ mode: String) -> String {
        switch mode {
        case "stereo": "双人立体声"
        case "quadraphonic": "四声道"
        default: "单声道"
        }
    }

    static func channelModeSelection(for rawMode: String?) -> String {
        switch rawMode {
        case "mono", "stereo", "quadraphonic":
            rawMode ?? ""
        default:
            ""
        }
    }

    private var channelModeControl: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text("声道模式（RX）")
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(AppColors.textSecondary)
                if dji.rxChannelMode == "quadraphonic" {
                    KoeBadge("当前：四声道", tint: AppColors.warning)
                    Spacer()
                    KoeActionButton("切回单声道") {
                        store.configureDji(DjiConfigPatch(rxChannelMode: "mono"))
                    }
                    .disabled(!dji.connected || isRecordingLocked)
                    .accessibilityIdentifier(KoeAccessibilityID.Dji.channelModeResetMonoButton)
                }
            }
            Picker("声道模式", selection: Binding(
                get: { Self.channelModeSelection(for: dji.rxChannelMode) },
                set: { next in
                    if !next.isEmpty, next != dji.rxChannelMode {
                        store.configureDji(DjiConfigPatch(rxChannelMode: next))
                    }
                }
            )) {
                Text("单声道").tag("mono")
                Text("双人立体声").tag("stereo")
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .disabled(!dji.connected || dji.rxChannelMode == nil || isRecordingLocked)
            .accessibilityIdentifier(KoeAccessibilityID.Dji.channelModePicker)
            .accessibilityValue(dji.rxChannelMode ?? "unknown")
            Toggle("安全轨（-6 dB 备份轨）", isOn: Binding(
                get: { dji.rxSafetyTrack },
                set: { next in
                    if next != dji.rxSafetyTrack {
                        store.configureDji(DjiConfigPatch(rxSafetyTrack: next))
                    }
                }
            ))
            .font(.system(size: AppFontSizes.xs))
            .disabled(!dji.connected || dji.rxChannelMode == nil || isRecordingLocked)
            .accessibilityIdentifier(KoeAccessibilityID.Dji.safetyTrackToggle)
            .accessibilityValue(dji.rxSafetyTrack ? "enabled" : "disabled")
            if isRecordingLocked {
                Text("录音进行中不可切换声道模式或安全轨，请先结束当前录音。")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
            }
        }
    }

    private var primaryTxSlotControl: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("默认主麦（双人分轨归属「我」）")
                .font(.system(size: AppFontSizes.xs, weight: .medium))
                .foregroundStyle(AppColors.textSecondary)
            Picker("默认主麦", selection: Binding(
                get: { dji.primaryTxSlot == 2 ? 2 : 1 },
                set: { next in
                    if next != dji.primaryTxSlot {
                        store.configureDji(DjiConfigPatch(primaryTxSlot: next))
                    }
                }
            )) {
                Text("TX1（我）").tag(1)
                Text("TX2（我）").tag(2)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .accessibilityIdentifier(KoeAccessibilityID.Dji.primaryTxSlotPicker)
            .accessibilityValue("tx\(dji.primaryTxSlot == 2 ? 2 : 1)")
        }
    }

    private var noiseCancellationControl: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("AI 降噪（全部 TX）")
                .font(.system(size: AppFontSizes.xs, weight: .medium))
                .foregroundStyle(AppColors.textSecondary)
            Picker("AI 降噪", selection: Binding(
                get: { dji.noiseCancellation },
                set: { next in
                    if next != dji.noiseCancellation {
                        store.configureDji(DjiConfigPatch(noiseCancellation: next))
                    }
                }
            )) {
                Text("关闭").tag("off")
                Text("基础").tag("basic")
                Text("强").tag("strong")
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .disabled(!dji.connected || onlineTransmitters.isEmpty)
            .accessibilityIdentifier(KoeAccessibilityID.Dji.noiseCancellationPicker)
            .accessibilityValue(dji.noiseCancellation)
        }
    }

    private var micLedPrivacyControl: some View {
        Toggle("熄灭麦克风指示灯（隐私模式）", isOn: Binding(
            get: { dji.micLedOff },
            set: { next in
                if next != dji.micLedOff {
                    store.configureDji(DjiConfigPatch(micLedOff: next))
                }
            }
        ))
        .font(.system(size: AppFontSizes.xs))
        .disabled(!dji.connected || onlineTransmitters.isEmpty)
        .accessibilityIdentifier(KoeAccessibilityID.Dji.micLedPrivacyToggle)
        .accessibilityValue(dji.micLedOff ? "enabled" : "disabled")
    }

    private func remoteRecordingControl(_ tx: DjiTransmitterSnapshot) -> some View {
        HStack(spacing: 6) {
            Text("TX\(tx.slot + 1) 专属控制")
                .font(.system(size: AppFontSizes.xs, weight: .semibold))
                .foregroundStyle(AppColors.textPrimary)
            if tx.internalRecording {
                KoeBadge("内录中", tint: AppColors.danger)
            } else if tx.charging {
                KoeBadge("在仓充电", tint: AppColors.warning)
            }
            Spacer()
            KoeActionButton(
                tx.internalRecording ? "远程停止内录" : "远程开始内录",
                systemImage: tx.internalRecording ? "stop.circle.fill" : "record.circle"
            ) {
                store.djiAction(.setTxInternalRecording, slot: tx.slot, active: !tx.internalRecording)
            }
            .disabled(!dji.connected || (tx.charging && !tx.internalRecording))
            .accessibilityIdentifier(KoeAccessibilityID.Dji.txRemoteRecordButton(tx.slot))
            .accessibilityValue(tx.internalRecording ? "recording" : "idle")
        }
    }

    private func sharedRecordingControls(_ tx: DjiTransmitterSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("全部 TX 共享内录策略")
                .font(.system(size: AppFontSizes.xs, weight: .semibold))
            Toggle("32-bit Float 内录", isOn: Binding(
                get: { tx.float32Recording },
                set: { next in
                    if next != tx.float32Recording {
                        store.configureDji(DjiConfigPatch(txSlot: tx.slot, txFloat32: next))
                    }
                }
            ))
            .font(.system(size: AppFontSizes.xs))
            .accessibilityIdentifier(KoeAccessibilityID.Dji.txFloat32Toggle)
            .accessibilityValue(tx.float32Recording ? "enabled" : "disabled")

            VStack(alignment: .leading, spacing: 4) {
                Text("自动内录策略")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textSecondary)
                Picker("TX\(tx.slot + 1) 自动内录策略", selection: Binding(
                    get: { tx.autoRecordMode },
                    set: { next in
                        if next != tx.autoRecordMode {
                            store.configureDji(DjiConfigPatch(txSlot: tx.slot, txAutoRecordMode: next))
                        }
                    }
                )) {
                    Text("关闭").tag("off")
                    Text("开机").tag("startup")
                    Text("随 RX").tag("with_rx")
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .accessibilityIdentifier(KoeAccessibilityID.Dji.txAutoRecordModePicker)
                .accessibilityValue(tx.autoRecordMode)
            }

            Toggle("低电量自动内录兜底", isOn: Binding(
                get: { tx.lowBatteryAutoRecord },
                set: { next in
                    if next != tx.lowBatteryAutoRecord {
                        store.configureDji(DjiConfigPatch(txSlot: tx.slot, txLowBatteryAutoRecord: next))
                    }
                }
            ))
            .font(.system(size: AppFontSizes.xs))
            .accessibilityIdentifier(KoeAccessibilityID.Dji.txLowBatteryAutoRecordToggle)
            .accessibilityValue(tx.lowBatteryAutoRecord ? "enabled" : "disabled")
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
    }
}
