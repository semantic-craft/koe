import KoeAppleCore
import SwiftUI

struct IOSTodayView: View {
    let store: HostSessionStore
    let onOpenDevice: () -> Void
    let onOpenWorkspace: (IOSModeWorkspaceRoute) -> Void
    var onOpenRecording: (HostCommand) -> Void = { _ in }
    var onAsk: () -> Void = {}
    var onSettings: (IOSSettingsFocusSection) -> Void = { _ in }
    var isVisible = true
    @State private var showingPhone = false
    @State private var pendingWorkspace: IOSModeWorkspaceRoute?
    @State private var selectedFile: UInt32?
    @State private var expandedFile: UInt32?
    @State private var collapsedRecord: String?
    @State private var readingPosition: String?

    private var hero: DeviceFileSnapshot? {
        let files = store.device.files
        if let selectedFile, let selected = files.first(where: { $0.id == selectedFile }) { return selected }
        if let first = files.first { return first }
        guard !store.device.connected, let last = store.records.first(where: { $0.beanOfflineNote == true }) else { return nil }
        return DeviceFileSnapshot(id: 0, title: last.title, durationMs: last.durationMs, synced: true,
                                  displayTitle: last.displayTitle, createdAtEpochSec: last.createdAtEpochSec,
                                  entryRecordId: last.id, recordStage: last.recordStage)
    }

    var body: some View {
        let device = store.device
        let file = hero
        let detail = store.recordDetail.detail.flatMap { $0.id == file?.localID ? $0 : nil }
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let file {
                    IOSBeanHeroCard(store: store, file: file, detail: detail, openSettings: onSettings)
                        .background {
                            if let detail, !detail.segments.isEmpty {
                                IOSTranscriptAnchor().id(detail.id)
                            }
                        }
                    if let detail, !detail.segments.isEmpty {
                        transcript(detail)
                    }
                    let others = device.files.filter { $0.id != file.id }
                    if !others.isEmpty { otherRecordings(others) }
                } else if device.transferInterrupted {
                    IOSCard { IOSBeanReconnect(store: store) }
                } else if device.connected {
                    IOSCard {
                        if device.catalogLoading {
                            ProgressView("正在读取录音清单…")
                        } else {
                            Text("录音豆上还没有录音").font(IOSFonts.headline)
                            Button("查看录音豆", action: onOpenDevice).frame(minHeight: 44)
                        }
                    }
                } else {
                    IOSBeanConnectCard(store: store, onOpenDevice: onOpenDevice)
                }
                Button("用手机直接录", systemImage: "mic") { showingPhone = true }
                    .font(IOSFonts.subheadlineSemibold)
                    .foregroundStyle(IOSColors.textSecondary)
                    .frame(maxWidth: .infinity, minHeight: 44)
                    .accessibilityIdentifier("phone-capture")
                if store.today.hasRecordingActions {
                    DisclosureGroup {
                        TodayRecordingActions(today: store.today, secondary: IOSColors.textSecondary, open: onOpenRecording)
                    } label: {
                        let count = store.today.pendingQueue.totalCount
                        Text(count > 0 ? "待处理录音 · \(count) 条" : "继续收听")
                            .font(IOSFonts.subheadlineMedium)
                    }
                    .foregroundStyle(IOSColors.textSecondary)
                    .tint(IOSColors.textSecondary)
                    .padding(.horizontal, 12)
                }
            }
            .scrollTargetLayout()
            .frame(maxWidth: 720)
            .padding(16)
            .frame(maxWidth: .infinity)
        }
        .scrollPosition(id: $readingPosition)
        .background(IOSColors.bgPanel)
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: $showingPhone, onDismiss: {
            if let pendingWorkspace {
                self.pendingWorkspace = nil
                onOpenWorkspace(pendingWorkspace)
            }
        }) {
            IOSPhoneCaptureSheet(store: store) { pendingWorkspace = $0 }
        }
        .task(id: isVisible ? file?.localID : nil) {
            guard isVisible, let id = file?.localID, store.navigation.detailId != id,
                  !store.playback.isPlaying else { return }
            store.send(.selectRecord(recordId: id))
        }
        .onChange(of: device.files.first?.id) { previous, _ in
            selectedFile = readingPosition == nil ? nil : selectedFile ?? previous
        }
    }

    @ViewBuilder private func transcript(_ detail: RecordDetailSnapshot) -> some View {
        let expanded = collapsedRecord != detail.id
        Button {
            collapsedRecord = expanded ? detail.id : nil
        } label: {
            HStack {
                Text(detail.recordStage == "transcribing" ? "已转出的文字" : "转写原文").font(IOSFonts.headline)
                Spacer()
                Text(expanded ? "收起" : "展开").font(IOSFonts.footnoteMedium)
                Image(systemName: expanded ? "chevron.up" : "chevron.down").font(IOSFonts.caption)
            }
            .foregroundStyle(IOSColors.textPrimary)
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        if expanded {
            ForEach(detail.segments) { segment in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    IOSSegmentPlaybackButton(store: store, recordID: detail.id, segment: segment, detail: detail)
                    Text(segment.text)
                        .font(IOSFonts.subheadlineMedium)
                        .foregroundStyle(IOSColors.textPrimary)
                        .lineSpacing(4)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .textSelection(.enabled)
                }
                .background(store.recordDetail.focusSegmentId == segment.id ? IOSColors.brandSoft : Color.clear)
                .overlay(alignment: .top) { Divider() }
                .id(segment.id)
            }
        }
        Button("问这条录音", systemImage: "bubble.left") {
            if store.sendReturningError(.setAskScope(scope: "record", recordId: detail.id)) == nil { onAsk() }
        }
        .font(IOSFonts.headline)
        .frame(maxWidth: .infinity, minHeight: 44)
        .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.control))
    }

    private func otherRecordings(_ files: [DeviceFileSnapshot]) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("录音豆上的其他录音").font(IOSFonts.headline)
            VStack(spacing: 0) {
                ForEach(files) { file in
                    if file.id != files.first?.id { Divider() }
                    Button {
                        if let id = file.localID {
                            onOpenRecording(.selectRecord(recordId: id))
                        } else {
                            expandedFile = expandedFile == file.id ? nil : file.id
                        }
                    } label: {
                        fileLabel(file)
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("bean-file-\(file.id)")
                    if expandedFile == file.id && file.localID == nil {
                        IOSBeanQueueChoices(fileId: file.id) { command in
                            guard store.sendReturningError(command) == nil else { return }
                            if case .queueBeanRecording(_, true) = command { selectedFile = file.id }
                            expandedFile = nil
                        }
                        .padding(.bottom, 12)
                    }
                }
            }
            .padding(.horizontal, 16)
            .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
        }
    }

    private func fileLabel(_ file: DeviceFileSnapshot) -> some View {
        HStack(spacing: 10) {
            Image(systemName: file.recordStage == "ready" ? "text.book.closed" : "waveform")
                .foregroundStyle(IOSColors.textSecondary)
            VStack(alignment: .leading, spacing: 4) {
                Text(file.visibleTitle).font(IOSFonts.subheadlineSemibold).lineLimit(2)
                Text(IOSRecordingLabel.duration(file.durationMs)).font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
            }
            Spacer(minLength: 4)
            Text(file.shortStatus).font(IOSFonts.footnoteMedium)
                .foregroundStyle(file.recordStage == "ready" ? IOSColors.success : IOSColors.textSecondary)
            Image(systemName: "chevron.right").font(IOSFonts.caption).foregroundStyle(IOSColors.textMuted)
        }
        .monospacedDigit()
        .frame(minHeight: 70)
        .contentShape(Rectangle())
    }
}

struct IOSBeanQueueChoices: View {
    let fileId: UInt32
    let send: (HostCommand) -> Void

    var body: some View {
        HStack {
            Button("排在后面") { send(.queueBeanRecording(fileId: fileId, prioritize: false)) }
                .frame(maxWidth: .infinity, minHeight: 44)
                .foregroundStyle(IOSColors.textPrimary)
                .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
            Button("优先取回这条") { send(.queueBeanRecording(fileId: fileId, prioritize: true)) }
                .frame(maxWidth: .infinity, minHeight: 44)
                .background(IOSColors.brandSoft, in: RoundedRectangle(cornerRadius: IOSRadii.control))
        }
        .font(IOSFonts.footnoteSemibold)
    }
}

// SwiftUI 17 can keep the same row visible but shift it by the change in header height.
// Compensate only when reading below the header, without scrolling on initial layout.
private struct IOSTranscriptAnchor: UIViewRepresentable {
    func makeUIView(context: Context) -> AnchorView {
        let view = AnchorView()
        view.isUserInteractionEnabled = false
        return view
    }

    func updateUIView(_ view: AnchorView, context: Context) {}

    final class AnchorView: UIView {
        private var lastSize: CGSize?

        override func layoutSubviews() {
            super.layoutSubviews()
            defer { lastSize = bounds.size }
            guard let lastSize, lastSize.width == bounds.width, lastSize.height != bounds.height else { return }
            var parent = superview
            while let view = parent, !(view is UIScrollView) { parent = view.superview }
            guard let scroll = parent as? UIScrollView else { return }
            let top = convert(bounds, to: scroll).minY
            guard top + lastSize.height <= scroll.bounds.minY else { return }
            scroll.contentOffset.y += bounds.height - lastSize.height
        }
    }
}
