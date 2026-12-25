import AppKit
import Foundation
import KoeMacUI
import os
import SwiftUI
@MainActor
public final class KoeAppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate {
    let sessionHolder = KoeSessionHolder()
    let inboxSyncBridge = TextInboxSyncBridge()
    public var store: HostSessionStore? {
        didSet {
            sessionHolder.store = store
            oldValue?.onSnapshotChanged = nil
            oldValue?.onRuntimeStateMutated = nil
            oldValue?.onBeforeDestroySession = nil
            oldValue?.bridgeActions = HostBridgeActions()
            if let oldValue, oldValue !== store {
                inboxSyncBridge.stop()
                wakeupScheduler.detach(handle: oldValue.handle)
                oldValue.shutdown()
            }
            lastSyncedInputs = nil
            lastSyncedAppMetadata = nil
            lastObservedHardwareGeneration = 0
            lastTick = nil
            _bluetoothBridge?.store = store
            _files?.store = store
            _playback?.store = store
            _capture?.store = store
            _localTranscription?.store = store
            store?.onSnapshotChanged = { [weak self] snapshot in
                guard let self else { return }
                self.applyLifecycle(device: snapshot.device, lifecycle: snapshot.lifecycle)
                self.syncStatusItemIcon(snapshot: snapshot)
                if let store = self.store {
                    self.inboxSyncBridge.syncDirectoryWatcher(snapshot: snapshot.inboxSync, store: store)
                }
            }
            store?.bridgeActions = HostBridgeActions(
                requestBleScan: { [weak self] in self?.handleBleScanRequest() },
                flushBleOutbound: { [weak self] in self?.bluetoothBridge.flushOutboundFrames() },
                flushDjiOutbound: { [weak self] in self?.djiHardware.flush($0) },
                rescanDjiVolumes: { [weak self] in self?.djiHardware.rescanVolumes(completion: $0) },
                resumeMicrophone: { [weak self] in self?.capture.resume() },
                openExternalURL: { url in KoeAppDelegate.openValidatedExternalURL(url) },
                revealPathInFinder: { [weak self] path in
                    let root = self?.store?.workspacePath ?? KoeMainEntry.workspacePath ?? HostSessionStore.defaultWorkspacePath()
                    KoeAppDelegate.revealLocalDirectory(path, withinWorkspace: root)
                }
            )
            if let store {
                KoeWindowPresenter.bind(
                    store: store,
                    replacing: oldValue,
                    onlyUnboundWindows: oldValue == nil
                )
                if store.handle != 0 {
                    activateOpenedStore(store, asyncStartup: false)
                }
            } else {
                inboxSyncBridge.stop()
                KoeWindowPresenter.unbind(store: oldValue)
                _audioInputMonitor?.stop()
                syncStatusItemIcon(snapshot: nil)
            }
        }
    }
    private var _djiHardware: DjiHardwareHost?
    var djiHardware: DjiHardwareHost {
        if let existing = _djiHardware { return existing }
        let created = DjiHardwareHost(store: { [weak self] in self?.store })
        _djiHardware = created
        return created
    }
    private var _bluetoothBridge: BluetoothBridge?
    public var bluetoothBridge: BluetoothBridge {
        if let existing = _bluetoothBridge { return existing }
        let created = BluetoothBridge()
        _bluetoothBridge = created
        created.store = store
        return created
    }
    private var _files: NativeFileActions?
    var files: NativeFileActions {
        if let existing = _files { return existing }
        let created = NativeFileActions()
        _files = created
        created.store = store
        return created
    }
    private var _playback: NativePlayback?
    var playback: NativePlayback {
        if let existing = _playback { return existing }
        let created = NativePlayback()
        _playback = created
        created.store = store
        return created
    }
    private var _audioInputMonitor: CoreAudioInputMonitor?
    private var audioInputMonitor: CoreAudioInputMonitor {
        if let existing = _audioInputMonitor { return existing }
        let created = CoreAudioInputMonitor()
        _audioInputMonitor = created
        return created
    }
    private let defaultInputsProvider: () -> [MicrophoneInput]
    private let usesSystemInputsProvider: Bool
    private let usesDeferredOpenOnLaunch: Bool
    private var _capture: NativeCapture?
    var capture: NativeCapture {
        if let existing = _capture { return existing }
        let created = NativeCapture(source: NativeAudioSource(), systemSource: NativeSystemAudioSource())
        _capture = created
        created.store = store
        return created
    }
    private var _localTranscription: NativeLocalTranscription?
    var localTranscription: NativeLocalTranscription {
        if let existing = _localTranscription { return existing }
        let created = NativeLocalTranscription()
        _localTranscription = created
        created.store = store
        return created
    }
    private let makeDefaultStore: @MainActor () -> HostSessionStore
    private var lastSyncedInputs: [HostAudioInputDescriptor]?
    private var lastSyncedAppMetadata: (version: String, build: String)?
    private var lastObservedHardwareGeneration: UInt64 = 0
    private let workspaceNotificationCenter: NotificationCenter
    private let workspaceObserverBox = OSAllocatedUnfairLock<[NSObjectProtocol]>(uncheckedState: [])
    private let distributedNotificationCenter: NotificationCenter
    private let distributedObserverBox = OSAllocatedUnfairLock<[NSObjectProtocol]>(uncheckedState: [])
    private let isConsoleSessionUnlocked: @MainActor () -> Bool
    private let screenLockGraceSeconds: TimeInterval
    private let screenLockTimerBox = OSAllocatedUnfairLock<Timer?>(uncheckedState: nil)
    private var isScreenLocked = false
    private var pendingUnlockSystemWake = false
    let defaultNotificationCenter: NotificationCenter
    let dayChangedObserverBox = OSAllocatedUnfairLock<[NSObjectProtocol]>(uncheckedState: [])
    let wakeupScheduler = HostWakeupScheduler()
    var isWakeupSchedulerActive = false
    var isTicking = false

    public override convenience init() {
        self.init(
            playback: nil,
            usesSystemInputsProvider: true,
            usesDeferredOpenOnLaunch: true
        )
    }

    convenience init(makeDefaultStore: @escaping @MainActor () -> HostSessionStore) {
        self.init(playback: nil, makeDefaultStore: makeDefaultStore)
    }

    init(
        playback: NativePlayback? = nil,
        capture: NativeCapture? = nil,
        localTranscription: NativeLocalTranscription? = nil,
        bluetoothBridge: BluetoothBridge? = nil,
        files: NativeFileActions? = nil,
        audioInputMonitor: CoreAudioInputMonitor? = nil,
        defaultInputsProvider: @escaping () -> [MicrophoneInput] = NativeAudioSource.inputs,
        usesSystemInputsProvider: Bool = false,
        usesDeferredOpenOnLaunch: Bool = false,
        workspaceNotificationCenter: NotificationCenter = NSWorkspace.shared.notificationCenter,
        distributedNotificationCenter: NotificationCenter = DistributedNotificationCenter.default(),
        defaultNotificationCenter: NotificationCenter = .default,
        isConsoleSessionUnlocked: @escaping @MainActor () -> Bool = { KoeAppDelegate.defaultConsoleSessionUnlocked() },
        screenLockGraceSeconds: TimeInterval = 120,
        makeDefaultStore: @escaping @MainActor () -> HostSessionStore = { KoeAppDelegate.createDefaultStore() }
    ) {
        self._bluetoothBridge = bluetoothBridge
        self._files = files
        self._playback = playback
        self._capture = capture
        self._localTranscription = localTranscription
        self._audioInputMonitor = audioInputMonitor
        self.defaultInputsProvider = defaultInputsProvider
        self.usesSystemInputsProvider = usesSystemInputsProvider
        self.usesDeferredOpenOnLaunch = usesDeferredOpenOnLaunch
        self.workspaceNotificationCenter = workspaceNotificationCenter
        self.distributedNotificationCenter = distributedNotificationCenter
        self.defaultNotificationCenter = defaultNotificationCenter
        self.isConsoleSessionUnlocked = isConsoleSessionUnlocked
        self.screenLockGraceSeconds = screenLockGraceSeconds
        self.makeDefaultStore = makeDefaultStore
        super.init()
        startObservingWorkspacePowerNotifications()
        startObservingScreenLockNotifications()
        startObservingCalendarDayChanged()
    }
    deinit {
        Self.invalidateScreenLockTimer(screenLockTimerBox)
        Self.removeWorkspaceObservers(workspaceObserverBox, from: workspaceNotificationCenter)
        Self.removeWorkspaceObservers(distributedObserverBox, from: distributedNotificationCenter)
        Self.removeWorkspaceObservers(dayChangedObserverBox, from: defaultNotificationCenter)
    }

    private static func createDefaultStore(deferInitialOpen: Bool = false) -> HostSessionStore {
        HostSessionStore(
            workspacePath: KoeMainEntry.workspacePath,
            credentials: NativeCredentials(workspaceOverride: KoeMainEntry.workspacePath != nil),
            deferInitialOpen: deferInitialOpen
        )
    }

    @discardableResult
    public func ensureSessionStore() -> HostSessionStore {
        if let store { return store }
        let initialized = makeDefaultStore()
        store = initialized
        return initialized
    }
    private lazy var lifecycle = NativeQuitCoordinator(
        send: { [weak self] in self?.store?.send($0) },
        reply: { [weak self] allowed in
            self?.quitPanel?.close()
            self?.quitPanel = nil
            NSApp?.reply(toApplicationShouldTerminate: allowed)
        }
    )
    private var quitPanel: NativeQuitPanel?
    var statusItem: NSStatusItem?
    var renderedStatusIconState: KoeMenuBarIconState?
    var lastTick: TimeInterval?

    public func applicationWillFinishLaunching(_ notification: Notification) {
        if store == nil, usesDeferredOpenOnLaunch {
            let deferred = Self.createDefaultStore(deferInitialOpen: true)
            store = deferred
            deferred.openSessionAsync { [weak self, weak deferred] opened in
                guard let self, let deferred, self.store === deferred, opened else { return }
                self.activateOpenedStore(deferred, asyncStartup: true)
                self.startPostLaunchHardware()
            }
            return
        }
        _ = ensureSessionStore()
    }

    public func applicationDidFinishLaunching(_ notification: Notification) {
        if store == nil {
            _ = ensureSessionStore()
        }
        // Only customize the menu bar. The Dock selects AppIcon at the current scale and appearance.
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        item.menu = buildStatusMenu()
        statusItem = item
        syncStatusItemIconFromStore()
        KoeWindowPresenter.presentPrimaryWorkspaceWindow()
        if store?.handle != 0 {
            startPostLaunchHardware()
        }
    }

    private func activateOpenedStore(_ openedStore: HostSessionStore, asyncStartup: Bool) {
        syncAppMetadataIfNeeded(useAsync: asyncStartup)
        audioInputMonitor.start { [weak self] in
            self?.syncAudioInputsIfNeededAsync()
        }
        if asyncStartup {
            syncAudioInputsIfNeededAsync(force: true)
        } else {
            syncAudioInputsIfNeeded(force: true)
        }
        openedStore.reconcileMenuSlicesIfNeeded()
        inboxSyncBridge.syncDirectoryWatcher(snapshot: openedStore.settings.inboxSync, store: openedStore)
        applyLifecycle(device: openedStore.device, lifecycle: openedStore.lifecycle)
        syncStatusItemIconFromStore()
        if isWakeupSchedulerActive {
            attachWakeupScheduler(to: openedStore)
        }
    }

    private func startPostLaunchHardware() {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.bluetoothBridge.activateHost()
            self.djiHardware.start()
            self.startWakeupScheduler()
        }
    }

    public func syncAudioInputsIfNeeded(
        force: Bool = false,
        inputsProvider: (() -> [MicrophoneInput])? = nil
    ) {
        guard let store, store.handle != 0 else { return }
        let observedGeneration = audioInputMonitor.currentChangeGeneration
        if !force, inputsProvider == nil, lastSyncedInputs != nil, observedGeneration == lastObservedHardwareGeneration {
            return
        }
        if inputsProvider == nil {
            lastObservedHardwareGeneration = observedGeneration
        }
        let descriptors = HostAudioInputDescriptor.normalized(
            (inputsProvider ?? defaultInputsProvider)().map {
                HostAudioInputDescriptor(id: $0.id, name: $0.name, transport: $0.transport, isDefault: $0.isDefault)
            }
        )
        guard force || lastSyncedInputs != descriptors else { return }
        lastSyncedInputs = descriptors
        store.send(.syncAudioInputs(inputs: descriptors))
    }

    private func syncAudioInputsIfNeededAsync(force: Bool = false) {
        guard let store, store.handle != 0 else { return }
        let observedGeneration = audioInputMonitor.currentChangeGeneration
        if !force, lastSyncedInputs != nil, observedGeneration == lastObservedHardwareGeneration {
            return
        }
        lastObservedHardwareGeneration = observedGeneration
        let applyDescriptors: @MainActor @Sendable ([HostAudioInputDescriptor]) -> Void = { [weak self, weak store] descriptors in
            guard let self, let store, self.store === store, store.handle != 0 else { return }
            let existing = HostAudioInputDescriptor.normalized(
                store.captureStudio.studio.inputs.map {
                    HostAudioInputDescriptor(id: $0.id, name: $0.name, transport: $0.transport, isDefault: $0.isDefault)
                }
            )
            let changedFromRuntime = existing != descriptors
            guard changedFromRuntime else {
                self.lastSyncedInputs = descriptors
                return
            }
            guard force || self.lastSyncedInputs != descriptors else {
                self.lastSyncedInputs = descriptors
                return
            }
            self.lastSyncedInputs = descriptors
            store.sendAsync(.syncAudioInputs(inputs: descriptors))
        }
        if usesSystemInputsProvider {
            DispatchQueue.global(qos: .userInitiated).async {
                let descriptors = HostAudioInputDescriptor.normalized(
                    NativeAudioSource.inputs().map {
                        HostAudioInputDescriptor(id: $0.id, name: $0.name, transport: $0.transport, isDefault: $0.isDefault)
                    }
                )
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        applyDescriptors(descriptors)
                    }
                }
            }
        } else {
            let descriptors = HostAudioInputDescriptor.normalized(
                defaultInputsProvider().map {
                    HostAudioInputDescriptor(id: $0.id, name: $0.name, transport: $0.transport, isDefault: $0.isDefault)
                }
            )
            applyDescriptors(descriptors)
        }
    }

    public func syncAppMetadataIfNeeded(
        infoDictionary: [String: Any]? = Bundle.main.infoDictionary,
        useAsync: Bool = false
    ) {
        guard let store, store.handle != 0, let infoDictionary else { return }
        guard let rawVersion = (infoDictionary["CFBundleShortVersionString"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines),
              !rawVersion.isEmpty else {
            return
        }
        let rawBuild = (infoDictionary["CFBundleVersion"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveBuild = (rawBuild?.isEmpty == false) ? rawBuild! : AppUpdateSnapshot.defaultBuild
        if let lastSyncedAppMetadata,
           lastSyncedAppMetadata.version == rawVersion,
           lastSyncedAppMetadata.build == effectiveBuild {
            return
        }
        store.reconcileMenuSlicesIfNeeded()
        let current = store.settings.appUpdate
        lastSyncedAppMetadata = (version: rawVersion, build: effectiveBuild)
        guard rawVersion != current.currentVersion || effectiveBuild != current.currentBuild else {
            return
        }
        if useAsync {
            store.sendAsync(.syncAppMetadata(version: rawVersion, build: effectiveBuild))
        } else {
            store.send(.syncAppMetadata(version: rawVersion, build: effectiveBuild))
        }
    }

    #if DEBUG
    nonisolated public static let defaultAllowLoopback = true
    #else
    nonisolated public static let defaultAllowLoopback = false
    #endif

    public static func isAllowedExternalReleaseURL(
        _ url: URL,
        allowLoopback: Bool = defaultAllowLoopback
    ) -> Bool {
        guard url.user == nil, url.password == nil, url.fragment == nil else { return false }
        let rawString = url.absoluteString
        let rawBeforeQueryOrFrag = rawString.prefix { $0 != "?" && $0 != "#" }.lowercased()
        if rawBeforeQueryOrFrag.contains("\\")
            || rawBeforeQueryOrFrag.contains("%2e")
            || rawBeforeQueryOrFrag.contains("%2f")
            || rawBeforeQueryOrFrag.contains("%5c") {
            return false
        }
        let pathSegments = url.path.split(separator: "/", omittingEmptySubsequences: false)
        if pathSegments.contains(".") || pathSegments.contains("..") {
            return false
        }
        let scheme = url.scheme?.lowercased()
        let rawHost = url.host?.lowercased() ?? ""
        let host = rawHost.hasSuffix(".") ? String(rawHost.dropLast()) : rawHost
        if host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]" {
            return allowLoopback && (scheme == "http" || scheme == "https")
        }
        guard scheme == "https", host == "github.com" else { return false }
        let port = url.port ?? 443
        guard port == 443 else { return false }
        let path = url.path
        return path == "/semantic-craft/koe/releases"
            || path.hasPrefix("/semantic-craft/koe/releases/")
    }

    private static func openValidatedExternalURL(_ url: URL) {
        guard isAllowedExternalReleaseURL(url) else { return }
        NSWorkspace.shared.open(url)
    }

    private static func normalizedDirectoryPath(_ url: URL) -> String {
        var path = url.path
        while path.count > 1 && path.hasSuffix("/") { path.removeLast() }
        return path
    }

    public static func isSafeRevealDirectory(_ path: String, withinWorkspace workspaceRoot: String) -> Bool {
        validatedRevealDirectoryURL(path, withinWorkspace: workspaceRoot) != nil
    }

    private static func validatedRevealDirectoryURL(_ path: String, withinWorkspace workspaceRoot: String) -> URL? {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedRoot = workspaceRoot.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.hasPrefix("/"), !trimmed.contains("\0"),
              !trimmedRoot.isEmpty, trimmedRoot.hasPrefix("/"), !trimmedRoot.contains("\0") else {
            return nil
        }
        if trimmed.split(separator: "/").contains("..") || trimmedRoot.split(separator: "/").contains("..") {
            return nil
        }
        let fm = FileManager.default
        let stdRoot = URL(fileURLWithPath: trimmedRoot).standardizedFileURL
        let rootURL = stdRoot.resolvingSymlinksInPath()
        var rootIsDir: ObjCBool = false
        guard fm.fileExists(atPath: rootURL.path, isDirectory: &rootIsDir), rootIsDir.boolValue else { return nil }

        let stdTarget = URL(fileURLWithPath: trimmed).standardizedFileURL
        if let attrs = try? fm.attributesOfItem(atPath: stdTarget.path),
           (attrs[.type] as? FileAttributeType) == .typeSymbolicLink {
            return nil
        }
        let targetURL = stdTarget.resolvingSymlinksInPath()
        var targetIsDir: ObjCBool = false
        guard fm.fileExists(atPath: targetURL.path, isDirectory: &targetIsDir), targetIsDir.boolValue else { return nil }

        let rootPath = normalizedDirectoryPath(rootURL)
        let targetPath = normalizedDirectoryPath(targetURL)
        let rootPrefix = rootPath == "/" ? "/" : rootPath + "/"
        guard targetPath == rootPath || targetPath.hasPrefix(rootPrefix) else { return nil }

        let stdRootPath = normalizedDirectoryPath(stdRoot)
        let stdTargetPath = normalizedDirectoryPath(stdTarget)
        let stdRootPrefix = stdRootPath == "/" ? "/" : stdRootPath + "/"
        if stdTargetPath.hasPrefix(stdRootPrefix) {
            var cursor = rootURL
            for component in stdTargetPath.dropFirst(stdRootPrefix.count).split(separator: "/") {
                cursor = cursor.appendingPathComponent(String(component))
                if let attrs = try? fm.attributesOfItem(atPath: cursor.path),
                   (attrs[.type] as? FileAttributeType) == .typeSymbolicLink {
                    return nil
                }
            }
        }
        return targetURL
    }

    private static func revealLocalDirectory(_ path: String, withinWorkspace workspaceRoot: String) {
        guard let target = validatedRevealDirectoryURL(path, withinWorkspace: workspaceRoot) else { return }
        NSWorkspace.shared.activateFileViewerSelecting([target])
    }

    public func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
    public func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        KoeWindowPresenter.presentPrimaryWorkspaceWindow()
        return true
    }
    private func applyLifecycle(device: DeviceSnapshot, lifecycle current: LifecycleSnapshot?) {
        bluetoothBridge.syncWithRuntimeDevice(device)
        bluetoothBridge.flushOutboundFrames()
        if _playback != nil || store?.playback.recordId != nil {
            playback.tick()
        }
        if _capture != nil || store?.hasActiveMicrophone == true {
            capture.apply()
        }
        localTranscription.apply()
        lifecycle.apply(current)
        quitPanel?.update(current)
        KoeWindowPresenter.applyWindowRequest(from: current)
    }
    public func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard let store, store.handle != 0 else { return .terminateNow }
        store.reconcileMenuSlicesIfNeeded()
        if quitPanel != nil { return .terminateLater }
        let result = lifecycle.request()
        bluetoothBridge.flushOutboundFrames()
        if result == .terminateLater {
            let panel = NativeQuitPanel { [weak self] in self?.lifecycle.cancel() }
            quitPanel = panel
            panel.show(store.lifecycle)
        }
        return result
    }
    public func applicationWillTerminate(_ notification: Notification) {
        stopWakeupScheduler()
        Self.invalidateScreenLockTimer(screenLockTimerBox)
        Self.removeWorkspaceObservers(workspaceObserverBox, from: workspaceNotificationCenter)
        Self.removeWorkspaceObservers(distributedObserverBox, from: distributedNotificationCenter)
        Self.removeWorkspaceObservers(dayChangedObserverBox, from: defaultNotificationCenter)
        _audioInputMonitor?.stop()
        _capture?.shutdown()
        _playback?.stop()
        _bluetoothBridge?.shutdown()
        _djiHardware?.stop()
        lifecycle.shutdown()
        _localTranscription?.shutdown()
        inboxSyncBridge.stop()
        store?.shutdown()
    }

    private func startObservingWorkspacePowerNotifications() {
        let onSleep = workspaceNotificationCenter.addObserver(forName: NSWorkspace.willSleepNotification, object: nil, queue: nil) { [weak self] _ in
            guard let delegate = self else { return }
            Self.runOnMainActor { delegate.handleHostSleep() }
        }
        let onWake = workspaceNotificationCenter.addObserver(forName: NSWorkspace.didWakeNotification, object: nil, queue: nil) { [weak self] _ in
            guard let delegate = self else { return }
            Self.runOnMainActor { delegate.handleSystemWake() }
        }
        workspaceObserverBox.withLockUnchecked { $0 = [onSleep, onWake] }
    }

    private func startObservingScreenLockNotifications() {
        let onLock = distributedNotificationCenter.addObserver(
            forName: Notification.Name("com.apple.screenIsLocked"),
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let delegate = self else { return }
            Self.runOnMainActor { delegate.handleScreenLocked() }
        }
        let onUnlock = distributedNotificationCenter.addObserver(
            forName: Notification.Name("com.apple.screenIsUnlocked"),
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let delegate = self else { return }
            Self.runOnMainActor { delegate.handleScreenUnlocked() }
        }
        distributedObserverBox.withLockUnchecked { $0 = [onLock, onUnlock] }
    }

    private func handleSystemWake() {
        if isScreenLocked || !isConsoleSessionUnlocked() {
            pendingUnlockSystemWake = true
            bluetoothBridge.handleHostWake(isConsoleUnlocked: false)
            return
        }
        pendingUnlockSystemWake = false
        handleHostWake()
        if let store {
            store.reconcileMenuSlicesIfNeeded()
            inboxSyncBridge.syncDirectoryWatcher(snapshot: store.settings.inboxSync, store: store, forcePoll: true)
        }
    }

    private func handleScreenLocked() {
        isScreenLocked = true
        bluetoothBridge.handleScreenLocked()
        Self.invalidateScreenLockTimer(screenLockTimerBox)
        let delay = max(0, screenLockGraceSeconds)
        let timer = Timer(timeInterval: delay, repeats: false) { [weak self] _ in
            guard let delegate = self else { return }
            Self.runOnMainActor {
                guard delegate.isScreenLocked else { return }
                delegate.bluetoothBridge.yieldForHost(.screenLocked)
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        screenLockTimerBox.withLockUnchecked { $0 = timer }
    }

    private func handleScreenUnlocked() {
        let unlocked = isConsoleSessionUnlocked()
        guard unlocked else { return }
        isScreenLocked = false
        Self.invalidateScreenLockTimer(screenLockTimerBox)
        bluetoothBridge.handleScreenUnlocked(isConsoleUnlocked: unlocked)
        if pendingUnlockSystemWake {
            pendingUnlockSystemWake = false
            djiHardware.didWake()
            if let store {
                store.reconcileMenuSlicesIfNeeded()
                inboxSyncBridge.syncDirectoryWatcher(snapshot: store.settings.inboxSync, store: store, forcePoll: true)
            }
            if isWakeupSchedulerActive {
                tick()
            }
        } else if let store {
            store.reconcileMenuSlicesIfNeeded()
            inboxSyncBridge.syncDirectoryWatcher(snapshot: store.settings.inboxSync, store: store)
        }
    }

    nonisolated static func defaultConsoleSessionUnlocked() -> Bool {
        guard let session = CGSessionCopyCurrentDictionary() as? [String: Any] else {
            return false
        }
        let onConsole = (session[kCGSessionOnConsoleKey as String] as? Bool) ?? false
        let screenLocked = (session["CGSSessionScreenIsLocked"] as? Bool) ?? false
        return onConsole && !screenLocked
    }

    nonisolated private static func invalidateScreenLockTimer(_ box: OSAllocatedUnfairLock<Timer?>) {
        let timer = box.withLockUnchecked { current -> Timer? in
            let snapshot = current
            current = nil
            return snapshot
        }
        guard let timer else { return }
        if Thread.isMainThread {
            timer.invalidate()
        } else {
            DispatchQueue.main.async { timer.invalidate() }
        }
    }

    nonisolated private static func removeWorkspaceObservers(_ box: OSAllocatedUnfairLock<[NSObjectProtocol]>, from center: NotificationCenter) {
        let tokens = box.withLockUnchecked { current -> [NSObjectProtocol] in
            let snapshot = current
            current = []
            return snapshot
        }
        tokens.forEach(center.removeObserver)
    }

    nonisolated static func runOnMainActor(_ body: @MainActor @Sendable @escaping () -> Void) {
        if Thread.isMainThread {
            MainActor.assumeIsolated(body)
        } else {
            DispatchQueue.main.async { MainActor.assumeIsolated(body) }
        }
    }
    public func applicationDockMenu(_ sender: NSApplication) -> NSMenu? { buildStatusMenu() }
    public func menuNeedsUpdate(_ menu: NSMenu) { populate(menu) }
    public func buildStatusMenu() -> NSMenu {
        let menu = NSMenu(title: "Koe")
        menu.delegate = self
        populate(menu)
        return menu
    }
    private func populate(_ menu: NSMenu) {
        menu.removeAllItems()
        store?.reconcileMenuSlicesIfNeeded()
        let device = store?.device
        let isPhoneOwner = store?.today.picker?.beanControlOwner == "phone"
        let status = NSMenuItem(title: hardwareStatusTitle, action: nil, keyEquivalent: "")
        status.isEnabled = false
        menu.addItem(status)
        menu.addItem(.separator())
        addCaptureItems(to: menu)
        menu.addItem(.separator())
        addNavigationItems(to: menu)
        menu.addItem(.separator())
        if store != nil {
            let beanMenu = NSMenu(title: "录音豆")
            beanMenu.autoenablesItems = false
            if isPhoneOwner {
                addAction("连回 Mac 录音豆", #selector(scanFromMenu), to: beanMenu)
            } else {
                let scanTitle = device?.connected == true ? "重新扫描录音豆" : "查找录音豆"
                let scanItem = addAction(scanTitle, #selector(scanFromMenu), to: beanMenu)
                scanItem.isEnabled = device?.transferPhase != "reconnecting"
                let release = addAction("切回手机（释放控制权）", #selector(releaseBleControl), to: beanMenu)
                release.isEnabled = store?.canReleaseToPhone == true
            }
            menu.addItem(withTitle: "录音豆", action: nil, keyEquivalent: "").submenu = beanMenu
        }
        addAction("手动导入…", #selector(importFromMenu), to: menu).keyEquivalent = "o"
        let open = NSMenuItem(title: "打开 Koe", action: #selector(openWindow), keyEquivalent: "")
        open.target = self
        menu.addItem(open)
        menu.addItem(.separator())
        let appUpdate = store?.settings.appUpdate ?? .empty
        let versionItem = NSMenuItem(title: appUpdate.compactMenuVersionLabel, action: nil, keyEquivalent: "")
        versionItem.isEnabled = false
        menu.addItem(versionItem)
        let updateTitle: String
        if appUpdate.isChecking {
            updateTitle = "正在检查更新…"
        } else if appUpdate.isUpdateAvailable, let latest = appUpdate.latestVersion, !latest.isEmpty {
            updateTitle = "检查更新…（新版本 v\(latest)）"
        } else {
            updateTitle = "检查更新…"
        }
        let isQuitting = store?.lifecycle.map { $0.quitPhase != "running" } ?? false
        let checkUpdateItem = NSMenuItem(title: updateTitle, action: #selector(checkForUpdatesFromMenu), keyEquivalent: "")
        checkUpdateItem.target = self
        checkUpdateItem.isEnabled = !appUpdate.isChecking && !isQuitting
        menu.addItem(checkUpdateItem)
        menu.addItem(.separator())
        let quit = NSMenuItem(title: "退出 Koe", action: #selector(quit), keyEquivalent: "q")
        quit.target = self
        menu.addItem(quit)
    }
    public func requestUpdateCheck() {
        let activeStore = ensureSessionStore()
        activeStore.reconcileMenuSlicesIfNeeded()
        if let quitPhase = activeStore.lifecycle?.quitPhase, quitPhase != "running" {
            activeStore.send(.checkAppUpdate)
            return
        }
        activeStore.requestUpdatePopoverPresentation()
        activeStore.send(.checkAppUpdate)
    }
    @objc public func checkForUpdatesFromMenu() {
        KoeWindowPresenter.presentPrimaryWorkspaceWindow()
        requestUpdateCheck()
    }
    @objc public func showAboutPanel() {
        let activeStore = ensureSessionStore()
        activeStore.reconcileMenuSlicesIfNeeded()
        let appUpdate = activeStore.settings.appUpdate
        NSApp?.activate(ignoringOtherApps: true)
        NSApp?.orderFrontStandardAboutPanel(options: [
            .applicationName: "Koe",
            .applicationVersion: appUpdate.currentVersion,
            .version: appUpdate.currentBuild
        ])
    }
    func prepareManualScan() {
        store?.send(.deviceOpenGuide)
    }
    func handleBleScanRequest() {
        bluetoothBridge.requestScan()
    }
    @objc private func scanFromMenu() {
        store?.reconcileMenuSlicesIfNeeded()
        guard store?.device.transferPhase != "reconnecting" else { return }
        prepareManualScan()
        bluetoothBridge.startScanningIfPoweredOn(initiatedByUser: true)
        KoeWindowPresenter.presentPrimaryWorkspaceWindow()
    }
    @objc private func releaseBleControl() { store?.send(.deviceRelease) }
    @objc private func openWindow() { KoeWindowPresenter.presentPrimaryWorkspaceWindow() }
    @objc private func quit() { NSApp?.terminate(nil) }
}
