import KoeAppleCore
import SwiftUI

enum IOSAppTab: Hashable, CaseIterable {
    case recordings
    case records
}

enum IOSDetailRoute: Hashable {
    case ask
    case record(String)
    case workspace(IOSModeWorkspaceRoute)
}

struct IOSRootTabView: View {
    let store: HostSessionStore
    @Environment(IOSFileActions.self) private var fileActions: IOSFileActions?

    @State private var selectedTab: IOSAppTab = .recordings
    @State private var recordingsPath: [IOSDetailRoute] = []
    @State private var recordsPath: [IOSDetailRoute] = []
    @State private var settingsFocus: IOSSettingsFocusSection?
    @State private var speechCards: [IOSAppTab: Bool] = [:]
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
            tabNavigationStack(tab: .recordings, path: $recordingsPath) {
                IOSTodayView(
                    store: store,
                    onOpenDevice: { showingDeviceSheet = true },
                    onOpenWorkspace: { route in
                        recordingsPath.append(IOSDetailRoute.workspace(route))
                    },
                    onOpenRecording: openTodayRecording,
                    onAsk: openAsk,
                    onSettings: openSettings,
                    isVisible: selectedTab == .recordings && recordingsPath.isEmpty
                )
            }
            .tabItem {
                Label("录音", systemImage: "waveform")
                .accessibilityIdentifier("tab-recordings")
            }
            .tag(IOSAppTab.recordings)

            tabNavigationStack(tab: .records, path: $recordsPath) {
                IOSRecordsView(
                    store: store,
                    onSelectRecord: { recordId in
                        openRecordInCurrentTab(recordId)
                    },
                    onOpenSource: { recordId, segmentId in
                        openSource(recordId: recordId, segmentId: segmentId)
                    },
                    onAsk: openAsk
                )
            }
            .tabItem {
                Label("记录", systemImage: "text.book.closed")
                .accessibilityIdentifier("tab-records")
            }
            .tag(IOSAppTab.records)
        }
        .onChange(of: recordingsPath) { previous, current in
            handleReturn(from: previous, to: current)
        }
        .onChange(of: recordsPath) { previous, current in
            handleReturn(from: previous, to: current)
        }
        .onChange(of: selectedTab) {
            restoreDetail(in: selectedTab == .records ? recordsPath : recordingsPath)
        }
        .onChange(of: store.navigation.notice) { dismissedNotice = nil }
        .tint(IOSColors.brand)
        .sheet(isPresented: $showingDeviceSheet, onDismiss: {
            if openSettingsAfterDevice {
                settingsFocus = nil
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
                onExportDiagnostics: fileActions == nil ? nil : { pendingDiagnosticsExport = true },
                initialSection: settingsFocus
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
                VStack(spacing: 0) {
                    if tab == .recordings {
                        HStack(spacing: 8) {
                            Text("录音").font(.largeTitle.bold()).foregroundStyle(IOSColors.textPrimary)
                            Spacer(minLength: 4)
                            deviceStatusPill
                            settingsButton
                        }
                        .padding(.leading, 20)
                        .padding(.trailing, 10)
                        .padding(.top, 6)
                        .background(IOSColors.bgPanel)
                    }
                    root()
                }
                .toolbar(.hidden, for: .navigationBar)
                .navigationDestination(for: IOSDetailRoute.self) { route in
                    switch route {
                    case .ask:
                        IOSAskView(store: store, onOpenSource: openSource)
                    case .record(let recordId):
                        IOSRecordDetailView(
                            store: store, recordId: recordId, onOpenRelatedSource: openSource,
                            onAsk: openAsk, onNextPending: openTodayRecording, onSettings: openSettings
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
            .onPreferenceChange(IOSSpeechCardVisible.self) { visible in
                speechCards[tab] = visible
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
            if device.transferInterrupted { return IOSColors.warning }
            if device.connected { return IOSColors.success }
            return device.phase == "disconnected" ? IOSColors.textMuted : IOSColors.warning
        }()

        return Button {
            showingDeviceSheet = true
        } label: {
            devicePillContent(label: device.compactBeanLabel(released: isReleased), dotColor: dotColor)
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
        content
            .padding(.horizontal, 12)
            .frame(minHeight: 36)
            .background(IOSColors.surface1, in: Capsule())
            .frame(minHeight: 44)
            .contentShape(Rectangle())
    }

    private var settingsButton: some View {
        Button {
            settingsFocus = nil
            showingSettingsSheet = true
        } label: {
            Image(systemName: "gearshape")
                .font(.title3)
                .foregroundStyle(IOSColors.textPrimary)
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("settings-button")
        .accessibilityLabel("设置")
    }

    private var errorBar: IOSHostErrorBar {
        IOSHostErrorBar(store: store, speechCardVisible: speechCards[selectedTab] == true)
    }

    private func hasVisibleDockedBars(route: IOSDetailRoute?) -> Bool {
        if errorBar.message != nil { return true }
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
                errorBar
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
        case .recordings: recordingsPath = []
        case .records: recordsPath = []
        }
    }

    private func handleReturn(from previous: [IOSDetailRoute], to current: [IOSDetailRoute]) {
        guard previous.count > current.count else { return }
        if case .record(let id) = previous.last, store.navigation.detailId == id, store.navigation.canGoBack {
            store.send(.back)
        }
        restoreDetail(in: current)
    }

    private func restoreDetail(in path: [IOSDetailRoute]) {
        if case .record(let id) = path.last, store.navigation.detailId != id {
            store.send(.selectRecord(recordId: id))
        }
    }

    private func openAsk() {
        if selectedTab != .records {
            recordsPath = [.ask]
            selectedTab = .records
        } else if recordsPath.last != .ask {
            recordsPath.append(.ask)
        }
    }

    private func openSettings(_ section: IOSSettingsFocusSection) {
        settingsFocus = section
        showingSettingsSheet = true
    }

    private func openTodayRecording(_ command: HostCommand) {
        guard store.sendReturningError(command) == nil,
              let id = store.navigation.detailId, store.navigation.section == "detail" else { return }
        // Rust selects the next record. Replace this detail so Back returns directly to Today.
        if selectedTab == .records {
            recordsPath = [.record(id)]
        } else {
            recordingsPath = [.record(id)]
        }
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
        case .recordings: recordingsPath.append(IOSDetailRoute.record(recordId))
        case .records: recordsPath.append(IOSDetailRoute.record(recordId))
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
    var speechCardVisible = false

    private var handledPolicyError: Bool {
        guard speechCardVisible, let blocker = store.settings.speech.blocker,
              blocker == "cloud_selected_local_only" || blocker == "apple_unavailable" else { return false }
        return store.navigation.effectiveError == "音频只留本机；请切换到 Apple 本机语音，或先保留原音稍后处理。文字纪要与问答仍可使用已配置的文字服务。"
    }

    var message: String? { handledPolicyError ? nil : store.navigation.effectiveError }

    var body: some View {
        if let errorMessage = message {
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
