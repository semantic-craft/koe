import SwiftUI

private final class AccessibilityAnchorNSView: NSView {
    var onPress: (() -> Void)?

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func accessibilityPerformPress() -> Bool {
        guard let onPress else { return false }
        onPress()
        return true
    }
}

private struct AccessibilityAnchor: NSViewRepresentable {
    let identifier: String
    var label: String?
    var onPress: (() -> Void)?

    func makeNSView(context: Context) -> AccessibilityAnchorNSView {
        let view = AccessibilityAnchorNSView(frame: .zero)
        view.setAccessibilityElement(false)
        apply(to: view)
        return view
    }

    func updateNSView(_ nsView: AccessibilityAnchorNSView, context: Context) {
        apply(to: nsView)
    }

    private func apply(to view: AccessibilityAnchorNSView) {
        view.setAccessibilityIdentifier(identifier)
        view.setAccessibilityLabel(label)
        view.onPress = onPress
    }
}

private struct TranscriptScrollTrigger: Equatable {
    let recordId: String
    let focusSegmentId: String?
    let highlightJumpGeneration: UInt64
    let highlightJumpTargetId: String?
}

struct RecordDetailView: View {
    let store: HostSessionStore
    @State private var tab = "summary"
    @State private var returnTab: String?
    @State private var selectedHighlightID: String?
    @State private var review: RecordingReviewPreview?
    @State private var renaming = false
    @State private var titleDraft = ""
    @State private var highlightJumpGeneration: UInt64 = 0
    @State private var highlightJumpTargetId: String?

    var body: some View {
        let slice = store.recordDetail
        if let detail = slice.detail {
            let jumpHighlights = VoiceHighlight.targets(in: detail)
            VStack(alignment: .leading, spacing: 0) {
                heading(detail)
                    .padding(.horizontal, AppSpacing.page)
                    .padding(.top, AppSpacing.xl)
                    .padding(.bottom, AppSpacing.md)

                if !jumpHighlights.isEmpty {
                    highlightJumpBar(jumpHighlights, detail: detail, focusedSegmentId: slice.focusSegmentId)
                        .padding(.horizontal, AppSpacing.page)
                        .padding(.bottom, AppSpacing.md)
                }

                HStack(spacing: AppSpacing.xl) {
                    tabButton("summary", "纪要")
                    tabButton("transcript", "原文")
                    tabButton("highlights", "重点 \(detail.highlights.count + detail.unalignedMarksMs.count)")
                    Spacer()
                    if let returnTab {
                        Button(returnTab == "summary" ? "返回纪要" : "返回重点", systemImage: "arrow.uturn.backward") {
                            tab = returnTab
                            self.returnTab = nil
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, AppSpacing.page)

                KoeHairlineDivider()

                HStack(alignment: .top, spacing: 0) {
                    ZStack {
                        // Keep the originating scroll view mounted, including its expanded sections.
                        if tab == "summary" || returnTab == "summary" {
                            readingPane("summary") { summary(detail) }
                        }
                        if tab == "highlights" || returnTab == "highlights" {
                            readingPane("highlights") { highlights(detail) }
                        }
                        if tab == "transcript" {
                            ScrollViewReader { proxy in
                                ScrollView {
                                    TranscriptDetailView(detail: detail, store: store) { segmentId in
                                        proxy.scrollTo(segmentId, anchor: .center)
                                    }
                                    .task(
                                        id: TranscriptScrollTrigger(
                                            recordId: detail.id,
                                            focusSegmentId: slice.focusSegmentId,
                                            highlightJumpGeneration: highlightJumpGeneration,
                                            highlightJumpTargetId: highlightJumpTargetId
                                        )
                                    ) {
                                        guard let focus = slice.focusSegmentId ?? highlightJumpTargetId else { return }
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
                                    .padding(AppSpacing.page)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                }
                            }
                        }
                    }
                    .onChange(of: slice.focusSegmentId, initial: true) { _, focus in
                        if focus != nil { tab = "transcript" }
                    }

                    Rectangle().fill(AppColors.border.opacity(0.75)).frame(width: 0.5)

                    inspector(tasks: slice.recordTasks, memories: slice.recordMemories)
                        .padding(AppSpacing.lg)
                        .frame(width: 264)
                        .background(AppColors.bgPanel)
                        .accessibilityElement(children: .contain)
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.inspector)
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.page)
            .sheet(item: $review) { preview in
                RecordingReviewSheet(preview: preview, store: store) { segment in
                    jump(preview.detail.openSourceCommand(for: segment), segmentID: segment.id)
                }
                .tint(AppColors.brandAccent)
            }
            .onChange(of: detail.id) { _, _ in
                review = nil
                renaming = false
                returnTab = nil
                selectedHighlightID = nil
                highlightJumpTargetId = nil
                tab = store.recordDetail.focusSegmentId == nil ? "summary" : "transcript"
            }
        } else {
            EmptyState(icon: "doc.text", title: "请选择一条记录", detail: "从所有记录或今天的时间线打开。")
        }
    }

    private func readingPane<Content: View>(_ key: String, @ViewBuilder content: () -> Content) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: AppSpacing.lg, content: content)
                .padding(AppSpacing.page)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .opacity(tab == key ? 1 : 0)
        .allowsHitTesting(tab == key)
        .accessibilityHidden(tab != key)
    }

    private func heading(_ detail: RecordDetailSnapshot) -> some View {
        VStack(alignment: .leading, spacing: AppSpacing.md) {
            HStack(spacing: AppSpacing.md) {
                Text(TimeLabel.date(detail.createdAtEpochSec))
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
                    .monospacedDigit()
                Spacer()
                let pending = store.recordDetail.pendingRecording
                if let pending, pending.reason != detail.status {
                    Text(pending.reason)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textSecondary)
                }
                if let preview = RecordingReviewPreview(detail) {
                    KoeActionButton("查看新稿", isPrimary: true) { review = preview }
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.reviewWritingButton)
                } else if let action = pending?.processingAction {
                    KoeActionButton(action.title, isPrimary: true) { store.send(action.command) }
                        .disabled(detail.isProcessing)
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.processPendingButton)
                } else if detail.currentMinutes != nil && pending == nil {
                    KoeActionButton("重新整理纪要", systemImage: "arrow.clockwise") {
                        store.send(.summarize(recordId: detail.id))
                    }
                    .disabled(detail.isProcessing || detail.segments.isEmpty)
                    .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.summarizeButton)
                }
                if let next = store.recordDetail.nextPending {
                    KoeActionButton("下一条", systemImage: "arrow.right") { store.send(next) }
                        .help("跳过当前录音，打开下一条待处理录音")
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.nextPendingButton)
                }
            }

            if let hint = detail.transcriptionRetryHint {
                Text(hint)
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("record-cloud-retry-hint")
            }

            HStack(spacing: AppSpacing.sm) {
                if renaming {
                    TextField("记录标题", text: $titleDraft)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: AppFontSizes.lg))
                        .onSubmit { rename(detail.id) }
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.titleField)
                    KoeActionButton("保存", isPrimary: true) { rename(detail.id) }
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.titleSaveButton)
                    KoeActionButton("取消") { renaming = false }
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.titleCancelButton)
                } else {
                    Text(detail.title)
                        .font(.system(size: AppFontSizes.lg, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineLimit(2)
                        .textSelection(.enabled)
                    Button { titleDraft = detail.title; renaming = true } label: {
                        Image(systemName: "pencil")
                            .font(.system(size: AppFontSizes.xs))
                            .frame(width: 28, height: 28)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .focusEffectDisabled()
                    .foregroundStyle(AppColors.textMuted)
                    .help("重命名")
                    .accessibilityLabel("重命名")
                    .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.renameButton)
                }
                Spacer(minLength: AppSpacing.sm)
                if !renaming {
                    if detail.mode != "meeting" {
                        KoeActionButton("转为实时纪要", systemImage: "doc.text.magnifyingglass") {
                            store.promoteRecordToMeeting(recordID: detail.id)
                        }
                        .disabled(detail.isProcessing)
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.promoteToMeetingButton)
                    }
                    KoeActionButton(
                        detail.archived ? "取消归档" : "归档保护",
                        systemImage: detail.archived ? "lock.open" : "lock"
                    ) {
                        store.send(.setRecordArchived(recordId: detail.id, archived: !detail.archived))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.archiveToggleButton)
                    .accessibilityValue(detail.archived ? "archived" : "active")
                    KoeActionButton("移到回收站", systemImage: "trash", isDestructive: true) {
                        store.send(.trashRecord(recordId: detail.id))
                    }
                    .disabled(detail.archived || detail.isProcessing)
                    .help(detail.archived ? "已开启归档保护，取消归档后可移入回收站" : "")
                    .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.trashButton)
                }
            }

            HStack(spacing: AppSpacing.sm) {
                KoeBadge(detail.status, tint: AppColors.textSecondary)
                if detail.archived {
                    KoeBadge("已归档", tint: AppColors.textMuted)
                }
                let backups = detail.captureLanes.filter { ["dji_backup", "dji_backup_tx1", "dji_backup_tx2"].contains($0.lane) }
                if !backups.isEmpty {
                    Menu("DJI 内录备份") {
                        ForEach(backups, id: \.lane) { backup in
                            Button(PlaybackLaneSnapshot.label(for: backup.lane)) {
                                store.send(.selectPlaybackLane(lane: backup.lane))
                            }
                            .disabled(backup.audioPath == nil)
                            if let note = backup.interruption { Text(note) }
                        }
                    }
                    .fixedSize()
                    .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.djiBackupMenu)
                }
                if let tx1 = detail.captureLanes.first(where: { $0.lane == "dji_tx1" }),
                   let tx2 = detail.captureLanes.first(where: { $0.lane == "dji_tx2" }) {
                    KoeBadge("双人分轨", tint: AppColors.accent)
                    if tx1.audioPath != nil {
                        KoeInlineActionButton(title: "听 TX1", icon: "headphones") {
                            store.send(.selectPlaybackLane(lane: "dji_tx1"))
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.playTx1Button)
                    }
                    if tx2.audioPath != nil {
                        KoeInlineActionButton(title: "听 TX2", icon: "headphones") {
                            store.send(.selectPlaybackLane(lane: "dji_tx2"))
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.playTx2Button)
                    }
                    if let alignNote = tx2.interruption ?? tx1.interruption, !alignNote.isEmpty {
                        Text(alignNote).foregroundStyle(AppColors.warning)
                    }
                }
                Text(detail.source)
                if detail.durationMs > 0 {
                    Text(TimeLabel.duration(detail.durationMs)).monospacedDigit()
                }
                Text("\(detail.segments.count) 段原文").monospacedDigit()
            }
            .font(.system(size: AppFontSizes.xs))
            .foregroundStyle(AppColors.textMuted)
        }
    }

    private func highlightJumpBar(_ highlights: [VoiceHighlight], detail: RecordDetailSnapshot, focusedSegmentId: String?) -> some View {
        HStack(spacing: AppSpacing.sm) {
            HStack(spacing: AppSpacing.xs) {
                Image(systemName: "star.fill")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(AppColors.brandAccent)
                Text("重点标记")
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(AppColors.textMuted)
            }
            .fixedSize()

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: AppSpacing.sm) {
                    ForEach(highlights) { target in
                        highlightJumpChip(
                            target, detail: detail,
                            isFocused: tab == "transcript" && focusedSegmentId == target.segmentID
                                && (target.markMs == nil || selectedHighlightID == target.id)
                        )
                    }
                }
            }
        }
        .background(AccessibilityAnchor(identifier: KoeAccessibilityID.RecordDetail.highlightBar))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.highlightBar)
    }

    private func highlightJumpChip(_ target: VoiceHighlight, detail: RecordDetailSnapshot, isFocused: Bool) -> some View {
        let source = target.source
        let preview = Self.highlightPreviewQuote(source.quote)
        let timeText = target.time
        let chipIdentifier = KoeAccessibilityID.RecordDetail.highlightChip(target.segmentID)
            + (target.occurrence == 0 ? "" : ".\(target.occurrence)")
        let chipLabel = "★ \(timeText) \(preview)"
        return Button {
            jump(target.command(in: detail), segmentID: target.segmentID, highlightID: target.id)
        } label: {
            HStack(spacing: AppSpacing.xs) {
                Image(systemName: "star.fill")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(AppColors.brandAccent)
                Text(timeText)
                    .font(.system(size: AppFontSizes.xs, weight: .semibold))
                    .foregroundStyle(AppColors.brandAccent)
                    .monospacedDigit()
                Text(preview)
                    .font(.system(size: AppFontSizes.xs, weight: isFocused ? .semibold : .regular))
                    .foregroundStyle(isFocused ? AppColors.textPrimary : AppColors.textSecondary)
                    .lineLimit(1)
                    .frame(maxWidth: 220, alignment: .leading)
            }
            .padding(.horizontal, AppSpacing.sm)
            .frame(minHeight: 28)
            .background(
                isFocused ? AppColors.accentSoft : AppColors.bgSubtle,
                in: RoundedRectangle(cornerRadius: AppRadii.control)
            )
            .overlay(
                RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous)
                    .stroke((isFocused ? AppColors.brandAccent.opacity(0.45) : AppColors.border).opacity(0.85), lineWidth: 0.5)
            )
            .background(
                AccessibilityAnchor(identifier: chipIdentifier, label: chipLabel) {
                    jump(target.command(in: detail), segmentID: target.segmentID, highlightID: target.id)
                }
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .help(source.quote)
        .accessibilityLabel(chipLabel)
        .accessibilityIdentifier(chipIdentifier)
        .accessibilityValue(isFocused ? "selected" : "unselected")
    }

    private func jump(_ command: HostCommand, segmentID: String, highlightID: String? = nil) {
        guard store.sendReturningError(command) == nil,
              store.recordDetail.focusSegmentId == segmentID else { return }
        if tab != "transcript" { returnTab = tab }
        tab = "transcript"
        selectedHighlightID = highlightID
        highlightJumpTargetId = segmentID
        highlightJumpGeneration &+= 1
    }

    private func sourceLinks(_ source: SourceSnapshot, in detail: RecordDetailSnapshot) -> some View {
        let segment = detail.segment(for: source)
        return ScrollView(.horizontal, showsIndicators: false) {
            HStack {
                SourceLink(source: source, store: store) {
                    jump(detail.openSourceCommand(for: source), segmentID: segment?.id ?? source.segmentId)
                }
                VoiceMarkLinks(marks: segment?.marksMs ?? source.marksMs) { ms in
                    jump(detail.openSourceCommand(for: source, markMs: ms), segmentID: segment?.id ?? source.segmentId)
                }
            }
        }
    }

    nonisolated static func deduplicatedHighlights(_ highlights: [SourceSnapshot]) -> [SourceSnapshot] {
        RecordDetailSnapshot.deduplicatedHighlights(highlights)
    }

    nonisolated static func highlightPreviewQuote(_ quote: String, maxCharacters: Int = 24) -> String {
        RecordDetailSnapshot.highlightPreviewQuote(quote, maxCharacters: maxCharacters)
    }

    private func tabButton(_ key: String, _ title: String) -> some View {
        let active = tab == key
        return Button {
            tab = key
            returnTab = nil
        } label: {
            VStack(spacing: 8) {
                Text(title)
                    .font(.system(size: AppFontSizes.sm, weight: active ? .semibold : .regular))
                    .foregroundStyle(active ? AppColors.textPrimary : AppColors.textMuted)
                    .monospacedDigit()
                Rectangle()
                    .fill(active ? AppColors.brandAccent : Color.clear)
                    .frame(height: 2)
            }
            .fixedSize(horizontal: true, vertical: false)
            .padding(.top, 4)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.tab(key))
        .accessibilityValue(active ? "selected" : "unselected")
    }

    @ViewBuilder private func summary(_ detail: RecordDetailSnapshot) -> some View {
        if let writing = detail.writing {
            KoeCard {
                RecordingWritingView(writing: writing, detail: detail, store: store) { segment in
                    jump(detail.openSourceCommand(for: segment), segmentID: segment.id)
                }
                .id(detail.id)
            }
        }
        if detail.minutesStale && detail.writing?.review == nil {
            StaleMinutesBanner(recordId: detail.id, isProcessing: detail.isProcessing, store: store)
        }
        if let original = detail.shortOriginal {
            Text("原话").font(.headline)
            Text(original).textSelection(.enabled)
            if detail.currentMinutes == nil && !detail.minutesStale && detail.writing?.review == nil && store.recordDetail.pendingRecording == nil {
                KoeActionButton("整理纪要", systemImage: "text.alignleft") {
                    store.send(.summarize(recordId: detail.id))
                }
                .disabled(detail.isProcessing)
                .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.summarizeButton)
            }
        } else if let minutes = detail.currentMinutes {
            ReadingOutline(
                minutes: minutes,
                detail: detail,
                onAdoptTerm: detail.canEditTranscript ? { term in
                    store.send(.adoptMinuteTerm(recordId: detail.id, term: term))
                } : nil,
                isBusy: detail.isProcessing
            ) { segment, mark in
                jump(detail.openSourceCommand(for: segment, markMs: mark), segmentID: segment.id)
            }
        } else if detail.showsEmptyMinutes && detail.writing == nil {
            VStack(spacing: AppSpacing.md) {
                EmptyState(icon: "text.alignleft", title: "纪要还没有生成", detail: "原始内容已保留，整理后可查看结论与原话。")
                if store.recordDetail.pendingRecording == nil {
                    KoeActionButton("整理纪要", systemImage: "text.alignleft", isPrimary: true) {
                        store.send(.summarize(recordId: detail.id))
                    }
                    .disabled(detail.segments.isEmpty || detail.isProcessing)
                    .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.summarizeButton)
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, AppSpacing.lg)
        }
        ForEach(SummarySectionItem.keyed(detail.visibleSummary)) { item in
            let block = item.section
            KoeCard {
                VStack(alignment: .leading, spacing: AppSpacing.md) {
                    Text(block.title)
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                    Text(block.text)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textSecondary)
                        .lineSpacing(6)
                        .textSelection(.enabled)
                    if !block.sources.isEmpty {
                        VStack(alignment: .leading, spacing: AppSpacing.xs) {
                            ForEach(block.sources) { source in sourceLinks(source, in: detail) }
                        }
                    }
                }
            }
        }
        if detail.currentMinutes != nil {
            KoeActionButton("AI 分析下一步", systemImage: "sparkles", isPrimary: true) {
                if store.prepareNextSteps(recordId: detail.id) {
                    store.send(.navigate(section: "ask"))
                }
            }
            .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.nextStepsButton)
        }
    }

    @ViewBuilder private func highlights(_ detail: RecordDetailSnapshot) -> some View {
        if !detail.unalignedMarksMs.isEmpty {
            Text("未对齐原文的标记  " + detail.unalignedMarksMs.map(TimeLabel.duration).joined(separator: " · "))
                .font(.callout).monospacedDigit().foregroundStyle(AppColors.textSecondary)
        }
        if detail.highlights.isEmpty && detail.unalignedMarksMs.isEmpty {
            EmptyState(icon: "bookmark", title: "还没有标记重点", detail: "在原文中标记值得再次回看的段落。")
        }
        ForEach(detail.highlights) { source in
            KoeCard {
                VStack(alignment: .leading, spacing: AppSpacing.sm) {
                    Text(source.quote)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineSpacing(6)
                    sourceLinks(source, in: detail)
                }
            }
        }
    }

    private func inspector(tasks: [TaskSnapshot], memories: [MemorySnapshot]) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: AppSpacing.lg) {
                Text("记录里的行动")
                    .font(.system(size: AppFontSizes.sm, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)

                if tasks.isEmpty {
                    Text("从原文中提取一项待办。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                } else {
                    VStack(alignment: .leading, spacing: AppSpacing.sm) {
                        ForEach(tasks) { item in
                            VStack(alignment: .leading, spacing: AppSpacing.sm) {
                                Text(item.text)
                                    .font(.system(size: AppFontSizes.xs))
                                    .foregroundStyle(item.completed ? AppColors.textMuted : AppColors.textPrimary)
                                    .lineSpacing(4)
                                    .strikethrough(item.completed)
                                    .fixedSize(horizontal: false, vertical: true)
                                if item.state == "proposed" {
                                    HStack(spacing: AppSpacing.sm) {
                                        KoeInlineActionButton(title: "确认待办", tint: AppColors.textPrimary) {
                                            store.send(.reviewItem(itemId: item.id, decision: .accept))
                                        }
                                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.inspectorTaskAcceptButton(item.id))
                                        KoeInlineActionButton(title: "忽略", tint: AppColors.textSecondary) {
                                            store.send(.reviewItem(itemId: item.id, decision: .dismiss))
                                        }
                                        .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.inspectorTaskDismissButton(item.id))
                                    }
                                } else {
                                    KoeInlineActionButton(
                                        title: item.completed ? "恢复为未完成" : "标为完成",
                                        tint: AppColors.textSecondary
                                    ) {
                                        store.send(.completeTask(itemId: item.id, completed: !item.completed))
                                    }
                                    .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.inspectorTaskCompleteButton(item.id))
                                    .accessibilityValue(item.completed ? "completed" : "pending")
                                }
                            }
                            .padding(AppSpacing.md)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
                        }
                    }
                }

                KoeHairlineDivider()

                Text("值得记住")
                    .font(.system(size: AppFontSizes.sm, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)

                if memories.isEmpty {
                    Text("选择一段原文，留作长期记忆。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                } else {
                    VStack(alignment: .leading, spacing: AppSpacing.sm) {
                        ForEach(memories) { item in
                            VStack(alignment: .leading, spacing: AppSpacing.sm) {
                                Text(item.text)
                                    .font(.system(size: AppFontSizes.xs))
                                    .foregroundStyle(AppColors.textPrimary)
                                    .lineSpacing(4)
                                    .fixedSize(horizontal: false, vertical: true)
                                KoeInlineActionButton(
                                    title: item.state == "proposed" ? "记住这条" : "移除",
                                    tint: item.state == "proposed" ? AppColors.textPrimary : AppColors.textSecondary
                                ) {
                                    store.send(.reviewItem(itemId: item.id, decision: item.state == "proposed" ? .accept : .dismiss))
                                }
                                .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.inspectorMemoryActionButton(item.id))
                                .accessibilityValue(item.state)
                            }
                            .padding(AppSpacing.md)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
                        }
                    }
                }
            }
        }
    }

    private func rename(_ id: String) {
        store.send(.renameRecord(recordId: id, title: titleDraft))
        if store.navigation.effectiveError == nil { renaming = false }
    }
}
