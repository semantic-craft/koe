import SwiftUI

struct QuickNoteCardInspectorView: View {
    let card: QuickNoteCardSnapshot
    let projects: [QuickNoteProjectCountSnapshot]
    let store: HostSessionStore
    var availableWidth: CGFloat = 940
    @Binding var includeAnalysis: Bool
    @Binding var includeSources: Bool
    let onExportWorkspace: (WorkspaceExportRequest) -> Void

    @State private var projectDraft = ""
    @State private var showExportPopover = false

    private var usesSideBySideLayout: Bool {
        availableWidth >= 760
    }

    var body: some View {
        VStack(alignment: .leading, spacing: AppSpacing.lg) {
            actionHeaderCard

            if usesSideBySideLayout {
                HStack(alignment: .top, spacing: AppSpacing.lg) {
                    rawTranscriptColumn
                        .frame(maxWidth: .infinity, alignment: .topLeading)
                    analysisAndNextStepsColumn
                        .frame(maxWidth: .infinity, alignment: .topLeading)
                }
            } else {
                VStack(alignment: .leading, spacing: AppSpacing.lg) {
                    rawTranscriptColumn
                    analysisAndNextStepsColumn
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.QuickNote.inspector)
        .onAppear { projectDraft = card.project ?? "" }
        .onChange(of: card.id) { _, _ in projectDraft = card.project ?? "" }
    }

    private var actionHeaderCard: some View {
        KoeCard {
            VStack(alignment: .leading, spacing: AppSpacing.md) {
                HStack(spacing: AppSpacing.sm) {
                    Text(card.title)
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineLimit(1)
                    KoeBadge(
                        card.project ?? "收件箱",
                        tint: card.project == nil ? AppColors.warning : AppColors.accent
                    )
                    KoeBadge(card.status, tint: AppColors.textSecondary)
                    Spacer(minLength: AppSpacing.sm)
                    KoeActionButton("问本次内容", systemImage: "bubble.left.and.text.bubble.right") {
                        store.send(.setAskScope(scope: "record", recordId: card.id))
                        store.send(.navigate(section: "ask"))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.QuickNote.askButton)
                    KoeActionButton("完整校对与播放", systemImage: "slider.horizontal.below.rectangle") {
                        store.send(.selectRecord(recordId: card.id))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.QuickNote.openDetailButton)
                }

                HStack(spacing: AppSpacing.sm) {
                    if !projects.isEmpty {
                        Menu {
                            ForEach(projects) { project in
                                Button(project.name) {
                                    projectDraft = project.name
                                    store.send(.setRecordProject(recordId: card.id, project: project.name))
                                }
                            }
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: "folder")
                                Text("已有项目")
                            }
                            .font(.system(size: AppFontSizes.xs, weight: .medium))
                            .foregroundStyle(AppColors.textPrimary)
                        }
                        .menuStyle(.borderlessButton)
                        .tint(AppColors.textPrimary)
                        .fixedSize()
                        .padding(.horizontal, 10)
                        .frame(minHeight: 32)
                        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.control))
                        .overlay(RoundedRectangle(cornerRadius: AppRadii.control).stroke(AppColors.border))
                        .accessibilityIdentifier(KoeAccessibilityID.QuickNote.existingProjectsMenu)
                    }

                    TextField("归入项目名称", text: $projectDraft)
                        .textFieldStyle(.roundedBorder)
                        .frame(maxWidth: 190)
                        .onSubmit { assignTypedProject() }
                        .accessibilityIdentifier(KoeAccessibilityID.QuickNote.projectField)

                    KoeActionButton("归入项目", systemImage: "folder.badge.plus") {
                        assignTypedProject()
                    }
                    .disabled(projectDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    .accessibilityIdentifier(KoeAccessibilityID.QuickNote.assignProjectButton)

                    if card.project != nil {
                        KoeActionButton("移回收件箱", systemImage: "tray.and.arrow.down") {
                            projectDraft = ""
                            store.send(.setRecordProject(recordId: card.id))
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.QuickNote.moveToInboxButton)
                    }

                    Spacer(minLength: AppSpacing.sm)

                    KoeActionButton("导出 Markdown", systemImage: "square.and.arrow.up") {
                        showExportPopover.toggle()
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.QuickNote.exportButton)
                    .popover(isPresented: $showExportPopover, arrowEdge: .bottom) {
                        VStack(alignment: .leading, spacing: AppSpacing.md) {
                            Text("导出闪记")
                                .font(.system(size: AppFontSizes.sm, weight: .semibold))
                                .foregroundStyle(AppColors.textPrimary)
                            Toggle("附带 AI 整理", isOn: $includeAnalysis)
                                .font(.system(size: AppFontSizes.xs))
                                .toggleStyle(.checkbox)
                                .accessibilityIdentifier(KoeAccessibilityID.QuickNote.exportIncludeAnalysisToggle)
                                .accessibilityValue(includeAnalysis ? "enabled" : "disabled")
                            Toggle("附带来源标签", isOn: $includeSources)
                                .font(.system(size: AppFontSizes.xs))
                                .toggleStyle(.checkbox)
                                .accessibilityIdentifier(KoeAccessibilityID.QuickNote.exportIncludeSourcesToggle)
                                .accessibilityValue(includeSources ? "enabled" : "disabled")
                            HStack {
                                Spacer()
                                KoeActionButton("导出", systemImage: "square.and.arrow.up", isPrimary: true) {
                                    showExportPopover = false
                                    onExportWorkspace(
                                        WorkspaceExportRequest.forQuickNote(
                                            card,
                                            includeAnalysis: includeAnalysis,
                                            includeSources: includeSources
                                        )
                                    )
                                }
                                .accessibilityIdentifier(KoeAccessibilityID.QuickNote.exportConfirmButton)
                            }
                        }
                        .padding(AppSpacing.lg)
                        .frame(width: 220)
                        .background(AppColors.surfaceElevated)
                        .foregroundStyle(AppColors.textPrimary)
                        .tint(AppColors.brandAccent)
                    }
                }
            }
        }
    }

    private var rawTranscriptColumn: some View {
        KoeCard {
            VStack(alignment: .leading, spacing: AppSpacing.md) {
                HStack {
                    Text("原文保留")
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                    Spacer()
                    Text("点击任意原话跳转校对与定位")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                }

                if card.segments.isEmpty {
                    Text(card.status)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textMuted)
                        .padding(.vertical, AppSpacing.md)
                } else {
                    VStack(alignment: .leading, spacing: AppSpacing.sm) {
                        ForEach(Array(card.segments.enumerated()), id: \.element.id) { index, segment in
                            segmentRow(index: index + 1, segment: segment)
                        }
                    }
                }
            }
        }
    }

    private func segmentRow(index: Int, segment: SegmentSnapshot) -> some View {
        Button {
            store.send(.openSource(recordId: card.id, segmentId: segment.id))
        } label: {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    Text("[S\(index)]")
                        .font(.system(size: AppFontSizes.xs, weight: .semibold))
                        .foregroundStyle(AppColors.brandAccent)
                        .monospacedDigit()
                    if let speaker = segment.speaker, !speaker.isEmpty {
                        KoeBadge(speaker, tint: AppColors.textSecondary)
                    }
                    if segment.timed == true || (segment.timed == nil && card.durationMs > 0) {
                        Text(TimeLabel.duration(segment.startMs))
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                            .monospacedDigit()
                    }
                    if segment.isEdited {
                        KoeBadge("已校对", tint: AppColors.success)
                    }
                    Spacer()
                }
                Text(segment.text)
                    .font(.system(size: AppFontSizes.sm))
                    .foregroundStyle(AppColors.textPrimary)
                    .lineSpacing(4)
                    .multilineTextAlignment(.leading)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(AppSpacing.md)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(KoeAccessibilityID.QuickNote.segmentRow(segment.id))
    }

    private var analysisAndNextStepsColumn: some View {
        VStack(alignment: .leading, spacing: AppSpacing.lg) {
            KoeCard {
                VStack(alignment: .leading, spacing: AppSpacing.md) {
                    HStack {
                        Text("这段话在说什么")
                            .font(.system(size: AppFontSizes.md, weight: .semibold))
                            .foregroundStyle(AppColors.textPrimary)
                        Spacer()
                        if card.minutesStale {
                            KoeBadge("原文已改，待更新", tint: AppColors.warning)
                        }
                        if card.canSummarize {
                            KoeActionButton(
                                card.gist == nil && card.topics.isEmpty ? "生成理解" : "重新整理",
                                systemImage: "text.alignleft"
                            ) {
                                store.send(.summarize(recordId: card.id))
                            }
                            .accessibilityIdentifier(KoeAccessibilityID.QuickNote.summarizeButton)
                        }
                    }

                    if let gist = card.gist {
                        Text(gist)
                            .font(.system(size: AppFontSizes.sm))
                            .foregroundStyle(AppColors.textPrimary)
                            .lineSpacing(4)
                            .fixedSize(horizontal: false, vertical: true)
                    }

                    if !card.topics.isEmpty {
                        ForEach(card.topics) { topic in
                            VStack(alignment: .leading, spacing: 6) {
                                Text(topic.title)
                                    .font(.system(size: AppFontSizes.sm, weight: .semibold))
                                    .foregroundStyle(AppColors.textPrimary)
                                if !topic.summary.isEmpty {
                                    Text(topic.summary)
                                        .font(.system(size: AppFontSizes.xs))
                                        .foregroundStyle(AppColors.textSecondary)
                                        .fixedSize(horizontal: false, vertical: true)
                                }
                                ForEach(topic.sources) { source in
                                    SourceLink(source: source, store: store)
                                }
                            }
                            .padding(AppSpacing.md)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
                        }
                    } else if card.gist == nil {
                        Text(card.canSummarize ? "尚未生成 AI 理解，原文已完整保留。" : "在模型设置中配置文本服务后可生成 AI 理解。")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                    }
                }
            }

            KoeCard {
                VStack(alignment: .leading, spacing: AppSpacing.md) {
                    Text("下一步确认")
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)

                    if card.nextSteps.isEmpty {
                        Text("还没有关联到本条闪记的待办或记忆。")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                        if let firstSegment = card.segments.first {
                            HStack(spacing: AppSpacing.sm) {
                                KoeActionButton("从首段建待办", systemImage: "checklist") {
                                    store.send(.createTask(recordId: card.id, segmentId: firstSegment.id))
                                }
                                .accessibilityIdentifier(KoeAccessibilityID.QuickNote.createTaskFromFirstSegmentButton)
                                KoeActionButton("从首段存记忆", systemImage: "bookmark") {
                                    store.send(.saveMemory(recordId: card.id, segmentId: firstSegment.id))
                                }
                                .accessibilityIdentifier(KoeAccessibilityID.QuickNote.saveMemoryFromFirstSegmentButton)
                            }
                        }
                    } else {
                        ForEach(card.nextSteps) { item in
                            WorkspaceReviewItemRow(item: item, store: store)
                        }
                    }
                }
            }
        }
    }

    private func assignTypedProject() {
        let trimmed = projectDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        store.send(.setRecordProject(recordId: card.id, project: trimmed))
    }
}

struct WorkspaceReviewItemRow: View {
    let item: WorkspaceSourcedItemSnapshot
    let store: HostSessionStore

    var body: some View {
        VStack(alignment: .leading, spacing: AppSpacing.sm) {
            HStack(alignment: .top, spacing: AppSpacing.sm) {
                if item.kind == "task" && item.state == "accepted" {
                    Button {
                        store.send(.completeTask(itemId: item.id, completed: !item.completed))
                    } label: {
                        Image(systemName: item.completed ? "checkmark.circle.fill" : "circle")
                            .font(.system(size: AppFontSizes.sm))
                            .foregroundStyle(item.completed ? AppColors.success : AppColors.textMuted)
                            .frame(width: 24, height: 24)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(item.completed ? "恢复待办" : "完成待办")
                    .accessibilityIdentifier(KoeAccessibilityID.Review.workspaceItemCompleteButton(item.id))
                    .accessibilityValue(item.completed ? "completed" : "pending")
                }
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        KoeBadge(
                            item.kind == "task" ? "待办" : "记忆",
                            tint: item.state == "proposed" ? AppColors.warning : AppColors.accent
                        )
                        if item.state == "proposed" {
                            KoeBadge("待确认", tint: AppColors.warning)
                        }
                        if let due = item.due, !due.isEmpty {
                            Text(due)
                                .font(.system(size: AppFontSizes.xs))
                                .foregroundStyle(AppColors.textMuted)
                        }
                    }
                    Text(item.text)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(item.completed ? AppColors.textMuted : AppColors.textPrimary)
                        .lineSpacing(3)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if item.state == "proposed" {
                HStack(spacing: AppSpacing.sm) {
                    KoeActionButton("采纳", isPrimary: true) {
                        store.send(.reviewItem(itemId: item.id, decision: .accept))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.Review.workspaceItemAcceptButton(item.id))
                    KoeActionButton("忽略") {
                        store.send(.reviewItem(itemId: item.id, decision: .dismiss))
                    }
                    .accessibilityIdentifier(KoeAccessibilityID.Review.workspaceItemDismissButton(item.id))
                    Spacer()
                }
            }

            ForEach(item.sources) { source in
                SourceLink(source: source, store: store)
            }
        }
        .padding(AppSpacing.md)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Review.workspaceItemRow(item.id))
        .accessibilityValue(item.completed ? "completed" : item.state)
    }
}
