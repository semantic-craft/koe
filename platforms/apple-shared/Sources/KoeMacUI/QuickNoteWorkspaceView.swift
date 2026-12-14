import SwiftUI

public struct QuickNoteWorkspaceView: View {
    public let store: HostSessionStore
    private let onExportWorkspace: (WorkspaceExportRequest) -> Void

    @State private var selectedFilter: QuickNoteFilterSelection = .all
    @State private var draftTitle = ""
    @State private var draftText = ""
    @State private var includeAnalysis = true
    @State private var includeSources = true

    public init(
        store: HostSessionStore,
        onExportWorkspace: @escaping (WorkspaceExportRequest) -> Void = { _ in }
    ) {
        self.store = store
        self.onExportWorkspace = onExportWorkspace
    }

    private var quickNote: QuickNoteWorkspaceSnapshot {
        store.quickNoteWorkspace
    }

    private var canStartOrStopSession: Bool {
        if quickNote.isActive { return true }
        return quickNote.canStart
    }

    private var visibleCards: [QuickNoteCardSnapshot] {
        quickNote.filteredCards(for: selectedFilter)
    }

    private var activeCard: QuickNoteCardSnapshot? {
        quickNote.resolvedSelectedCard(for: selectedFilter)
    }

    public var body: some View {
        GeometryReader { proxy in
            let contentWidth = max(0, min(proxy.size.width - AppSpacing.page * 2, 1140))
            ScrollView {
                VStack(alignment: .leading, spacing: AppSpacing.xl) {
                    headerAndControlStrip
                    quickInputCard
                    if quickNote.cards.isEmpty {
                        workflowStrip
                    }
                    filterBar

                    if quickNote.cards.isEmpty {
                        EmptyState(
                            icon: CaptureMode.quickNote.icon,
                            title: "还没有随心闪记",
                            detail: "使用上方开始一段语音闪记，或直接输入一段文字想法。"
                        )
                    } else if visibleCards.isEmpty {
                        EmptyState(
                            icon: "tray",
                            title: "当前分组没有闪记",
                            detail: "切换收件箱或项目筛选查看其他已保存的闪记。"
                        )
                    } else {
                        cardSelectorStrip
                        if let card = activeCard {
                            QuickNoteCardInspectorView(
                                card: card,
                                projects: quickNote.projects,
                                store: store,
                                availableWidth: contentWidth,
                                includeAnalysis: $includeAnalysis,
                                includeSources: $includeSources,
                                onExportWorkspace: onExportWorkspace
                            )
                        }
                    }

                    Text(quickNote.mcpReadNote)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                        .padding(.top, AppSpacing.xs)
                }
                .padding(AppSpacing.page)
                .frame(maxWidth: 1140, alignment: .leading)
                .frame(maxWidth: .infinity, alignment: .center)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.QuickNote.page)
        .onChange(of: quickNote.projects) { _, updated in
            if case .project(let name) = selectedFilter,
               !updated.contains(where: { $0.name == name }) {
                selectedFilter = .all
            }
        }
    }

    private var headerAndControlStrip: some View {
        HStack(alignment: .top, spacing: AppSpacing.lg) {
            PageHeading(
                title: "随心闪记",
                subtitle: "说一段就收一段，完整保留原话，同时给出独立 AI 理解和下一步整理。"
            )
            Spacer(minLength: AppSpacing.md)
            HStack(spacing: AppSpacing.sm) {
                KoeBadge(quickNote.sourceLabel, tint: AppColors.textSecondary)
                if quickNote.isActive {
                    KoeBadge("记录中", tint: AppColors.brandAccent)
                }
                KoeActionButton(
                    quickNote.isActive ? "结束当前闪记" : "开始一段闪记",
                    systemImage: quickNote.isActive ? "stop.fill" : "waveform",
                    isPrimary: true
                ) {
                    if quickNote.isActive {
                        store.performCaptureAction(.end)
                    } else {
                        store.startCapture(.quickNote, stayOnPage: true)
                    }
                }
                .disabled(!canStartOrStopSession)
                .accessibilityIdentifier(KoeAccessibilityID.QuickNote.captureToggleButton)
                .accessibilityValue(quickNote.isActive ? "recording" : "idle")
            }
        }
    }

    private var quickInputCard: some View {
        KoeCard {
            HStack(spacing: AppSpacing.sm) {
                TextField("闪记标题（可选）", text: $draftTitle)
                    .textFieldStyle(.roundedBorder)
                    .frame(maxWidth: 200)
                    .onSubmit { saveQuickTextNote() }
                    .accessibilityIdentifier(KoeAccessibilityID.QuickNote.draftTitleField)
                TextField("随手记下一段想法，回车保存", text: $draftText)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { saveQuickTextNote() }
                    .accessibilityIdentifier(KoeAccessibilityID.QuickNote.draftTextField)
                KoeActionButton("保存文字闪记", systemImage: "plus", isPrimary: false) {
                    saveQuickTextNote()
                }
                .disabled(draftText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .accessibilityIdentifier(KoeAccessibilityID.QuickNote.saveTextButton)
            }
        }
    }

    private struct WorkflowStage: Identifiable {
        let step: Int
        let title: String
        var id: Int { step }
    }

    private var workflowStrip: some View {
        let stages = [
            "录音或输入", "原文保留", "AI 理解", "收件箱与项目归类", "复查与导出"
        ].enumerated().map { WorkflowStage(step: $0.offset + 1, title: $0.element) }
        return ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: AppSpacing.sm) {
                ForEach(stages) { stage in
                    HStack(spacing: 6) {
                        Text("\(stage.step)")
                            .font(.system(size: AppFontSizes.xs, weight: .semibold))
                            .foregroundStyle(AppColors.textPrimary)
                            .frame(width: 20, height: 20)
                            .background(AppColors.accentSoft, in: RoundedRectangle(cornerRadius: AppRadii.control))
                        Text(stage.title)
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textSecondary)
                        if stage.step < stages.count {
                            Image(systemName: "chevron.right")
                                .font(.system(size: 10))
                                .foregroundStyle(AppColors.textMuted)
                        }
                    }
                }
            }
            .padding(.horizontal, AppSpacing.md)
            .padding(.vertical, AppSpacing.sm)
            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
        }
    }

    private var filterBar: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: AppSpacing.sm) {
                filterPill(
                    "全部 (\(quickNote.totalCount))",
                    id: KoeAccessibilityID.QuickNote.filterAll,
                    isSelected: selectedFilter == .all
                ) {
                    selectedFilter = .all
                }
                filterPill(
                    "收件箱 (\(quickNote.inboxCount))",
                    id: KoeAccessibilityID.QuickNote.filterInbox,
                    isSelected: selectedFilter == .inbox
                ) {
                    selectedFilter = .inbox
                }
                ForEach(quickNote.projects) { project in
                    filterPill(
                        "\(project.name) (\(project.count))",
                        id: KoeAccessibilityID.QuickNote.filterProject(project.name),
                        isSelected: selectedFilter == .project(project.name)
                    ) {
                        selectedFilter = .project(project.name)
                    }
                }
            }
        }
    }

    private var cardSelectorStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: AppSpacing.md) {
                ForEach(visibleCards) { card in
                    let selected = activeCard?.id == card.id
                    Button {
                        store.send(.selectQuickNoteRecord(recordId: card.id))
                    } label: {
                        VStack(alignment: .leading, spacing: 6) {
                            HStack(spacing: 6) {
                                Text(card.title)
                                    .font(.system(size: AppFontSizes.sm, weight: selected ? .semibold : .medium))
                                    .foregroundStyle(AppColors.textPrimary)
                                    .lineLimit(1)
                                Spacer(minLength: 4)
                                KoeBadge(
                                    card.project ?? "收件箱",
                                    tint: card.project == nil ? AppColors.warning : AppColors.textSecondary
                                )
                            }
                            Text(card.segments.first?.text ?? card.status)
                                .font(.system(size: AppFontSizes.xs))
                                .foregroundStyle(AppColors.textSecondary)
                                .lineLimit(1)
                            Text("\(TimeLabel.date(card.createdAtEpochSec))  \(card.source)")
                                .font(.system(size: AppFontSizes.xs))
                                .foregroundStyle(AppColors.textMuted)
                                .monospacedDigit()
                        }
                        .padding(AppSpacing.md)
                        .frame(width: 260, alignment: .leading)
                        .background(
                            selected ? AppColors.accentSoft : AppColors.surface1,
                            in: RoundedRectangle(cornerRadius: AppRadii.cardOuter)
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: AppRadii.cardOuter)
                                .stroke(selected ? AppColors.accent : AppColors.border)
                        )
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier(KoeAccessibilityID.QuickNote.card(card.id))
                    .accessibilityValue(selected ? "selected" : "unselected")
                }
            }
        }
    }

    private func filterPill(
        _ title: String,
        id: String,
        isSelected: Bool,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: AppFontSizes.xs, weight: isSelected ? .semibold : .regular))
                .foregroundStyle(isSelected ? AppColors.textPrimary : AppColors.textMuted)
                .monospacedDigit()
                .lineLimit(1)
                .padding(.horizontal, AppSpacing.md)
                .frame(minHeight: 30)
                .background(
                    isSelected ? AppColors.accentSoft : AppColors.surface1,
                    in: RoundedRectangle(cornerRadius: AppRadii.control)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: AppRadii.control)
                        .stroke(isSelected ? AppColors.accent.opacity(0.45) : AppColors.border)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(id)
        .accessibilityValue(isSelected ? "selected" : "unselected")
    }

    private func saveQuickTextNote() {
        let trimmed = draftText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        store.send(.createNote(
            title: draftTitle,
            text: trimmed,
            stayOnPage: true
        ))
        guard store.navigation.effectiveError == nil else { return }
        draftTitle = ""
        draftText = ""
    }
}
