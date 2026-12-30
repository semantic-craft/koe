import SwiftUI

struct TodayView: View {
    let store: HostSessionStore
    @State private var showBeanGuide = false
    @State private var showDjiGuide = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: AppSpacing.page) {
                if store.activeCaptureMode != nil {
                    ActiveCaptureBar(store: store, compact: true)
                } else {
                    sourceStrip(store.today)
                }
                if store.today.hasRecordingActions {
                    KoeCard {
                        TodayRecordingActions(today: store.today, secondary: AppColors.textSecondary) { store.send($0) }
                    }
                }
                TodayTimeline(store: store)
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
        let dji = store.djiSlice
        let input = today.captureSelectedLabel
        let studio = store.captureStudio.studio
        let includesSystem = studio.includeSystemAudio && studio.canIncludeSystemAudio
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: AppSpacing.sm) {
                deviceButton("安克录音豆", icon: "waveform.badge.mic", detail: beanDetail(today)) {
                    showBeanGuide.toggle()
                }
                .accessibilityIdentifier(KoeAccessibilityID.Today.beanGuideButton)
                .popover(isPresented: $showBeanGuide) { BeanDevicePopoverView(store: store) }

                Rectangle()
                    .fill(AppColors.border.opacity(0.75))
                    .frame(width: 0.5, height: 22)

                deviceButton("DJI Mic Mini 2S", icon: "mic.badge.plus", detail: djiDetail(dji)) {
                    showDjiGuide.toggle()
                }
                .accessibilityIdentifier(KoeAccessibilityID.Today.djiGuideButton)
                .popover(isPresented: $showDjiGuide) { DjiDevicePopoverView(store: store) }
            }
            .padding(.horizontal, AppSpacing.sm)
            .padding(.vertical, AppSpacing.xs)

            KoeHairlineDivider()

            HStack(spacing: AppSpacing.sm) {
                Button {
                    store.send(.navigate(section: "capture"))
                } label: {
                    HStack(spacing: AppSpacing.xs) {
                        Text(studio.canStart ? "音源" : "暂不可录")
                            .foregroundStyle(studio.canStart ? AppColors.textMuted : AppColors.warning)
                        Text(input)
                            .foregroundStyle(AppColors.textPrimary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        if includesSystem {
                            Image(systemName: "speaker.wave.2").accessibilityLabel("同时录系统声音")
                        }
                        Image(systemName: "chevron.right")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(AppColors.textMuted)
                    }
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .padding(.horizontal, AppSpacing.xs)
                    .frame(minHeight: 30)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .help("设置音源，当前为「\(input)」" + (includesSystem ? "，同时录系统声音" : ""))
                .accessibilityIdentifier(KoeAccessibilityID.Today.sourceTitleButton)
                .accessibilityValue(input)
                Spacer(minLength: 4)
                KoeActionButton("开始录音", systemImage: "mic.fill", isPrimary: true) {
                    store.startCapture(.quickNote, stayOnPage: true)
                }
                .disabled(!studio.canStart)
                .accessibilityIdentifier(KoeAccessibilityID.Today.startQuickNoteButton)
                KoeActionButton("全天听记", systemImage: "clock") {
                    store.startCapture(.allDay, stayOnPage: true)
                }
                .disabled(!studio.canStart)
                .help("只录麦克风，不录系统声音")
                .accessibilityIdentifier(KoeAccessibilityID.Today.startAllDayButton)
                KoeActionButton("开始会议", systemImage: "waveform") {
                    store.send(.startSystemAudioMeeting)
                }
                .help("录制麦克风和系统声音。录音豆不支持双路，会议会另选可用麦克风。")
                .accessibilityIdentifier(KoeAccessibilityID.Today.startMeetingButton)
            }
            .padding(.horizontal, AppSpacing.md)
            .padding(.vertical, AppSpacing.sm)
        }
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous)
                .stroke(AppColors.border.opacity(0.8), lineWidth: 0.5)
        )
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Today.sourceStrip)
    }

    private func deviceButton(
        _ name: String, icon: String, detail: String, action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: AppSpacing.sm) {
                Image(systemName: icon)
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(AppColors.textSecondary)
                VStack(alignment: .leading, spacing: 1) {
                    Text(name)
                        .fontWeight(.medium)
                        .foregroundStyle(AppColors.textPrimary)
                    Text(detail)
                        .foregroundStyle(AppColors.textMuted)
                }
                Spacer(minLength: 0)
                Image(systemName: "chevron.right")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(AppColors.textMuted)
            }
            .font(.system(size: AppFontSizes.xs))
            .lineLimit(1)
            .frame(maxWidth: .infinity, minHeight: 36, alignment: .leading)
            .padding(.horizontal, AppSpacing.sm)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .accessibilityLabel(name)
        .accessibilityValue(detail)
        .help(detail)
    }

    private func beanDetail(_ today: TodaySlice) -> String {
        if today.deviceConnected {
            return [today.deviceState, today.batteryPercent.map { "\($0)%" }, today.boxBatteryPercent.map { "仓 \($0)%" }]
                .compactMap { $0 }
                .joined(separator: "  ")
        }
        if today.beanControlState == "released" { return "Mac 已断开 · 重新连接" }
        return "按键录音 · 蓝牙取回"
    }

    private func djiDetail(_ dji: DjiSnapshot) -> String {
        if dji.volumes.contains(where: \.importing) { return "正在导入充电仓录音" }
        let pending = dji.volumes.reduce(0) { $0 + $1.pendingCount }
        if pending > 0 { return "充电仓 · \(pending) 个文件待导入" }
        if dji.transmitters.contains(where: { $0.connected && ($0.recordingTimeRemainingTenths ?? .max) < 30 }) {
            return "发射器剩余可录不足 3 小时"
        }
        if dji.isVisible { return store.today.picker?.djiBadge ?? dji.displayStatus }
        return "接收器收音 · 接盒导入"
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
                            KoeHairlineDivider(leadingInset: AppSpacing.lg)
                        }
                    }
                }
                .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Today.pendingActionsSection)
    }
}

struct TodayTimeline: View {
    let store: HostSessionStore
    @State private var hoveredRecordId: String?

    private static func todayBounds() -> (start: UInt64, end: UInt64) {
        let now = Date()
        let startDate = Calendar.current.startOfDay(for: now)
        let endDate = Calendar.current.date(byAdding: .day, value: 1, to: startDate) ?? startDate.addingTimeInterval(86_400)
        return (
            start: UInt64(max(0, startDate.timeIntervalSince1970)),
            end: UInt64(max(0, endDate.timeIntervalSince1970))
        )
    }

    private func filteredTodayRecords(from source: [RecordSnapshot]) -> [RecordSnapshot] {
        let bounds = Self.todayBounds()
        var result: [RecordSnapshot] = []
        result.reserveCapacity(min(source.count, 32))
        for record in source where record.createdAtEpochSec >= bounds.start && record.createdAtEpochSec < bounds.end {
            result.append(record)
        }
        return result
    }

    var body: some View {
        let source = store.recordsSlice.records
        let today = filteredTodayRecords(from: source)
        let lastRecordId = today.last?.id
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
                        if let latest = source.first {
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
                    ForEach(today) { record in
                        timelineRow(record, showDivider: record.id != lastRecordId)
                    }
                }
                .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Today.timelineSection)
    }

    private func timelineRow(_ record: RecordSnapshot, showDivider: Bool) -> some View {
        let isHovered = hoveredRecordId == record.id
        let isMeeting = record.effectiveMode == "meeting"
        return HStack(spacing: AppSpacing.md) {
            Button {
                store.send(.selectRecord(recordId: record.id))
            } label: {
                HStack(spacing: AppSpacing.md) {
                    Text(TimeLabel.timeOfDay(record.createdAtEpochSec))
                        .font(.system(size: AppFontSizes.xs, weight: .medium))
                        .foregroundStyle(AppColors.textMuted)
                        .monospacedDigit()
                        .frame(width: 58, alignment: .leading)
                    Text(isMeeting ? "会议纪要" : record.modeLabel)
                        .font(.system(size: 11, weight: isMeeting ? .semibold : .medium))
                        .foregroundStyle(isMeeting ? AppColors.textPrimary : AppColors.textMuted)
                        .frame(width: 54, alignment: .leading)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(record.title)
                            .font(.system(size: AppFontSizes.sm, weight: .medium))
                            .foregroundStyle(AppColors.textPrimary)
                            .lineLimit(1)
                        Text("\(TimeLabel.duration(record.durationMs)) · \(record.source)")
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
            .focusEffectDisabled()
            .accessibilityIdentifier(KoeAccessibilityID.Today.timelineRow(record.id))
            if !isMeeting {
                KoeInlineActionButton(title: "转为会议纪要", tint: AppColors.textSecondary) {
                    store.promoteRecordToMeeting(recordID: record.id)
                }
                .opacity(isHovered ? 1 : 0.001)
                .accessibilityIdentifier(KoeAccessibilityID.Today.timelinePromoteButton(record.id))
            }
        }
        .padding(.horizontal, AppSpacing.lg)
        .padding(.vertical, 9)
        .background(isHovered ? AppColors.hoverFill.opacity(0.45) : Color.clear)
        .overlay(alignment: .bottom) {
            if showDivider {
                KoeHairlineDivider(leadingInset: AppSpacing.lg)
            }
        }
        .onHover { hovering in
            if hovering {
                hoveredRecordId = record.id
            } else if hoveredRecordId == record.id {
                hoveredRecordId = nil
            }
        }
    }
}
