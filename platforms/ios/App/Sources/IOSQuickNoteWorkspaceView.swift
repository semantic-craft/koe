import KoeAppleCore
import SwiftUI

struct IOSQuickNoteWorkspaceView: View {
    let store: HostSessionStore
    let onSelectRecord: (String) -> Void
    let onOpenSource: (String, HostCommand) -> Void
    var onAsk: () -> Void = {}
    @State private var filter: QuickNoteFilterSelection = .all
    @State private var selection: Set<String>?
    private var workspace: QuickNoteWorkspaceSnapshot { store.quickNoteWorkspace }
    private var visibleCards: [QuickNoteCardSnapshot] { workspace.filteredCards(for: filter) }

    var body: some View {
        IOSWorkspaceCaptureHeader(store: store, mode: .quickNote, title: "收件箱 \(workspace.inboxCount)  |  共 \(workspace.totalCount) 条",
                                  source: workspace.sourceLabel, status: workspace.isActive ? "记录中" : "就绪",
                                  isActive: workspace.isActive, canStart: workspace.canStart)
        ScrollView(.horizontal, showsIndicators: false) {
            HStack {
                filterButton("全部", .all)
                filterButton("收件箱", .inbox)
                ForEach(workspace.projects) { project in filterButton(project.name, .project(project.name)) }
            }
        }
        IOSQuickNoteCardList(store: store, cards: visibleCards, projects: workspace.projects,
                             inspectedID: workspace.resolvedSelectedCard(for: filter)?.id, selection: $selection,
                             onSelectRecord: onSelectRecord)
        .onChange(of: workspace.projects) {
            if case .project(let name) = filter, !workspace.projects.contains(where: { $0.name == name }) {
                filter = .all
            }
        }
        .onChange(of: visibleCards.map(\.id)) { _, ids in selection?.formIntersection(ids) }
        if selection == nil, let card = workspace.resolvedSelectedCard(for: filter) {
            inspector(card)
        }
    }

    private func filterButton(_ title: String, _ value: QuickNoteFilterSelection) -> some View {
        IOSFilterChip(title, selected: filter == value) {
            filter = value
            selection = nil
        }
    }

    @ViewBuilder
    private func inspector(_ card: QuickNoteCardSnapshot) -> some View {
        Text(card.title).font(.headline)
        IOSQuickNoteReading(store: store, card: card, onOpenSource: onOpenSource)
        Button("AI 分析下一步") {
            if store.prepareNextSteps(recordId: card.id) { onAsk() }
        }
        .buttonStyle(.borderedProminent)
        .accessibilityIdentifier("quick-note-next-steps-\(card.id)")
        IOSPrimaryButton("打开完整详情", isPrimary: false) { onSelectRecord(card.id) }
        IOSWorkspaceExport(title: "导出闪记 Markdown") { analysis, sources in
            .forQuickNote(card, includeAnalysis: analysis, includeSources: sources)
        }
    }
}

struct IOSQuickNoteReading: View {
    let store: HostSessionStore
    let card: QuickNoteCardSnapshot
    let onOpenSource: (String, HostCommand) -> Void

    var body: some View {
        if card.hasAnalysis {
            IOSCard {
                VStack(alignment: .leading, spacing: 10) {
                    Text("主题").font(.headline)
                    if let gist = card.visibleGist { Text(gist) }
                    ForEach(card.visibleTopics) { topic in
                        if !topic.title.isEmpty { Text(topic.title).font(.subheadline.bold()) }
                        if !topic.summary.isEmpty { Text(topic.summary) }
                        ForEach(topic.sources) { source in
                            IOSSourceLink(source: source) { open(source) }
                            IOSQuickNoteMarkLinks(marks: marks(for: source)) { ms in open(source, markMs: ms) }
                        }
                    }
                }
            }
        } else if card.minutesStale {
            Text("原文已改，待更新").foregroundStyle(.secondary)
        }
        if !card.nextSteps.isEmpty {
            IOSCard {
                VStack(alignment: .leading, spacing: 8) {
                    Text("下一步确认").font(.headline)
                    ForEach(card.nextSteps) { item in
                        IOSWorkspaceReviewRow(item: item, store: store) { source in open(source) }
                    }
                }
            }
        }
        IOSCard {
            VStack(alignment: .leading, spacing: 8) {
                Text("闪记原文").font(.headline)
                IOSQuickNoteTranscript(card: card, onOpenSource: onOpenSource)
                if card.segments.isEmpty { Text(card.status).foregroundStyle(.secondary) }
            }
        }
    }

    private func open(_ source: SourceSnapshot, markMs: UInt64? = nil) {
        card.openSource(source, markMs: markMs, using: onOpenSource)
    }

    private func marks(for source: SourceSnapshot) -> [UInt64] {
        if !source.marksMs.isEmpty { return source.marksMs }
        return card.segments.first {
            ($0.recordId ?? card.id) == source.recordId && ($0.segmentId ?? $0.id) == source.segmentId
        }?.marksMs ?? []
    }
}

struct IOSQuickNoteTranscript: View {
    let card: QuickNoteCardSnapshot
    let onOpenSource: (String, HostCommand) -> Void

    var body: some View {
        ForEach(card.segments) { segment in
            IOSWorkspaceTranscript(segments: [segment], recordID: card.id, title: card.title) { source in
                card.openSource(source, using: onOpenSource)
            }
            IOSQuickNoteMarkLinks(marks: segment.marksMs) { ms in
                let source = SourceSnapshot(recordId: card.id, title: card.title, segment: segment)
                card.openSource(source, markMs: ms, using: onOpenSource)
            }
        }
    }
}

private struct IOSQuickNoteMarkLinks: View {
    let marks: [UInt64]
    let onOpen: (UInt64) -> Void

    var body: some View {
        ForEach(marks.indices, id: \.self) { index in
            let ms = marks[index]
            Button("手动标记 \(TimeLabel.duration(ms))") { onOpen(ms) }
                .buttonStyle(.bordered)
                .buttonBorderShape(.capsule)
        }
    }
}

struct IOSQuickNoteCardList: View {
    let store: HostSessionStore
    let cards: [QuickNoteCardSnapshot]
    let projects: [QuickNoteProjectCountSnapshot]
    let inspectedID: String?
    @Binding var selection: Set<String>?
    var onSelectRecord: (String) -> Void = { _ in }

    var body: some View {
        HStack {
            IOSInlineTextButton(selection != nil ? "取消多选" : "多选", systemImage: selection != nil ? "xmark" : "checklist") {
                selection = selection == nil ? [] : nil
            }
            if let selectedIDs = selection {
                Spacer()
                IOSProjectMenu(title: "批量归类（\(selectedIDs.count)）", projects: projects.map(\.name)) { project in
                    let ids = cards.map(\.id).filter(selectedIDs.contains)
                    guard !ids.isEmpty else { return }
                    if store.sendReturningError(.batchSetRecordProject(recordIds: ids, project: project)) == nil {
                        selection = nil
                    }
                }.disabled(selectedIDs.isEmpty)
            }
        }
        if cards.isEmpty {
            Text("此分类暂无闪记。").foregroundStyle(.secondary)
        }
        ForEach(cards) { card in
            cardRow(card)
        }
    }

    private func cardRow(_ card: QuickNoteCardSnapshot) -> some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 8) {
                Button {
                    if let selectedIDs = selection {
                        if selectedIDs.contains(card.id) {
                            selection?.remove(card.id)
                        } else {
                            selection?.insert(card.id)
                        }
                    } else {
                        store.send(.selectQuickNoteRecord(recordId: card.id))
                    }
                } label: {
                    HStack {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(card.title)
                                .font(IOSFonts.headline)
                                .foregroundStyle(IOSColors.textPrimary)
                            if let preview = card.listPreview {
                                Text(preview)
                                    .font(IOSFonts.subheadline)
                                    .foregroundStyle(IOSColors.textSecondary)
                                    .lineLimit(2)
                                    .multilineTextAlignment(.leading)
                            }
                            Text("\(card.listTime)  ·  \(card.project ?? "收件箱")  ·  \(card.status)")
                                .font(IOSFonts.caption)
                                .foregroundStyle(IOSColors.textMuted)
                        }
                        Spacer()
                        if let selectedIDs = selection {
                            Image(systemName: selectedIDs.contains(card.id) ? "checkmark.circle.fill" : "circle")
                                .foregroundStyle(selectedIDs.contains(card.id) ? IOSColors.brand : IOSColors.textMuted)
                        } else if inspectedID == card.id {
                            Image(systemName: "checkmark")
                                .font(IOSFonts.footnoteSemibold)
                                .foregroundStyle(IOSColors.brand)
                        }
                    }
                    .contentShape(Rectangle())
                }.buttonStyle(.plain)
                if selection == nil {
                    HStack {
                        IOSProjectMenu(title: "项目归类", identifier: "project-assign-\(card.id)", projects: projects.map(\.name)) { project in
                            store.send(.setRecordProject(recordId: card.id, project: project))
                        }
                        Spacer()
                        Button("阅读大纲") { onSelectRecord(card.id) }
                            .font(.subheadline)
                            .frame(minHeight: 44)
                            .accessibilityIdentifier("quick-note-open-detail-\(card.id)")
                    }
                }
            }
        }
    }
}

struct IOSProjectMenu: View {
    let title: String
    var identifier = "project-batch-assign"
    let projects: [String]
    let assign: (String?) -> Void
    @State private var creating = false
    @State private var name = ""

    var body: some View {
        Menu {
            ForEach(projects, id: \.self) { project in Button(project) { assign(project) } }
            Button("新建项目…") {
                name = ""
                creating = true
            }
            .accessibilityIdentifier("project-new")
            Button("移回收件箱") { assign(nil) }
        } label: {
            IOSMenuPillLabel(title: title, systemImage: "folder")
        }
        .accessibilityIdentifier(identifier)
        .alert("新建项目", isPresented: $creating) {
            TextField("项目名称", text: $name)
                .onSubmit { submitName() }
                .accessibilityIdentifier("project-name")
            Button("取消", role: .cancel) {}
            Button("归入项目") { submitName() }.disabled(trimmedName.isEmpty)
            .accessibilityIdentifier("project-confirm")
        }
    }

    private func submitName() {
        guard !trimmedName.isEmpty else { return }
        assign(trimmedName)
        creating = false
    }

    private var trimmedName: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }
}

private extension QuickNoteCardSnapshot {
    func openSource(_ source: SourceSnapshot, markMs: UInt64? = nil, using open: (String, HostCommand) -> Void) {
        let route = inputVersion == nil ? source.recordId : id
        open(route, openSourceCommand(for: source, markMs: markMs))
    }
}
