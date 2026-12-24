import SwiftUI

public struct QuickNoteWorkspaceView: View {
    public let store: HostSessionStore
    private let onExportWorkspace: (WorkspaceExportRequest) -> Void

    @State private var reading = QuickNoteReading()
    @State private var includeAnalysis = true
    @State private var includeSources = true

    public init(
        store: HostSessionStore,
        onExportWorkspace: @escaping (WorkspaceExportRequest) -> Void = { _ in }
    ) {
        self.store = store
        self.onExportWorkspace = onExportWorkspace
    }

    init(store: HostSessionStore, reading: QuickNoteReading, onExportWorkspace: @escaping (WorkspaceExportRequest) -> Void) {
        self.init(store: store, onExportWorkspace: onExportWorkspace)
        _reading = State(initialValue: reading)
    }

    private var quickNote: QuickNoteWorkspaceSnapshot {
        store.quickNoteWorkspace
    }

    private var canStartOrStopSession: Bool {
        if quickNote.isActive { return true }
        return quickNote.canStart
    }

    private var visibleCards: [QuickNoteCardSnapshot] {
        quickNote.filteredCards(for: reading.selectedFilter)
    }

    private var activeCard: QuickNoteCardSnapshot? {
        quickNote.resolvedSelectedCard(for: reading.selectedFilter)
    }

    public var body: some View {
        ScrollViewReader { scroll in
            workspace
                .onChange(of: activeCard?.id, initial: true) { _, id in
                    if let id, let origin = reading.takeOrigin(for: id) {
                        scroll.scrollTo(origin, anchor: .center)
                    }
                }
        }
    }

    private var workspace: some View {
        GeometryReader { proxy in
            let contentWidth = max(0, min(proxy.size.width - AppSpacing.page * 2, 1140))
            ScrollView {
                VStack(alignment: .leading, spacing: AppSpacing.xl) {
                    headerAndControlStrip
                    if quickNote.cards.isEmpty {
                        workflowStrip
                    }
                    filterBar

                    if quickNote.cards.isEmpty {
                        EmptyState(
                            icon: CaptureMode.quickNote.icon,
                            title: "还没有随心闪记",
                            detail: "点「开始录音」，说出此刻的想法。"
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
                                reading: reading,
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
            if case .project(let name) = reading.selectedFilter,
               !updated.contains(where: { $0.name == name }) {
                reading.selectedFilter = .all
            }
        }
    }

    private var headerAndControlStrip: some View {
        HStack(alignment: .top, spacing: AppSpacing.lg) {
            PageHeading(
                title: "随心闪记",
                subtitle: "录下想法，转写后可以核对原话、整理到项目。"
            )
            Spacer(minLength: AppSpacing.md)
            HStack(spacing: AppSpacing.sm) {
                KoeBadge(quickNote.sourceLabel, tint: AppColors.textSecondary)
                if quickNote.isActive {
                    KoeBadge("记录中", tint: AppColors.brandAccent)
                }
                KoeActionButton(
                    quickNote.isActive ? "结束录音" : "开始录音",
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

    private struct WorkflowStage: Identifiable {
        let step: Int
        let title: String
        var id: Int { step }
    }

    private var workflowStrip: some View {
        let stages = [
            "录音", "核对原文", "按需整理", "收件箱与项目归类", "复查与导出"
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
                    isSelected: reading.selectedFilter == .all
                ) {
                    reading.selectedFilter = .all
                }
                filterPill(
                    "收件箱 (\(quickNote.inboxCount))",
                    id: KoeAccessibilityID.QuickNote.filterInbox,
                    isSelected: reading.selectedFilter == .inbox
                ) {
                    reading.selectedFilter = .inbox
                }
                ForEach(quickNote.projects) { project in
                    filterPill(
                        "\(project.name) (\(project.count))",
                        id: KoeAccessibilityID.QuickNote.filterProject(project.name),
                        isSelected: reading.selectedFilter == .project(project.name)
                    ) {
                        reading.selectedFilter = .project(project.name)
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
                            if let preview = card.listPreview {
                                Text(preview)
                                    .font(.system(size: AppFontSizes.xs))
                                    .foregroundStyle(AppColors.textSecondary)
                                    .lineLimit(2)
                            }
                            ViewThatFits(in: .horizontal) {
                                Text("\(card.listTime) · \(card.source) · \(card.status)")
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(card.listTime)
                                    Text("\(card.source) · \(card.status)")
                                }
                            }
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
}

@Observable
final class QuickNoteReading {
    enum Anchor: Hashable {
        case segment(String)
        case topic(Int)
        case item(String)
    }

    var selectedFilter: QuickNoteFilterSelection = .all
    var expandedTopics: Set<Int> = []
    private var recordID: String?
    private var origin: Anchor?

    func open(
        _ source: SourceSnapshot, in card: QuickNoteCardSnapshot, from anchor: Anchor, markMs: UInt64? = nil
    ) -> HostCommand {
        recordID = card.id
        origin = anchor
        return card.openSourceCommand(for: source, markMs: markMs)
    }

    func takeOrigin(for id: String) -> Anchor? {
        defer { origin = nil }
        guard recordID == id else {
            recordID = id
            expandedTopics.removeAll()
            return nil
        }
        return origin
    }
}

extension QuickNoteCardSnapshot {
    func source(for segment: SegmentSnapshot) -> SourceSnapshot {
        SourceSnapshot(recordId: id, title: title, segment: segment)
    }

    func taskCommand(for segment: SegmentSnapshot) -> HostCommand {
        let source = source(for: segment)
        return .createTask(recordId: source.recordId, segmentId: source.segmentId)
    }

    func memoryCommand(for segment: SegmentSnapshot) -> HostCommand {
        let source = source(for: segment)
        return .saveMemory(recordId: source.recordId, segmentId: source.segmentId)
    }
}
