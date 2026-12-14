import AppKit
import Foundation
import KoeMacUI
import Testing
@testable import Koe

private final class SpyWorkspaceWindow: NSWindow {
    var simulatedMiniaturized = false
    var deminiaturizeCalls = 0
    var orderFrontCalls = 0
    var makeKeyAndOrderFrontCalls = 0
    var orderOutCalls = 0

    override var isMiniaturized: Bool {
        simulatedMiniaturized || super.isMiniaturized
    }

    override func deminiaturize(_ sender: Any?) {
        deminiaturizeCalls += 1
        simulatedMiniaturized = false
        super.deminiaturize(sender)
    }

    override func orderFront(_ sender: Any?) {
        orderFrontCalls += 1
        super.orderFront(sender)
    }

    override func makeKeyAndOrderFront(_ sender: Any?) {
        makeKeyAndOrderFrontCalls += 1
        super.makeKeyAndOrderFront(sender)
    }

    override func orderOut(_ sender: Any?) {
        orderOutCalls += 1
        super.orderOut(sender)
    }
}

extension SerializedMacHostSuites {
    @Suite("KoeWindowPresenter window request lifecycle dispatch", .serialized)
    struct WindowRequestPresenterTests {
        @Test("applyWindowRequest enforces monotonic seq idempotency and routes show, hide, focus, and unknown actions")
        @MainActor
        func monotonicSequenceAndActionRouting() {
            KoeWindowPresenter.bind(store: nil)
            defer { KoeWindowPresenter.bind(store: nil) }

            var dispatched: [KoeWindowPresenter.WindowRequestAction] = []
            let sink: (KoeWindowPresenter.WindowRequestAction) -> Void = { dispatched.append($0) }

            #expect(KoeWindowPresenter.applyWindowRequest(seq: 0, action: "show", perform: sink) == nil)
            #expect(dispatched.isEmpty)

            #expect(KoeWindowPresenter.applyWindowRequest(seq: 1, action: "show", perform: sink) == .show)
            #expect(KoeWindowPresenter.applyWindowRequest(seq: 1, action: "show", perform: sink) == nil)
            #expect(KoeWindowPresenter.applyWindowRequest(seq: 0, action: "hide", perform: sink) == nil)
            #expect(dispatched == [.show])

            #expect(KoeWindowPresenter.applyWindowRequest(seq: 2, action: "hide", perform: sink) == .hide)
            #expect(KoeWindowPresenter.applyWindowRequest(seq: 1, action: "focus", perform: sink) == nil)
            #expect(KoeWindowPresenter.applyWindowRequest(seq: 3, action: "focus", perform: sink) == .focus)
            #expect(KoeWindowPresenter.applyWindowRequest(seq: 4, action: "unknown", perform: sink) == nil)
            #expect(KoeWindowPresenter.applyWindowRequest(seq: 4, action: "show", perform: sink) == nil)
            #expect(KoeWindowPresenter.applyWindowRequest(seq: 5, action: nil, perform: sink) == nil)
            #expect(dispatched == [.show, .hide, .focus])
        }

        @Test("show reveals silently without stealing focus, hide orders out and deactivates UI slices, and bind ignores stale startup seq")
        @MainActor
        func silentShowHideAndStoreBindReset() throws {
            let root = FileManager.default.temporaryDirectory.appendingPathComponent("koe-winreq-\(UUID().uuidString)")
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
            let store = HostSessionStore(workspacePath: root.path)
            let window = SpyWorkspaceWindow(
                contentRect: NSRect(x: -16000, y: -16000, width: 900, height: 600),
                styleMask: [.titled, .closable, .miniaturizable, .resizable],
                backing: .buffered,
                defer: false
            )
            window.alphaValue = 0
            window.collectionBehavior = [.ignoresCycle, .transient]

            defer {
                window.orderOut(nil)
                KoeWindowPresenter.unbind(store: store)
                store.shutdown()
                try? FileManager.default.removeItem(at: root)
            }

            KoeWindowPresenter.bind(store: store)
            KoeWindowPresenter.rememberWindow(window)

            window.simulatedMiniaturized = true
            window.orderOut(nil)
            store.setUISlicesActive(false)
            window.orderFrontCalls = 0
            window.makeKeyAndOrderFrontCalls = 0
            window.deminiaturizeCalls = 0
            window.orderOutCalls = 0

            KoeWindowPresenter.applyWindowRequest(from: LifecycleSnapshot(
                keepAwake: false,
                quitPhase: "running",
                message: nil,
                windowRequestSeq: 1,
                windowRequestAction: "show"
            ))
            #expect(window.deminiaturizeCalls == 1)
            #expect(window.orderFrontCalls == 1)
            #expect(window.makeKeyAndOrderFrontCalls == 0)
            #expect(window.isVisible)
            #expect(store.isUISlicesActive)

            KoeWindowPresenter.applyWindowRequest(from: LifecycleSnapshot(
                keepAwake: false,
                quitPhase: "running",
                message: nil,
                windowRequestSeq: 1,
                windowRequestAction: "hide"
            ))
            #expect(window.orderOutCalls == 0)
            #expect(window.isVisible)

            KoeWindowPresenter.applyWindowRequest(from: LifecycleSnapshot(
                keepAwake: false,
                quitPhase: "running",
                message: nil,
                windowRequestSeq: 2,
                windowRequestAction: "hide"
            ))
            #expect(window.orderOutCalls == 1)
            #expect(!window.isVisible)
            #expect(!store.isUISlicesActive)

            KoeWindowPresenter.unbind(store: store)
            var replayed = false
            #expect(KoeWindowPresenter.applyWindowRequest(seq: 1, action: "show", perform: { _ in replayed = true }) == .show)
            #expect(replayed)
        }
    }
}
