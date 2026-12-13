import AppKit
import Foundation
import KoeMacUI
import Observation
import SwiftUI

@MainActor
@Observable
final class KoeSessionHolder {
    @ObservationIgnored let notificationCoordinator: KoeNotificationCoordinator
    @ObservationIgnored private var hookedStoreID: ObjectIdentifier?
    @ObservationIgnored private var upstreamSnapshotHook: ((HostSnapshot) -> Void)?

    var store: HostSessionStore? {
        willSet {
            if let current = store, hookedStoreID == ObjectIdentifier(current) {
                current.onSnapshotChanged = upstreamSnapshotHook
            }
            hookedStoreID = nil
            upstreamSnapshotHook = nil
        }
        didSet {
            let activeStore = store
            if activeStore == nil || oldValue !== activeStore {
                notificationCoordinator.onOpenRecord = nil
                notificationCoordinator.reset()
            }
            guard let activeStore else { return }
            Task { @MainActor [weak self, weak activeStore] in
                self?.installSnapshotHookIfNeeded(on: activeStore)
            }
        }
    }

    init(notificationCoordinator: KoeNotificationCoordinator = KoeNotificationCoordinator()) {
        self.notificationCoordinator = notificationCoordinator
    }

    func installSnapshotHookIfNeeded(on candidateStore: HostSessionStore?) {
        guard let candidateStore,
              candidateStore === store,
              hookedStoreID != ObjectIdentifier(candidateStore) else {
            return
        }
        hookedStoreID = ObjectIdentifier(candidateStore)
        notificationCoordinator.onOpenRecord = { [weak candidateStore] recordId in
            guard let candidateStore else { return }
            candidateStore.send(.selectRecord(recordId: recordId))
            KoeWindowPresenter.presentPrimaryWorkspaceWindow()
        }
        notificationCoordinator.process(snapshot: candidateStore.snapshot)
        let previous = candidateStore.onSnapshotChanged
        upstreamSnapshotHook = previous
        candidateStore.onSnapshotChanged = { [weak self] snapshot in
            previous?(snapshot)
            self?.notificationCoordinator.process(snapshot: snapshot)
        }
    }
}

private struct KoeWorkspaceSceneHost: View {
    let appDelegate: KoeAppDelegate

    var body: some View {
        if let store = appDelegate.sessionHolder.store {
            KoeWorkspaceRootView(
                store: store,
                onImport: { appDelegate.files.importFile() },
                onExport: { appDelegate.files.exportRecord($0) },
                onExportRecords: { appDelegate.files.exportRecords($0) },
                onExportWorkspace: { appDelegate.files.exportWorkspace($0) },
                onExportDiagnostics: { appDelegate.files.exportDiagnosticsBundle() }
            )
            .onAppear {
                appDelegate.sessionHolder.installSnapshotHookIfNeeded(on: store)
                KoeWindowPresenter.presentPrimaryWorkspaceWindow()
            }
        } else {
            Color.clear
                .onAppear {
                    _ = appDelegate.ensureSessionStore()
                }
        }
    }
}

struct KoeNativeSceneApp: App {
    @NSApplicationDelegateAdaptor(KoeAppDelegate.self) private var appDelegate

    var body: some Scene {
        WindowGroup("Koe") {
            KoeWorkspaceSceneHost(appDelegate: appDelegate)
        }
        .windowResizability(.contentMinSize)
        .commands {
            CommandGroup(after: .newItem) {
                Button("手动导入…") { appDelegate.files.importFile() }
                    .keyboardShortcut("o", modifiers: .command)
            }
            CommandGroup(replacing: .appInfo) {
                Button("关于 Koe") {
                    appDelegate.showAboutPanel()
                }
                Divider()
                Button("检查更新…") {
                    appDelegate.checkForUpdatesFromMenu()
                }
            }
        }
    }
}

@main
public enum KoeMainEntry {
    @MainActor static var workspacePath: String?
    @MainActor
    public static func main() {
        let args = CommandLine.arguments
        if args.contains("--verify-self") { exit(KoeSelfCheckRunner.runVerifySelf()) }
        if args.contains("--smoke-test") { exit(KoeSelfCheckRunner.runSmokeTest()) }
        if let index = args.firstIndex(of: "--workspace-root") {
            guard args.indices.contains(index + 1), args[index + 1].hasPrefix("/") else {
                fputs("--workspace-root requires an absolute directory path\n", stderr)
                exit(2)
            }
            workspacePath = args[index + 1]
        }
        KoeNativeSceneApp.main()
    }
}
