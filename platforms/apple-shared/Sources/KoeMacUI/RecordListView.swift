import SwiftUI

struct RecordListView: View {
    let store: HostSessionStore
    private let onImport: () -> Void
    private let onExportRecord: (String) -> Void
    private let onExportRecords: ([String]) -> Void

    @State private var selectedFilter: RecordFilterCategory = .all
    @State private var selectedProjectFilter: RecordProjectFilter = .all
    @State private var sortOrder: RecordSortOrder = .newest
    @State private var searchQuery = ""
    @State private var isManaging = false
    @State private var selectedIds: Set<String> = []
    @State private var renamingRecordId: String?
    @State private var renameDraft = ""
    @FocusState private var isSearchFocused: Bool

    init(
        store: HostSessionStore,
        onImport: @escaping () -> Void = {},
        onExportRecord: @escaping (String) -> Void = { _ in },
        onExportRecords: @escaping ([String]) -> Void = { _ in }
    ) {
        self.store = store
        self.onImport = onImport
        self.onExportRecord = onExportRecord
        self.onExportRecords = onExportRecords
        _searchQuery = State(initialValue: store.recordSearch.query)
    }

    private var trimmedSearchQuery: String {
        RecordListFormatting.normalizedSearchQuery(searchQuery)
    }

    private var isSearching: Bool {
        !trimmedSearchQuery.isEmpty
    }

    private var isSearchPending: Bool {
        isSearching && store.recordSearch.query != trimmedSearchQuery
    }

    private var distinctProjects: [String] {
        RecordListFormatting.mergedDistinctProjects(
            windowProjects: store.recordWindow.distinctProjects,
            records: store.records
        )
    }

    private var filteredSearchHits: [RecordSearchHitSnapshot] {
        store.recordSearch.hits.filter {
            $0.record.matches(
                filter: selectedFilter,
                projectFilter: selectedProjectFilter,
                query: ""
            )
        }
    }

    private var filtered: [RecordSnapshot] {
        let matched = store.records.filter {
            $0.matches(
                filter: selectedFilter,
                projectFilter: selectedProjectFilter,
                query: ""
            )
        }
        return sortOrder.sort(matched)
    }

    private var visibleRecords: [RecordSnapshot] {
        isSearching ? filteredSearchHits.map(\.record) : filtered
    }

    private var selectedVisibleRecords: [RecordSnapshot] {
        visibleRecords.filter { selectedIds.contains($0.id) }
    }

    private var allVisibleSelected: Bool {
        !visibleRecords.isEmpty && visibleRecords.allSatisfy { selectedIds.contains($0.id) }
    }

    private var summaryMetaText: String {
        if isSearching {
            let count = filteredSearchHits.count
            if count != store.recordSearch.totalHits {
                return "显示 \(count) / 共命中 \(store.recordSearch.totalHits) 条"
            }
            return "共命中 \(store.recordSearch.totalHits) 条"
        }
        let unfilteredAll = selectedFilter == .all && selectedProjectFilter == .all
        if unfilteredAll && store.recordWindow.hasMore {
            return "已加载 \(filtered.count) / 共 \(store.recordWindow.totalLiveCount) 条"
        }
        let countText = "共 \(unfilteredAll ? store.recordWindow.totalLiveCount : filtered.count) 条"
        let totalMs = filtered.reduce(UInt64(0)) { $0 + $1.durationMs }
        if let durationText = RecordListFormatting.totalDurationLabel(ms: totalMs) {
            return "\(countText)  总时长 \(durationText)"
        }
        return countText
    }

    private func categoryCount(_ category: RecordFilterCategory) -> Int? {
        if !isSearching && category == .all && selectedProjectFilter == .all {
            return store.recordWindow.totalLiveCount
        }
        let source = isSearching ? store.recordSearch.hits.map(\.record) : store.records
        let count = source.filter {
            $0.matches(filter: category, projectFilter: selectedProjectFilter, query: "")
        }.count
        if category == .all { return count }
        return count > 0 ? count : nil
    }

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    headerBar
                    searchAndFilters

                    if isManaging && !visibleRecords.isEmpty {
                        RecordSelectionControlStrip(
                            visibleCount: visibleRecords.count,
                            selectedCount: selectedVisibleRecords.count,
                            allVisibleSelected: allVisibleSelected,
                            onToggleSelectAll: {
                                if allVisibleSelected {
                                    selectedIds.subtract(visibleRecords.map(\.id))
                                } else {
                                    selectedIds.formUnion(visibleRecords.map(\.id))
                                }
                            },
                            onClearSelection: { selectedIds.removeAll() }
                        )
                    }

                    if isSearching {
                        searchResultsContent
                    } else {
                        windowedRecordsContent
                    }
                }
                .padding(30)
            }

            if isManaging {
                BatchRecordActionBar(
                    selectedRecords: selectedVisibleRecords,
                    existingProjects: distinctProjects,
                    onAssignProject: { project in
                        let ids = selectedVisibleRecords.map(\.id)
                        guard !ids.isEmpty else { return }
                        store.send(.batchSetRecordProject(recordIds: ids, project: project))
                    },
                    onSetArchived: { archived in
                        let ids = selectedVisibleRecords.map(\.id)
                        guard !ids.isEmpty else { return }
                        store.send(.batchSetRecordArchived(recordIds: ids, archived: archived))
                    },
                    onExportMarkdown: {
                        let ids = selectedVisibleRecords.map(\.id)
                        guard !ids.isEmpty else { return }
                        onExportRecords(ids)
                    },
                    onTrash: {
                        let ids = selectedVisibleRecords.map(\.id)
                        guard !ids.isEmpty else { return }
                        store.send(.batchTrashRecords(recordIds: ids))
                    }
                )
            }
        }
        .task(id: trimmedSearchQuery) {
            if trimmedSearchQuery.isEmpty {
                if !store.recordSearch.query.isEmpty {
                    store.sendAsync(.searchRecords(query: "", limit: 40))
                }
                return
            }
            guard trimmedSearchQuery != store.recordSearch.query else { return }
            try? await Task.sleep(for: .milliseconds(220))
            guard !Task.isCancelled else { return }
            if trimmedSearchQuery != store.recordSearch.query {
                store.sendAsync(.searchRecords(query: trimmedSearchQuery, limit: 40))
            }
        }
        .onChange(of: store.recordsSlice) { _, updated in
            let validIds = Set(updated.records.map(\.id)).union(updated.search.hits.map(\.record.id))
            selectedIds = selectedIds.intersection(validIds)
            if let renaming = renamingRecordId, !updated.records.contains(where: { $0.id == renaming }) {
                cancelRename()
            }
            let availableProjects = RecordListFormatting.mergedDistinctProjects(
                windowProjects: updated.window.distinctProjects,
                records: updated.records
            )
            if case let .project(name) = selectedProjectFilter,
               !availableProjects.contains(name) {
                selectedProjectFilter = .all
            }
            if updated.records.isEmpty && updated.search.hits.isEmpty && isManaging {
                isManaging = false
            }
        }
    }

    @ViewBuilder
    private var searchResultsContent: some View {
        if isSearchPending && filteredSearchHits.isEmpty {
            HStack(spacing: 10) {
                ProgressView().controlSize(.small)
                Text("正在搜索全部历史记录…")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
            }
            .padding(.vertical, 28)
            .frame(maxWidth: .infinity)
        } else if filteredSearchHits.isEmpty {
            EmptyState(
                icon: "magnifyingglass",
                title: "没有匹配的记录",
                detail: "已检索全部历史标题与转写内容，尝试更换关键词或切换筛选条件。"
            )
        } else {
            LazyVStack(spacing: 0) {
                ForEach(filteredSearchHits) { hit in
                    RecordSearchHitRow(
                        hit: hit,
                        store: store,
                        isManaging: isManaging,
                        isSelected: selectedIds.contains(hit.record.id),
                        onToggleSelect: { toggleSelection(hit.record.id) }
                    )
                }
            }
        }
    }

    @ViewBuilder
    private var windowedRecordsContent: some View {
        if store.records.isEmpty && store.recordWindow.totalLiveCount == 0 {
            EmptyState(
                icon: "tray.full",
                title: "还没有记录",
                detail: "开始录音或通过右上角导入音频、文字、Markdown 与资料包。"
            )
        } else if filtered.isEmpty {
            EmptyState(
                icon: "magnifyingglass",
                title: "没有匹配的记录",
                detail: "尝试切换上方筛选分类、项目条件或加载更早记录。"
            )
        } else {
            LazyVStack(spacing: 0) {
                ForEach(filtered) { record in
                    RecordRow(
                        record: record,
                        store: store,
                        projects: distinctProjects,
                        isManaging: isManaging,
                        isSelected: selectedIds.contains(record.id),
                        isRenaming: renamingRecordId == record.id,
                        renameDraft: $renameDraft,
                        onToggleSelect: { toggleSelection(record.id) },
                        onBeginRename: { beginRename(record) },
                        onCommitRename: { commitRename(record.id) },
                        onCancelRename: { cancelRename() },
                        onExportRecord: onExportRecord
                    )
                }
            }
        }
        if store.recordWindow.hasMore {
            RecordWindowFooter(window: store.recordWindow) {
                store.sendAsync(
                    .setRecordWindow(windowDays: RecordWindowSnapshot.nextWindowDays(after: store.recordWindow.windowDays))
                )
            }
        }
    }

    private var headerBar: some View {
        HStack(alignment: .top, spacing: 16) {
            PageHeading(
                title: "记录",
                subtitle: "检索、排序、归类并清理每一条录音与资料。"
            )
            Spacer(minLength: 12)
            HStack(spacing: 8) {
                KoeActionButton("手动导入…", systemImage: "square.and.arrow.down", action: onImport)
                KoeActionButton("回收站", systemImage: "trash") {
                    store.send(.navigate(section: "trash"))
                }
                if !store.records.isEmpty || store.recordWindow.totalLiveCount > 0 {
                    Text(summaryMetaText)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                        .monospacedDigit()
                    KoeActionButton(
                        isManaging ? "完成管理" : "批量管理",
                        systemImage: isManaging ? "checkmark" : "checklist",
                        isPrimary: isManaging
                    ) {
                        toggleManageMode()
                    }
                }
            }
            .padding(.top, 2)
        }
    }

    private var searchAndFilters: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                    TextField("搜索全部历史标题、转写原文或项目名称", text: $searchQuery)
                        .textFieldStyle(.roundedBorder)
                        .focused($isSearchFocused)
                        .onSubmit {
                            isSearchFocused = false
                            if trimmedSearchQuery != store.recordSearch.query {
                                store.sendAsync(.searchRecords(query: trimmedSearchQuery, limit: 40))
                            }
                        }
                    if !searchQuery.isEmpty {
                        Button {
                            searchQuery = ""
                            if !store.recordSearch.query.isEmpty {
                                store.sendAsync(.searchRecords(query: "", limit: 40))
                            }
                        } label: {
                            Text("清除")
                                .font(.system(size: AppFontSizes.xs))
                                .foregroundStyle(AppColors.textSecondary)
                                .padding(.horizontal, 8)
                                .frame(minHeight: 30)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }

                if !distinctProjects.isEmpty || selectedProjectFilter != .all {
                    RecordProjectFilterMenu(
                        distinctProjects: distinctProjects,
                        selectedProjectFilter: $selectedProjectFilter
                    )
                }

                RecordSortOrderMenu(sortOrder: $sortOrder)
            }

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    ForEach([RecordFilterCategory.all, .meeting, .quickNote, .allDay, .inbox, .archived]) { category in
                        RecordFilterPill(
                            title: category == .meeting ? "会议纪要" : category.title,
                            count: categoryCount(category),
                            isSelected: selectedFilter == category
                        ) {
                            selectedFilter = category
                        }
                    }
                }
            }
            if let section = selectedFilter.workspaceSection {
                Button("打开" + section.title + "工作区 ›") {
                    store.send(.navigate(section: section.rawValue))
                }
                .buttonStyle(.borderless)
            }
        }
    }

    private func toggleManageMode() {
        isManaging.toggle()
        if isManaging {
            cancelRename()
        } else {
            selectedIds.removeAll()
        }
    }

    private func toggleSelection(_ id: String) {
        if selectedIds.contains(id) {
            selectedIds.remove(id)
        } else {
            selectedIds.insert(id)
        }
    }

    private func beginRename(_ record: RecordSnapshot) {
        renamingRecordId = record.id
        renameDraft = record.title
    }

    private func commitRename(_ id: String) {
        let trimmed = renameDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        store.send(.renameRecord(recordId: id, title: trimmed))
        if store.navigation.effectiveError == nil {
            cancelRename()
        }
    }

    private func cancelRename() {
        renamingRecordId = nil
        renameDraft = ""
    }
}

extension RecordFilterCategory {
    var workspaceSection: HostSection? {
        switch self {
        case .quickNote, .inbox: .notes
        case .allDay: .allDay
        case .meeting: .liveMinutes
        case .all, .archived: nil
        }
    }
}
