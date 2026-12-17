import SwiftUI

public struct KoeWorkspaceRootView: View {
    public let store: HostSessionStore
    @State private var suggestedQuestion = ""
    private let importAction: () -> Void
    private let exportAction: (String) -> Void
    private let exportRecordsAction: ([String]) -> Void
    let exportWorkspaceAction: (WorkspaceExportRequest) -> Void
    private let exportDiagnosticsAction: (() -> Void)?

    public init(
        store: HostSessionStore,
        onImport: @escaping () -> Void = {},
        onExport: @escaping (String) -> Void = { _ in },
        onExportRecords: @escaping ([String]) -> Void = { _ in },
        onExportWorkspace: @escaping (WorkspaceExportRequest) -> Void = { _ in },
        onExportDiagnostics: (() -> Void)? = nil
    ) {
        self.store = store
        importAction = onImport
        exportAction = onExport
        exportRecordsAction = onExportRecords
        exportWorkspaceAction = onExportWorkspace
        exportDiagnosticsAction = onExportDiagnostics
    }

    public var body: some View {
        let nav = store.navigation
        HStack(spacing: 0) {
            SidebarView(store: store)
            Rectangle().fill(AppColors.border).frame(width: 1)
            VStack(spacing: 0) {
                toolbar(nav)
                if nav.section != "live_minutes" {
                    LiveCaptionBar(store: store)
                }
                if let message = nav.effectiveError {
                    HStack(spacing: 10) {
                        Image(systemName: "exclamationmark.circle")
                        Text(message).textSelection(.enabled)
                        Spacer()
                        Button("关闭") { store.clearError() }
                            .buttonStyle(.borderless)
                            .accessibilityIdentifier(KoeAccessibilityID.Workspace.errorDismissButton)
                    }
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.danger)
                    .padding(.horizontal, AppSpacing.page)
                    .padding(.vertical, AppSpacing.md)
                    .background(AppColors.danger.opacity(0.10))
                    .accessibilityElement(children: .contain)
                    .accessibilityIdentifier(KoeAccessibilityID.Workspace.errorBanner)
                } else if let notice = nav.notice, !notice.isEmpty {
                    HStack { Text(notice); Spacer() }
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textSecondary)
                        .padding(.horizontal, AppSpacing.page)
                        .padding(.vertical, AppSpacing.md)
                        .background(AppColors.surface1)
                        .accessibilityElement(children: .contain)
                        .accessibilityIdentifier(KoeAccessibilityID.Workspace.noticeBanner)
                }
                page(nav.section).frame(maxWidth: .infinity, maxHeight: .infinity)
                if nav.section != "today" && nav.section != "live_minutes" {
                    ActiveCaptureBar(store: store, isLiveMinutesSection: false)
                }
                if let undo = nav.undoTrash {
                    UndoTrashBar(undo: undo, store: store)
                }
                if nav.hasPlayableDetailAsset && (nav.section == "detail" || store.playback.isPlaying) {
                    PlayerBarView(store: store)
                }
            }
            .background(AppColors.surface0)
        }
        .foregroundStyle(AppColors.textPrimary)
        .tint(AppColors.brandAccent)
        .frame(minWidth: 920, minHeight: 680)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Workspace.root)
        .overlay {
            if nav.hasConnectGuide {
                ZStack {
                    Color.black.opacity(0.55)
                        .ignoresSafeArea()
                        .onTapGesture { store.send(.deviceCloseGuide) }
                    ConnectGuideSheet(store: store)
                }
            }
        }
    }

    private func toolbar(_ nav: NavigationChromeSlice) -> some View {
        HStack(spacing: AppSpacing.md) {
            Button { store.send(.back) } label: {
                Image(systemName: "chevron.left")
                    .font(.system(size: AppFontSizes.xs, weight: .medium))
                    .foregroundStyle(nav.canGoBack ? AppColors.textPrimary : AppColors.textMuted.opacity(0.45))
                    .frame(width: 28, height: 28)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!nav.canGoBack)
            .help("返回上一页")
            .accessibilityLabel("返回上一页")
            .accessibilityIdentifier(KoeAccessibilityID.Workspace.backButton)
            Text(sectionTitle(nav))
                .font(.system(size: AppFontSizes.sm, weight: .medium))
                .foregroundStyle(AppColors.textSecondary)
                .lineLimit(1)
                .accessibilityIdentifier(KoeAccessibilityID.Workspace.sectionTitle)
            Spacer()
            if let detailId = nav.detailId, nav.section == "detail" {
                KoeActionButton("问这条记录", systemImage: "bubble.left.and.text.bubble.right") {
                    store.send(.setAskScope(scope: "record", recordId: detailId))
                    store.send(.navigate(section: "ask"))
                }
                .accessibilityIdentifier(KoeAccessibilityID.Workspace.askRecordButton)
                KoeActionButton("导出", systemImage: "square.and.arrow.up") { exportAction(detailId) }
                    .accessibilityIdentifier(KoeAccessibilityID.Workspace.exportRecordButton)
            }
        }
        .padding(.horizontal, AppSpacing.page)
        .frame(height: 48)
        .background(AppColors.surface0)
        .overlay(alignment: .bottom) { Rectangle().fill(AppColors.border).frame(height: 1) }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Workspace.toolbar)
    }

    private func sectionTitle(_ nav: NavigationChromeSlice) -> String {
        HostSection.title(for: nav.section, detailTitle: nav.detailTitle)
    }

    @ViewBuilder func page(_ section: String) -> some View {
        switch section {
        case "notes": QuickNoteWorkspaceView(store: store, onExportWorkspace: exportWorkspaceAction)
        case "all_day": AllDayWorkspaceView(store: store, onExportWorkspace: exportWorkspaceAction)
        case "records":
            RecordListView(
                store: store,
                onImport: importAction,
                onExportRecord: exportAction,
                onExportRecords: exportRecordsAction
            )
        case "detail":
            RecordDetailView(store: store) {
                suggestedQuestion = StructuredMinutesSnapshot.nextStepsQuestion
            }
        case "tasks": TasksView(store: store)
        case "memory": TasksView(store: store, initialTab: .memory)
        case "live_minutes": LiveMinutesView(store: store, onExportWorkspace: exportWorkspaceAction)
        case "ask":
            AskView(store: store, suggestedQuestion: suggestedQuestion)
                .onAppear { suggestedQuestion = "" }
        case "trash": TrashView(store: store)
        case "settings", "capture": SettingsDoctorView(store: store, initialTab: .hardware, onExportDiagnostics: exportDiagnosticsAction)
        default: TodayView(store: store)
        }
    }
}

private struct UndoTrashBar: View {
    let undo: UndoTrashSnapshot
    let store: HostSessionStore

    private var summaryText: String {
        if undo.count > 1 {
            return "已将 \(undo.count) 条记录移入回收站"
        }
        return "已将《\(undo.title)》移入回收站"
    }

    var body: some View {
        HStack(spacing: AppSpacing.md) {
            Image(systemName: "trash")
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textMuted)
            Text(summaryText)
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .lineLimit(1)
            Spacer()
            KoeActionButton("撤销", systemImage: "arrow.uturn.backward") {
                if undo.count > 1 {
                    store.send(.batchRestoreRecords(recordIds: undo.effectiveRecordIds))
                } else {
                    store.send(.restoreRecord(recordId: undo.recordId))
                }
            }
            .accessibilityIdentifier(KoeAccessibilityID.Workspace.undoTrashRestoreButton)
            KoeInlineActionButton(title: "关闭", tint: AppColors.textMuted) {
                store.send(.dismissUndoTrash)
            }
            .accessibilityIdentifier(KoeAccessibilityID.Workspace.undoTrashDismissButton)
        }
        .padding(.horizontal, AppSpacing.page)
        .padding(.vertical, AppSpacing.sm)
        .background(AppColors.surface1)
        .overlay(alignment: .top) { Rectangle().fill(AppColors.border).frame(height: 1) }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Workspace.undoTrashBar)
    }
}
