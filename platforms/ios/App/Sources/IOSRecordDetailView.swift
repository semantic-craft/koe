import KoeAppleCore
import SwiftUI

enum IOSRecordDetailTab: String, CaseIterable, Identifiable {
    case summary = "纪要"
    case transcript = "原文"
    case highlights = "重点"

    var id: String { rawValue }
}

struct IOSVoiceHighlight: Identifiable {
    let source: SourceSnapshot
    let globalId: String
    let markMs: UInt64?
    let occurrence: Int
    let timed: Bool

    var id: String { "\(source.id)-\(occurrence)" }
    var tag: String { occurrence == 0 ? globalId : "\(globalId)-\(occurrence)" }
    var label: String {
        if let markMs { return "手动标记 \(TimeLabel.duration(markMs))" }
        return timed ? TimeLabel.duration(source.startMs) : "原话"
    }

    static func entries(source: SourceSnapshot, segment: SegmentSnapshot) -> [Self] {
        let marks = source.marksMs.isEmpty ? segment.marksMs : source.marksMs
        if marks.isEmpty {
            return [Self(source: source, globalId: segment.id, markMs: nil,
                         occurrence: 0, timed: segment.timed != false)]
        }
        return marks.enumerated().map { index, ms in
            Self(source: source, globalId: segment.id, markMs: ms, occurrence: index, timed: true)
        }
    }

    static func entries(in detail: RecordDetailSnapshot) -> [Self] {
        RecordDetailSnapshot.deduplicatedHighlights(detail.highlights).flatMap { source -> [Self] in
            guard let segment = detail.segment(for: source) else { return [] }
            return entries(source: source, segment: segment)
        }
    }
}

private struct IOSReadingOrigin {
    let tab: IOSRecordDetailTab
    let anchor: String?
}

private struct TranscriptScrollTrigger: Equatable {
    let recordId: String
    let focus: String?
    let generation: UInt64
}

struct IOSRecordDetailView: View {
    let store: HostSessionStore
    let recordId: String
    var onOpenRelatedSource: (SourceSnapshot) -> Void = { _ in }
    var onAsk: () -> Void = {}
    var onNextPending: (HostCommand) -> Void = { _ in }
    var onSettings: (IOSSettingsFocusSection) -> Void = { _ in }
    #if DEBUG
    var inspectOnAppear: ((Self) -> Void)?
    #endif
    @Environment(\.dismiss) private var dismiss
    @State private var edit: IOSRecordEdit?
    @State private var review: RecordingReviewPreview?
    @Environment(IOSFileActions.self) private var files

    @State private var origin: IOSReadingOrigin?
    @State private var readingPosition: String?
    @State private var sourceJumpGeneration: UInt64 = 0
    @State private var returnAnchor: String?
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
                let highlights = IOSVoiceHighlight.entries(in: detail)
                if !highlights.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 8) {
                            ForEach(highlights) { target in
                                let preview = RecordDetailSnapshot.highlightPreviewQuote(target.source.quote)
                                Button("★ \(target.label) \(preview)") {
                                    openSource(target.source, in: detail, markMs: target.markMs)
                                }
                                .font(.footnote.monospacedDigit())
                                .lineLimit(1)
                                .buttonStyle(.bordered)
                                .buttonBorderShape(.capsule)
                                .accessibilityIdentifier("record-detail-highlight-chip-\(target.tag)")
                            }
                        }
                        .padding(.horizontal, 16)
                    }
                }
            }

            if selectedTab == .transcript, let origin {
                Button {
                    self.origin = nil
                    selectedTab = origin.tab
                    returnAnchor = origin.anchor ?? "detail-header"
                    sourceJumpGeneration &+= 1
                } label: {
                    Label(origin.tab == .transcript ? "返回章节" : "返回\(origin.tab.rawValue)",
                          systemImage: "arrow.uturn.backward")
                }
                .accessibilityIdentifier("record-detail-return")
                .frame(minHeight: 44)
            }

            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 14) {
                        if let detail {
                            headerCard(detail).id("detail-header")
                            switch selectedTab {
                            case .summary:
                                summarySection(detail, slice: slice)
                            case .transcript:
                                if !detail.speakers.isEmpty {
                                    speakerStrip(detail)
                                }
                                let chapters = detail.visibleChapters
                                if !chapters.isEmpty {
                                    IOSCard {
                                        VStack(alignment: .leading, spacing: 8) {
                                            Text("章节").font(.headline)
                                            ForEach(chapters.indices, id: \.self) { index in
                                                let chapter = chapters[index]
                                                Button {
                                                    guard let source = detail.transcriptSource(chapter.segmentId) else { return }
                                                    openSource(source, in: detail, chapter: true)
                                                } label: {
                                                    HStack {
                                                        if detail.segments.first(where: { $0.id == chapter.segmentId })?.timed != false {
                                                            Text(TimeLabel.duration(chapter.startMs)).monospacedDigit()
                                                        }
                                                        Text(chapter.title).multilineTextAlignment(.leading)
                                                    }
                                                    .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                                                }
                                            }
                                        }
                                    }
                                    .id("transcript-chapters")
                                }
                                transcriptSection(detail, focusSegmentId: focus)
                            case .highlights:
                                highlightsSection(detail)
                            }
                        } else if let record = fallbackRecord {
                            IOSCard {
                                VStack(alignment: .leading, spacing: 8) {
                                    Text(record.displayTitle ?? record.title)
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
                    .scrollTargetLayout()
                    .padding(16)
                    .frame(maxWidth: .infinity)
                }
                .background(IOSColors.bgPanel)
                .scrollPosition(id: $readingPosition)
                .task(id: TranscriptScrollTrigger(
                    recordId: recordId, focus: selectedTab == .transcript ? focus : nil,
                    generation: sourceJumpGeneration
                )) {
                    guard let target = returnAnchor ?? (selectedTab == .transcript ? focus : nil) else { return }
                    returnAnchor = nil
                    for pass in 0..<2 {
                        if pass == 0 {
                            await Task.yield()
                        } else {
                            try? await Task.sleep(for: .milliseconds(20))
                        }
                        guard !Task.isCancelled else { return }
                        proxy.scrollTo(target, anchor: target == "transcript-chapters" || selectedTab != .transcript ? .top : .center)
                    }
                }
            }

            IOSDjiPlaybackLanes(store: store, recordId: recordId)
            IOSPlayerBarView(store: store, recordId: recordId)
        }
        .sheet(item: $edit) {
            IOSRecordEditorSheet(store: store, edit: $0, existingSpeakers: detail?.speakers.map(\.name) ?? [])
                .tint(IOSColors.brand)
        }
        .sheet(item: $review) { preview in
            RecordingReviewSheet(preview: preview, store: store) { segment in
                openSource(preview.detail.source(for: segment), in: preview.detail)
            }
            .tint(IOSColors.brand)
        }
        .navigationTitle(detail?.displayTitle ?? detail?.title ?? fallbackRecord?.displayTitle ?? fallbackRecord?.title ?? "记录详情")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                if let detail {
                    detailMenu(detail)
                }
            }
        }
        .onChange(of: selectedTab) { _, tab in
            if tab != .transcript { origin = nil }
        }
        .onChange(of: detail?.needsTextSummaryConsent, initial: true) { _, needsConsent in
            if needsConsent == true { selectedTab = .transcript }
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
                    if detail.beanOfflineNote != true { IOSBadge(detail.modeLabel, tint: IOSColors.accent) }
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
                IOSProcessingGuidance(store: store, detail: detail, openSettings: onSettings)
                VStack(spacing: 6) {
                    if let pending = store.recordDetail.pendingRecording, pending.reason != detail.status {
                        Text(pending.reason)
                            .font(IOSFonts.subheadline)
                            .foregroundStyle(IOSColors.textSecondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    if let hint = detail.transcriptionRetryHint {
                        Text(hint)
                            .font(IOSFonts.footnote)
                            .foregroundStyle(IOSColors.textSecondary)
                            .fixedSize(horizontal: false, vertical: true)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .accessibilityIdentifier("record-cloud-retry-hint")
                    }
                    HStack(spacing: 8) {
                        if detail.needsTextSummaryConsent || IOSProcessingGuidance.hasSpeechCard(detail, speech: store.settings.speech)
                            || IOSProcessingGuidance.needsTextSetup(detail, provider: store.settings.provider) {
                            EmptyView()
                        } else if let preview = RecordingReviewPreview(detail) {
                            IOSPrimaryButton("查看新稿", fillsWidth: true, minimumHeight: 44) { review = preview }
                                .accessibilityIdentifier("record-detail-review-writing")
                        } else if let action = store.recordDetail.pendingRecording?.processingAction {
                            IOSPrimaryButton(action.title, fillsWidth: true, minimumHeight: 44) {
                                store.send(action.command)
                            }
                            .disabled(detail.isProcessing)
                            .accessibilityIdentifier("record-detail-process-pending")
                        } else if store.recordDetail.nextPending == nil && store.recordDetail.pendingRecording == nil {
                            standardProcessingButtons(detail)
                                .disabled(detail.isProcessing)
                        }
                        if let next = store.recordDetail.nextPending {
                            IOSPrimaryButton("下一条", isPrimary: false, fillsWidth: true, minimumHeight: 44) {
                                onNextPending(next)
                            }
                            .accessibilityHint("跳过当前录音，打开下一条待处理录音")
                            .accessibilityIdentifier("record-detail-next-pending")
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
    private func standardProcessingButtons(_ detail: RecordDetailSnapshot) -> some View {
        IOSPrimaryButton(detail.currentMinutes == nil ? "整理纪要" : "重新整理纪要", systemImage: "doc.text", isPrimary: true, fillsWidth: true) {
            store.send(.summarize(recordId: detail.id))
        }
        if detail.canRetranscribe {
            IOSPrimaryButton("重新转写", systemImage: "waveform", isPrimary: false, fillsWidth: true) {
                store.send(.transcribe(recordId: detail.id))
            }
        }
    }

    @ViewBuilder
    private func summarySection(_ detail: RecordDetailSnapshot, slice: RecordDetailSlice) -> some View {
        let sections = SummarySectionItem.keyed(detail.visibleSummary)
        if let writing = detail.writing {
            IOSCard {
                RecordingWritingView(writing: writing, detail: detail, store: store) { segment in
                    openSource(detail.source(for: segment), in: detail)
                }
            }
            .id("record-writing")
        }
        if detail.minutesStale && detail.writing?.review == nil {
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
                        citations(section.citations, claim: section.body, key: section.id, detail: detail)
                        ForEach(section.points.indices, id: \.self) { index in
                            let point = section.points[index]
                            VStack(alignment: .leading, spacing: 6) {
                                Text("•  \(point.label)").lineSpacing(4).textSelection(.enabled)
                                citations(point.citations, claim: point.label, key: "\(section.id).\(index)", detail: detail)
                            }
                            .padding(.leading, 8)
                        }
                    }
                    .font(IOSFonts.subheadline)
                    .foregroundStyle(IOSColors.textPrimary)
                }
                .id("summary-\(section.id)")
            }
            if let terms = minutes.terms, !terms.isEmpty {
                IOSCard {
                    VStack(alignment: .leading, spacing: 10) {
                        Label("术语纠错与热词", systemImage: "character.book.closed")
                            .font(IOSFonts.headline)
                        ForEach(Array(terms.enumerated()), id: \.offset) { _, item in
                            VStack(alignment: .leading, spacing: 6) {
                                HStack(alignment: .center, spacing: 8) {
                                    Text(item.term).font(IOSFonts.subheadline.weight(.semibold))
                                    Spacer(minLength: 8)
                                    if item.isAdopted {
                                        Text("已加入热词")
                                            .font(IOSFonts.caption)
                                            .foregroundStyle(IOSColors.brand)
                                    } else if detail.canEditTranscript {
                                        Button("修正并加入热词") {
                                            store.send(.adoptMinuteTerm(recordId: detail.id, term: item.term))
                                        }
                                        .font(IOSFonts.caption.weight(.semibold))
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                        .disabled(detail.isProcessing)
                                    }
                                }
                                if let heard = item.heard, !heard.isEmpty {
                                    Text("原识别：\(heard.joined(separator: "、"))")
                                        .font(IOSFonts.caption)
                                        .foregroundStyle(IOSColors.textMuted)
                                }
                                if !item.definition.isEmpty {
                                    Text(item.definition)
                                        .font(IOSFonts.caption)
                                        .foregroundStyle(IOSColors.textSecondary)
                                }
                                citations(item.citations, claim: "", key: "term.\(item.term)", detail: detail)
                            }
                        }
                    }
                }
            }
        } else if detail.showsEmptyMinutes && detail.writing == nil {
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
                    ForEach(item.section.sources) { source in
                            IOSSourceLink(source: source) { openRelated(source, in: detail) }
                            if let segment = detail.segment(for: source) {
                                markLinks(segment, in: detail)
                            }
                        }
                }
            }
            .id("summary-item-\(item.id)")
        }

        if !slice.recordTasks.isEmpty {
            Text("关联待办").font(.headline)
            ForEach(slice.recordTasks) { task in
                IOSTaskCard(store: store, task: task, onOpenSource: { openRelated($0, in: detail) })
                    .id("task-\(task.id)")
            }
        }
        if !slice.recordMemories.isEmpty {
            Text("关联记忆").font(.headline)
            ForEach(slice.recordMemories) { memory in
                IOSMemoryCard(store: store, memory: memory, onOpenSource: { openRelated($0, in: detail) })
                    .id("memory-\(memory.id)")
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

    @ViewBuilder private func citations(_ ids: [String], claim: String, key: String, detail: RecordDetailSnapshot) -> some View {
        if !ids.isEmpty {
            ScrollView(.horizontal) {
                HStack {
                    if !claim.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                       let excerpt = detail.excerpt(claim: claim, citations: ids) {
                        Button("复制带引文的观点", systemImage: "doc.on.doc") {
                            UIPasteboard.general.string = excerpt
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        .accessibilityIdentifier("copy-quoted-point-\(key)")
                    }
                    ForEach(ids.indices, id: \.self) { index in
                        if let segment = detail.segments.first(where: { $0.id == ids[index] }) {
                            Button("[\(segment.id)]") { openSource(detail.source(for: segment), in: detail) }
                                .buttonStyle(.bordered)
                                .buttonBorderShape(.capsule)
                                .controlSize(.small)
                            markLinks(segment, in: detail)
                        }
                    }
                }
            }
            .scrollIndicators(.hidden)
        }
    }

    @ViewBuilder
    private func markLinks(_ segment: SegmentSnapshot, in detail: RecordDetailSnapshot) -> some View {
        ForEach(segment.marksMs.indices, id: \.self) { index in
            let ms = segment.marksMs[index]
            Button("手动标记 \(TimeLabel.duration(ms))") {
                openSource(detail.source(for: segment), in: detail, markMs: ms)
            }
            .buttonStyle(.bordered)
            .buttonBorderShape(.capsule)
            .accessibilityIdentifier("source-mark-\(segment.id)-\(index)")
        }
    }

    private func openRelated(_ source: SourceSnapshot, in detail: RecordDetailSnapshot) {
        if detail.segment(for: source) != nil {
            openSource(source, in: detail)
        } else {
            onOpenRelatedSource(source)
        }
    }

    private func openSource(_ source: SourceSnapshot, in detail: RecordDetailSnapshot,
                            markMs: UInt64? = nil, chapter: Bool = false) {
        guard detail.segment(for: source) != nil,
              store.sendReturningError(detail.openSourceCommand(for: source, markMs: markMs)) == nil else { return }
        if selectedTab != .transcript {
            origin = IOSReadingOrigin(tab: selectedTab, anchor: readingPosition)
        } else if chapter {
            origin = IOSReadingOrigin(tab: .transcript, anchor: "transcript-chapters")
        }
        selectedTab = .transcript
        sourceJumpGeneration &+= 1
    }

    private func speakerStrip(_ detail: RecordDetailSnapshot) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(detail.speakers) { speaker in
                    Button("\(speaker.name) · \(speaker.segmentCount)") {
                        guard let source = detail.transcriptSource(speaker.firstSegmentId) else { return }
                        openSource(source, in: detail)
                    }
                    .accessibilityIdentifier("speaker-jump-\(speaker.firstSegmentId)")
                }
            }
            .font(IOSFonts.footnoteMedium)
            .buttonStyle(.bordered)
            .buttonBorderShape(.capsule)
        }
    }

    @ViewBuilder
    private func transcriptSection(_ detail: RecordDetailSnapshot, focusSegmentId: String?) -> some View {
        if detail.segments.isEmpty {
            if detail.recordStage == "no_speech" {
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
                let source = detail.source(for: segment)
                IOSCard(borderColor: isFocused ? IOSColors.brand : IOSColors.border) {
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 8) {
                            IOSSegmentPlaybackButton(store: store, recordID: detail.id, segment: segment, detail: detail)
                            Menu {
                                Button("修改本段说话人") { edit = .speaker(detail.id, segment) }
                                    .accessibilityIdentifier("segment-speaker-edit-\(segment.id)")
                                if let speaker = segment.speaker, !speaker.isEmpty {
                                    Button(segment.recordId == nil ? "改名或合并说话人" : "在本片改名或合并说话人") {
                                        edit = .renameSpeaker(source.recordId, speaker)
                                    }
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
                        if isFocused && segment.timed == false {
                            Text("这句没有时间信息").font(.footnote).foregroundStyle(IOSColors.textSecondary)
                        } else if segment.timed != false && (segment.audioAvailable == false ||
                            (segment.audioAvailable == nil && isFocused && store.playback.recordId == source.recordId && !store.playback.canRequestPlayback)) {
                            Text("这段原音不可用").font(.footnote).foregroundStyle(IOSColors.textSecondary)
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
                                store.send(.addHighlight(recordId: source.recordId, segmentId: source.segmentId))
                            }
                            .accessibilityIdentifier("segment-highlight-\(segment.id)")
                            IOSPrimaryButton("建待办", isPrimary: false, minimumHeight: 34) {
                                store.send(.createTask(recordId: source.recordId, segmentId: source.segmentId))
                            }
                            IOSPrimaryButton("存记忆", isPrimary: false, minimumHeight: 34) {
                                store.send(.saveMemory(recordId: source.recordId, segmentId: source.segmentId))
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
        let targets = IOSVoiceHighlight.entries(in: detail)
        if targets.isEmpty && detail.unalignedMarksMs.isEmpty {
            IOSEmptyState(
                icon: "star",
                title: "暂无重点摘录",
                detail: "在原文页签中点击标重点，将关键句收敛到这里。"
            )
        }
        ForEach(targets) { target in
            Button {
                openSource(target.source, in: detail, markMs: target.markMs)
            } label: {
                IOSCard {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(target.label)
                            .font(.caption.monospacedDigit())
                            .foregroundStyle(IOSColors.textMuted)
                        Text(target.source.quote)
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
            .accessibilityIdentifier("highlight-card-\(target.tag)")
            .id(target.id)
        }
        ForEach(detail.unalignedMarksMs.indices, id: \.self) { index in
            Text("手动标记 \(TimeLabel.duration(detail.unalignedMarksMs[index])) · 未对齐原文")
                .font(.footnote.monospacedDigit())
                .foregroundStyle(IOSColors.textSecondary)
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
