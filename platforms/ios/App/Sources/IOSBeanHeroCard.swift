import KoeAppleCore
import SwiftUI

struct IOSBeanConnectCard: View {
    let store: HostSessionStore
    let onOpenDevice: () -> Void
    @State private var showingHelp = false

    var body: some View {
        let device = store.device
        let waiting = device.phase != "disconnected" && store.today.beanControlState != "released"
        VStack(spacing: 16) {
            ZStack {
                Circle().stroke(IOSColors.border.opacity(0.55))
                Circle().stroke(IOSColors.border).padding(28)
                Image("BeanConnectCase").resizable().scaledToFit().padding(16)
            }
            .frame(maxWidth: 280)
            .aspectRatio(1, contentMode: .fit)
            .accessibilityHidden(true)
            .padding(.vertical, 12)
            Text("首次连接录音豆").font(.title2.bold())
            Text("把录音豆放入充电仓，靠近手机")
                .foregroundStyle(IOSColors.textSecondary)
                .multilineTextAlignment(.center)
            if waiting {
                ProgressView(device.beanStatusLabel(released: false)).tint(IOSColors.brand)
                Button("查看连接状态", action: onOpenDevice).frame(minHeight: 44)
            } else {
                Button("连接录音豆", systemImage: "antenna.radiowaves.left.and.right") {
                    guard !store.device.isReconnectingOffline else { return }
                    store.bridgeActions.requestBleScan()
                }
                .buttonStyle(IOSBeanButtonStyle())
                .accessibilityIdentifier("bean-connect")
            }
            Button {
                showingHelp.toggle()
            } label: {
                HStack {
                    Text("找不到录音豆？")
                    Image(systemName: showingHelp ? "chevron.up" : "chevron.down")
                }
                .font(IOSFonts.footnoteSemibold)
                .foregroundStyle(IOSColors.textSecondary)
                .frame(minHeight: 44)
            }
            .accessibilityValue(showingHelp ? "已展开" : "已收起")
            if showingHelp {
                Text("短按充电仓下方的按钮。若已连到 Mac，请在 Koe 的「录音豆」菜单选「切回手机」。")
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
            }
        }
        .padding(24)
        .frame(maxWidth: .infinity)
        .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
    }
}

struct IOSBeanHeroCard: View {
    let store: HostSessionStore
    let file: DeviceFileSnapshot
    let detail: RecordDetailSnapshot?
    let openSettings: (IOSSettingsFocusSection) -> Void

    private var stage: String? { detail?.recordStage ?? file.recordStage }
    private var local: Bool {
        store.settings.provider.meetingAudioPolicy != "cloud_allowed" || store.settings.speech.engine == "apple_speech"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if detail?.needsTextSummaryConsent != true {
                header
            }
            content
        }
        .padding(20)
        .frame(maxWidth: .infinity, alignment: .leading)
        .foregroundStyle(IOSColors.textPrimary)
        .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
    }

    private var header: some View {
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 6) {
                Text(detail?.currentMinutes?.title ?? file.visibleTitle).font(.title2.bold())
                let duration = IOSRecordingLabel.duration(file.durationMs)
                let titleIncludesTime = detail?.currentMinutes == nil && file.recordTitle == nil && file.displayTitle != nil
                let time = titleIncludesTime ? nil : file.createdAtEpochSec.map(IOSRecordingLabel.time)
                Text(time.map { "\($0) · \(duration)" } ?? duration)
                    .font(IOSFonts.subheadline).foregroundStyle(IOSColors.textSecondary).monospacedDigit()
            }
            Spacer(minLength: 0)
            if detail?.currentMinutes == nil {
                Image("BeanConnected").resizable().scaledToFit().frame(width: 56, height: 56)
                    .overlay(alignment: .bottomTrailing) {
                        Circle().fill(store.device.connected ? IOSColors.success : IOSColors.warning)
                            .frame(width: 10, height: 10)
                    }
                    .accessibilityHidden(true)
            }
        }
    }

    @ViewBuilder private var content: some View {
        let device = store.device
        if file.localID == nil && device.transferInterrupted &&
            (file.downloading || !device.files.contains(where: \.downloading)) {
            Divider()
            IOSBeanReconnect(store: store)
        } else if file.localID == nil && file.queuedForTranscribe {
            VStack(spacing: 10) {
                if file.downloading {
                    IOSDayring {
                        Circle().stroke(IOSColors.bgSubtle, lineWidth: 8)
                        Circle().trim(from: 0, to: min(1, max(0, device.progress)))
                            .stroke(IOSColors.brand, style: StrokeStyle(lineWidth: 8, lineCap: .round))
                            .rotationEffect(.degrees(-90))
                        VStack(spacing: 6) {
                            Text(device.transferLabel).font(.largeTitle.bold()).monospacedDigit()
                            Text("正在取回").font(IOSFonts.subheadline).foregroundStyle(IOSColors.textSecondary)
                        }
                    }
                    .frame(width: 172, height: 172)
                } else {
                    ProgressView().tint(IOSColors.brand)
                }
                Text("已排队，传完自动转写").font(IOSFonts.headline)
                Text("不用守着，可以先看其他录音").font(IOSFonts.footnote).foregroundStyle(IOSColors.textSecondary)
            }
            .frame(maxWidth: .infinity)
        } else if let detail, detail.needsTextSummaryConsent || IOSProcessingGuidance.hasSpeechCard(detail, speech: store.settings.speech) {
            if !detail.needsTextSummaryConsent { Divider() }
            IOSProcessingGuidance(store: store, detail: detail, openSettings: openSettings)
        } else {
            switch stage {
            case "transcribing", "summarizing":
                processing
            case "failed", "no_speech":
                recovery
            case "ready", "needs_consent":
                if let detail {
                    results(detail)
                } else {
                    openDetail
                }
            default:
                primaryAction
            }
        }
    }

    private var primaryAction: some View {
        VStack(spacing: 12) {
            IOSDayring {
                Button {
                    if file.synced && store.device.files.isEmpty, let id = file.localID {
                        store.send(.transcribe(recordId: id))
                    } else {
                        store.send(.queueBeanRecording(fileId: file.id, prioritize: true))
                    }
                } label: {
                    VStack(spacing: 8) {
                        Image(systemName: "waveform").font(.title)
                        Text("转成文字").font(.title2.bold())
                        if store.settings.provider.textSummaryConsent == "allowed" {
                            Text("并整理重点").font(IOSFonts.subheadlineSemibold)
                        }
                    }
                    .foregroundStyle(IOSColors.onAccent)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(IOSColors.brand, in: Circle())
                    .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("bean-transcribe")
                .disabled(store.device.recording || store.device.stopping)
            }
            .frame(width: 210, height: 210)
            if file.downloading {
                Text("正在后台取回 \(store.device.transferLabel) · 不用等，点一下先排队")
            } else if store.device.recording || store.device.stopping {
                Text("结束录音后就能取回")
            } else if file.queued {
                Text("正在排队取回")
            }
            Label(local ? "原音只留手机" : "云端转写会上传音频", systemImage: local ? "lock" : "icloud.and.arrow.up")
        }
        .font(IOSFonts.footnote)
        .foregroundStyle(IOSColors.textSecondary)
        .frame(maxWidth: .infinity)
        .multilineTextAlignment(.center)
    }

    private var processing: some View {
        VStack(spacing: 10) {
            IOSDayring {
                Circle().stroke(IOSColors.bgSubtle, lineWidth: 8)
                ProgressView().controlSize(.large).tint(IOSColors.brand)
            }
            .frame(width: 190, height: 190)
            if stage == "summarizing" {
                Text("正在整理重点…").font(IOSFonts.headline)
            } else {
                Text(local ? "正在手机上转成文字…" : "正在云端转成文字…").font(IOSFonts.headline)
                Text(local ? "原音留在手机，不上传" : "正在使用已授权的云端语音服务")
                    .font(IOSFonts.footnote).foregroundStyle(IOSColors.textSecondary)
            }
        }
        .frame(maxWidth: .infinity)
    }

    @ViewBuilder private var recovery: some View {
        let silent = stage == "no_speech"
        Divider()
        Image(systemName: "exclamationmark.circle").font(.title).foregroundStyle(IOSColors.warning)
        Text(silent ? "未检测到说话声 · 原音已保存" : "转写没有完成").font(IOSFonts.title3)
        if let detail {
            if let hint = detail.transcriptionRetryHint {
                Text(hint).font(IOSFonts.footnote).foregroundStyle(IOSColors.textSecondary)
            }
            Button(silent ? "重新转写" : "原地重试转写") {
                store.send(.transcribe(recordId: detail.id))
            }
            .buttonStyle(IOSBeanButtonStyle())
            Button("先听原音") {
                guard store.navigation.detailId == detail.id, store.navigation.hasPlayableDetailAsset else { return }
                store.send(.playback(isPlaying: true))
            }
            .buttonStyle(IOSBeanButtonStyle(primary: false))
            .disabled(!store.playback.canRequestPlayback || !store.navigation.hasPlayableDetailAsset)
            Button("检查语音设置") { openSettings(.speech) }
                .frame(maxWidth: .infinity, minHeight: 44)
        } else {
            openDetail
        }
    }

    @ViewBuilder private var openDetail: some View {
        if let id = file.localID {
            Button("查看这条录音") { store.send(.selectRecord(recordId: id)) }
                .buttonStyle(IOSBeanButtonStyle())
        }
    }

    @ViewBuilder private func results(_ detail: RecordDetailSnapshot) -> some View {
        if let overview = detail.currentMinutes?.overview ?? detail.visibleSummary.first?.text, !overview.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Label("重点", systemImage: "sparkles").font(IOSFonts.headline).foregroundStyle(IOSColors.brand)
                Text(overview).font(IOSFonts.subheadline).lineSpacing(4).textSelection(.enabled)
            }
        } else {
            IOSProcessingGuidance(store: store, detail: detail, openSettings: openSettings)
            if store.settings.provider.textSummaryConsent != "local_only",
               !IOSProcessingGuidance.needsTextSetup(detail, provider: store.settings.provider) {
                Button("整理重点") { store.send(.summarize(recordId: detail.id)) }
                    .buttonStyle(IOSBeanButtonStyle(primary: false))
            }
        }
        let tasks = store.recordDetail.recordTasks
        if !tasks.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                Label("要做的事", systemImage: "checklist").font(IOSFonts.headline).foregroundStyle(IOSColors.brand)
                ForEach(tasks) { task in
                    Button {
                        if task.state == "proposed", store.sendReturningError(.reviewItem(itemId: task.id, decision: .accept)) != nil { return }
                        store.send(.completeTask(itemId: task.id, completed: !task.completed))
                    } label: {
                        HStack {
                            Image(systemName: task.completed ? "checkmark.circle.fill" : "circle")
                                .font(.title3).foregroundStyle(task.completed ? IOSColors.success : IOSColors.textMuted)
                            Text(task.text).strikethrough(task.completed)
                        }
                        .font(IOSFonts.subheadlineMedium)
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityValue(task.completed ? "已完成" : "未完成")
                }
            }
        }
    }
}

private struct IOSDayring<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        ZStack {
            Circle().strokeBorder(IOSColors.brand.opacity(0.48), style: StrokeStyle(lineWidth: 10, dash: [2, 7]))
                .accessibilityHidden(true)
            ZStack { content() }.padding(21)
        }
    }
}

struct IOSBeanReconnect: View {
    let store: HostSessionStore

    var body: some View {
        let device = store.device
        let waiting = device.isReconnectingOffline || device.phase != "disconnected"
        VStack(alignment: .leading, spacing: 14) {
            Image(systemName: "antenna.radiowaves.left.and.right.slash").font(.title).foregroundStyle(IOSColors.warning)
            Text("已取回 \(device.transferLabel) · 进度已保存").font(IOSFonts.title3)
            Text("把录音豆靠近手机，连上后会接着传。").foregroundStyle(IOSColors.textSecondary)
            if device.files.contains(where: \.queuedForTranscribe) {
                Text("已为你排好转写。").font(IOSFonts.footnote)
            }
            ProgressView(value: min(1, max(0, device.progress))).tint(IOSColors.warning)
            if waiting {
                ProgressView("正在重新连接录音豆…")
            } else {
                Button("重新连接并继续") {
                    guard !store.device.isReconnectingOffline else { return }
                    store.bridgeActions.requestBleScan()
                }
                .buttonStyle(IOSBeanButtonStyle())
            }
        }
    }
}
