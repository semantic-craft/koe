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

enum KoeCommandShortcutActions {
    static let navigation: [(key: KeyEquivalent, title: String, command: HostCommand)] =
        zip("12345", HostSection.menuSections).map { key, section in
            (KeyEquivalent(key), section.title, .navigate(section: section.rawValue))
        }

    static func mark(phase: String?) -> HostCommand? {
        phase == "recording" ? .markActiveCapture : nil
    }

    enum Playback {
        case toggle, backward, forward

        func command(playable: Bool, isPlaying: Bool, positionMs: UInt64, durationMs: UInt64) -> HostCommand? {
            guard playable else { return nil }
            switch self {
            case .toggle:
                return .playback(isPlaying: !isPlaying)
            case .backward:
                return .seek(positionMs: min(positionMs - min(15_000, positionMs), durationMs))
            case .forward:
                let position = min(positionMs, durationMs)
                return .seek(positionMs: position + min(15_000, durationMs - position))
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
            CommandMenu("导航") {
                ForEach(KoeCommandShortcutActions.navigation, id: \.key.character) { item in
                    Button(item.title) { appDelegate.sessionHolder.store?.send(item.command) }
                        .keyboardShortcut(item.key, modifiers: .command)
                        .disabled(appDelegate.sessionHolder.store == nil)
                }
            }
            CommandMenu("录音与回放") {
                let store = appDelegate.sessionHolder.store
                Button("标记重点") {
                    if let command = KoeCommandShortcutActions.mark(phase: store?.activeCapture?.phase) {
                        store?.send(command)
                    }
                }
                .keyboardShortcut("m", modifiers: [.command, .shift])
                .disabled(KoeCommandShortcutActions.mark(phase: store?.activeCapture?.phase) == nil)

                Divider()

                Group {
                    Button("播放 / 暂停") { playback(.toggle) }
                        .keyboardShortcut("p", modifiers: [.command, .option])
                    Button("后退 15 秒") { playback(.backward) }
                        .keyboardShortcut(.leftArrow, modifiers: [.command, .option])
                    Button("快进 15 秒") { playback(.forward) }
                        .keyboardShortcut(.rightArrow, modifiers: [.command, .option])
                }
                .disabled(store?.navigation.hasPlayableDetailAsset != true)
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

    @MainActor
    private func playback(_ action: KoeCommandShortcutActions.Playback) {
        guard let store = appDelegate.sessionHolder.store else { return }
        let navigation = store.navigation
        let playback = store.playback
        if let command = action.command(
            playable: navigation.hasPlayableDetailAsset,
            isPlaying: playback.isPlaying,
            positionMs: playback.positionMs,
            durationMs: navigation.detailDurationMs
        ) {
            store.send(command)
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
