import AppKit
import Foundation
import KoeMacUI

@MainActor
public enum KoeWindowPresenter {
    public enum WindowRequestAction: String, Equatable, Sendable {
        case show
        case hide
        case focus
    }

    private static var cachedWorkspaceWindow: NSWindow?
    private static weak var boundStore: HostSessionStore?
    private static var lastHandledWindowRequestSeq: UInt64 = 0
    private static let trackedWindows = NSHashTable<NSWindow>.weakObjects()
    private static let miniaturizedWindows = NSHashTable<NSWindow>.weakObjects()
    private static let deminiaturizingWindows = NSHashTable<NSWindow>.weakObjects()
    private static let windowStores = NSMapTable<NSWindow, HostSessionStore>.weakToWeakObjects()
    private static var observers: [NSObjectProtocol] = []

    public static func isWorkspaceWindow(_ window: NSWindow) -> Bool {
        guard window.sheetParent == nil, !window.styleMask.contains(.docModalWindow) else { return false }
        let className = String(describing: type(of: window))
        if className.contains("StatusBar") || className.contains("Popup") || window is NSPanel {
            return false
        }
        return window.styleMask.contains(.titled) || window.styleMask.contains(.closable)
    }

    private static func registerWorkspaceWindow(_ window: NSWindow) -> HostSessionStore? {
        window.isReleasedWhenClosed = false
        cachedWorkspaceWindow = window
        trackedWindows.add(window)
        if windowStores.object(forKey: window) == nil, let boundStore {
            windowStores.setObject(boundStore, forKey: window)
        }
        return windowStores.object(forKey: window) ?? boundStore
    }

    public static func bind(
        store: HostSessionStore?,
        replacing previousStore: HostSessionStore? = nil,
        onlyUnboundWindows: Bool = false
    ) {
        installObserversIfNeeded()
        let previousBound = boundStore
        boundStore = store
        guard let store else {
            lastHandledWindowRequestSeq = 0
            return
        }
        let initialSeq = store.lifecycle?.windowRequestSeq ?? 0
        if previousBound === store {
            lastHandledWindowRequestSeq = max(lastHandledWindowRequestSeq, initialSeq)
        } else {
            lastHandledWindowRequestSeq = initialSeq
        }
        if let cached = cachedWorkspaceWindow, isWorkspaceWindow(cached) {
            trackedWindows.add(cached)
        }
        var ownsAnyWindow = false
        for win in trackedWindows.allObjects where isWorkspaceWindow(win) {
            let existing = windowStores.object(forKey: win)
            let canClaim: Bool
            if onlyUnboundWindows {
                canClaim = existing == nil || existing?.handle == 0 || existing === store
            } else if let previousStore {
                canClaim = existing == nil || existing?.handle == 0 || existing === store || existing === previousStore
            } else {
                canClaim = true
            }
            guard canClaim else {
                continue
            }
            ownsAnyWindow = true
            win.isReleasedWhenClosed = false
            windowStores.setObject(store, forKey: win)
            if win.isMiniaturized {
                miniaturizedWindows.add(win)
            } else {
                miniaturizedWindows.remove(win)
            }
        }
        if ownsAnyWindow {
            recomputeUISlicesActive(for: store, closingWindow: nil)
        }
    }

    static func unbind(store: HostSessionStore?) {
        guard let store else { return }
        if boundStore === store {
            boundStore = nil
            lastHandledWindowRequestSeq = 0
        }
        for win in trackedWindows.allObjects where windowStores.object(forKey: win) === store {
            windowStores.removeObject(forKey: win)
            trackedWindows.remove(win)
            miniaturizedWindows.remove(win)
            deminiaturizingWindows.remove(win)
            if cachedWorkspaceWindow === win {
                cachedWorkspaceWindow = nil
            }
        }
    }

    public static func rememberWindow(_ window: NSWindow?) {
        installObserversIfNeeded()
        guard let window, isWorkspaceWindow(window) else { return }
        let targetStore = registerWorkspaceWindow(window)
        if window.isMiniaturized {
            miniaturizedWindows.add(window)
        } else {
            miniaturizedWindows.remove(window)
        }
        if let targetStore { recomputeUISlicesActive(for: targetStore, closingWindow: nil) }
    }

    public static func presentWindow(_ window: NSWindow?, activateApp: Bool = true) {
        guard let window else { return }
        installObserversIfNeeded()
        if isWorkspaceWindow(window) {
            let targetStore = registerWorkspaceWindow(window)
            miniaturizedWindows.remove(window)
            if window.isMiniaturized { deminiaturizingWindows.add(window) }
            targetStore?.setUISlicesActive(true)
        }
        if window.isMiniaturized { window.deminiaturize(nil) }
        if activateApp {
            if let app = NSApp, app.activationPolicy() != .regular {
                _ = app.setActivationPolicy(.regular)
            }
            NSApp?.activate(ignoringOtherApps: true)
            window.makeKeyAndOrderFront(nil)
            window.orderFrontRegardless()
        } else {
            window.orderBack(nil)
        }
    }

    private static func resolvePrimaryWorkspaceWindow() -> NSWindow? {
        NSApp?.windows.first(where: { isWorkspaceWindow($0) && $0.isVisible })
            ?? (cachedWorkspaceWindow.flatMap { isWorkspaceWindow($0) ? $0 : nil })
            ?? trackedWindows.allObjects.first(where: { isWorkspaceWindow($0) })
            ?? NSApp?.windows.first(where: { isWorkspaceWindow($0) })
    }

    public static func presentPrimaryWorkspaceWindow() {
        if let app = NSApp, app.activationPolicy() != .regular {
            _ = app.setActivationPolicy(.regular)
        }
        NSApp?.activate(ignoringOtherApps: true)
        if let target = resolvePrimaryWorkspaceWindow() { presentWindow(target) }
    }

    public static func showPrimaryWorkspaceWindowSilently() {
        guard let target = resolvePrimaryWorkspaceWindow() else { return }
        installObserversIfNeeded()
        let targetStore = registerWorkspaceWindow(target)
        miniaturizedWindows.remove(target)
        if target.isMiniaturized {
            deminiaturizingWindows.add(target)
            target.deminiaturize(nil)
        }
        target.orderFront(nil)
        targetStore?.setUISlicesActive(true)
    }

    public static func hideWorkspaceWindows() {
        var windows: [NSWindow] = []
        var seenWindows = Set<ObjectIdentifier>()
        let collectWindow: (NSWindow) -> Void = { window in
            guard isWorkspaceWindow(window) else { return }
            if seenWindows.insert(ObjectIdentifier(window)).inserted {
                windows.append(window)
            }
        }
        if let cached = cachedWorkspaceWindow { collectWindow(cached) }
        for win in trackedWindows.allObjects { collectWindow(win) }
        for win in NSApp?.windows ?? [] { collectWindow(win) }

        var affectedStores: [HostSessionStore] = []
        var seenStores = Set<ObjectIdentifier>()
        let collectStore: (HostSessionStore?) -> Void = { store in
            guard let store else { return }
            if seenStores.insert(ObjectIdentifier(store)).inserted {
                affectedStores.append(store)
            }
        }
        collectStore(boundStore)
        for win in windows {
            deminiaturizingWindows.remove(win)
            miniaturizedWindows.remove(win)
            collectStore(windowStores.object(forKey: win))
            win.orderOut(nil)
        }
        for store in affectedStores {
            let owned = trackedWindows.allObjects.filter {
                isWorkspaceWindow($0) && (windowStores.object(forKey: $0) ?? boundStore) === store
            }
            if owned.isEmpty {
                store.setUISlicesActive(false)
            } else {
                recomputeUISlicesActive(for: store, closingWindow: nil)
            }
        }
    }

    @discardableResult
    public static func applyWindowRequest(
        seq: UInt64,
        action: String?,
        perform: ((WindowRequestAction) -> Void)? = nil
    ) -> WindowRequestAction? {
        guard seq > 0, seq > lastHandledWindowRequestSeq else { return nil }
        lastHandledWindowRequestSeq = seq
        guard let raw = action, let resolved = WindowRequestAction(rawValue: raw) else {
            return nil
        }
        (perform ?? performWindowRequest)(resolved)
        return resolved
    }

    public static func applyWindowRequest(from lifecycle: LifecycleSnapshot?) {
        guard let lifecycle else { return }
        _ = applyWindowRequest(seq: lifecycle.windowRequestSeq, action: lifecycle.windowRequestAction)
    }

    private static func performWindowRequest(_ action: WindowRequestAction) {
        switch action {
        case .show:
            showPrimaryWorkspaceWindowSilently()
        case .hide:
            hideWorkspaceWindows()
        case .focus:
            presentPrimaryWorkspaceWindow()
        }
    }

    private static func installObserversIfNeeded() {
        guard observers.isEmpty else { return }
        let names = [
            NSWindow.didBecomeKeyNotification,
            NSWindow.didBecomeMainNotification,
            NSWindow.didDeminiaturizeNotification,
            NSWindow.didMiniaturizeNotification,
            NSWindow.willCloseNotification
        ]
        observers = names.map { name in
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { notification in
                let eventName = notification.name
                let window = notification.object as? NSWindow
                MainActor.assumeIsolated {
                    handleWindowEvent(name: eventName, window: window)
                }
            }
        }
    }

    private static func handleWindowEvent(name: Notification.Name, window: NSWindow?) {
        guard let window else { return }
        if name == NSWindow.willCloseNotification {
            guard trackedWindows.contains(window) else { return }
        }
        guard isWorkspaceWindow(window), let targetStore = registerWorkspaceWindow(window) else { return }
        switch name {
        case NSWindow.willCloseNotification:
            deminiaturizingWindows.remove(window)
            miniaturizedWindows.remove(window)
            recomputeUISlicesActive(for: targetStore, closingWindow: window)
        case NSWindow.didMiniaturizeNotification:
            deminiaturizingWindows.remove(window)
            miniaturizedWindows.add(window)
            recomputeUISlicesActive(for: targetStore, closingWindow: nil)
        case NSWindow.didDeminiaturizeNotification:
            deminiaturizingWindows.remove(window)
            miniaturizedWindows.remove(window)
            recomputeUISlicesActive(for: targetStore, closingWindow: nil)
        default:
            miniaturizedWindows.remove(window)
            recomputeUISlicesActive(for: targetStore, closingWindow: nil)
        }
    }

    private static func recomputeUISlicesActive(for store: HostSessionStore, closingWindow: NSWindow?) {
        let windows = trackedWindows.allObjects.filter {
            isWorkspaceWindow($0) && (windowStores.object(forKey: $0) ?? boundStore) === store
        }
        guard !windows.isEmpty else { return }
        let anyActive = windows.contains { window in
            window !== closingWindow
                && (window.isVisible || deminiaturizingWindows.contains(window))
                && !miniaturizedWindows.contains(window)
        }
        store.setUISlicesActive(anyActive)
    }
}
