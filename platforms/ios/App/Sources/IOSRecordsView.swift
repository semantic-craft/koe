import KoeAppleCore
import SwiftUI
import UniformTypeIdentifiers

struct IOSRecordsView: View {
    let store: HostSessionStore
    let onAsk: () -> Void
    @State private var segment: IOSActionsSegment = .all
    @FocusState private var focused: Bool
    let onSelectRecord: (String) -> Void
    let onOpenSource: ((String, String) -> Void)?
    @Environment(IOSFileActions.self) private var files

    @State private var query = IOSRecordListQuery()
    @State private var showingTrashSheet = false
    @State private var importing = false
    @State private var selecting = false
    @State private var selectedIDs: Set<String> = []
    @State private var filteredRecords: [RecordSnapshot]
    @State private var projects: [String]
    @State private var selectedRecordIDs: [String] = []
    @State private var selectedRecords: [RecordSnapshot] = []

    init(
        store: HostSessionStore,
        onSelectRecord: @escaping (String) -> Void,
        onOpenSource: ((String, String) -> Void)? = nil,
        onAsk: @escaping () -> Void = {}
    ) {
        self.store = store
        self.onAsk = onAsk
        self.onSelectRecord = onSelectRecord
        self.onOpenSource = onOpenSource
        var initialQuery = IOSRecordListQuery()
        initialQuery.text = store.recordSearch.query
        _query = State(initialValue: initialQuery)
        _filteredRecords = State(initialValue: initialQuery.results(in: store.records))
        _projects = State(initialValue: RecordListFormatting.mergedDistinctProjects(
            windowProjects: store.recordWindow.distinctProjects,
            records: store.records
        ))
    }

    private var trimmedSearchQuery: String {
        RecordListFormatting.normalizedSearchQuery(query.text)
    }

    private var isSearching: Bool {
        !trimmedSearchQuery.isEmpty
    }

    private var isSearchPending: Bool {
        isSearching && store.recordSearch.query != trimmedSearchQuery
    }

    private var filteredSearchHits: [RecordSearchHitSnapshot] {
        store.recordSearch.hits.filter {
            $0.record.matches(filter: query.category, projectFilter: query.project, query: "")
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            VStack(spacing: 6) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass")
                        .font(IOSFonts.footnote)
                        .foregroundStyle(IOSColors.textMuted)
                    TextField("搜索录音，或直接向 AI 提问…", text: $query.text)
                        .focused($focused)
                        .font(IOSFonts.subheadline)
                        .foregroundStyle(IOSColors.textPrimary)
                        .submitLabel(.search)
                        .accessibilityIdentifier("records-search-input")
                        .onSubmit {
                            if trimmedSearchQuery != store.recordSearch.query {
                                store.sendAsync(.searchRecords(query: trimmedSearchQuery, limit: 40))
                            }
                        }
                    if !query.text.isEmpty {
                        Button {
                            query.text = ""
                            if !store.recordSearch.query.isEmpty {
                                store.sendAsync(.searchRecords(query: "", limit: 40))
                            }
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(IOSFonts.subheadline)
                                .foregroundStyle(IOSColors.textMuted)
                                .frame(minWidth: 36, minHeight: 36)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("清空搜索")
                    }
                }
                .padding(.horizontal, 12)
                .frame(minHeight: 50)
                .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.control))
                .overlay(
                    RoundedRectangle(cornerRadius: IOSRadii.control)
                        .stroke(IOSColors.border, lineWidth: 1)
                )
                .padding(.horizontal, 16)

                if !selecting {
                    Button {
                        focused = false
                        if isSearching { store.askDraft = trimmedSearchQuery }
                        query.text = ""
                        store.send(.setAskScope(scope: "all", recordId: nil))
                        onAsk()
                    } label: {
                        HStack {
                            Image(systemName: "sparkles").foregroundStyle(IOSColors.brand)
                            Text(isSearching ? "问 AI · " + trimmedSearchQuery : "向 AI 提问")
                                .lineLimit(1).font(IOSFonts.subheadlineSemibold)
                            Spacer()
                            Image(systemName: "arrow.right").foregroundStyle(IOSColors.textSecondary)
                        }
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .padding(.horizontal, 24)
                    .accessibilityIdentifier("records-ask")
                    if !isSearching {
                        Picker("记录分类", selection: $segment) {
                            Text("全部录音").tag(IOSActionsSegment.all)
                            Text("待办 (\(store.tasks.filter(IOSTaskFilter.pending.matches).count))").tag(IOSActionsSegment.tasks)
                            Text("记忆 (\(store.memories.filter { $0.state == "proposed" }.count))").tag(IOSActionsSegment.memories)
                        }
                        .pickerStyle(.segmented)
                        .padding(.horizontal, 16)
                        .frame(minHeight: 44)
                    }
                }
            }
            .padding(.top, 10)
            .padding(.bottom, 6)
            .background(IOSColors.bgPanel)

            if isSearching {
                IOSRecordSearchResultsList(
                    hits: filteredSearchHits,
                    isSearchPending: isSearchPending,
                    onSelectRecord: onSelectRecord,
                    onOpenSource: { recordId, segmentId in
                        if let onOpenSource {
                            onOpenSource(recordId, segmentId)
                        } else {
                            store.send(.openSource(recordId: recordId, segmentId: segmentId))
                        }
                    }
                )
            } else if segment != .all {
                IOSActionsView(store: store, onOpenSource: { source in
                    onOpenSource?(source.recordId, source.segmentId)
                }, selectedSegment: segment)
            } else if filteredRecords.isEmpty {
                ScrollView {
                    VStack(spacing: 12) {
                        if store.records.isEmpty && query == IOSRecordListQuery() && store.device.showsOfflineTransfer {
                            IOSOfflineTransferProgress(device: store.device)
                                .padding(16)
                        } else {
                            IOSEmptyState(
                                icon: "tray",
                                title: "暂无匹配记录",
                                detail: "切换筛选条件，或去「录音」取回录音豆上的录音。"
                            )
                        }
                        if store.recordWindow.hasMore {
                            IOSRecordWindowFooter(window: store.recordWindow) {
                                store.sendAsync(
                                    .setRecordWindow(windowDays: RecordWindowSnapshot.nextWindowDays(after: store.recordWindow.windowDays))
                                )
                            }
                            .padding(.horizontal, 16)
                        }
                    }
                }
                .background(IOSColors.bgPanel)
            } else {
                List(selection: selecting ? $selectedIDs : nil) {
                    if store.device.showsOfflineTransfer {
                        IOSOfflineTransferProgress(device: store.device)
                    }
                    ForEach(groups) { group in
                        Section {
                            ForEach(group.records) { record in
                                row(record)
                            }
                        } header: {
                            if let day = group.day {
                                HStack {
                                    Text(day).font(IOSFonts.headline)
                                    Spacer()
                                    Text("\(group.records.count) 条录音").font(IOSFonts.footnote)
                                }
                                .textCase(nil)
                                .foregroundStyle(IOSColors.textPrimary)
                            }
                        }
                    }
                    if store.recordWindow.hasMore {
                        IOSRecordWindowFooter(window: store.recordWindow) {
                            store.sendAsync(
                                .setRecordWindow(windowDays: RecordWindowSnapshot.nextWindowDays(after: store.recordWindow.windowDays))
                            )
                        }
                        .listRowInsets(EdgeInsets(top: 8, leading: 16, bottom: 14, trailing: 16))
                        .listRowSeparator(.hidden)
                        .listRowBackground(Color.clear)
                    }
                }
                .environment(\.editMode, .constant(selecting ? .active : .inactive))
                .listStyle(.insetGrouped)
                .scrollContentBackground(.hidden)
                .background(IOSColors.bgPanel)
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
        .onAppear { refreshDerivedRecords() }
        .onChange(of: store.recordsSlice) { _, _ in refreshDerivedRecords() }
        .onChange(of: query) { _, _ in refreshDerivedRecords() }
        .onChange(of: isSearching) { _, active in
            if active && (selecting || !selectedIDs.isEmpty) {
                selecting = false
                selectedIDs.removeAll()
                refreshSelectedRecords(filtered: filteredRecords, ids: [])
            }
        }
        .onChange(of: selectedIDs) { _, ids in refreshSelectedRecords(filtered: filteredRecords, ids: ids) }
        .background(IOSColors.bgPanel)
        .scrollDismissesKeyboard(.interactively)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if selecting {
                ToolbarItemGroup(placement: .bottomBar) {
                    IOSRecordSelectAllButton(records: filteredRecords, selectedIDs: $selectedIDs)
                    Spacer()
                    Button("导出所选记录", systemImage: "square.and.arrow.up") {
                        files.exportRecords(selectedRecordIDs)
                    }
                    .labelStyle(.iconOnly)
                    .disabled(selectedRecordIDs.isEmpty)
                    .accessibilityIdentifier("records-export-button")
                    IOSRecordBatchMenu(store: store, selected: selectedRecords, projects: projects) {
                        selectedIDs.removeAll()
                        selecting = false
                    }
                }
            }
        }
        .fileImporter(
            isPresented: $importing,
            allowedContentTypes: [.wav, .plainText, UTType(filenameExtension: "md") ?? .text,
                                  UTType(filenameExtension: "koepack") ?? .data]
        ) { result in
            switch result {
            case .success(let url): Task { await files.importFile(url) }
            case .failure(let error): files.pickerFailed(error)
            }
        }
        .sheet(isPresented: $showingTrashSheet) {
            IOSTrashView(store: store)
                .tint(IOSColors.brand)
        }
    }

    private struct RecordGroup: Identifiable {
        let day: String?
        let records: [RecordSnapshot]
        var id: String? { day }
    }

    private var groups: [RecordGroup] {
        guard query.order == .newest || query.order == .oldest else {
            return [RecordGroup(day: nil, records: filteredRecords)]
        }
        let calendar = Calendar.current
        let byDay = Dictionary(grouping: filteredRecords) { record in
            calendar.startOfDay(for: Date(timeIntervalSince1970: Double(record.createdAtEpochSec)))
        }
        return byDay.keys.sorted(by: { query.order == .newest ? $0 > $1 : $0 < $1 }).map { date in
            let label = calendar.isDateInToday(date) ? "今天" : calendar.isDateInYesterday(date) ? "昨天" :
                date.formatted(.dateTime.year().month().day())
            return RecordGroup(day: label, records: byDay[date] ?? [])
        }
    }

    private func row(_ record: RecordSnapshot) -> some View {
        Group {
            if selecting {
                IOSRecordCardRow(record: record)
                    .contentShape(Rectangle())
                    .tag(record.id)
            } else {
                Button {
                    onSelectRecord(record.id)
                } label: {
                    IOSRecordCardRow(record: record)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .swipeActions(edge: .trailing, allowsFullSwipe: true) {
                    if record.canTrash && store.navigation.savingRecordId != record.id {
                        Button(role: .destructive) {
                            store.send(.trashRecord(recordId: record.id))
                        } label: {
                            Label("移入回收站", systemImage: "trash")
                        }
                    } else if record.archived {
                        Button {
                            store.send(.setRecordArchived(recordId: record.id, archived: false))
                        } label: {
                            Label("取消归档", systemImage: "archivebox")
                        }
                    }
                }
            }
        }
        .accessibilityIdentifier("records-row-\(record.id)")
        .listRowInsets(EdgeInsets())
        .listRowSeparator(.hidden)
        .listRowBackground(Color.clear)
    }

    private var header: some View {
        let trashCount = store.navigation.trashCount
        return HStack(spacing: 6) {
            Text(selecting ? "已选 \(selectedRecordIDs.count)" : "记录")
                    .font(.largeTitle.bold()).foregroundStyle(IOSColors.textPrimary)
            Spacer()
            if selecting {
                Button("取消") {
                    selectedIDs.removeAll()
                    selecting = false
                }
                .accessibilityIdentifier("records-cancel-selection")
            } else {
                Button("导入", systemImage: "square.and.arrow.down") {
                    importing = true
                }
                .labelStyle(.iconOnly)
                .frame(minWidth: 44, minHeight: 44)
                .tint(IOSColors.textPrimary)
                .accessibilityIdentifier("records-import-button")
                Menu {
                    Picker("排序", selection: $query.order) {
                        ForEach(RecordSortOrder.allCases) { Text($0.title).tag($0) }
                    }
                    Picker("项目", selection: $query.project) {
                        Text("全部项目").tag(RecordProjectFilter.all)
                        Text("未归类").tag(RecordProjectFilter.unassigned)
                        ForEach(projects, id: \.self) { Text($0).tag(RecordProjectFilter.project($0)) }
                    }
                    Menu("筛选录音") {
                        ForEach(RecordFilterCategory.allCases) { category in
                            Button(category.title) {
                                segment = .all
                                query.category = category
                            }
                            .accessibilityIdentifier("records-filter-\(category.rawValue)")
                        }
                    }
                    .accessibilityIdentifier("records-filter-menu")
                    Button("选择记录", systemImage: "checkmark.circle") { selecting = true }
                        .disabled(store.records.isEmpty || isSearching || segment != .all)
                        .accessibilityIdentifier("records-select-button")
                    Button(trashCount > 0 ? "回收站 (\(trashCount))" : "回收站", systemImage: "trash") {
                        showingTrashSheet = true
                    }
                    .accessibilityIdentifier("records-trash-button")
                } label: {
                    Image(systemName: "ellipsis").frame(width: 44, height: 44).accessibilityLabel("更多记录操作")
                }
                .tint(IOSColors.textPrimary)
                .accessibilityIdentifier("records-menu")
            }
        }
        .font(.title3)
        .padding(.leading, 20)
        .padding(.trailing, 10)
        .padding(.top, 6)
    }

    private func refreshDerivedRecords() {
        var windowQuery = query
        windowQuery.text = ""
        let nextFiltered = windowQuery.results(in: store.records)
        filteredRecords = nextFiltered
        projects = RecordListFormatting.mergedDistinctProjects(
            windowProjects: store.recordWindow.distinctProjects,
            records: store.records
        )
        if case let .project(name) = query.project, !projects.contains(name) {
            query.project = .all
        }
        let visible = Set(nextFiltered.map(\.id))
        let pruned = selectedIDs.intersection(visible)
        if pruned != selectedIDs { selectedIDs = pruned }
        refreshSelectedRecords(filtered: nextFiltered, ids: pruned)
    }

    private func refreshSelectedRecords(filtered: [RecordSnapshot], ids: Set<String>) {
        let items = filtered.filter { ids.contains($0.id) }
        selectedRecords = items
        selectedRecordIDs = items.map(\.id)
    }
}

struct IOSRecordSelectAllButton: View {
    let records: [RecordSnapshot]
    @Binding var selectedIDs: Set<String>

    var body: some View {
        let visible = Set(records.map(\.id))
        let allSelected = !visible.isEmpty && visible.isSubset(of: selectedIDs)
        Button(allSelected ? "取消全选" : "全选") {
            selectedIDs = allSelected ? [] : visible
        }
        .disabled(visible.isEmpty)
        .accessibilityIdentifier("records-batch-select-all")
    }
}

enum IOSTrashRemoval {
    case record(String)
    case all

    var title: String {
        switch self {
        case .record: "彻底删除这条记录？"
        case .all: "清空回收站？"
        }
    }

    @MainActor
    func confirm(in store: HostSessionStore) {
        switch self {
        case .record(let id): store.send(.purgeRecord(recordId: id))
        case .all: store.send(.emptyTrash)
        }
    }
}

struct IOSTrashView: View {
    let store: HostSessionStore
    @Environment(\.dismiss) private var dismiss
    @State private var pendingRemoval: IOSTrashRemoval?

    var body: some View {
        let trashRecords = store.trashRecords
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if trashRecords.isEmpty {
                        IOSEmptyState(
                            icon: "trash",
                            title: "回收站为空",
                            detail: "左滑记录可随时移入回收站，并在 30 天内恢复。"
                        )
                    } else {
                        ForEach(trashRecords) { item in
                            IOSCard {
                                VStack(alignment: .leading, spacing: 8) {
                                    HStack {
                                        Text(item.title)
                                            .font(.system(size: AppFontSizes.sm, weight: .semibold))
                                            .foregroundStyle(IOSColors.textPrimary)
                                            .lineLimit(1)
                                        Spacer()
                                        IOSBadge("剩余 \(item.remainingDays) 天", tint: IOSColors.textMuted)
                                    }
                                    if !item.preview.isEmpty {
                                        Text(item.preview)
                                            .font(.system(size: AppFontSizes.xs))
                                            .foregroundStyle(IOSColors.textSecondary)
                                            .lineLimit(2)
                                    }
                                    HStack(spacing: 8) {
                                        IOSPrimaryButton("恢复", systemImage: "arrow.uturn.backward", isPrimary: true) {
                                            store.send(.restoreRecord(recordId: item.id))
                                        }
                                        .accessibilityIdentifier("trash-restore-\(item.id)")
                                        IOSPrimaryButton("彻底删除", systemImage: "trash", isPrimary: false) {
                                            pendingRemoval = .record(item.id)
                                        }
                                        .accessibilityIdentifier("trash-purge-\(item.id)")
                                    }
                                }
                            }
                        }
                    }
                }
                .padding(16)
            }
            .background(IOSColors.bgPanel)
            .alert(
                pendingRemoval?.title ?? "", isPresented: Binding(
                    get: { pendingRemoval != nil },
                    set: { if !$0 { pendingRemoval = nil } }
                ), presenting: pendingRemoval
            ) { removal in
                Button("确认永久删除", role: .destructive) { removal.confirm(in: store) }
                .accessibilityIdentifier("purge-confirm")
                Button("取消", role: .cancel) {}
                .accessibilityIdentifier("purge-cancel")
            } message: { _ in
                Text("记录及其音频文件将被永久删除，无法恢复。")
            }
            .navigationTitle("回收站")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    if !trashRecords.isEmpty {
                        Button("清空") {
                            pendingRemoval = .all
                        }
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("完成") {
                        dismiss()
                    }
                    .accessibilityIdentifier("trash-sheet-close")
                }
            }
        }
    }
}

struct IOSRecordListQuery: Equatable {
    var text = ""
    var category: RecordFilterCategory = .all
    var order: RecordSortOrder = .newest
    var project: RecordProjectFilter = .all

    func results(in records: [RecordSnapshot]) -> [RecordSnapshot] {
        order.sort(records.filter { $0.matches(filter: category, projectFilter: project, query: text) })
    }
}
