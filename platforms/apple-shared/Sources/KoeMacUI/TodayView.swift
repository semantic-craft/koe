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
    }

    func sourceStrip(_ today: TodaySlice) -> some View {
        let picker = today.picker
        let dji = store.djiSlice
        let beanOnly = today.deviceConnected && (picker?.djiState ?? "disconnected") == "disconnected"
        return VStack(alignment: .leading, spacing: AppSpacing.sm) {
            HStack(spacing: AppSpacing.sm) {
                Circle()
                    .fill(beanOnly ? AppColors.success : dji.statusColor)
                    .frame(width: 8, height: 8)
                Button {
                    store.send(.navigate(section: "capture"))
                } label: {
                    Text(beanOnly ? "录音豆" : dji.displayName)
                        .font(.system(size: AppFontSizes.sm, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("设置音源")
                KoeBadge(beanOnly ? today.deviceState : captureBadge(picker, dji: dji), tint: AppColors.textSecondary)
                if beanOnly && picker?.canSwitchToBean == true {
                    KoeInlineActionButton(title: "切换为录音豆") {
                        store.send(.selectCaptureSource(source: "bean"))
                    }
                }
                Spacer(minLength: 4)
                KoeActionButton("开始会议", systemImage: "waveform", isPrimary: true) {
                    store.send(.startSystemAudioMeeting)
                }
                KoeActionButton("记闪记", systemImage: "pencil") {
                    store.startCapture(.quickNote, stayOnPage: true)
                }
            }
            .lineLimit(1)
            if let hint = hardwareHint(picker, dji: dji) {
                Button { store.send(.navigate(section: "capture")) } label: {
                    Text(hint)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textSecondary)
                        .lineLimit(1)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .padding(AppSpacing.lg)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
    }

    private func captureBadge(_ picker: ModePickerSnapshot?, dji: DjiSnapshot) -> String {
        guard picker?.djiState == "rx_ready" else { return picker?.djiBadge ?? "DJI 未连接" }
        let online = dji.transmitters.filter { $0.connected && !$0.charging }
        let status = online.count > 1 ? "\(online.count)TX 离仓" : picker?.djiSummary ?? "已就绪"
        return [status, dji.rxChannelMode.map(DjiHardwareSettingsSection.channelModeBadge)].compactMap { $0 }
            .joined(separator: "  ")
    }

    private func hardwareHint(_ picker: ModePickerSnapshot?, dji: DjiSnapshot) -> String? {
        if picker?.djiState == "case_mounted" {
            let pending = dji.volumes.reduce(0) { $0 + $1.pendingCount }
            let lowSpace = dji.transmitters.contains { $0.connected && ($0.recordingTimeRemainingTenths ?? .max) < 30 }
            let summary = pending > 0 ? "\(pending) 个文件待导入" : picker?.djiSummary ?? "充电仓已连接"
            return lowSpace ? "\(summary)  剩余空间不足 3 小时，可查看安全清理" : summary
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
                            } else {
                                KoeActionButton("完成") { store.send(.completeTask(itemId: item.id, completed: true)) }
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
                        } else {
                            KoeInlineActionButton(title: "查看记录") {
                                store.send(.navigate(section: "records"))
                            }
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
            if record.effectiveMode != "meeting" {
                KoeActionButton("转为会议纪要") { store.promoteRecordToMeeting(recordID: record.id) }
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
