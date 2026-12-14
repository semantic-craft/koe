import SwiftUI

struct TodayView: View {
    let store: HostSessionStore

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: AppSpacing.page) {
                if store.activeCaptureMode != nil {
                    ActiveCaptureBar(store: store, compact: true)
                } else {
                    sourceStrip(store.today)
                }
                TimelineView(.everyMinute) { clock in
                    TodayTimeline(store: store, date: clock.date)
                }
                pendingActions
            }
            .padding(AppSpacing.page)
            .frame(maxWidth: 960, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Today.page)
    }

    func sourceStrip(_ today: TodaySlice) -> some View {
        let picker = today.picker
        let dji = store.djiSlice
        let primaryKind = picker?.primaryHardwareKind
            ?? (today.deviceConnected ? "bean" : (dji.isVisible ? "dji" : "system"))
        return VStack(alignment: .leading, spacing: AppSpacing.sm) {
            HStack(spacing: AppSpacing.sm) {
                Circle()
                    .fill(primaryStatusColor(primaryKind, today: today, dji: dji))
                    .frame(width: 8, height: 8)
                Button {
                    store.send(.navigate(section: "capture"))
                } label: {
                    Text(primaryTitle(primaryKind, today: today, picker: picker, dji: dji))
                        .font(.system(size: AppFontSizes.sm, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("设置音源")
                .accessibilityIdentifier(KoeAccessibilityID.Today.sourceTitleButton)
                KoeBadge(
                    primaryBadge(primaryKind, today: today, picker: picker, dji: dji),
                    tint: primaryKind == "bean" && today.deviceConnected ? AppColors.success : AppColors.textSecondary
                )
                primaryInlineAction(primaryKind, today: today, picker: picker)
                Spacer(minLength: 4)
                KoeActionButton("记闪记", systemImage: "pencil", isPrimary: true) {
                    store.startCapture(.quickNote, stayOnPage: true)
                }
                .fixedSize()
                .accessibilityIdentifier(KoeAccessibilityID.Today.startQuickNoteButton)
                KoeActionButton("全天听记", systemImage: "clock") {
                    store.startCapture(.allDay, stayOnPage: true)
                }
                .fixedSize()
                .accessibilityIdentifier(KoeAccessibilityID.Today.startAllDayButton)
                KoeActionButton("开始会议", systemImage: "waveform") {
                    store.send(.startSystemAudioMeeting)
                }
                .fixedSize()
                .accessibilityIdentifier(KoeAccessibilityID.Today.startMeetingButton)
            }
            .lineLimit(1)
            if let hint = hardwareHint(primaryKind: primaryKind, picker: picker, dji: dji) {
                Button { store.send(.navigate(section: "capture")) } label: {
                    Text(hint)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textSecondary)
                        .lineLimit(1)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier(KoeAccessibilityID.Today.sourceHintButton)
            }
        }
        .padding(AppSpacing.lg)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Today.sourceStrip)
    }

    private func primaryStatusColor(_ kind: String, today: TodaySlice, dji: DjiSnapshot) -> Color {
        switch kind {
        case "bean":
            if today.deviceConnected { return AppColors.success }
            return today.beanControlState == "released" ? AppColors.textMuted : AppColors.warning
        case "dji":
            return dji.statusColor
        default:
            return AppColors.textSecondary
        }
    }

    private func primaryTitle(
        _ kind: String,
        today: TodaySlice,
        picker: ModePickerSnapshot?,
        dji: DjiSnapshot
    ) -> String {
        switch kind {
        case "bean":
            if let title = picker?.primaryHardwareTitle, !title.isEmpty { return title }
            return today.deviceName.isEmpty ? "Soundcore Work" : today.deviceName
        case "dji":
            return dji.displayName
        default:
            return picker?.primaryHardwareTitle ?? today.captureSelectedLabel
        }
    }

    private func primaryBadge(
        _ kind: String,
        today: TodaySlice,
        picker: ModePickerSnapshot?,
        dji: DjiSnapshot
    ) -> String {
        switch kind {
        case "bean":
            if today.deviceConnected {
                return [
                    today.deviceState,
                    today.batteryPercent.map { "\($0)%" },
                    today.boxBatteryPercent.map { "仓 \($0)%" }
                ]
                .compactMap { $0 }
                .joined(separator: " ")
            }
            return picker?.primaryHardwareBadge ?? today.deviceState
        case "dji":
            return captureBadge(picker, dji: dji)
        default:
            return picker?.primaryHardwareBadge ?? today.captureSelectedBadge
        }
    }

    @ViewBuilder
    private func primaryInlineAction(
        _ kind: String,
        today: TodaySlice,
        picker: ModePickerSnapshot?
    ) -> some View {
        if kind == "bean" {
            if !today.deviceConnected, picker?.canConnectBean ?? true {
                KoeInlineActionButton(title: today.beanControlState == "released" ? "连回录音豆" : "连接录音豆") {
                    store.send(.deviceOpenGuide)
                    store.bridgeActions.requestBleScan()
                }
                .fixedSize()
                .accessibilityIdentifier(KoeAccessibilityID.Today.sourceInlineActionButton)
            } else if picker?.canSwitchToBean == true {
                KoeInlineActionButton(title: "切换为录音豆") {
                    store.send(.selectCaptureSource(source: "bean"))
                }
                .fixedSize()
                .accessibilityIdentifier(KoeAccessibilityID.Today.sourceInlineActionButton)
            }
        } else if kind == "dji" {
            if picker?.canSwitchToDji == true {
                KoeInlineActionButton(title: "切换为 DJI") {
                    store.send(.selectCaptureSource(source: "dji"))
                }
                .fixedSize()
                .accessibilityIdentifier(KoeAccessibilityID.Today.sourceInlineActionButton)
            }
        } else if picker?.canConnectBean ?? !today.deviceConnected {
            KoeInlineActionButton(title: today.beanControlState == "released" ? "连回录音豆" : "连接录音豆") {
                store.send(.deviceOpenGuide)
                store.bridgeActions.requestBleScan()
            }
            .fixedSize()
            .accessibilityIdentifier(KoeAccessibilityID.Today.sourceInlineActionButton)
        }
    }

    private func captureBadge(_ picker: ModePickerSnapshot?, dji: DjiSnapshot) -> String {
        guard picker?.djiState == "rx_ready" else { return picker?.djiBadge ?? dji.displayStatus }
        let online = dji.transmitters.filter { $0.connected && !$0.charging }
        let status = online.count > 1 ? "\(online.count)TX 离仓" : picker?.djiSummary ?? "已就绪"
        return [status, dji.rxChannelMode.map(DjiHardwareSettingsSection.channelModeBadge)].compactMap { $0 }
            .joined(separator: "  ")
    }

    private func hardwareHint(
        primaryKind: String,
        picker: ModePickerSnapshot?,
        dji: DjiSnapshot
    ) -> String? {
        if picker?.djiState == "case_mounted" {
            let pending = dji.volumes.reduce(0) { $0 + $1.pendingCount }
            let lowSpace = dji.transmitters.contains { $0.connected && ($0.recordingTimeRemainingTenths ?? .max) < 30 }
            let base = pending > 0 ? "\(pending) 个文件待导入" : picker?.djiSummary ?? "充电仓已连接"
            let summary = primaryKind == "bean" ? "DJI 充电仓已连接  \(base)" : base
            return lowSpace ? "\(summary)  剩余空间不足 3 小时，可查看安全清理" : summary
        }
        if picker?.secondaryDjiReady == true {
            if picker?.djiState == "rx_ready" {
                let stereo2Tx = dji.rxChannelMode == "stereo"
                    && dji.transmitters.filter({ $0.connected && !$0.charging }).count == 2
                return stereo2Tx
                    ? "DJI 双人分轨已就绪  开始会议将自动使用 DJI + 系统音频"
                    : "DJI Mic Mini 2S 已就绪  开始会议将自动使用 DJI + 系统音频"
            }
            if picker?.djiState == "rx_waiting_tx" {
                return "DJI 接收器已接入  \(picker?.djiBadge ?? dji.displayStatus)"
            }
        }
        if picker?.djiState == "rx_ready", dji.rxChannelMode == "stereo",
           dji.transmitters.filter({ $0.connected && !$0.charging }).count == 2 {
            return "双人分轨已就绪"
        }
        return nil
    }

    var pendingTasks: [TaskSnapshot] {
        Array(store.tasks.lazy.filter { !$0.completed && $0.state != "dismissed" }.prefix(5))
    }

    private var pendingActions: some View {
        let pending = pendingTasks
        return VStack(alignment: .leading, spacing: AppSpacing.md) {
            HStack {
                Text("待确认行动")
                    .font(.system(size: AppFontSizes.md, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)
                Spacer()
                KoeInlineActionButton(title: "查看全部与记忆", trailingIcon: "chevron.right", tint: AppColors.textSecondary) {
                    store.send(.navigate(section: "tasks"))
                }
                .accessibilityIdentifier(KoeAccessibilityID.Today.viewAllTasksButton)
            }
            if pending.isEmpty {
                KoeCard {
                    Text("暂无待处理行动")
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textMuted)
                }
            } else {
                VStack(spacing: 0) {
                    ForEach(Array(pending.enumerated()), id: \.element.id) { idx, item in
                        HStack(spacing: AppSpacing.md) {
                            Text(item.text)
                                .font(.system(size: AppFontSizes.sm))
                                .foregroundStyle(AppColors.textPrimary)
                                .lineLimit(2)
                            Spacer(minLength: AppSpacing.sm)
                            if item.state == "proposed" {
                                KoeActionButton("确认") { store.send(.reviewItem(itemId: item.id, decision: .accept)) }
                                    .accessibilityIdentifier(KoeAccessibilityID.Today.pendingTaskAction(item.id))
                                    .accessibilityValue("proposed")
                            } else {
                                KoeActionButton("完成") { store.send(.completeTask(itemId: item.id, completed: true)) }
                                    .accessibilityIdentifier(KoeAccessibilityID.Today.pendingTaskAction(item.id))
                                    .accessibilityValue("pending")
                            }
                        }
                        .padding(.horizontal, AppSpacing.lg)
                        .padding(.vertical, AppSpacing.md)
                        if idx < pending.count - 1 {
                            Divider().overlay(AppColors.border).padding(.leading, AppSpacing.lg)
                        }
                    }
                }
                .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
                .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Today.pendingActionsSection)
        .accessibilityValue("\(pending.count)")
    }
}

struct TodayTimeline: View {
    let store: HostSessionStore
    let date: Date
    @State private var hoveredRecordId: String?

    var records: [RecordSnapshot] {
        guard let day = Calendar.current.dateInterval(of: .day, for: date) else { return [] }
        let start = day.start.timeIntervalSince1970
        let end = day.end.timeIntervalSince1970
        return store.records.filter { (start..<end).contains(Double($0.createdAtEpochSec)) }
    }

    var body: some View {
        let today = records
        VStack(alignment: .leading, spacing: AppSpacing.md) {
            Text("今日时间轴")
                .font(.system(size: AppFontSizes.md, weight: .semibold))
                .foregroundStyle(AppColors.textPrimary)
            if today.isEmpty {
                KoeCard {
                    HStack {
                        Text("今天还没有记录")
                            .font(.system(size: AppFontSizes.sm))
                            .foregroundStyle(AppColors.textMuted)
                        Spacer()
                        if let latest = store.records.first {
                            KoeInlineActionButton(title: "最近记录  " + latest.title) {
                                store.send(.selectRecord(recordId: latest.id))
                            }
                            .accessibilityIdentifier(KoeAccessibilityID.Today.timelineLatestButton)
                        } else {
                            KoeInlineActionButton(title: "查看记录") {
                                store.send(.navigate(section: "records"))
                            }
                            .accessibilityIdentifier(KoeAccessibilityID.Today.timelineViewRecordsButton)
                        }
                    }
                }
            } else {
                LazyVStack(spacing: 0) {
                    ForEach(Array(today.enumerated()), id: \.element.id) { idx, record in
                        timelineRow(record)
                        if idx < today.count - 1 {
                            Divider().overlay(AppColors.border).padding(.leading, AppSpacing.lg)
                        }
                    }
                }
                .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
                .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Today.timelineSection)
        .accessibilityValue("\(today.count)")
    }

    private func timelineRow(_ record: RecordSnapshot) -> some View {
        let isHovered = hoveredRecordId == record.id
        return HStack(spacing: AppSpacing.md) {
            Button {
                store.send(.selectRecord(recordId: record.id))
            } label: {
                HStack(spacing: AppSpacing.md) {
                    Text(Date(timeIntervalSince1970: Double(record.createdAtEpochSec)), style: .time)
                        .font(.system(size: AppFontSizes.xs, weight: .medium))
                        .foregroundStyle(AppColors.textSecondary)
                        .monospacedDigit()
                        .frame(width: 68, alignment: .leading)
                    KoeBadge(
                        record.effectiveMode == "meeting" ? "会议纪要" : record.modeLabel,
                        tint: record.effectiveMode == "meeting" ? AppColors.accent : AppColors.textSecondary
                    )
                    .frame(width: 72, alignment: .leading)
                    VStack(alignment: .leading, spacing: AppSpacing.xs) {
                        Text(record.title)
                            .font(.system(size: AppFontSizes.sm, weight: .medium))
                            .foregroundStyle(AppColors.textPrimary)
                            .lineLimit(1)
                        Text("\(TimeLabel.duration(record.durationMs))  \(record.source)")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                            .monospacedDigit()
                            .lineLimit(1)
                    }
                    Spacer(minLength: AppSpacing.sm)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier(KoeAccessibilityID.Today.timelineRow(record.id))
            if record.effectiveMode != "meeting" {
                KoeActionButton("转为会议纪要") { store.promoteRecordToMeeting(recordID: record.id) }
                    .accessibilityIdentifier(KoeAccessibilityID.Today.timelinePromoteButton(record.id))
            }
        }
        .padding(.horizontal, AppSpacing.lg)
        .padding(.vertical, AppSpacing.md)
        .background(isHovered ? AppColors.hoverFill.opacity(0.45) : Color.clear)
        .onHover { hovering in
            if hovering {
                hoveredRecordId = record.id
            } else if hoveredRecordId == record.id {
                hoveredRecordId = nil
            }
        }
    }
}
