import SwiftUI

struct TodayView: View {
    let store: HostSessionStore

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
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
            .padding(24)
            .frame(maxWidth: 960, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
    }

    func sourceStrip(_ today: TodaySlice) -> some View {
        let picker = today.picker
        let dji = store.djiSlice
        let beanOnly = today.deviceConnected && (picker?.djiState ?? "disconnected") == "disconnected"
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Circle().fill(beanOnly ? AppColors.success : dji.statusColor).frame(width: 7, height: 7)
                Button {
                    store.send(.navigate(section: "capture"))
                } label: {
                    Text(beanOnly ? "录音豆" : dji.displayName)
                        .font(.system(size: AppFontSizes.sm, weight: .semibold))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain).help("设置音源")
                KoeBadge(beanOnly ? today.deviceState : captureBadge(picker, dji: dji))
                if beanOnly && picker?.canSwitchToBean == true {
                    Button("切换为录音豆") { store.send(.selectCaptureSource(source: "bean")) }
                        .buttonStyle(.borderless)
                }
                Spacer(minLength: 2)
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
                    Text(hint).contentShape(Rectangle())
                }
                .buttonStyle(.plain).font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
            }
        }
        .padding(14)
        .background(AppColors.bgPanel, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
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
        return VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("待确认行动").font(.headline)
                Spacer()
                Button("查看全部与记忆 ›") { store.send(.navigate(section: "tasks")) }
                    .buttonStyle(.borderless)
            }
            if pending.isEmpty {
                Text("暂无待处理行动").foregroundStyle(AppColors.textMuted)
            }
            ForEach(pending) { item in
                HStack {
                    Text(item.text).lineLimit(2)
                    Spacer()
                    if item.state == "proposed" {
                        KoeActionButton("确认") { store.send(.reviewItem(itemId: item.id, decision: .accept)) }
                    } else {
                        KoeActionButton("完成") { store.send(.completeTask(itemId: item.id, completed: true)) }
                    }
                }
            }
        }
    }
}

struct TodayTimeline: View {
    let store: HostSessionStore
    let date: Date

    var records: [RecordSnapshot] {
        guard let day = Calendar.current.dateInterval(of: .day, for: date) else { return [] }
        let start = day.start.timeIntervalSince1970
        let end = day.end.timeIntervalSince1970
        return store.records.filter { (start..<end).contains(Double($0.createdAtEpochSec)) }
    }

    var body: some View {
        let today = records
        VStack(alignment: .leading, spacing: 12) {
            Text("今日时间轴").font(.headline)
            if today.isEmpty {
                HStack {
                    Text("今天还没有记录").foregroundStyle(AppColors.textMuted)
                    Spacer()
                    if let latest = store.records.first {
                        Button("最近记录  " + latest.title) { store.send(.selectRecord(recordId: latest.id)) }
                            .lineLimit(1).buttonStyle(.borderless)
                    } else {
                        Button("查看记录") { store.send(.navigate(section: "records")) }.buttonStyle(.borderless)
                    }
                }.padding(16).background(AppColors.bgPanel, in: RoundedRectangle(cornerRadius: AppRadii.control))
            } else {
                LazyVStack(spacing: 0) {
                    ForEach(today) { record in
                        timelineRow(record)
                        Divider()
                    }
                }
            }
        }
    }

    private func timelineRow(_ record: RecordSnapshot) -> some View {
        HStack(spacing: 12) {
            Button {
                store.send(.selectRecord(recordId: record.id))
            } label: {
                HStack(spacing: 12) {
                    Text(Date(timeIntervalSince1970: Double(record.createdAtEpochSec)), style: .time)
                        .monospacedDigit()
                    KoeBadge(record.effectiveMode == "meeting" ? "会议纪要" : record.modeLabel)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(record.title).font(.body.weight(.medium)).lineLimit(1)
                        Text("\(TimeLabel.duration(record.durationMs))  \(record.source)")
                            .font(.caption).foregroundStyle(AppColors.textSecondary)
                    }
                    Spacer()
                }.contentShape(Rectangle())
            }.buttonStyle(.plain)
            if record.effectiveMode != "meeting" {
                KoeActionButton("转为会议纪要") { store.promoteRecordToMeeting(recordID: record.id) }
            }
        }.padding(.vertical, 10)
    }
}
