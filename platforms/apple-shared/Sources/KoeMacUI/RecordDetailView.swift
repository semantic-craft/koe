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
    @State private var renaming = false
    @State private var titleDraft = ""
    @State private var highlightJumpGeneration: UInt64 = 0
    @State private var highlightJumpTargetId: String?

    var body: some View {
        let slice = store.recordDetail
        if let detail = slice.detail {
            let jumpHighlights = Self.deduplicatedHighlights(detail.highlights)
            VStack(alignment: .leading, spacing: 0) {
                heading(detail)
                    .padding(.horizontal, AppSpacing.page)
                    .padding(.top, AppSpacing.xl)
                    .padding(.bottom, AppSpacing.md)

                if !jumpHighlights.isEmpty {
                    highlightJumpBar(jumpHighlights, focusedSegmentId: slice.focusSegmentId)
                        .padding(.horizontal, AppSpacing.page)
                        .padding(.bottom, AppSpacing.md)
                }

                HStack(spacing: AppSpacing.xl) {
                    tabButton("summary", "纪要")
                    tabButton("transcript", "原文")
                    tabButton("highlights", "重点 \(detail.highlights.count)")
                    Spacer()
                }
                .padding(.horizontal, AppSpacing.page)

                Divider().overlay(AppColors.border)

                HStack(alignment: .top, spacing: 0) {
                    ScrollViewReader { proxy in
                        ScrollView {
                            Group {
                                switch tab {
                                case "transcript":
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
                                case "highlights":
                                    VStack(alignment: .leading, spacing: AppSpacing.lg) { highlights(detail) }
                                default:
                                    VStack(alignment: .leading, spacing: AppSpacing.lg) { summary(detail) }
                                }
                            }
                            .padding(AppSpacing.page)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .onChange(of: slice.focusSegmentId, initial: true) { _, focus in
                            if focus != nil { tab = "transcript" }
                        }
                    }

                    Rectangle().fill(AppColors.border).frame(width: 1)

                    inspector(tasks: slice.recordTasks, memories: slice.recordMemories)
                        .padding(AppSpacing.lg)
                        .frame(width: 264)
                        .background(AppColors.bgPanel)
                }
            }
            .onChange(of: detail.id) { _, _ in
                renaming = false
                highlightJumpTargetId = nil
                tab = store.recordDetail.focusSegmentId == nil ? "summary" : "transcript"
            }
        } else {
            EmptyState(icon: "doc.text", title: "请选择一条记录", detail: "从所有记录或今天的时间线打开。")
        }
    }

    private func heading(_ detail: RecordDetailSnapshot) -> some View {
        VStack(alignment: .leading, spacing: AppSpacing.md) {
            Text(TimeLabel.date(detail.createdAtEpochSec))
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textMuted)
                .monospacedDigit()

            HStack(spacing: AppSpacing.sm) {
                if renaming {
                    TextField("记录标题", text: $titleDraft)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: AppFontSizes.lg))
                        .onSubmit { rename(detail.id) }
                    KoeActionButton("保存", isPrimary: true) { rename(detail.id) }
                    KoeActionButton("取消") { renaming = false }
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
                    .foregroundStyle(AppColors.textMuted)
                    .help("重命名")
                }
                Spacer(minLength: AppSpacing.sm)
                if !renaming {
                    if detail.mode != "meeting" {
                        KoeActionButton("转为实时纪要", systemImage: "doc.text.magnifyingglass") {
                            store.promoteRecordToMeeting(recordID: detail.id)
                        }
                        .disabled(detail.isProcessing)
                    }
                    KoeActionButton(
                        detail.archived ? "取消归档" : "归档保护",
                        systemImage: detail.archived ? "lock.open" : "lock"
                    ) {
                        store.send(.setRecordArchived(recordId: detail.id, archived: !detail.archived))
                    }
                    KoeActionButton("移到回收站", systemImage: "trash", isDestructive: true) {
                        store.send(.trashRecord(recordId: detail.id))
                    }
                    .disabled(detail.archived || detail.isProcessing)
                    .help(detail.archived ? "已开启归档保护，取消归档后可移入回收站" : "")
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
                }
                if let tx1 = detail.captureLanes.first(where: { $0.lane == "dji_tx1" }),
                   let tx2 = detail.captureLanes.first(where: { $0.lane == "dji_tx2" }) {
                    KoeBadge("双人分轨", tint: AppColors.accent)
                    if tx1.audioPath != nil {
                        KoeInlineActionButton(title: "听 TX1", icon: "headphones") {
                            store.send(.selectPlaybackLane(lane: "dji_tx1"))
                        }
                    }
                    if tx2.audioPath != nil {
                        KoeInlineActionButton(title: "听 TX2", icon: "headphones") {
                            store.send(.selectPlaybackLane(lane: "dji_tx2"))
                        }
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

    private func highlightJumpBar(_ highlights: [SourceSnapshot], focusedSegmentId: String?) -> some View {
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
                    ForEach(highlights) { source in
                        highlightJumpChip(
                            source,
                            isFocused: tab == "transcript" && focusedSegmentId == source.segmentId
                        )
                    }
                }
            }
        }
        .background(AccessibilityAnchor(identifier: "record-detail-highlight-bar"))
        .accessibilityIdentifier("record-detail-highlight-bar")
    }

    private func highlightJumpChip(_ source: SourceSnapshot, isFocused: Bool) -> some View {
        let preview = Self.highlightPreviewQuote(source.quote)
        let timeText = TimeLabel.duration(source.startMs)
        let chipIdentifier = "record-detail-highlight-chip-\(source.segmentId)"
        let chipLabel = "★ \(timeText) \(preview)"
        return Button {
            jumpToHighlight(source)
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
                RoundedRectangle(cornerRadius: AppRadii.control)
                    .stroke(isFocused ? AppColors.brandAccent.opacity(0.45) : AppColors.border)
            )
            .background(
                AccessibilityAnchor(identifier: chipIdentifier, label: chipLabel) {
                    jumpToHighlight(source)
                }
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(source.quote)
        .accessibilityLabel(chipLabel)
        .accessibilityIdentifier(chipIdentifier)
    }

    private func jumpToHighlight(_ source: SourceSnapshot) {
        tab = "transcript"
        highlightJumpTargetId = source.segmentId
        highlightJumpGeneration &+= 1
        store.send(.openSource(recordId: source.recordId, segmentId: source.segmentId))
    }

    nonisolated static func deduplicatedHighlights(_ highlights: [SourceSnapshot]) -> [SourceSnapshot] {
        var seenSegmentIds = Set<String>()
        return highlights.filter { seenSegmentIds.insert($0.segmentId).inserted }
    }

    nonisolated static func highlightPreviewQuote(_ quote: String, maxCharacters: Int = 24) -> String {
        let normalized = quote.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard !normalized.isEmpty else { return "重点段落" }
        guard normalized.count > maxCharacters else { return normalized }
        return String(normalized.prefix(maxCharacters)) + "…"
    }

    private func tabButton(_ key: String, _ title: String) -> some View {
        let active = tab == key
        return Button { tab = key } label: {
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
    }

    @ViewBuilder private func summary(_ detail: RecordDetailSnapshot) -> some View {
        if detail.summary.isEmpty {
            KoeCard {
                VStack(spacing: AppSpacing.md) {
                    EmptyState(icon: "text.alignleft", title: "纪要还没有生成", detail: "原始内容已经保留。整理后，这里会显示结论和对应的原话。")
                    KoeActionButton("整理纪要", systemImage: "text.alignleft", isPrimary: true) {
                        store.send(.summarize(recordId: detail.id))
                    }
                    .disabled(detail.segments.isEmpty || detail.isProcessing)
                }
            }
        } else {
            if detail.minutesStale {
                StaleMinutesBanner(recordId: detail.id, isProcessing: detail.isProcessing, store: store)
            }
            ForEach(SummarySectionItem.keyed(detail.summary)) { item in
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
                                ForEach(block.sources) { source in SourceLink(source: source, store: store) }
                            }
                        }
                    }
                }
            }
        }
    }

    @ViewBuilder private func highlights(_ detail: RecordDetailSnapshot) -> some View {
        if detail.highlights.isEmpty {
            EmptyState(icon: "bookmark", title: "还没有标记重点", detail: "在原文中标记值得再次回看的段落。")
        }
        ForEach(detail.highlights) { source in
            KoeCard {
                VStack(alignment: .leading, spacing: AppSpacing.sm) {
                    Text(source.quote)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineSpacing(6)
                    SourceLink(source: source, store: store)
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
                                        KoeInlineActionButton(title: "忽略", tint: AppColors.textSecondary) {
                                            store.send(.reviewItem(itemId: item.id, decision: .dismiss))
                                        }
                                    }
                                } else {
                                    KoeInlineActionButton(
                                        title: item.completed ? "恢复为未完成" : "标为完成",
                                        tint: AppColors.textSecondary
                                    ) {
                                        store.send(.completeTask(itemId: item.id, completed: !item.completed))
                                    }
                                }
                            }
                            .padding(AppSpacing.md)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
                            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
                        }
                    }
                }

                Divider().overlay(AppColors.border)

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
                            }
                            .padding(AppSpacing.md)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
                            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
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
