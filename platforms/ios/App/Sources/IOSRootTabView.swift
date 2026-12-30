import KoeAppleCore
import SwiftUI

enum IOSAppTab: Hashable {
    case today
    case records
    case actions
    case ask
}

enum IOSDetailRoute: Hashable {
    case record(String)
    case workspace(IOSModeWorkspaceRoute)
}

struct IOSRootTabView: View {
    let store: HostSessionStore
    @Environment(IOSFileActions.self) private var fileActions: IOSFileActions?

    @State private var selectedTab: IOSAppTab = .today
    @State private var todayPath: [IOSDetailRoute] = []
    @State private var recordsPath: [IOSDetailRoute] = []
    @State private var actionsPath: [IOSDetailRoute] = []
    @State private var askPath: [IOSDetailRoute] = []
    @State private var dismissedNotice: String?
    @State private var showingDeviceSheet = false
    @State private var showingSettingsSheet = false
    @State private var openSettingsAfterDevice = false
    @State private var pendingDiagnosticsExport = false

    private var tabSelection: Binding<IOSAppTab> {
        Binding(
            get: { selectedTab },
            set: { nextTab in
                if nextTab == selectedTab {
                    popToRoot(for: nextTab)
                } else {
                    selectedTab = nextTab
                }
            }
        )
    }

    var body: some View {
        GeometryReader { viewport in
            tabs.environment(\.iosViewportHeight, viewport.size.height)
        }
    }

    private var tabs: some View {
        TabView(selection: tabSelection) {
            tabNavigationStack(tab: .today, path: $todayPath) {
                IOSTodayView(
                    store: store,
                    onOpenDevice: { showingDeviceSheet = true },
                    onOpenWorkspace: { route in
                        todayPath.append(IOSDetailRoute.workspace(route))
                    },
                    onOpenRecording: openTodayRecording
                )
            }
            .tabItem {
                Label("今天", systemImage: "square.grid.2x2")
                .accessibilityIdentifier("tab-today")
            }
            .tag(IOSAppTab.today)

            tabNavigationStack(tab: .records, path: $recordsPath) {
                IOSRecordsView(
                    store: store,
                    onSelectRecord: { recordId in
                        openRecordInCurrentTab(recordId)
                    },
                    onOpenSource: { recordId, segmentId in
                        openSource(recordId: recordId, segmentId: segmentId)
                    }
                )
            }
            .tabItem {
                Label("记录", systemImage: "tray.full")
                .accessibilityIdentifier("tab-records")
            }
            .tag(IOSAppTab.records)

            tabNavigationStack(tab: .actions, path: $actionsPath) {
                IOSActionsView(
                    store: store,
                    onOpenSource: { source in
                        openSource(source)
                    }
                )
            }
            .tabItem {
                Label("行动", systemImage: "checklist")
                .accessibilityIdentifier("tab-actions")
            }
            .tag(IOSAppTab.actions)

            tabNavigationStack(tab: .ask, path: $askPath) {
                IOSAskView(
                    store: store,
                    onOpenSource: { source in
                        openSource(source)
                    }
                )
            }
            .tabItem {
                Label("问 AI", systemImage: "bubble.left.and.text.bubble.right")
                .accessibilityIdentifier("tab-ask")
            }
            .tag(IOSAppTab.ask)
        }
        .onChange(of: todayPath) { previous, current in
            guard current.isEmpty, case .record(let id) = previous.first,
                  store.navigation.detailId == id, store.navigation.canGoBack else { return }
            store.send(.back)
        }
        .onChange(of: store.navigation.notice) { dismissedNotice = nil }
        .tint(IOSColors.brand)
        .sheet(isPresented: $showingDeviceSheet, onDismiss: {
            if openSettingsAfterDevice {
                openSettingsAfterDevice = false
                showingSettingsSheet = true
            }
        }) {
            IOSDeviceSheetView(store: store, onOpenRecord: openRecordInCurrentTab, onOpenSettings: {
                openSettingsAfterDevice = true
            })
            .tint(IOSColors.brand)
        }
        .sheet(isPresented: $showingSettingsSheet, onDismiss: {
            if pendingDiagnosticsExport {
                pendingDiagnosticsExport = false
                fileActions?.exportDiagnosticsBundle()
            }
        }) {
            IOSSettingsView(
                store: store,
                onExportDiagnostics: fileActions == nil ? nil : { pendingDiagnosticsExport = true }
            )
            .tint(IOSColors.brand)
        }
    }

    @ViewBuilder
    private func tabNavigationStack<Content: View>(
        tab: IOSAppTab,
        path: Binding<[IOSDetailRoute]>,
        @ViewBuilder root: () -> Content
    ) -> some View {
        VStack(spacing: 0) {
            NavigationStack(path: path) {
                root()
                    .toolbar {
                        ToolbarItemGroup(placement: .topBarTrailing) {
                            deviceStatusPill
                            settingsButton
                        }
                    }
                    .navigationDestination(for: IOSDetailRoute.self) { route in
                        switch route {
                        case .record(let recordId):
                            IOSRecordDetailView(
                                store: store, recordId: recordId, onOpenRelatedSource: openSource,
                                onAsk: openAsk, onNextPending: openTodayRecording
                            )
                        case .workspace(let modeRoute):
                            IOSModeWorkspacesView(
                                store: store,
                                route: modeRoute,
                                onSelectRecord: openRecordInCurrentTab,
                                onOpenSource: openSource,
                                onOpenQuickNoteSource: openQuickNoteSource,
                                onAsk: openAsk
                            )
                        }
                    }
            }
            if tab == selectedTab {
                dockedOverlayStack(route: path.wrappedValue.last)
            }
        }
    }

    private var deviceStatusPill: some View {
        let device = store.device
        let isReleased = store.today.beanControlState == "released"
        let pillLabel = device.beanStatusLabel(released: isReleased)
        let dotColor: Color = {
            if isReleased { return IOSColors.textMuted }
            if device.connected { return IOSColors.success }
            return device.phase == "disconnected" ? IOSColors.textMuted : IOSColors.warning
        }()

        return Button {
            showingDeviceSheet = true
        } label: {
            devicePillContent(label: pillLabel, dotColor: dotColor)
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("device-status-pill")
        .accessibilityLabel(pillLabel)
    }

    @ViewBuilder
    private func devicePillContent(label: String, dotColor: Color) -> some View {
        let content = HStack(spacing: 6) {
            Circle()
                .fill(dotColor)
                .frame(width: 7, height: 7)
            ViewThatFits(in: .horizontal) {
                Text(label).fixedSize()
                if store.device.connected && store.today.beanControlState != "released" {
                    Text("录音豆已连接").fixedSize()
                }
                Text(label).minimumScaleFactor(0.75)
            }
            .font(IOSFonts.captionSemibold)
            .foregroundStyle(IOSColors.textPrimary)
            .monospacedDigit()
            .lineLimit(1)
        }
        if #available(iOS 26, *) {
            content
                .padding(.horizontal, 6)
                .frame(minHeight: 32)
                .contentShape(Rectangle())
        } else {
            content
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(IOSColors.bgSubtle, in: Capsule())
                .overlay(Capsule().stroke(IOSColors.border, lineWidth: 1))
                .contentShape(Rectangle())
        }
    }

    private var settingsButton: some View {
        Button {
            showingSettingsSheet = true
        } label: {
            settingsIconContent
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("settings-button")
        .accessibilityLabel("设置")
    }

    @ViewBuilder
    private var settingsIconContent: some View {
        let icon = Image(systemName: "gearshape")
            .font(IOSFonts.subheadlineMedium)
            .foregroundStyle(IOSColors.textPrimary)
        if #available(iOS 26, *) {
            icon
                .frame(minWidth: 32, minHeight: 32)
                .contentShape(Rectangle())
        } else {
            icon
                .frame(width: 34, height: 34)
                .background(IOSColors.bgSubtle, in: Circle())
                .overlay(Circle().stroke(IOSColors.border, lineWidth: 1))
                .contentShape(Rectangle())
        }
    }

    private func hasVisibleDockedBars(route: IOSDetailRoute?) -> Bool {
        if store.navigation.effectiveError != nil { return true }
        if let notice = store.navigation.notice, !notice.isEmpty, notice != dismissedNotice { return true }
        if IOSMiniPlayerBar.miniPlayerRecordID(store.navigation, visibleRoute: route) != nil { return true }
        if store.liveCaption != nil { return true }
        if store.activeCapture != nil { return true }
        return store.navigation.undoTrash != nil
    }

    @ViewBuilder
    private func dockedOverlayStack(route: IOSDetailRoute?) -> some View {
        if hasVisibleDockedBars(route: route) {
            VStack(spacing: 6) {
                IOSHostErrorBar(store: store)
                if let notice = store.navigation.notice, !notice.isEmpty, notice != dismissedNotice {
                    HStack(spacing: 8) {
                        Text(notice)
                            .font(IOSFonts.captionMedium)
                            .foregroundStyle(IOSColors.textPrimary)
                            .lineLimit(2)
                        Spacer()
                        Button {
                            dismissedNotice = notice
                        } label: {
                            Image(systemName: "xmark")
                                .font(IOSFonts.captionSemibold)
                                .foregroundStyle(IOSColors.textSecondary)
                                .frame(minWidth: 44, minHeight: 34)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("关闭提示")
                    }
                    .padding(.leading, 12)
                    .padding(.trailing, 2)
                    .padding(.vertical, 2)
                    .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
                    .overlay(
                        RoundedRectangle(cornerRadius: IOSRadii.card)
                            .stroke(IOSColors.border, lineWidth: 1)
                    )
                }
                IOSMiniPlayerBar(store: store, visibleRoute: route, openRecord: openRecordInCurrentTab)
                IOSLiveCaptionBar(store: store) { recordId in
                    openRecordInCurrentTab(recordId)
                }
                IOSActiveCaptureBar(store: store)
                IOSUndoTrashBar(store: store)
            }
            .padding(.horizontal, 12)
            .padding(.top, 8)
            .padding(.bottom, 8)
            .frame(maxWidth: .infinity)
            .iosChromeSurface()
            .overlay(alignment: .top) {
                Rectangle()
                    .fill(IOSColors.border)
                    .frame(height: 0.5)
            }
        }
    }

    private func popToRoot(for tab: IOSAppTab) {
        switch tab {
        case .today: todayPath = []
        case .records: recordsPath = []
        case .actions: actionsPath = []
        case .ask: askPath = []
        }
    }

    private func openAsk() {
        askPath.removeAll()
        selectedTab = .ask
    }

    private func openTodayRecording(_ command: HostCommand) {
        guard store.sendReturningError(command) == nil,
              let id = store.navigation.detailId, store.navigation.section == "detail" else { return }
        // Rust selects the next record. Replace this detail so Back returns directly to Today.
        todayPath = [.record(id)]
    }

    private func openRecordInCurrentTab(_ recordId: String) {
        store.send(.selectRecord(recordId: recordId))
        showRecordInCurrentTab(recordId)
    }

    private func openSource(_ source: SourceSnapshot) {
        openSource(recordId: source.recordId, segmentId: source.segmentId)
    }

    private func openSource(recordId: String, segmentId: String) {
        store.send(.openSource(recordId: recordId, segmentId: segmentId))
        showRecordInCurrentTab(recordId)
    }

    private func openQuickNoteSource(recordId: String, command: HostCommand) {
        guard store.sendReturningError(command) == nil else { return }
        showRecordInCurrentTab(recordId)
    }

    private func showRecordInCurrentTab(_ recordId: String) {
        switch selectedTab {
        case .today: todayPath.append(IOSDetailRoute.record(recordId))
        case .records: recordsPath.append(IOSDetailRoute.record(recordId))
        case .actions: actionsPath.append(IOSDetailRoute.record(recordId))
        case .ask: askPath.append(IOSDetailRoute.record(recordId))
        }
    }
}

private struct IOSUndoTrashBar: View {
    let store: HostSessionStore

    var body: some View {
        if let undo = store.navigation.undoTrash {
            HStack(spacing: 10) {
                Image(systemName: "trash")
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
                Text("已移入回收站  \(undo.title)")
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textPrimary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                IOSPrimaryButton("撤销", isPrimary: true, minimumHeight: 34) {
                    let ids = undo.effectiveRecordIds
                    if ids.count > 1 {
                        store.send(.batchRestoreRecords(recordIds: ids))
                    } else {
                        store.send(.restoreRecord(recordId: undo.recordId))
                    }
                }
                .accessibilityIdentifier("trash-undo")
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 4)
            .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
            .overlay(
                RoundedRectangle(cornerRadius: IOSRadii.card)
                    .stroke(IOSColors.border, lineWidth: 1)
            )
            .task(id: undo.recordId) {
                try? await Task.sleep(for: .seconds(8))
                guard !Task.isCancelled else { return }
                if store.navigation.undoTrash?.recordId == undo.recordId {
                    store.send(.dismissUndoTrash)
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("undo-trash-bar")
        }
    }
}

struct IOSHostErrorBar: View {
    let store: HostSessionStore
    var identifier = "host-error"

    var body: some View {
        if let errorMessage = store.navigation.effectiveError {
            HStack(spacing: 8) {
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.danger)
                Text(errorMessage)
                    .accessibilityIdentifier(identifier)
                    .font(IOSFonts.caption)
                    .foregroundStyle(IOSColors.textPrimary)
                    .lineLimit(2)
                Spacer(minLength: 4)
                IOSPrimaryButton("知道了", isPrimary: false, minimumHeight: 32) {
                    store.clearError()
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 4)
            .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
            .overlay(
                RoundedRectangle(cornerRadius: IOSRadii.card)
                    .stroke(IOSColors.danger.opacity(0.4), lineWidth: 1)
            )
        }
    }
}
