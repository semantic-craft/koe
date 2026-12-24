import KoeAppleCore
import SwiftUI

enum IOSRecordDetailTab: String, CaseIterable, Identifiable {
    case summary = "纪要"
    case transcript = "原文"
    case highlights = "重点"

    var id: String { rawValue }
}

private struct TranscriptScrollTrigger: Equatable {
    let recordId: String
    let focus: String?
    let generation: UInt64
    let targetId: String?
}

struct IOSRecordDetailView: View {
    let store: HostSessionStore
    let recordId: String
    var onOpenRelatedSource: (SourceSnapshot) -> Void = { _ in }
    var onAsk: () -> Void = {}
    #if DEBUG
    var inspectOnAppear: ((Self) -> Void)?
    #endif
    @Environment(\.dismiss) private var dismiss
    @State private var edit: IOSRecordEdit?
    @Environment(IOSFileActions.self) private var files

    @State private var highlightJumpGeneration: UInt64 = 0
    @State private var highlightJumpTargetId: String?
    @State private var selectedTab: IOSRecordDetailTab = .summary

    var body: some View {
        let slice = store.recordDetail
        let detail = slice.detail?.id == recordId ? slice.detail : nil
        let fallbackRecord = detail == nil ? store.records.first(where: { $0.id == recordId }) : nil
        let focus = focusTarget

        VStack(spacing: 0) {
            Picker("内容视图", selection: $selectedTab) {
                ForEach(IOSRecordDetailTab.allCases) { tab in
                    Text(tab.rawValue).tag(tab)
                }
            }
            .pickerStyle(.segmented)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .background(IOSColors.bgPanel)

            if let detail {
                let highlights = RecordDetailSnapshot.deduplicatedHighlights(detail.highlights)
                if !highlights.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 8) {
                            ForEach(highlights, id: \.segmentId) { source in
                                let preview = RecordDetailSnapshot.highlightPreviewQuote(source.quote)
                                Button("★ \(TimeLabel.duration(source.startMs)) \(preview)") {
                                    jumpToHighlight(source)
                                }
                                .font(.footnote.monospacedDigit())
                                .lineLimit(1)
                                .buttonStyle(.bordered)
                                .buttonBorderShape(.capsule)
                                .accessibilityIdentifier("record-detail-highlight-chip-\(source.segmentId)")
                            }
                        }
                        .padding(.horizontal, 16)
                    }
                }
            }

            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 14) {
                        if let detail {
                            headerCard(detail)
                            switch selectedTab {
                            case .summary:
                                summarySection(detail, slice: slice)
                            case .transcript:
                                let chapters = detail.visibleChapters
                                if !chapters.isEmpty {
                                    IOSCard {
                                        VStack(alignment: .leading, spacing: 8) {
                                            Text("章节").font(.headline)
                                            ForEach(chapters.indices, id: \.self) { index in
                                                let chapter = chapters[index]
                                                Button {
                                                    guard let source = detail.transcriptSource(chapter.segmentId) else { return }
                                                    openSource(source)
                                                    proxy.scrollTo(source.segmentId, anchor: .center)
                                                } label: {
                                                    HStack {
                                                        Text(TimeLabel.duration(chapter.startMs)).monospacedDigit()
                                                        Text(chapter.title).multilineTextAlignment(.leading)
                                                    }
                                                    .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                                                }
                                            }
                                        }
                                    }
                                }
                                transcriptSection(detail, focusSegmentId: focus)
                            case .highlights:
                                highlightsSection(detail)
                            }
                        } else if let record = fallbackRecord {
                            IOSCard {
                                VStack(alignment: .leading, spacing: 8) {
                                    Text(record.title)
                                        .font(.system(size: AppFontSizes.lg, weight: .semibold))
                                        .foregroundStyle(IOSColors.textPrimary)
                                    Text(record.listPreview ?? record.status)
                                        .font(.system(size: AppFontSizes.sm))
                                        .foregroundStyle(IOSColors.textSecondary)
                                }
                            }
                        } else {
                            IOSEmptyState(
                                icon: "doc.text",
                                title: "未找到记录详情",
                                detail: "该记录可能已移入回收站。"
                            )
                        }
                    }
                    .frame(maxWidth: 760)
                    .padding(16)
                    .frame(maxWidth: .infinity)
                }
                .background(IOSColors.bgPanel)
                .task(id: TranscriptScrollTrigger(
                    recordId: recordId, focus: selectedTab == .transcript ? focus : nil,
                    generation: highlightJumpGeneration, targetId: highlightJumpTargetId
                )) {
                    guard selectedTab == .transcript, let focus = focus ?? highlightJumpTargetId else { return }
                    for pass in 0..<2 {
                        if pass == 0 {
                            await Task.yield()
                        } else {
                            try? await Task.sleep(for: .milliseconds(20))
                        }
                        guard !Task.isCancelled else { return }
                        proxy.scrollTo(focus, anchor: .center)
                    }
                }
            }

            IOSDjiPlaybackLanes(store: store, recordId: recordId)
            IOSPlayerBarView(store: store, recordId: recordId)
        }
        .sheet(item: $edit) {
            IOSRecordEditorSheet(store: store, edit: $0)
                .tint(IOSColors.brand)
        }
        .navigationTitle(detail?.title ?? fallbackRecord?.title ?? "记录详情")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                if let detail {
                    detailMenu(detail)
                }
            }
        }
        .onChange(of: [recordId, focus]) {
            if focus != nil { selectedTab = .transcript }
        }
        .onAppear {
            #if DEBUG
            inspectOnAppear?(self)
            #endif
            if focus != nil { selectedTab = .transcript }
            if store.recordDetail.detail?.id != recordId {
                store.send(.selectRecord(recordId: recordId))
            }
        }
    }

    var focusTarget: String? {
        let slice = store.recordDetail
        guard let detail = slice.detail, detail.id == recordId, let id = slice.focusSegmentId,
              !id.isEmpty, detail.segments.contains(where: { $0.id == id }) else { return nil }
        return id
    }

    private func detailMenu(_ detail: RecordDetailSnapshot) -> some View {
        Menu {
            Button("重命名") { edit = .title(detail) }
                .accessibilityIdentifier("detail-rename")
            Button("问这条记录") {
                if store.sendReturningError(.setAskScope(scope: "record", recordId: detail.id)) == nil { onAsk() }
            }
            .accessibilityIdentifier("detail-ask")
            Divider()
            Button("移入回收站", role: .destructive) {
                guard detail.canTrash, store.navigation.savingRecordId != detail.id else { return }
                if store.sendReturningError(.trashRecord(recordId: detail.id)) == nil { dismiss() }
            }
            .disabled(!detail.canTrash || store.navigation.savingRecordId == detail.id)
            .accessibilityIdentifier("detail-trash")
        } label: {
            Label("记录操作", systemImage: "ellipsis.circle")
                .labelStyle(.iconOnly)
        }
        .tint(IOSColors.textPrimary)
        .accessibilityIdentifier("detail-menu")
    }

    private func headerCard(_ detail: RecordDetailSnapshot) -> some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    IOSBadge(detail.modeLabel, tint: IOSColors.accent)
                    IOSBadge(detail.status, tint: IOSColors.textSecondary)
                    Spacer()
                    Text(TimeLabel.duration(detail.durationMs))
                        .font(IOSFonts.captionMedium)
                        .foregroundStyle(IOSColors.textMuted)
                        .monospacedDigit()
                }
                Text("\(TimeLabel.date(detail.createdAtEpochSec))  ·  \(detail.source)  ·  \(detail.segments.count) 段原文")
                    .font(IOSFonts.caption)
                    .foregroundStyle(IOSColors.textMuted)
                    .monospacedDigit()
                VStack(spacing: 6) {
                    HStack(spacing: 8) {
                        IOSPrimaryButton("整理纪要", systemImage: "doc.text", isPrimary: true, fillsWidth: true) {
                            store.send(.summarize(recordId: detail.id))
                        }
                        if detail.canRetranscribe {
                            IOSPrimaryButton("重新转写", systemImage: "waveform", isPrimary: false, fillsWidth: true) {
                                store.send(.transcribe(recordId: detail.id))
                            }
                        }
                    }
                    HStack(spacing: 8) {
                        IOSPrimaryButton(detail.archived ? "取消归档" : "归档", systemImage: "archivebox", isPrimary: false, fillsWidth: true) {
                            store.send(.setRecordArchived(recordId: detail.id, archived: !detail.archived))
                        }
                        .accessibilityIdentifier("detail-archive")
                        IOSPrimaryButton("导出 Markdown", systemImage: "square.and.arrow.up", isPrimary: false, fillsWidth: true) {
                            files.exportRecord(detail.id)
                        }
                        .accessibilityIdentifier("record-export-markdown")
                    }
                }
            }
        }
    }

    @ViewBuilder
    private func summarySection(_ detail: RecordDetailSnapshot, slice: RecordDetailSlice) -> some View {
        let sections = SummarySectionItem.keyed(detail.visibleSummary)
        if detail.minutesStale {
            IOSCard {
                VStack(alignment: .leading, spacing: 8) {
                    Label("原文已修改，当前纪要需要更新", systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(IOSColors.warning)
                    Button("重新整理纪要") { store.send(.summarize(recordId: detail.id)) }
                        .disabled(detail.isProcessing || detail.segments.isEmpty)
                }
            }
        }
        if let original = detail.shortOriginal {
            Text("原话").font(IOSFonts.headline)
            Text(original).textSelection(.enabled)
        } else if let minutes = detail.currentMinutes {
            ForEach(minutes.sections(recordTitle: detail.title)) { section in
                IOSCard {
                    VStack(alignment: .leading, spacing: 10) {
                        Text(section.heading).font(IOSFonts.headline)
                        if !section.body.isEmpty {
                            Text(section.body).lineSpacing(5).textSelection(.enabled)
                        }
                        citations(section.citations, detail: detail)
                        ForEach(section.points.indices, id: \.self) { index in
                            let point = section.points[index]
                            VStack(alignment: .leading, spacing: 6) {
                                Text("•  \(point.label)").lineSpacing(4).textSelection(.enabled)
                                citations(point.citations, detail: detail)
                            }
                            .padding(.leading, 8)
                        }
                    }
                    .font(IOSFonts.subheadline)
                    .foregroundStyle(IOSColors.textPrimary)
                }
            }
        } else if detail.showsEmptyMinutes {
            IOSEmptyState(
                icon: "doc.plaintext",
                title: "暂无纪要摘要",
                detail: "可在原文中标记重点，或点击上方整理纪要生成结构化总结。"
            )
        }
        ForEach(sections) { item in
            IOSCard {
                VStack(alignment: .leading, spacing: 8) {
                    Text(item.section.title).textSelection(.enabled)
                        .font(IOSFonts.headline)
                        .foregroundStyle(IOSColors.textPrimary)
                    Text(item.section.text).textSelection(.enabled)
                        .font(IOSFonts.subheadline)
                        .foregroundStyle(IOSColors.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                    IOSWorkspaceSources(sources: item.section.sources, onOpenSource: openSource)
                }
            }
        }

        if !slice.recordTasks.isEmpty {
            Text("关联待办").font(.headline)
            ForEach(slice.recordTasks) { task in
                IOSTaskCard(store: store, task: task, onOpenSource: openSource)
            }
        }
        if !slice.recordMemories.isEmpty {
            Text("关联记忆").font(.headline)
            ForEach(slice.recordMemories) { memory in
                IOSMemoryCard(store: store, memory: memory, onOpenSource: openSource)
            }
        }
        if detail.currentMinutes != nil {
            Button {
                if store.prepareNextSteps(recordId: detail.id) { onAsk() }
            } label: {
                Label("AI 分析下一步", systemImage: "sparkles").frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
        }
    }

    @ViewBuilder private func citations(_ ids: [String], detail: RecordDetailSnapshot) -> some View {
        if !ids.isEmpty {
            ScrollView(.horizontal) {
                HStack {
                    ForEach(ids.indices, id: \.self) { index in
                        Button("[\(ids[index])]") {
                            if let source = detail.transcriptSource(ids[index]) { openSource(source) }
                        }
                        .buttonStyle(.bordered)
                        .buttonBorderShape(.capsule)
                        .controlSize(.small)
                    }
                }
            }
            .scrollIndicators(.hidden)
        }
    }

    private func jumpToHighlight(_ source: SourceSnapshot) {
        guard source.recordId == recordId,
              let segment = store.recordDetail.detail?.segments.first(where: { $0.id == source.segmentId }),
              store.sendReturningError(.openSource(recordId: recordId, segmentId: source.segmentId)) == nil else { return }
        selectedTab = .transcript
        highlightJumpTargetId = source.segmentId
        highlightJumpGeneration &+= 1
        let playback = store.playback
        if segment.timed != false, playback.recordId == recordId, playback.asset != nil, !playback.isPlaying {
            store.send(.playback(isPlaying: true))
        }
    }

    private func openSource(_ source: SourceSnapshot) {
        guard source.recordId == recordId else {
            onOpenRelatedSource(source)
            return
        }
        if store.sendReturningError(.openSource(recordId: source.recordId, segmentId: source.segmentId)) == nil {
            selectedTab = .transcript
        }
    }

    @ViewBuilder
    private func transcriptSection(_ detail: RecordDetailSnapshot, focusSegmentId: String?) -> some View {
        if detail.segments.isEmpty {
            if detail.status == "无语音" {
                IOSEmptyState(
                    icon: "waveform.slash",
                    title: "未检测到语音",
                    detail: "这段录音未识别到人声，原始录音已保留，可回放或手动重新转写。"
                )
            } else {
                IOSEmptyState(
                    icon: "text.alignleft",
                    title: "暂无原文段落",
                    detail: "录音完成转写后将按时间顺序展示原文。"
                )
            }
        } else {
            ForEach(detail.segments) { segment in
                let isFocused = focusSegmentId == segment.id
                IOSCard(borderColor: isFocused ? IOSColors.brand : IOSColors.border) {
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 8) {
                            IOSSegmentPlaybackButton(store: store, recordID: detail.id, segment: segment)
                            Menu {
                                Button("修改本段说话人") { edit = .speaker(detail.id, segment) }
                                    .accessibilityIdentifier("segment-speaker-edit-\(segment.id)")
                                if let speaker = segment.speaker, !speaker.isEmpty {
                                    Button("改名或合并说话人") { edit = .renameSpeaker(detail.id, speaker) }
                                        .accessibilityIdentifier("segment-speaker-merge-\(segment.id)")
                                }
                            } label: {
                                IOSBadge(segment.speaker ?? "说话人", tint: IOSColors.textSecondary)
                                    .frame(minHeight: 44)
                                    .contentShape(Rectangle())
                            }
                            .disabled(!detail.canEditTranscript)
                            .accessibilityIdentifier("segment-speaker-\(segment.id)")
                            if isFocused {
                                IOSBadge("定位段落", tint: IOSColors.brand)
                                    .accessibilityIdentifier("segment-focused-\(segment.id)")
                            }
                            Spacer()
                            IOSInlineTextButton("编辑原文", systemImage: "pencil") {
                                edit = .text(detail.id, segment)
                            }
                            .accessibilityIdentifier("segment-edit-\(segment.id)")
                            .disabled(!detail.canEditTranscript)
                        }
                        Text(segment.text).textSelection(.enabled)
                            .font(IOSFonts.subheadline)
                            .foregroundStyle(IOSColors.textPrimary)
                            .fixedSize(horizontal: false, vertical: true)
                        if segment.isEdited, let original = segment.originalText {
                            DisclosureGroup("对照改前原文") { Text(original).textSelection(.enabled) }
                                .font(IOSFonts.footnote)
                                .accessibilityIdentifier("segment-original-\(segment.id)")
                        }
                        HStack(spacing: 8) {
                            IOSPrimaryButton("标重点", isPrimary: false, minimumHeight: 34) {
                                store.send(.addHighlight(recordId: detail.id, segmentId: segment.id))
                            }
                            .accessibilityIdentifier("segment-highlight-\(segment.id)")
                            IOSPrimaryButton("建待办", isPrimary: false, minimumHeight: 34) {
                                store.send(.createTask(recordId: detail.id, segmentId: segment.id))
                            }
                            IOSPrimaryButton("存记忆", isPrimary: false, minimumHeight: 34) {
                                store.send(.saveMemory(recordId: detail.id, segmentId: segment.id))
                            }
                        }
                    }
                }
                .id(segment.id)
            }
        }
    }

    @ViewBuilder
    private func highlightsSection(_ detail: RecordDetailSnapshot) -> some View {
        if detail.highlights.isEmpty {
            IOSEmptyState(
                icon: "star",
                title: "暂无重点摘录",
                detail: "在原文页签中点击标重点，将关键句收敛到这里。"
            )
        } else {
            ForEach(RecordDetailSnapshot.deduplicatedHighlights(detail.highlights), id: \.segmentId) { highlight in
                Button {
                    jumpToHighlight(highlight)
                } label: {
                    IOSCard {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(TimeLabel.duration(highlight.startMs))
                                .font(.caption.monospacedDigit())
                                .foregroundStyle(IOSColors.textMuted)
                            Text(highlight.quote)
                                .font(.subheadline)
                                .foregroundStyle(IOSColors.textPrimary)
                                .multilineTextAlignment(.leading)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("highlight-card-\(highlight.segmentId)")
            }
        }
    }
}

struct IOSDjiPlaybackLanes: View {
    let store: HostSessionStore
    let recordId: String

    var body: some View {
        let playback = store.playback
        if playback.recordId == recordId, store.navigation.detailId == recordId,
           playback.lanes.contains(where: { $0.id == "dji_tx1" || $0.id == "dji_tx2" || $0.id.hasPrefix("dji_backup") }) {
            VStack(alignment: .leading, spacing: 4) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(playback.lanes) { lane in
                            IOSFilterChip(lane.label, selected: playback.lane == lane.id) {
                                guard lane.available, store.playback.recordId == recordId,
                                      store.navigation.detailId == recordId else { return }
                                store.send(.selectPlaybackLane(lane: lane.id))
                            }
                            .disabled(!lane.available)
                            .accessibilityIdentifier("lane-\(lane.id)")
                        }
                    }
                }
                ForEach(playback.lanes) { lane in
                    if let note = lane.interruption, !note.isEmpty {
                        HStack(alignment: .firstTextBaseline) {
                            Text(lane.label).font(IOSFonts.captionSemibold)
                            Text(note).font(IOSFonts.caption)
                        }
                        .foregroundStyle(IOSColors.textSecondary)
                    }
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
        }
    }
}
